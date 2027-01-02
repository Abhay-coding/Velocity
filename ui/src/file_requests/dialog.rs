//! The file windows of other apps: recognizing them, keeping them out of sight, and answering them.
//! The window stays the app's own. It is only invisible, and gets a path and its own Open or Cancel command.
use std::{
    cell::RefCell,
    io,
    path::Path,
    ptr::{null, null_mut},
    sync::{
        atomic::{AtomicU32, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use windows_sys::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::{CloseHandle, HWND, LPARAM, RECT, WAIT_TIMEOUT},
        Graphics::{
            Dwm::{DwmSetWindowAttribute, DWMNCRP_DISABLED, DWMNCRP_USEWINDOWSTYLE, DWMWA_NCRENDERING_POLICY},
            Gdi::{RedrawWindow, RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME, RDW_INVALIDATE},
        },
        System::{
            SystemInformation::GetTickCount,
            Threading::{GetCurrentThreadId, OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE},
        },
        UI::{
            Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK},
            Input::KeyboardAndMouse::IsWindowEnabled,
            WindowsAndMessaging::*,
        },
    },
};

/// Followed by a process number.
const GUARD: &str = "--dialog-guard";
/// On every hidden window. The value is the last sign of life of Velocity.
/// A test build has its own, so that it never shares a window with an installed Velocity.
const MARK: PCWSTR = if cfg!(feature = "desktop-acceptance") { w!("Velocity.Hidden.Trial") } else { w!("Velocity.Hidden") };
/// Where a window was before it had to wait beside the screen.
const PLACE: PCWSTR = if cfg!(feature = "desktop-acceptance") { w!("Velocity.Place.Trial") } else { w!("Velocity.Place") };
/// Without a sign of life for this long, the guard shows the window again.
const SILENCE: i32 = 2500;
/// Only file windows have this part. It is made well before the window is shown.
const FILES: &str = "DUIViewWndClassName";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Kind {
    Open,
    Save,
    Folder,
}

