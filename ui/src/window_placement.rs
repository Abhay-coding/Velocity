use std::{mem::size_of, ptr::null_mut};

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use velocity_core::config::SearchPlacement;
use windows_sys::Win32::{
    Foundation::{HWND, POINT, RECT},
    Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, HMONITOR, MONITORINFO,
        MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL,
    },
    UI::WindowsAndMessaging::{
        GetCursorPos, GetForegroundWindow, GetWindowRect, IsZoomed, SetWindowPos, SWP_NOACTIVATE,
        SWP_NOZORDER,
    },
};

pub fn foreground_window() -> usize {
    unsafe { GetForegroundWindow() as usize }
}

pub fn window_handle(window: &slint::Window) -> Option<HWND> {
    let handle = window.window_handle();
    match handle.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get() as HWND),
        _ => None,
    }
}

/// Where a point of the window lies on the screen, in pixels.
pub fn on_screen(window: &slint::Window, x: f32, y: f32) -> (i32, i32) {
    let scale = window.scale_factor();
    let mut at = windows_sys::Win32::Foundation::POINT { x: (x * scale) as i32, y: (y * scale) as i32 };
    if let Some(hwnd) = window_handle(window) {
        unsafe { windows_sys::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut at) };
    }
    (at.x, at.y)
}

/// Brings a window that was open already back to the front.
pub fn raise(window: &slint::Window) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{IsIconic, SetForegroundWindow, ShowWindow, SW_RESTORE};
    let Some(hwnd) = window_handle(window) else { return };
    unsafe {
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        }
        SetForegroundWindow(hwnd);
    }
}

pub fn position(window: &slint::Window, foreground: usize, preference: SearchPlacement) {
    let Some(hwnd) = window_handle(window) else {
        return;
    };
    let previous = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL) };
    let center = preference == SearchPlacement::ActiveMonitor || previous.is_null();
    let monitor = if center {
        active_monitor(foreground as HWND, hwnd)
    } else {
        previous
    };
    // A maximized window reaches a little past its screen on purpose.
    if monitor == previous && unsafe { IsZoomed(hwnd) } != 0 {
        return;
    }
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let mut bounds = RECT::default();
    unsafe {
        if GetMonitorInfoW(monitor, &mut info) == 0 || GetWindowRect(hwnd, &mut bounds) == 0 {
            return;
        }
        let (x, y, width, height) = fit(bounds, info.rcWork, center);
        if (x, y, width, height)
            != (
                bounds.left,
                bounds.top,
                bounds.right - bounds.left,
                bounds.bottom - bounds.top,
            )
        {
            SetWindowPos(
                hwnd,
                null_mut(),
                x,
                y,
                width,
                height,
                SWP_NOACTIVATE | SWP_NOZORDER,
            );
        }
    }
}

/// Moves a window so that this point of the screen lies on its upper left part.
pub fn beside(window: &slint::Window, x: i32, y: i32) {
    let Some(hwnd) = window_handle(window) else { return };
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let mut bounds = RECT::default();
    unsafe {
        let monitor = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        if GetMonitorInfoW(monitor, &mut info) == 0 || GetWindowRect(hwnd, &mut bounds) == 0 {
            return;
        }
        let (dx, dy) = (x - 120 - bounds.left, y - 24 - bounds.top);
        let moved = RECT { left: bounds.left + dx, right: bounds.right + dx, top: bounds.top + dy, bottom: bounds.bottom + dy };
        let (x, y, width, height) = fit(moved, info.rcWork, false);
        SetWindowPos(hwnd, null_mut(), x, y, width, height, SWP_NOACTIVATE | SWP_NOZORDER);
    }
}

fn active_monitor(foreground: HWND, search: HWND) -> HMONITOR {
    unsafe {
        let monitor = MonitorFromWindow(foreground, MONITOR_DEFAULTTONULL);
        if !monitor.is_null() {
            return monitor;
        }
        let mut cursor = POINT::default();
        if GetCursorPos(&mut cursor) != 0 {
            return MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST);
        }
        MonitorFromWindow(search, MONITOR_DEFAULTTONEAREST)
    }
}

fn fit(bounds: RECT, work: RECT, center: bool) -> (i32, i32, i32, i32) {
    let width = (bounds.right - bounds.left).clamp(1, (work.right - work.left).max(1));
    let height = (bounds.bottom - bounds.top).clamp(1, (work.bottom - work.top).max(1));
    let x = if center {
        work.left + (work.right - work.left - width) / 2
    } else {
        bounds.left
    };
    let y = if center {
        work.top + (work.bottom - work.top - height) / 2
    } else {
        bounds.top
    };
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
    fn fits_search_to_a_monitor_left_of_the_primary_display() {
        let work = RECT {
            left: -1600,
            top: 40,
            right: 0,
            bottom: 920,
        };
        let old = RECT {
            left: 200,
            top: 100,
            right: 1000,
            bottom: 640,
        };
        assert_eq!(fit(old, work, true), (-1200, 210, 800, 540));
        assert_eq!(fit(old, work, false), (-800, 100, 800, 540));
        let oversized = RECT {
            left: 0,
            top: 0,
            right: 2300,
            bottom: 1300,
        };
        assert_eq!(fit(oversized, work, true), (-1600, 40, 1600, 880));
    }
}
