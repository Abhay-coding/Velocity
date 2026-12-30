//! The title bar belongs to the app, so the tabs can lie in it. Windows still moves, snaps, resizes and shadows the window.
use std::{cell::{Cell, RefCell}, collections::HashMap, mem::size_of, ptr::null_mut, rc::Rc, time::Duration};

use slint::ComponentHandle;
use windows::Win32::{Foundation::RECT as Area, UI::Shell::{SHAppBarMessage, ABE_BOTTOM, ABE_LEFT, ABE_RIGHT, ABE_TOP, ABM_GETAUTOHIDEBAREX, APPBARDATA}};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, ScreenToClient, MONITORINFO, MONITOR_DEFAULTTONEAREST},
    UI::{
        HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow, GetSystemMetricsForDpi},
        Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT},
        WindowsAndMessaging::{
            CallWindowProcW, DefWindowProcW, GetWindowLongW, GetWindowRect, IsZoomed, PostMessageW, SetWindowLongPtrW, SetWindowPos, ShowWindow,
            GWLP_WNDPROC, GWL_EXSTYLE, GWL_STYLE, HTCAPTION, HTCLIENT, HTMAXBUTTON, HTTOP, SIZE_MAXIMIZED, SIZE_MINIMIZED, SM_CXPADDEDBORDER, SM_CYSIZEFRAME,
            SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOSENDCHANGING, SWP_NOZORDER, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE,
            WM_ACTIVATE, WM_CLOSE, WM_DPICHANGED, WM_NCCALCSIZE, WM_NCDESTROY, WM_NCHITTEST, WM_NCLBUTTONDBLCLK, WM_NCLBUTTONDOWN,
            WM_NCLBUTTONUP, WM_NCMOUSEMOVE, WM_SIZE, WM_WINDOWPOSCHANGING, WINDOWPOS, WNDPROC,
        },
    },
};

use crate::{window_placement::window_handle, SearchBar, WindowFrame};

/// The pointer left the frame. windows-sys keeps it with the common controls.
const WM_NCMOUSELEAVE: u32 = 0x02A2;
/// The part of the window with the maximize button. The others move the window.
const FILL: usize = 3;

struct Frame {
    previous: WNDPROC,
    ui: slint::Weak<SearchBar>,
    /// In pixels of the window.
    parts: Cell<[RECT; 4]>,
    hovered: Cell<bool>,
    pressed: Cell<bool>,
}

thread_local! {
    static FRAMES: RefCell<HashMap<isize, Rc<Frame>>> = RefCell::default();
}

fn inside(part: &RECT, x: i32, y: i32) -> bool {
    x >= part.left && x < part.right && y >= part.top && y < part.bottom
}

/// What lies at a point of the window that Windows takes for its content.
fn hit(parts: &[RECT; 4], edge: i32, x: i32, y: i32) -> u32 {
    if inside(&parts[FILL], x, y) {
        HTMAXBUTTON
    } else if y < edge {
        HTTOP
    } else if parts[..FILL].iter().any(|part| inside(part, x, y)) {
        HTCAPTION
    } else {
        HTCLIENT
    }
}

fn metric(window: HWND, what: i32) -> i32 {
    unsafe { GetSystemMetricsForDpi(what, GetDpiForWindow(window)) }
}

fn border(window: HWND) -> i32 {
    metric(window, SM_CYSIZEFRAME) + metric(window, SM_CXPADDEDBORDER)
}

/// The height of the title bar that Windows would add above the content.
fn title(window: HWND) -> i32 {
    let mut around = RECT::default();
    unsafe {
        let style = |which| GetWindowLongW(window, which) as u32;
        AdjustWindowRectExForDpi(&mut around, style(GWL_STYLE), 0, style(GWL_EXSTYLE), GetDpiForWindow(window));
    }
    -around.top
}

/// The window library asks for a size of the content like this, and Windows itself never does.
const CONTENT_SIZE: u32 = SWP_NOMOVE | SWP_NOOWNERZORDER | SWP_NOACTIVATE | SWP_NOZORDER;

impl Frame {
    /// The window procedure can run in the middle of a frame, so the interface hears about it afterwards.
    fn tell(&self, change: impl FnOnce(&WindowFrame) + Send + 'static) {
        let _ = self.ui.upgrade_in_event_loop(move |ui| change(&ui.global::<WindowFrame>()));
    }

    fn hover(&self, on: bool) {
        if self.hovered.replace(on) != on {
            self.tell(move |frame| frame.set_fill_hover(on));
        }
        if !on {
            self.press(false);
        }
    }