impl Kind {
    /// By the number of the name field, the same in every language of Windows.
    fn of(field: i32, in_box: bool) -> Option<Self> {
        match (field, in_box) {
            (1148, true) => Some(Self::Open),
            (1001, true) => Some(Self::Save),
            (1152, false) => Some(Self::Folder),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Dialog {
    pub window: HWND,
    field: HWND,
    pub kind: Kind,
}
// A window handle is a number that every thread may use.
unsafe impl Send for Dialog {}

fn is(window: HWND, class: &str) -> bool {
    let mut name = [0u16; 64];
    let length = unsafe { GetClassNameW(window, name.as_mut_ptr(), name.len() as i32) };
    name[..length as usize].iter().copied().eq(class.encode_utf16())
}

fn message(window: HWND, message: u32, size: usize, data: LPARAM) -> Option<usize> {
    let mut answer = 0;
    let sent = unsafe { SendMessageTimeoutW(window, message, size, data, SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT | SMTO_BLOCK, 400, &mut answer) };
    (sent != 0).then_some(answer)
}

fn text(window: HWND) -> Option<Vec<u16>> {
    let mut text = vec![0u16; 32768];
    let length = message(window, WM_GETTEXT, text.len(), text.as_mut_ptr() as LPARAM)?;
    text.truncate(length);
    Some(text)
}

/// The styles of a part tell what it will be while its window is not on screen yet.
unsafe extern "system" fn find_field(child: HWND, found: LPARAM) -> i32 {
    let style = GetWindowLongW(child, GWL_STYLE) as u32;
    if !is(child, "Edit") || style & WS_VISIBLE == 0 || style & WS_DISABLED != 0 || GetWindowLongW(child, GWL_STYLE) & (ES_PASSWORD | ES_READONLY) != 0 {
        return 1;
    }
    let Some(kind) = Kind::of(GetDlgCtrlID(child), is(GetParent(child), "ComboBox")) else { return 1 };
    *(found as *mut Option<(HWND, Kind)>) = Some((child, kind));
    0
}

impl Dialog {
    pub fn identify(window: HWND) -> Option<Self> {
        unsafe {
            if IsWindowVisible(window) == 0 || IsWindowEnabled(window) == 0 {
                return None;
            }
            let dialog = Self::coming(window)?;
            (IsWindowVisible(dialog.field) != 0).then_some(dialog)
        }
    }

    /// Recognizes a file window that the app still prepares.
    pub fn coming(window: HWND) -> Option<Self> {
        unsafe {
            if !is(window, "#32770") {
                return None;
            }
            let button = |id| is(GetDlgItem(window, id), "Button");
            if !button(IDOK) || !button(IDCANCEL) || FindWindowExW(window, null_mut(), w!("DUIViewWndClassName"), null()).is_null() {
                return None;
            }
            let mut found: Option<(HWND, Kind)> = None;
            EnumChildWindows(window, Some(find_field), (&raw mut found) as LPARAM);
            let (field, kind) = found?;
            Some(Self { window, field, kind })
        }
    }

    pub fn open(self) -> bool {
        unsafe { IsWindow(self.window) != 0 }
    }

    pub fn hidden(self) -> bool {
        hidden(self.window)
    }

    pub fn give_back(self) {
        give_back(self.window);
    }

    /// The app, or the message that its file window shows now.
    pub fn bring_forward(self) {
        unsafe { SetForegroundWindow(GetLastActivePopup(self.window)) };
    }

    /// The name that the app proposes.
    pub fn name(self) -> String {
        text(self.field).map(|name| String::from_utf16_lossy(&name)).unwrap_or_default()
    }

    /// The kind of files that the app asks for, in its own words.
    pub fn filter(self) -> String {
        let choice = unsafe { GetDlgItem(self.window, 1136) };
        if choice.is_null() { String::new() } else { text(choice).map(|text| String::from_utf16_lossy(&text)).unwrap_or_default() }
    }

    /// Whether the app takes more than one file. Only accessibility tells this, and only once the list is there.
    pub fn several(self) -> Option<bool> {
        use windows::Win32::{
            Foundation::HWND as Window,
            System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED},
            UI::Accessibility::{CUIAutomation, IUIAutomation, IUIAutomationSelectionPattern, TreeScope_Descendants, UIA_ClassNamePropertyId, UIA_SelectionPatternId},
        };
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().ok()?;
            let ask = || -> windows::core::Result<bool> {
                let automation: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
                let list = automation.CreatePropertyCondition(UIA_ClassNamePropertyId, &windows::core::VARIANT::from("UIItemsView"))?;
                let found = automation.ElementFromHandle(Window(self.window as _))?.FindFirst(TreeScope_Descendants, &list)?;
                let choice: IUIAutomationSelectionPattern = found.GetCurrentPatternAs(UIA_SelectionPatternId)?;
                Ok(choice.CurrentCanSelectMultiple()?.as_bool())
            };
            let mut answer = None;
            for _ in 0..12 {
                answer = ask().ok();
                if answer.is_some() || !self.open() {
                    break;
                }
                thread::sleep(Duration::from_millis(150));
            }
            CoUninitialize();
            answer
        }
    }

    /// Fills the name field and presses the app's own button. False leaves everything as it was.
    pub fn accept(self, name: &[u16]) -> bool {
        if !self.hidden() || Self::identify(self.window) != Some(self) || name.contains(&0) {
            return false;
        }
        let before = text(self.field);
        if !self.fill(name) {
            if let Some(before) = before { self.fill(&before); }
            return false;
        }
        self.confirm();
        true
    }

    /// Whether the name that the app proposed is back in the field.
    pub fn holds(self, name: &str) -> bool {
        text(self.field).is_some_and(|text| text.iter().copied().eq(name.encode_utf16()))
    }

    fn fill(self, name: &[u16]) -> bool {
        let wide: Vec<u16> = name.iter().copied().chain([0]).collect();
        if message(self.field, WM_SETTEXT, 0, wide.as_ptr() as LPARAM) != Some(1) {
            return false;
        }
        let parent = unsafe { GetParent(self.field) };
        if is(parent, "ComboBox") {
            // Save As reads the field again only after the box around it reports a change.
            let change = (unsafe { GetDlgCtrlID(parent) } as usize & 0xFFFF) | (CBN_EDITCHANGE as usize) << 16;
            if message(unsafe { GetParent(parent) }, WM_COMMAND, change, parent as LPARAM).is_none() {
                return false;
            }
        }
        // A field that cuts off a long list would open the wrong files.
        text(self.field).as_deref() == Some(name)
    }

    pub fn cancel(self) {
        self.press(IDCANCEL);
    }

    pub fn confirm(self) {
        self.press(IDOK);
    }

    fn press(self, button: i32) {
        // Windows remembers where its file window was, and centers the questions of the app on it.
        come_back(self.window);
        unsafe { PostMessageW(self.window, WM_COMMAND, button as usize, GetDlgItem(self.window, button) as LPARAM) };
    }
}

/// One path stands alone. Several are quoted, as Windows itself writes them.
pub(super) fn written(paths: &[std::path::PathBuf]) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    let wide = |path: &Path| path.as_os_str().encode_wide().collect::<Vec<u16>>();
    if let [path] = paths {
        return wide(path);
    }
    let quote = u16::from(b'"');
    paths.iter().enumerate().flat_map(|(index, path)| {
        (index > 0).then_some(u16::from(b' ')).into_iter().chain([quote]).chain(wide(path)).chain([quote])
    }).collect()
}

