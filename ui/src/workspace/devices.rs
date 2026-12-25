//! Phones and drives under This PC in the sidebar.
use std::{
    os::windows::ffi::OsStrExt,
    path::PathBuf,
    sync::Mutex,
};

use windows_sys::Win32::{
    Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW},
    System::Diagnostics::Debug::{SetThreadErrorMode, SEM_FAILCRITICALERRORS},
};

use super::places::{Destination, Place};
use crate::phones;

/// What was connected at the last look.
static THERE: Mutex<Vec<Place>> = Mutex::new(Vec::new());

pub(super) fn all() -> Vec<Place> {
    THERE.lock().unwrap().clone()
}

pub(super) fn phone_is_there(name: &str) -> bool {
    THERE.lock().unwrap().iter().any(|place| place.destination == Destination::Phone(name.into()))
}

/// Looks at everything that is connected and returns whether that changed. A sleeping drive can take seconds.
pub(super) fn look() -> bool {
    // Two looks at once could store the older one last.
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap();
    let phones: Vec<_> = phones::connected().into_iter().map(|(name, _)| name).collect();
    phones::forget_missing(&phones);
    let mut now: Vec<_> = phones.into_iter().map(|name| place(name.clone(), "phone", Destination::Phone(name))).collect();
    now.extend(drives());
    let mut there = THERE.lock().unwrap();
    let changed = *there != now;
    *there = now;
    changed
}

fn place(name: String, glyph: &str, destination: Destination) -> Place {
    Place { name, glyph: glyph.into(), color: 0, destination }
}

fn drives() -> Vec<Place> {
    const REMOVABLE: u32 = 2;
    const NETWORK: u32 = 4;
    const OPTICAL: u32 = 5;
    let mut before = 0;
    // Otherwise Windows asks to insert a disc into an empty drive.
    unsafe { SetThreadErrorMode(SEM_FAILCRITICALERRORS, &mut before) };
    let letters = unsafe { GetLogicalDrives() };
    let mut found = Vec::new();
    for letter in (0..26u8).filter(|letter| letters & (1 << letter) != 0).map(|letter| char::from(b'A' + letter)) {
        let path = PathBuf::from(format!("{letter}:\\"));
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let kind = unsafe { GetDriveTypeW(wide.as_ptr()) };
        // A server that is off would hold up all the others.
        let label = if kind == NETWORK { None } else { label(&wide) };
        let (glyph, plain) = match kind {
            // Card readers and disc drives keep their letter while they are empty.
            REMOVABLE | OPTICAL if label.is_none() => continue,
            REMOVABLE => ("usb", "USB drive"),
            OPTICAL => ("drive", "Disc"),
            NETWORK => ("drive", "Network drive"),
            _ => ("drive", "Local Disk"),
        };
        let name = label.filter(|label| !label.is_empty()).unwrap_or_else(|| plain.into());
        found.push(place(format!("{name} ({letter}:)"), glyph, Destination::Folder(path)));
    }
    unsafe { SetThreadErrorMode(before, std::ptr::null_mut()) };
    found
}

/// The name of a drive, or None when it holds nothing that Windows can read.
fn label(root: &[u16]) -> Option<String> {
    let mut name = [0u16; 261];
    let null = std::ptr::null_mut::<u32>;
    let read = unsafe { GetVolumeInformationW(root.as_ptr(), name.as_mut_ptr(), name.len() as u32, std::ptr::null_mut(), null(), null(), std::ptr::null_mut(), 0) };
    let end = name.iter().position(|&letter| letter == 0)?;
    (read != 0).then(|| String::from_utf16_lossy(&name[..end]).trim().to_owned())
}

#[test]
fn connected_things_are_listed_once_and_changes_are_noticed() {
    let folder = tempfile::tempdir().unwrap();
    let cable = phones::pretend::connect("Sidebar phone", folder.path());
    look();
    assert!(phone_is_there("Sidebar phone"));
    let system = PathBuf::from(format!("{}\\", std::env::var("SystemDrive").unwrap()));
    let places = all();
    assert_eq!(places.iter().filter(|place| place.destination == Destination::Folder(system.clone())).count(), 1);
    assert!(places.iter().all(|place| ["phone", "usb", "drive"].contains(&place.glyph.as_str())));
    cable.pull_after(0);
    look();
    assert!(!phone_is_there("Sidebar phone"));
}
