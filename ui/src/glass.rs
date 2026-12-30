//! The soft blur of Windows 11 behind a window, and a title bar in the color of the window.
use std::{
    mem::size_of_val,
    sync::atomic::{AtomicBool, Ordering},
};

use slint::ComponentHandle;
use windows_sys::Win32::{Graphics::Dwm::DwmSetWindowAttribute, System::SystemInformation::OSVERSIONINFOW};

use crate::{window_placement, Theme};

const DARK_TITLE: u32 = 20;
const BACKDROP: u32 = 38;
const NO_BACKDROP: u32 = 1;
const ACRYLIC: u32 = 3;
/// The first Windows 11 where an app can ask for the blur.
const FIRST_BUILD: u32 = 22_621;

#[link(name = "ntdll")]
extern "system" {
    fn RtlGetVersion(version: *mut OSVERSIONINFOW) -> i32;
}

/// Only a graphics card can draw a window that lets something through.
static TRANSPARENT: AtomicBool = AtomicBool::new(false);

pub(crate) fn can_draw() {
    TRANSPARENT.store(true, Ordering::Relaxed);
}

fn build() -> u32 {
    let mut version = OSVERSIONINFOW { dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32, ..Default::default() };
    unsafe { RtlGetVersion(&mut version) };
    version.dwBuildNumber
}

/// A graphics card draws the windows.
pub(crate) fn accelerated() -> bool {
    TRANSPARENT.load(Ordering::Relaxed)
}

pub(crate) fn available() -> bool {
    accelerated() && build() >= FIRST_BUILD
}

/// Call after the window was shown. Hiding a window takes these with it.
pub(crate) fn dress<T: ComponentHandle>(ui: &T)
where
    for<'a> Theme<'a>: slint::Global<'a, T>,
{
    let Some(window) = window_placement::window_handle(ui.window()) else { return };
    let theme = ui.global::<Theme>();
    let set = |attribute: u32, value: u32| unsafe {
        // Older versions of Windows refuse what they do not know, which changes nothing.
        DwmSetWindowAttribute(window, attribute, (&value as *const u32).cast(), size_of_val(&value) as u32)
    };
    set(DARK_TITLE, theme.get_dark().into());
    set(BACKDROP, if theme.get_frosted() { ACRYLIC } else { NO_BACKDROP });
}