fn hidden(window: HWND) -> bool {
    !unsafe { GetPropW(window, MARK) }.is_null()
}

fn sign_of_life(window: HWND) -> bool {
    // Never zero, which would mean no mark.
    unsafe { SetPropW(window, MARK, (GetTickCount() | 1) as usize as _) != 0 }
}

/// The mark comes first, so that no window is hidden that nobody would show again.
/// It fails for programs that run as administrator, and those keep their window.
fn hide(window: HWND) -> bool {
    unsafe {
        let style = GetWindowLongW(window, GWL_EXSTYLE);
        if style & WS_EX_LAYERED as i32 != 0 || hidden(window) || !sign_of_life(window) {
            return false;
        }
        SetWindowLongW(window, GWL_EXSTYLE, style | WS_EX_LAYERED as i32);
        if SetLayeredWindowAttributes(window, 0, 0, LWA_ALPHA) == 0 {
            give_back(window);
            return false;
        }
        shadow(window, false);
        true
    }
}

/// Some apps, such as Claude, take the layered style away from their file window after it is shown.
fn stay_hidden(window: HWND) {
    unsafe {
        let style = GetWindowLongW(window, GWL_EXSTYLE);
        if style & WS_EX_LAYERED as i32 == 0 {
            SetWindowLongW(window, GWL_EXSTYLE, style | WS_EX_LAYERED as i32);
            SetLayeredWindowAttributes(window, 0, 0, LWA_ALPHA);
        }
    }
}

fn pack(x: i32, y: i32) -> usize {
    (u64::from(x as u32) << 32 | u64::from(y as u32)) as usize ^ EVER
}

fn unpack(place: usize) -> (i32, i32) {
    let place = (place ^ EVER) as u64;
    ((place >> 32) as i32, place as i32)
}

/// So that the top left corner is not zero, which would mean no place. No window is at this one.
const EVER: usize = 0x8000_0000_8000_0000;

/// Below all screens nothing of the window can show up, whatever the app does to it.
/// The same column keeps it with its screen and its scaling.
fn step_aside(window: HWND) {
    unsafe {
        let mut area = RECT::default();
        if !GetPropW(window, PLACE).is_null() || GetWindowRect(window, &mut area) == 0 || SetPropW(window, PLACE, pack(area.left, area.top) as _) == 0 {
            return;
        }
        let below = GetSystemMetrics(SM_YVIRTUALSCREEN) + GetSystemMetrics(SM_CYVIRTUALSCREEN) + 200;
        place(window, area.left, below);
    }
}

