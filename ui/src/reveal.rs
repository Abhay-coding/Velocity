//! Shows the window only when its picture is ready. Windows keeps the picture from the last time, so without this the
//! old folder would flash up, jump to its new place and change while the person looks.
use std::{
    cell::RefCell,
    ptr::null_mut,
    time::{Duration, Instant},
};

use slint::{ComponentHandle, Timer, TimerMode};
use windows_sys::{
    core::BOOL,
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_CLOAK},
        System::Threading::GetCurrentThreadId,
        UI::WindowsAndMessaging::{CallNextHookEx, IsIconic, IsWindowVisible, SetWindowsHookExW, UnhookWindowsHookEx, HCBT_ACTIVATE, HHOOK, WH_CBT},
    },
};

use crate::{window_placement::window_handle, SearchBar};

/// A window never stays unseen for longer, whatever happens.
const LONGEST: Duration = Duration::from_millis(400);
const LONGEST_HELD: Duration = Duration::from_secs(12);

#[derive(Clone, Copy, PartialEq)]
enum Then {
    /// Appears with its next picture.
    Show,
    /// Waits for `show`.
    Hold,
    /// Only draws once, so that the first real opening is as quick as all others.
    Hide,
}

struct Cover {
    ui: slint::Weak<SearchBar>,
    window: HWND,
    then: Then,
    drawn: bool,
    since: Instant,
    _timer: Timer,
}

thread_local! {
    static COVER: RefCell<Option<Cover>> = const { RefCell::new(None) };
}

fn cloak(window: HWND, on: bool) -> bool {
    let on = BOOL::from(on);
    unsafe { DwmSetWindowAttribute(window, DWMWA_CLOAK as u32, (&raw const on).cast(), size_of_val(&on) as u32) == 0 }
}

/// Call before the window is shown. A window that is on screen already stays as it is.
pub(crate) fn cover(ui: &SearchBar) {
    begin(ui, Then::Show);
}

/// The same, but the window waits for `show`.
pub(crate) fn hold(ui: &SearchBar) {
    begin(ui, Then::Hold);
}

fn begin(ui: &SearchBar, then: Then) {
    let Some(window) = window_handle(ui.window()) else { return };
    let covered = COVER.with_borrow_mut(|cover| cover.as_mut().filter(|cover| cover.window == window).map(|cover| {
        (cover.then, cover.drawn, cover.since) = (then, false, Instant::now());
    }).is_some());
    // A minimized window grows out of the taskbar as usual.
    if covered || unsafe { IsWindowVisible(window) != 0 || IsIconic(window) != 0 } || !cloak(window, true) {
        return;
    }
    let timer = Timer::default();
    timer.start(TimerMode::Repeated, Duration::from_millis(4), look);
    COVER.set(Some(Cover { ui: ui.as_weak(), window, then, drawn: false, since: Instant::now(), _timer: timer }));
}

/// Everything is in place, so the next picture is the right one.
pub(crate) fn await_picture(ui: &SearchBar) {
    COVER.with_borrow_mut(|cover| if let Some(cover) = cover { cover.drawn = false; });
    ui.window().request_redraw();
}

/// The window was drawn. Called while it still is, so the picture counts from the next round on.
pub(crate) fn drawn() {
    COVER.with_borrow_mut(|cover| if let Some(cover) = cover { cover.drawn = true; });
}

/// Nothing is missing any more.
pub(crate) fn ready() -> bool {
    COVER.with_borrow(|cover| cover.as_ref().is_none_or(|cover| cover.drawn))
}

pub(crate) fn show() {
    if let Some(cover) = COVER.take() { cloak(cover.window, false); }
}

fn look() {
    let Some((ui, then, drawn, age)) = COVER.with_borrow(|cover| cover.as_ref().map(|cover| (cover.ui.clone(), cover.then, cover.drawn, cover.since.elapsed()))) else { return };
    match then {
        Then::Show if drawn || age > LONGEST => show(),
        Then::Hold if age > LONGEST_HELD => show(),
        Then::Hide if drawn || age > LONGEST => {
            if let Some(ui) = ui.upgrade() { let _ = ui.hide(); }
            show();
        }
        _ => {}
    }
}

/// Draws the window once without anybody seeing it.
pub(crate) fn warm(ui: &SearchBar) {
    if ui.window().is_visible() {
        return;
    }
    begin(ui, Then::Hide);
    if COVER.with_borrow(Option::is_some) {
        quietly(|| { let _ = ui.show(); });
        await_picture(ui);
    }
}

/// Windows shown by this do not take the keyboard from the app in front.
pub(crate) fn quietly<T>(show: impl FnOnce() -> T) -> T {
    struct Hook(HHOOK);
    impl Drop for Hook {
        fn drop(&mut self) {
            unsafe { UnhookWindowsHookEx(self.0) };
        }
    }
    unsafe extern "system" fn refuse(code: i32, size: WPARAM, data: LPARAM) -> LRESULT {
        if code == HCBT_ACTIVATE as i32 { 1 } else { CallNextHookEx(null_mut(), code, size, data) }
    }
    let hook = unsafe { SetWindowsHookExW(WH_CBT, Some(refuse), null_mut(), GetCurrentThreadId()) };
    let _hook = (!hook.is_null()).then_some(Hook(hook));
    show()
}