    fn press(&self, on: bool) {
        if self.pressed.replace(on) != on {
            self.tell(move |frame| frame.set_fill_pressed(on));
        }
    }
}

unsafe extern "system" fn procedure(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let Some(frame) = FRAMES.with_borrow(|frames| frames.get(&(window as isize)).cloned()) else {
        return DefWindowProcW(window, message, w, l);
    };
    let before = || CallWindowProcW(frame.previous, window, message, w, l);
    match message {
        WM_NCCALCSIZE if w != 0 => {
            // The first rectangle is the one of the window, and becomes the one of its content.
            let content = l as *mut RECT;
            let top = (*content).top;
            before();
            (*content).top = top;
            if IsZoomed(window) != 0 {
                // A maximized window reaches past the screen by the width of its border.
                (*content).top += border(window);
                make_room(window, &mut *content);
            }
            0
        }
        WM_NCHITTEST => {
            let result = before();
            if result != HTCLIENT as LRESULT {
                return result;
            }
            let mut at = POINT { x: (l & 0xffff) as i16 as i32, y: (l >> 16 & 0xffff) as i16 as i32 };
            ScreenToClient(window, &mut at);
            let edge = if IsZoomed(window) != 0 { 0 } else { border(window) };
            hit(&frame.parts.get(), edge, at.x, at.y) as LRESULT
        }
        WM_NCMOUSEMOVE => {
            let on = w == HTMAXBUTTON as usize;
            frame.hover(on);
            if !on {
                return before();
            }
            let mut track = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE | TME_NONCLIENT, hwndTrack: window, dwHoverTime: 0 };
            TrackMouseEvent(&mut track);
            0
        }
        WM_NCMOUSELEAVE => {
            frame.hover(false);
            before()
        }
        // Windows would draw its own old button here.
        WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if w == HTMAXBUTTON as usize => {
            frame.press(true);
            0
        }
        WM_NCLBUTTONUP if w == HTMAXBUTTON as usize => {
            if frame.pressed.get() {
                frame.press(false);
                fill(window);
            }
            0
        }
        WM_WINDOWPOSCHANGING => {
            let wanted = l as *mut WINDOWPOS;
            // It adds room for a title bar that is not there, so the window would grow every time.
            if (*wanted).flags & (CONTENT_SIZE | SWP_NOSIZE) == CONTENT_SIZE {
                (*wanted).cy -= title(window);
            }
            before()
        }
        WM_DPICHANGED => {
            // The window library adds a title bar to the new size. Windows proposes the right one.
            let wanted = *(l as *const RECT);
            let result = before();
            if IsZoomed(window) == 0 {
                SetWindowPos(window, null_mut(), wanted.left, wanted.top, wanted.right - wanted.left, wanted.bottom - wanted.top, SWP_NOACTIVATE | SWP_NOZORDER);
            }
            result
        }
        WM_SIZE => {
            if w != SIZE_MINIMIZED as usize {
                let maximized = w == SIZE_MAXIMIZED as usize;
                frame.tell(move |frame| frame.set_maximized(maximized));
            }
            before()
        }
        WM_ACTIVATE => {
            let active = w & 0xffff != 0;
            frame.tell(move |frame| frame.set_active(active));
            before()
        }
        WM_NCDESTROY => {
            let result = before();
            FRAMES.with_borrow_mut(|frames| frames.remove(&(window as isize)));
            result
        }
        _ => before(),
    }
}

/// A taskbar that hides itself comes back only when a window leaves it a line of the screen.
fn make_room(window: HWND, content: &mut RECT) {
    const LINE: i32 = 2;
    let mut monitor = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    if unsafe { GetMonitorInfoW(MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST), &mut monitor) } == 0 {
        return;
    }
    let RECT { left, top, right, bottom } = monitor.rcMonitor;
    let hides = |edge| {
        let mut ask = APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, uEdge: edge, rc: Area { left, top, right, bottom }, ..Default::default() };
        unsafe { SHAppBarMessage(ABM_GETAUTOHIDEBAREX, &mut ask) != 0 }
    };
    if hides(ABE_BOTTOM) {
        content.bottom -= LINE;
    } else if hides(ABE_TOP) {
        content.top += LINE;
    } else if hides(ABE_LEFT) {
        content.left += LINE;
    } else if hides(ABE_RIGHT) {
        content.right -= LINE;
    }
}