fn come_back(window: HWND) {
    let was = unsafe { RemovePropW(window, PLACE) };
    if !was.is_null() {
        let (x, y) = unpack(was as usize);
        place(window, x, y);
    }
}

fn place(window: HWND, x: i32, y: i32) {
    unsafe { SetWindowPos(window, null_mut(), x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER) };
}

/// Windows draws the shadow of a window even when the window itself is invisible.
fn shadow(window: HWND, on: bool) {
    let policy = if on { DWMNCRP_USEWINDOWSTYLE } else { DWMNCRP_DISABLED };
    unsafe { DwmSetWindowAttribute(window, DWMWA_NCRENDERING_POLICY as u32, (&raw const policy).cast(), size_of_val(&policy) as u32) };
}

fn give_back(window: HWND) {
    unsafe {
        if RemovePropW(window, MARK).is_null() {
            return;
        }
        come_back(window);
        shadow(window, true);
        SetLayeredWindowAttributes(window, 0, 255, LWA_ALPHA);
        SetWindowLongW(window, GWL_EXSTYLE, GetWindowLongW(window, GWL_EXSTYLE) & !(WS_EX_LAYERED as i32));
        RedrawWindow(window, null(), null_mut(), RDW_ERASE | RDW_INVALIDATE | RDW_FRAME | RDW_ALLCHILDREN);
    }
}

/// A short second process while a window is hidden. It shows the window again if Velocity ends or stops answering.
pub(crate) fn guard() -> bool {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new(GUARD)) {
        return false;
    }
    let Some(velocity) = args.next().and_then(|pid| pid.to_str()?.parse().ok()) else { return true };
    struct Round {
        all: bool,
        left: u32,
    }
    unsafe extern "system" fn look(window: HWND, round: LPARAM) -> i32 {
        let round = &mut *(round as *mut Round);
        let life = GetPropW(window, MARK) as usize as u32;
        if life != 0 {
            round.left += 1;
            if round.all || GetTickCount().wrapping_sub(life) as i32 > SILENCE {
                give_back(window);
            }
        }
        1
    }
    let look_around = |all| {
        let mut round = Round { all, left: 0 };
        unsafe { EnumWindows(Some(look), (&raw mut round) as LPARAM) };
        round.left
    };
    unsafe {
        let process = OpenProcess(PROCESS_SYNCHRONIZE, 0, velocity);
        let mut idle = 0;
        while !process.is_null() && WaitForSingleObject(process, 250) == WAIT_TIMEOUT {
            idle = if look_around(false) == 0 { idle + 1 } else { 0 };
            if idle > 8 {
                return true;
            }
        }
        look_around(true);
    }
    true
}

struct Seen {
    window: HWND,
    made: Instant,
    shown: Option<Instant>,
    /// Velocity knows about it and gets ready.
    told: bool,
}

struct Watch {
    /// Hidden windows that were not handed over yet.
    seen: Vec<Seen>,
    /// The one that waits for an answer.
    held: Option<HWND>,
    suits: Box<dyn Fn(HWND) -> bool>,
    found: Box<dyn Fn(Dialog)>,
    beat: Instant,
    guard: Option<std::process::Child>,
}

thread_local! {
    static WATCH: RefCell<Option<Watch>> = const { RefCell::new(None) };
}

/// When the main thread last did something. Without it the hidden window gets no sign of life either.
static PULSE: AtomicU32 = AtomicU32::new(0);

pub(super) fn pulse() {
    PULSE.store(unsafe { GetTickCount() }, Ordering::Relaxed);
}

