//! Host the installed Microsoft document previewers in an isolated COM server.
//! All window and apartment operations stay on the Slint event-loop thread.
use slint::ComponentHandle;
use std::{
    cell::RefCell,
    path::Path,
    ptr::null_mut,
    rc::Rc,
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
    CreateWindowExW, DestroyWindow, SetWindowPos, SWP_NOACTIVATE, SWP_NOCOPYBITS, SWP_SHOWWINDOW,
    WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS,
};

const PDF: GUID = GUID::from_u128(0x3a84f9c2_6164_485c_a7d9_4b27f8ac009e);
const POWERPOINT: GUID = GUID::from_u128(0x65235197_874b_4a07_bdc5_e65ea825b718);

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
            let _ = self.handler.Unload();
            DestroyWindow(self.child.0);
        }
    }
}

impl Host {
    fn open(parent: HWND, path: &Path, bounds: [i32; 4]) -> Result<Self> {
        let clsid = if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
        {
            PDF
        } else {
            POWERPOINT
        };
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
            host.place(bounds)?;
            host.handler.DoPreview()?;
            Ok(host)
        }
    }

    fn place(&self, bounds: [i32; 4]) -> Result<()> {
        let [x, y, right, bottom] = bounds;
        let rect = RECT {
            left: 0,
            top: 0,
            right,
            bottom,
        };
        unsafe {
            SetWindowPos(
                self.child.0,
                null_mut(),
                x,
                y,
                right,
                bottom,
                SWP_NOACTIVATE | SWP_NOCOPYBITS | SWP_SHOWWINDOW,
            );
            self.handler.SetWindow(self.child, &rect)
        }
    }
}

struct Placement {
    path: slint::SharedString,
    bounds: [i32; 4],
    changed_at: Instant,
    attempted: bool,
    host: Option<Host>,
}

pub(crate) fn connect(ui: &crate::WorkspaceWindow) {
    let state = Rc::new(RefCell::new(None::<Placement>));
    let current = state.clone();
    let owner = ui.as_weak();
    ui.global::<crate::PreviewHost>().on_release(move || {
        if let Ok(mut active) = current.try_borrow_mut() {
            if active.take().is_some() {
                if let Some(ui) = owner.upgrade() {
                    ui.window().request_redraw();
                }
            }
        }
    });
    let weak = ui.as_weak();
    ui.global::<crate::PreviewHost>()
        .on_place(move |path, x, y, w, h| {
            let Some(ui) = weak.upgrade() else { return };
            let Ok(mut active) = state.try_borrow_mut() else {
                return;
            };
            if ui.get_preview_blocked() || w < 80. || h < 48. {
                active.take();
                return;
            }
            let Some(parent) = crate::window_placement::window_handle(ui.window()) else {
                return;
            };
            let scale = ui.window().scale_factor();
            let bounds = [x, y, w, h].map(|n| (n * scale).round() as i32);
            if active
                .as_ref()
                .is_none_or(|placed| placed.path != path || placed.bounds != bounds)
            {
                // Native previewers can leave their previous surface behind when moved
                // across the file list. Recreate the child once the bounds settle.
                active.take();
                *active = Some(Placement {
                    path,
                    bounds,
                    changed_at: Instant::now(),
                    attempted: false,
                    host: None,
                });
                ui.window().request_redraw();
                return;
            }
            let placed = active.as_mut().unwrap();
            if !placed.attempted && placed.changed_at.elapsed() >= Duration::from_millis(100) {
                placed.attempted = true;
                placed.host = Host::open(HWND(parent), Path::new(placed.path.as_str()), bounds)
                    .map_err(|err| tracing::warn!(?err, "Native document preview unavailable"))
                    .ok();
            }
        });
}
