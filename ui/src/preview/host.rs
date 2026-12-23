//! Host the installed Microsoft document previewers in an isolated COM server.
//! Office can take seconds to start, so each previewer runs on its own thread and the app stays responsive.
use slint::ComponentHandle;
use std::{
    cell::RefCell,
    path::Path,
    ptr::null_mut,
    rc::Rc,
    sync::{
        atomic::{AtomicU8, AtomicUsize, Ordering},
        mpsc::{self, Receiver, Sender, TryRecvError},
        Arc,
    },
    time::{Duration, Instant},
};
use windows::{
    core::{Interface, Result, GUID, HSTRING},
    Win32::{
        Foundation::{HWND, RECT},
        System::Com::{
            CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_LOCAL_SERVER,
            COINIT_APARTMENTTHREADED, STGM_READ, STGM_SHARE_DENY_NONE,
        },
        UI::Shell::{
            IInitializeWithItem, IPreviewHandler, IShellItem,
            PropertiesSystem::{IInitializeWithFile, IInitializeWithStream},
            SHCreateItemFromParsingName, SHCreateStreamOnFileEx,
        },
    },
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, MsgWaitForMultipleObjects, PeekMessageW, SetWindowPos, ShowWindow, TranslateMessage, MSG, PM_REMOVE, QS_ALLINPUT, SW_HIDE, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOCOPYBITS, SWP_SHOWWINDOW,
    WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS,
};

const WORD: GUID = GUID::from_u128(0x84f66100_ff7c_4fb4_b0c0_02cd7fb668fe);
const EXCEL: GUID = GUID::from_u128(0x00020827_0000_0000_c000_000000000046);
const POWERPOINT: GUID = GUID::from_u128(0x65235197_874b_4a07_bdc5_e65ea825b718);

/// Only Microsoft's own Office previewers are used, never whatever a file type is registered to.
fn previewer(extension: &str) -> Option<GUID> {
    Some(match extension {
        "doc" | "docx" | "docm" | "rtf" => WORD,
        "xls" | "xlsx" | "xlsm" => EXCEL,
        "ppt" | "pptx" | "pptm" | "pps" | "ppsx" => POWERPOINT,
        _ => return None,
    })
}

pub(super) fn available(extension: &str) -> bool {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CLASSES_ROOT, RRF_RT_ANY};
    previewer(extension).is_some_and(|id| {
        let key = HSTRING::from(format!("CLSID\\{{{id:?}}}"));
        unsafe { RegGetValueW(HKEY_CLASSES_ROOT, key.as_ptr(), std::ptr::null(), RRF_RT_ANY, null_mut(), null_mut(), null_mut()) == 0 }
    })
}

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

struct Host {
    child: HWND,
    handler: IPreviewHandler,
    _apartment: Apartment,
}

impl Drop for Host {
    fn drop(&mut self) {
        unsafe {
            // Unloading can take a while, so the old page is hidden first.
            ShowWindow(self.child.0, SW_HIDE);
            let _ = self.handler.Unload();
            DestroyWindow(self.child.0);
        }
    }
}

impl Host {
    fn open(parent: HWND, path: &Path, bounds: [i32; 4]) -> Result<Self> {
        let clsid = previewer(&super::extension(path)).ok_or_else(windows::core::Error::from_win32)?;
        let name = HSTRING::from(path.as_os_str());
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
            let apartment = Apartment;
            let handler: IPreviewHandler = CoCreateInstance(&clsid, None, CLSCTX_LOCAL_SERVER)?;
            if let Ok(init) = handler.cast::<IInitializeWithStream>() {
                let stream = SHCreateStreamOnFileEx(
                    &name,
                    (STGM_READ | STGM_SHARE_DENY_NONE).0,
                    0,
                    false,
                    None,
                )?;
                init.Initialize(&stream, STGM_READ.0)?;
            } else if let Ok(init) = handler.cast::<IInitializeWithFile>() {
                init.Initialize(&name, STGM_READ.0)?;
            } else {
                let item: IShellItem = SHCreateItemFromParsingName(&name, None)?;
                handler
                    .cast::<IInitializeWithItem>()?
                    .Initialize(&item, STGM_READ.0)?;
            }
            let child = CreateWindowExW(
                0,
                windows_sys::core::w!("STATIC"),
                null_mut(),
                WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
                0,
                0,
                1,
                1,
                parent.0,
                null_mut(),
                null_mut(),
                null_mut(),
            );
            if child.is_null() {
                return Err(windows::core::Error::from_win32());
            }
            let host = Host {
                child: HWND(child),
                handler,
                _apartment: apartment,
            };
            // Shown by its thread once the preview is ready and still wanted.
            host.move_to(bounds, false);
            let [_, _, right, bottom] = bounds;
            host.handler.SetWindow(host.child, &RECT { left: 0, top: 0, right, bottom })?;
            host.handler.DoPreview()?;
            Ok(host)
        }
    }

    /// Moves and resizes the running previewer, so it keeps its page and zoom.
    fn move_to(&self, [x, y, w, h]: [i32; 4], show: bool) {
        let show = if show { SWP_SHOWWINDOW } else { SWP_HIDEWINDOW };
        unsafe { SetWindowPos(self.child.0, null_mut(), x, y, w, h, SWP_NOACTIVATE | SWP_NOCOPYBITS | show) };
    }

    fn place(&self, bounds: [i32; 4], show: bool, resized: bool) {
        self.move_to(bounds, show);
        if resized {
            let [_, _, right, bottom] = bounds;
            let _ = unsafe { self.handler.SetRect(&RECT { left: 0, top: 0, right, bottom }) };
        }
    }
}