unsafe extern "system" fn event(_: HWINEVENTHOOK, kind: u32, window: HWND, object: i32, child: i32, _: u32, _: u32) {
    if object != OBJID_WINDOW || child != 0 || window.is_null() {
        return;
    }
    WATCH.with_borrow_mut(|watch| {
        let Some(watch) = watch else { return };
        if kind == EVENT_OBJECT_CREATE && is(window, FILES) {
            let root = GetAncestor(window, GA_ROOT);
            if is(root, "#32770") && !watch.seen.iter().any(|seen| seen.window == root) && (watch.suits)(root) && hide(root) {
                super::step("hidden");
                // Windows reports late now and then. Then the window is there already.
                let shown = (IsWindowVisible(root) != 0).then(Instant::now);
                watch.seen.push(Seen { window: root, made: Instant::now(), shown, told: false });
                watch.call_guard();
            }
        } else if kind == EVENT_OBJECT_SHOW {
            if let Some(seen) = watch.seen.iter_mut().find(|seen| seen.window == window) {
                super::step("shown");
                seen.shown.get_or_insert_with(Instant::now);
            }
        }
    });
}

impl Watch {
    fn call_guard(&mut self) {
        if self.guard.as_mut().is_some_and(|guard| matches!(guard.try_wait(), Ok(None))) {
            return;
        }
        let started = std::env::current_exe().and_then(|exe| std::process::Command::new(exe).arg(GUARD).arg(std::process::id().to_string()).spawn());
        match started {
            Ok(guard) => self.guard = Some(guard),
            Err(error) => {
                // Without the guard no window stays hidden.
                tracing::warn!(%error, "Could not guard the file window of an app");
                self.seen.drain(..).for_each(|seen| give_back(seen.window));
            }
        }
    }

    fn settle(&mut self) {
        let found = &self.found;
        let held = &mut self.held;
        self.seen.retain_mut(|seen| {
            if unsafe { IsWindow(seen.window) } == 0 {
                return false;
            }
            let Some(shown) = seen.shown else {
                // Made but never shown.
                let keep = seen.made.elapsed() < Duration::from_secs(10);
                if !keep {
                    give_back(seen.window);
                } else if !seen.told {
                    if let Some(dialog) = Dialog::coming(seen.window) {
                        super::step("coming");
                        seen.told = true;
                        pulse();
                        found(dialog);
                    }
                }
                return keep;
            };
            if let Some(dialog) = Dialog::identify(seen.window) {
                super::step("known");
                *held = Some(seen.window);
                step_aside(seen.window);
                pulse();
                if !seen.told { found(dialog); }
                return false;
            }
            // Its parts can come a moment later.
            let keep = shown.elapsed() < Duration::from_millis(400);
            if !keep { give_back(seen.window); }
            keep
        });
        for window in self.seen.iter().map(|seen| seen.window).chain(self.held) {
            if hidden(window) { stay_hidden(window); }
        }
        if self.beat.elapsed() > Duration::from_millis(250) {
            self.beat = Instant::now();
            if self.held.is_some_and(|window| !hidden(window)) {
                self.held = None;
            }
            let alive = unsafe { GetTickCount() }.wrapping_sub(PULSE.load(Ordering::Relaxed)) < 1000;
            let held = self.held.filter(|_| alive);
            self.seen.iter().map(|seen| seen.window).chain(held).for_each(|window| { sign_of_life(window); });
        }
    }
}

/// Catches file windows until it is dropped.
pub(super) struct Catcher {
    thread: u32,
    worker: Option<thread::JoinHandle<()>>,
}

