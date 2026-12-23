//! The floating preview opened with Space. One window serves every Velocity window.
use std::cell::RefCell;

use slint::{
    platform::{Key, WindowEvent},
    ComponentHandle, LogicalSize, SharedString, Weak,
};
use windows_sys::Win32::{
    Foundation::RECT,
    Graphics::{
        Dwm::{DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND},
        Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST},
    },
    UI::{
        Input::KeyboardAndMouse::ReleaseCapture,
        WindowsAndMessaging::{
            GetWindowRect, PostMessageW, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos,
            GWLP_HWNDPARENT, HTCAPTION, SWP_NOZORDER, WM_NCLBUTTONDOWN,
        },
    },
};

use crate::{
    preview::{self, layout},
    window_placement::window_handle,
    PreviewHost, PreviewView, QuickLookWindow, SearchBar, Theme,
};

struct QuickLook {
    window: QuickLookWindow,
    owner: Option<Weak<SearchBar>>,
}

thread_local! {
    static QUICK: RefCell<Option<QuickLook>> = const { RefCell::new(None) };
}

fn same(left: &Weak<SearchBar>, right: &SearchBar) -> bool {
    left.upgrade().is_some_and(|left| std::ptr::eq(left.window(), right.window()))
}

/// Matches the floating window to what its owner has selected.
pub(crate) fn sync(ui: &SearchBar) {
    let (window, owned) = QUICK.with_borrow(|quick| match quick {
        Some(quick) => (Some(quick.window.clone_strong()), quick.owner.as_ref().is_some_and(|owner| same(owner, ui))),
        None => (None, false),
    });
    if !ui.get_quick_open() {
        if let (Some(window), true) = (window, owned) {
            close(&window, ui);
        }
        return;
    }
    let window = match window {
        Some(window) => window,
        None => match create() {
            Ok(window) => window,
            Err(error) => {
                tracing::warn!(%error, "Quick Look could not open");
                return;
            }
        },
    };
    window.set_name(ui.get_quick_name());
    window.set_place(ui.get_quick_place());
    window.set_category(ui.get_quick_category());
    window.set_folder(ui.get_quick_folder());
    window.set_ready(ui.get_quick_ready());
    let view = ui.get_quick_preview();
    if window.get_view().token != view.token || !window.get_ready() {
        window.set_view(view);
    }
    if !owned {
        mirror_theme(ui, &window);
        QUICK.with_borrow_mut(|quick| {
            if let Some(quick) = quick {
                quick.owner = Some(ui.as_weak());
            }
        });
        if window.show().is_ok() {
            place(&window, ui);
        }
        window.invoke_focus_keys();
    }
}

fn mirror_theme(ui: &SearchBar, window: &QuickLookWindow) {
    let (source, target) = (ui.global::<Theme>(), window.global::<Theme>());
    target.set_high_contrast(source.get_high_contrast());
    target.set_reduce_motion(source.get_reduce_motion());
    target.set_text_scale(source.get_text_scale());
    target.set_system_canvas(source.get_system_canvas());
    target.set_system_ink(source.get_system_ink());
    target.set_system_highlight(source.get_system_highlight());
    target.set_system_highlight_ink(source.get_system_highlight_ink());
    target.set_windows_accent_on_dark(source.get_windows_accent_on_dark());
    target.set_windows_accent_on_light(source.get_windows_accent_on_light());
    target.set_windows_accent(source.get_windows_accent());
    window.set_dark(ui.get_dark());
}

#[cfg(feature = "desktop-acceptance")]
pub(crate) fn window() -> Option<QuickLookWindow> {
    QUICK.with_borrow(|quick| quick.as_ref().map(|quick| quick.window.clone_strong()))
}

fn owner() -> Option<SearchBar> {
    QUICK.with_borrow(|quick| quick.as_ref()?.owner.as_ref()?.upgrade())
}

/// Keys pressed here act on the list behind, so selection stays in one place.
fn send_key(key: SharedString) {
    if let Some(ui) = owner() {
        let _ = ui.window().dispatch_event_with_result(WindowEvent::KeyPressed { text: key.clone() });
        let _ = ui.window().dispatch_event_with_result(WindowEvent::KeyReleased { text: key });
    }
}