fn fill(window: HWND) {
    unsafe { ShowWindow(window, if IsZoomed(window) != 0 { SW_RESTORE } else { SW_MAXIMIZE }) };
}

/// Call after the window was shown. Windows makes it a little later, and makes a new one after it was hidden.
pub(crate) fn install(ui: &SearchBar) {
    if !attach(ui) {
        let weak = ui.as_weak();
        let timer = Rc::new(slint::Timer::default());
        let (tries, own) = (Cell::new(0), timer.clone());
        timer.start(slint::TimerMode::Repeated, Duration::from_millis(5), move || {
            tries.set(tries.get() + 1);
            if tries.get() > 400 || weak.upgrade().is_none_or(|ui| attach(&ui)) {
                own.stop();
            }
        });
    }
}

fn attach(ui: &SearchBar) -> bool {
    let Some(window) = window_handle(ui.window()) else { return false };
    if FRAMES.with_borrow(|frames| frames.contains_key(&(window as isize))) {
        return true;
    }
    let desk = ui.global::<WindowFrame>();
    let weak = ui.as_weak();
    desk.on_placed(move |part, x, y, width, height| {
        let Some(ui) = weak.upgrade() else { return };
        let scale = ui.window().scale_factor();
        let Some(frame) = window_handle(ui.window()).and_then(|window| FRAMES.with_borrow(|frames| frames.get(&(window as isize)).cloned())) else { return };
        let mut parts = frame.parts.get();
        let Some(place) = parts.get_mut(part as usize) else { return };
        let pixel = |value: f32| (value * scale).round() as i32;
        *place = RECT { left: pixel(x), top: pixel(y), right: pixel(x + width), bottom: pixel(y + height) };
        frame.parts.set(parts);
    });
    macro_rules! handle {
        ($event:ident, |$window:ident| $body:expr) => {{
            let weak = ui.as_weak();
            desk.$event(move || {
                if let Some($window) = weak.upgrade().and_then(|ui| window_handle(ui.window())) {
                    $body;
                }
            });
        }};
    }
    handle!(on_minimize, |window| unsafe { ShowWindow(window, SW_MINIMIZE) });
    handle!(on_fill, |window| fill(window));
    handle!(on_close, |window| unsafe { PostMessageW(window, WM_CLOSE, 0, 0) });
    unsafe {
        let previous = SetWindowLongPtrW(window, GWLP_WNDPROC, procedure as *const () as isize);
        if previous == 0 {
            return true;
        }
        let frame = Frame {
            previous: std::mem::transmute::<isize, WNDPROC>(previous),
            ui: ui.as_weak(),
            parts: Cell::default(),
            hovered: Cell::default(),
            pressed: Cell::default(),
        };
        FRAMES.with_borrow_mut(|frames| frames.insert(window as isize, Rc::new(frame)));
        // The content keeps its size, so the window loses the height of the title bar.
        let mut bounds = RECT::default();
        let kept = if IsZoomed(window) != 0 || GetWindowRect(window, &mut bounds) == 0 { SWP_NOSIZE } else { 0 };
        SetWindowPos(
            window, null_mut(), 0, 0, bounds.right - bounds.left, bounds.bottom - bounds.top - title(window),
            SWP_FRAMECHANGED | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSENDCHANGING | SWP_NOZORDER | kept,
        );
        desk.set_maximized(IsZoomed(window) != 0);
    }
    // A window made anew must hear about the places again.
    desk.set_custom(true);
    desk.set_round(desk.get_round() + 1);
    true
}

#[test]
fn the_tabs_and_buttons_stay_out_of_the_part_that_moves_the_window() {
    let part = |left, right| RECT { left, top: 0, right, bottom: 40 };
    let parts = [RECT::default(), part(400, 900), RECT::default(), part(946, 992)];
    assert_eq!(hit(&parts, 8, 200, 20), HTCLIENT, "A tab must get its clicks");
    assert_eq!(hit(&parts, 8, 600, 20), HTCAPTION);
    assert_eq!(hit(&parts, 8, 600, 3), HTTOP, "The upper edge must resize the window");
    assert_eq!(hit(&parts, 0, 600, 3), HTCAPTION, "A maximized window has no edge");
    assert_eq!(hit(&parts, 8, 960, 3), HTMAXBUTTON, "Windows shows its layouts over this button");
    assert_eq!(hit(&parts, 8, 920, 20), HTCLIENT);
    assert_eq!(hit(&parts, 8, 600, 60), HTCLIENT);
}
