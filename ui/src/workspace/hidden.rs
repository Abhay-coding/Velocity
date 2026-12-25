//! Whether folders show the items that Windows marks as hidden.
use std::sync::atomic::{AtomicBool, Ordering};

use windows_sys::Win32::{
    Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM},
    System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD},
};

static SHOWN: AtomicBool = AtomicBool::new(false);
/// Files such as desktop.ini, which Windows protects. Only File Explorer's own setting shows them.
static SYSTEM: AtomicBool = AtomicBool::new(false);

/// Follows File Explorer until something else was chosen here.
pub(crate) fn start(chosen: Option<bool>) {
    SHOWN.store(chosen.unwrap_or_else(|| explorer("Hidden") == Some(1)), Ordering::Relaxed);
    SYSTEM.store(explorer("ShowSuperHidden") == Some(1), Ordering::Relaxed);
}

pub(crate) fn shown() -> bool {
    SHOWN.load(Ordering::Relaxed)
}

/// Whether an item is hidden, and whether folders leave it out.
pub(super) fn check(attributes: u32) -> (bool, bool) {
    let hidden = attributes & FILE_ATTRIBUTE_HIDDEN != 0;
    let system = hidden && attributes & FILE_ATTRIBUTE_SYSTEM != 0;
    (hidden, hidden && (!shown() || (system && !SYSTEM.load(Ordering::Relaxed))))
}

fn explorer(name: &str) -> Option<u32> {
    let wide = |text: &str| text.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
    let key = wide(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced");
    let (mut value, mut size) = (0u32, 4u32);
    let code = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            wide(name).as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&mut value as *mut u32).cast(),
            &mut size,
        )
    };
    (code == 0).then_some(value)
}