impl Catcher {
    /// Both run on the catching thread and must return soon.
    pub fn start(suits: impl Fn(HWND) -> bool + Send + 'static, found: impl Fn(Dialog) + Send + 'static) -> io::Result<Self> {
        let (send, receive) = mpsc::sync_channel(0);
        let worker = thread::Builder::new().name("velocity-file-requests".into()).spawn(move || {
            let mut message = MSG::default();
            // The queue has to exist before the end can be posted to it.
            unsafe { PeekMessageW(&mut message, null_mut(), 0, 0, PM_NOREMOVE) };
            WATCH.set(Some(Watch { seen: Vec::new(), held: None, suits: Box::new(suits), found: Box::new(found), beat: Instant::now(), guard: None }));
            let hook = unsafe { SetWinEventHook(EVENT_OBJECT_CREATE, EVENT_OBJECT_SHOW, null_mut(), Some(event), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS) };
            if hook.is_null() {
                let _ = send.send(Err(io::Error::last_os_error()));
                return;
            }
            let mut running = send.send(Ok(unsafe { GetCurrentThreadId() })).is_ok();
            while running {
                // It sleeps until Windows reports a window, and looks often only while one is on its way.
                let wait = WATCH.with_borrow(|watch| watch.as_ref().map_or(u32::MAX, |watch| if !watch.seen.is_empty() { 5 } else if watch.held.is_some() { 10 } else { u32::MAX }));
                unsafe { MsgWaitForMultipleObjects(0, null(), 0, wait, QS_ALLINPUT) };
                while unsafe { PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) } != 0 {
                    running &= message.message != WM_QUIT;
                    unsafe { DispatchMessageW(&message) };
                }
                WATCH.with_borrow_mut(|watch| if let Some(watch) = watch { watch.settle(); });
            }
            unsafe { UnhookWinEvent(hook) };
            if let Some(watch) = WATCH.take() {
                watch.seen.iter().map(|seen| seen.window).chain(watch.held).for_each(give_back);
            }
        })?;
        let thread = receive.recv().map_err(io::Error::other)??;
        Ok(Self { thread, worker: Some(worker) })
    }
}

impl Drop for Catcher {
    fn drop(&mut self) {
        if unsafe { PostThreadMessageW(self.thread, WM_QUIT, 0, 0) } != 0 {
            let _ = self.worker.take().unwrap().join();
        }
    }
}

/// The window of the app that the person was in.
pub(super) fn behind(dialog: HWND) -> HWND {
    let owner = unsafe { GetWindow(dialog, GW_OWNER) };
    if owner.is_null() { dialog } else { owner }
}

/// The program that asks. Browsers show the file window from a helper process, so the window behind it counts.
pub(super) fn requester(dialog: HWND) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(behind(dialog), &mut pid) };
    pid
}

pub(super) fn close(process: windows_sys::Win32::Foundation::HANDLE) {
    unsafe { CloseHandle(process) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn plain(paths: &[&str]) -> String {
        String::from_utf16(&written(&paths.iter().map(PathBuf::from).collect::<Vec<_>>())).unwrap()
    }

    #[test]
    fn one_file_stands_alone_and_several_are_quoted() {
        assert_eq!(plain(&[r"C:\Trip\résumé, 1.txt"]), r"C:\Trip\résumé, 1.txt");
        assert_eq!(plain(&[r"C:\Trip\a b.png", r"D:\c.png"]), r#""C:\Trip\a b.png" "D:\c.png""#);
    }

    #[test]
    fn the_name_field_tells_what_is_asked() {
        assert_eq!(Kind::of(1148, true), Some(Kind::Open));
        assert_eq!(Kind::of(1001, true), Some(Kind::Save));
        assert_eq!(Kind::of(1152, false), Some(Kind::Folder));
        assert_eq!(Kind::of(1148, false), None, "A field of the app itself can have the same number");
        assert_eq!(Kind::of(41477, true), None);
    }

    #[test]
    fn a_window_finds_its_place_again() {
        for place in [(0, 0), (200, 80), (-1920, -40), (-1, 3000), (i32::MAX, 0)] {
            assert_ne!(pack(place.0, place.1), 0);
            assert_eq!(unpack(pack(place.0, place.1)), place);
        }
    }

    #[test]
    fn watching_starts_and_ends() {
        for _ in 0..2 {
            drop(Catcher::start(|_| false, |_| {}).unwrap());
        }
    }
}