type Place = ([i32; 4], bool);

const STARTING: u8 = 0;
const READY: u8 = 1;
const FAILED: u8 = 2;
/// Previewers still starting or closing. A stuck Office cannot collect more threads than this.
const MOST: usize = 3;
static RUNNING: AtomicUsize = AtomicUsize::new(0);

/// A previewer on its own thread. Dropping this closes it.
struct Remote {
    places: Sender<Place>,
    status: Arc<AtomicU8>,
}

impl Remote {
    /// Returns nothing while too many earlier previewers are still closing.
    fn start(parent: HWND, path: &Path, first: Place) -> Option<Self> {
        if RUNNING.fetch_add(1, Ordering::AcqRel) >= MOST {
            RUNNING.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        let (places, commands) = mpsc::channel();
        let status = Arc::new(AtomicU8::new(STARTING));
        let (parent, path, report) = (parent.0 as usize, path.to_owned(), status.clone());
        std::thread::spawn(move || {
            struct Leave;
            impl Drop for Leave {
                fn drop(&mut self) {
                    RUNNING.fetch_sub(1, Ordering::AcqRel);
                }
            }
            let _leave = Leave;
            match Host::open(HWND(parent as _), &path, first.0) {
                Ok(host) => host.serve(first, commands, &report),
                Err(error) => {
                    tracing::warn!(?error, "Office preview unavailable");
                    report.store(FAILED, Ordering::Release);
                }
            }
        });
        Some(Self { places, status })
    }
}

impl Host {
    /// Follows the pane until the app lets go of it.
    fn serve(self, first: Place, commands: Receiver<Place>, status: &AtomicU8) {
        let mut now = first.0;
        let mut wanted = Some(first);
        loop {
            loop {
                match commands.try_recv() {
                    Ok(place) => wanted = Some(place),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return,
                }
            }
            if let Some((bounds, show)) = wanted.take() {
                self.place(bounds, show, bounds[2..] != now[2..]);
                now = bounds;
                status.store(READY, Ordering::Release);
            }
            unsafe {
                MsgWaitForMultipleObjects(0, std::ptr::null(), 0, 16, QS_ALLINPUT);
                let mut message = MSG::default();
                while PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) != 0 {
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
        }
    }
}

struct Placement {
    path: slint::SharedString,
    bounds: [i32; 4],
    shown: bool,
    changed_at: Instant,
    seen: Instant,
    host: Option<Remote>,
}

pub(super) fn connect<T: ComponentHandle + 'static>(ui: &T, host: fn(&T) -> crate::PreviewHost<'_>) {
    let state = Rc::new(RefCell::new(None::<Placement>));
    let (current, owner) = (state.clone(), ui.as_weak());
    let release = Rc::new(move || {
        let Ok(mut active) = current.try_borrow_mut() else { return };
        let gone = active.take();
        drop(active);
        if gone.is_some() {
            if let Some(ui) = owner.upgrade() {
                host(&ui).set_office_ready(false);
                host(&ui).set_office_failed(false);
                ui.window().request_redraw();
            }
        }
    });
    let now = release.clone();
    host(ui).on_release(move || now());
    let watch = Rc::new(slint::Timer::default());
    let weak = ui.as_weak();
    host(ui).on_place(move |path, x, y, w, h, show| {
        let Some(ui) = weak.upgrade() else { return };
        if w < 80. || h < 48. {
            return release();
        }
        let Some(parent) = crate::window_placement::window_handle(ui.window()) else { return };
        let scale = ui.window().scale_factor();
        let bounds = [x, y, w, h].map(|n| (n * scale).round() as i32);
        let Ok(mut active) = state.try_borrow_mut() else { return };
        if active.as_ref().is_none_or(|placed| placed.path != path) {
            *active = Some(Placement { path, bounds, shown: show, changed_at: Instant::now(), seen: Instant::now(), host: None });
            host(&ui).set_office_ready(false);
            host(&ui).set_office_failed(false);
            // Closing the pane stops the calls, so an unseen previewer is removed.
            let (state, release) = (state.clone(), release.clone());
            watch.start(slint::TimerMode::Repeated, Duration::from_millis(250), move || {
                let lost = state.try_borrow().is_ok_and(|active| active.as_ref().is_some_and(|placed| placed.seen.elapsed() > Duration::from_millis(700)));
                if lost {
                    release();
                }
            });
            return;
        }
        let placed = active.as_mut().unwrap();
        placed.seen = Instant::now();
        if placed.bounds != bounds || placed.shown != show {
            (placed.bounds, placed.shown) = (bounds, show);
            if let Some(host) = &placed.host {
                let _ = host.places.send((bounds, show));
                // Slint redraws what the previewer uncovered.
                ui.window().request_redraw();
            }
        }
        // Office is slow to start, so files that are only passed over never start it.
        if show && placed.host.is_none() && placed.changed_at.elapsed() >= Duration::from_millis(350) {
            placed.host = Remote::start(HWND(parent), Path::new(placed.path.as_str()), (bounds, show));
        }
        let status = placed.host.as_ref().map_or(STARTING, |remote| remote.status.load(Ordering::Acquire));
        host(&ui).set_office_ready(status == READY);
        host(&ui).set_office_failed(status == FAILED);
    });
}