fn create() -> Result<QuickLookWindow, slint::PlatformError> {
    let window = QuickLookWindow::new()?;
    preview::connect_viewer(&window, |window| window.global::<PreviewHost>());
    let saved = layout::get();
    if saved.quick_width > 0. && saved.quick_height > 0. {
        window.window().set_size(LogicalSize::new(saved.quick_width.max(380.), saved.quick_height.max(280.)));
    }
    window.on_forward(send_key);
    window.on_dismiss(|| {
        if let Some(ui) = owner() {
            ui.invoke_close_quick_look();
        }
    });
    window.on_open_item(|| {
        if let Some(ui) = owner() {
            ui.invoke_close_quick_look();
        }
        send_key(Key::Return.into());
    });
    window.window().on_close_requested(|| {
        if let Some(ui) = owner() {
            ui.invoke_close_quick_look();
        }
        slint::CloseRequestResponse::HideWindow
    });
    let weak = window.as_weak();
    window.on_drag(move || {
        let weak = weak.clone();
        // Windows runs the move itself. Slint must first see the button as released.
        slint::Timer::single_shot(std::time::Duration::ZERO, move || {
            let Some(window) = weak.upgrade() else { return };
            let Some(handle) = window_handle(window.window()) else { return };
            let _ = window.window().dispatch_event_with_result(WindowEvent::PointerReleased {
                position: slint::LogicalPosition::new(-1., -1.),
                button: slint::platform::PointerEventButton::Left,
            });
            unsafe {
                ReleaseCapture();
                PostMessageW(handle, WM_NCLBUTTONDOWN, HTCAPTION as usize, 0);
            }
        });
    });
    let weak = window.as_weak();
    window.on_fill(move || {
        if let Some(window) = weak.upgrade() {
            window.window().set_maximized(!window.window().is_maximized());
        }
    });
    QUICK.with_borrow_mut(|quick| *quick = Some(QuickLook { window: window.clone_strong(), owner: None }));
    Ok(window)
}

fn close(window: &QuickLookWindow, ui: &SearchBar) {
    let size = window.window().size().to_logical(window.window().scale_factor());
    if !window.window().is_maximized() && size.width >= 100. {
        layout::change(|layout| (layout.quick_width, layout.quick_height) = (size.width, size.height));
    }
    window.global::<PreviewHost>().invoke_media_stop();
    window.global::<PreviewHost>().invoke_release();
    QUICK.with_borrow_mut(|quick| {
        if let Some(quick) = quick {
            quick.owner = None;
        }
    });
    // Dropping the view stops its document process.
    window.set_ready(false);
    window.set_view(PreviewView::default());
    let _ = window.hide();
    if let Some(handle) = window_handle(ui.window()).filter(|_| ui.window().is_visible()) {
        unsafe { SetForegroundWindow(handle) };
    }
}

/// Centers the window over its owner and keeps it above that window.
fn place(window: &QuickLookWindow, ui: &SearchBar) {
    let (Some(handle), Some(owner)) = (window_handle(window.window()), window_handle(ui.window())) else { return };
    unsafe {
        SetWindowLongPtrW(handle, GWLP_HWNDPARENT, owner as isize);
        let corner = DWMWCP_ROUND;
        DwmSetWindowAttribute(handle, DWMWA_WINDOW_CORNER_PREFERENCE as u32, (&raw const corner).cast(), 4);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let (mut own, mut behind) = (RECT::default(), RECT::default());
        if GetMonitorInfoW(MonitorFromWindow(owner, MONITOR_DEFAULTTONEAREST), &mut info) == 0
            || GetWindowRect(handle, &mut own) == 0
            || GetWindowRect(owner, &mut behind) == 0
        {
            return;
        }
        let (x, y, width, height) = center(own, behind, info.rcWork);
        SetWindowPos(handle, std::ptr::null_mut(), x, y, width, height, SWP_NOZORDER);
        SetForegroundWindow(handle);
    }
}

fn center(own: RECT, behind: RECT, work: RECT) -> (i32, i32, i32, i32) {
    let width = (own.right - own.left).min((work.right - work.left) * 94 / 100);
    let height = (own.bottom - own.top).min((work.bottom - work.top) * 94 / 100);
    let x = (behind.left + behind.right - width) / 2;
    let y = (behind.top + behind.bottom - height) / 2;
    (
        x.clamp(work.left, (work.right - width).max(work.left)),
        y.clamp(work.top, (work.bottom - height).max(work.top)),
        width,
        height,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_look_stays_on_the_owners_screen() {
        let rect = |left, top, right, bottom| RECT { left, top, right, bottom };
        let work = rect(-1600, 0, 0, 860);
        assert_eq!(center(rect(0, 0, 800, 600), rect(-1500, 100, -500, 700), work), (-1400, 100, 800, 600));
        let (x, y, width, height) = center(rect(0, 0, 4000, 3000), rect(-200, 700, 0, 860), work);
        assert!(x >= -1600 && y >= 0 && x + width <= 0 && y + height <= 860);
    }
}
