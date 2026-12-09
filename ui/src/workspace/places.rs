use std::{
    ffi::{OsStr, OsString},
    io,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    sync::atomic::Ordering,
};

use windows::{
    core::{GUID, PCWSTR, PWSTR},
    Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED},
    Win32::UI::Shell::{
        BHID_EnumItems, FOLDERID_ComputerFolder, FOLDERID_Downloads, FOLDERID_SkyDrive,
        IEnumShellItems, IShellItem, SHCreateItemFromParsingName, SHGetKnownFolderItem,
        SHGetKnownFolderPath, KF_FLAG_DEFAULT, SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_FILESYSPATH,
        SIGDN_NORMALDISPLAY,
    },
};
use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};

use super::model::{entry, sort, Entry, Listing, ReadRequest};

#[derive(Clone)]
pub(super) enum Destination {
    Folder(PathBuf),
    Computer,
    Shell(OsString),
}

#[derive(Clone)]
pub(super) struct Place {
    pub name: String,
    pub glyph: String,
    pub destination: Destination,
}

pub(super) fn downloads_address() -> Option<PathBuf> {
    known_path(&FOLDERID_Downloads)
}

pub(super) fn list(history: Option<&Path>) -> Vec<Place> {
    let mut places = Vec::new();
    if let Some(home) = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        push(&mut places, "Home", "home", Destination::Folder(home));
    }
    if let Some(path) = downloads_address() {
        push(
            &mut places,
            "Downloads",
            "download",
            Destination::Folder(path),
        );
    }
    if let Some(history) = history {
        for path in crate::quick_access::pinned_folders(history) {
            if !path.is_absolute() {
                continue;
            }
            let label = path
                .file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy()
                .into_owned();
            push(&mut places, &label, "pin", Destination::Folder(path));
        }
    }
    let mut cloud = known_path(&FOLDERID_SkyDrive)
        .into_iter()
        .collect::<Vec<_>>();
    for key in ["OneDriveCommercial", "OneDriveConsumer", "OneDrive"] {
        if let Some(path) = std::env::var_os(key)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
        {
            if !cloud.contains(&path) {
                cloud.push(path);
            }
        }
    }
    for path in cloud {
        let label = path
            .file_name()
            .unwrap_or_else(|| OsStr::new("OneDrive"))
            .to_string_lossy()
            .into_owned();
        push(&mut places, &label, "cloud", Destination::Folder(path));
    }
    push(&mut places, "This PC", "computer", Destination::Computer);
    push(
        &mut places,
        "Network",
        "network",
        Destination::Shell("shell:NetworkPlacesFolder".into()),
    );
    push(
        &mut places,
        "Libraries",
        "library",
        Destination::Shell("shell:Libraries".into()),
    );
    let gallery = "::{e88865ea-0e1c-4e20-9aa6-edcd0212c87c}";
    if let Ok(_apartment) = Apartment::enter() {
        let wide: Vec<_> = gallery.encode_utf16().chain(Some(0)).collect();
        if unsafe { SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(wide.as_ptr()), None) }
            .is_ok()
        {
            push(
                &mut places,
                "Gallery",
                "gallery",
                Destination::Shell(format!("shell:{gallery}").into()),
            );
        }
    }
    push(
        &mut places,
        "Recycle Bin",
        "trash",
        Destination::Shell("shell:RecycleBinFolder".into()),
    );
    push(
        &mut places,
        "Settings",
        "settings",
        Destination::Shell("ms-settings:".into()),
    );
    places
}

fn push(places: &mut Vec<Place>, name: &str, glyph: &str, destination: Destination) {
    places.push(Place {
        name: name.into(),
        glyph: glyph.into(),
        destination,
    });
}

fn known_path(id: &GUID) -> Option<PathBuf> {
    unsafe { SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None) }
        .ok()
        .and_then(owned)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

fn owned(pointer: PWSTR) -> Option<OsString> {
    if pointer.is_null() {
        return None;
    }
    // Known Folder and Shell display names use COM task-allocator ownership.
    let value = OsString::from_wide(unsafe { pointer.as_wide() });
    unsafe {
        CoTaskMemFree(Some(pointer.as_ptr().cast()));
    }
    Some(value)
}

struct Apartment;
impl Apartment {
    fn enter() -> windows::core::Result<Self> {
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        }
        Ok(Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe {
            CoUninitialize();
        }
    }
}

pub(super) fn computer(request: &ReadRequest) -> io::Result<Listing> {
    let mut entries = devices(request).unwrap_or_default();
    let drives = unsafe { GetLogicalDrives() };
    for drive in 0..26 {
        if request.cancelled.load(Ordering::Acquire) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if drives & (1 << drive) == 0 {
            continue;
        }
        let path = PathBuf::from(format!("{}:\\", char::from(b'A' + drive)));
        if !entries.iter().any(|entry| entry.path == path) {
            let label = path.display().to_string();
            entries.push(volume(path, label, false));
        }
    }
    if !request.view.query.is_empty() {
        let query = request.view.query.to_lowercase();
        entries.retain(|entry| entry.row.name.to_lowercase().contains(&query));
    }
    sort(&mut entries, request.descending, &request.layout);
    Ok(Listing {
        entries,
        partial: false,
        siblings: vec![],
    })
}

fn devices(request: &ReadRequest) -> windows::core::Result<Vec<Entry>> {
    let _apartment = Apartment::enter()?;
    let computer: IShellItem =
        unsafe { SHGetKnownFolderItem(&FOLDERID_ComputerFolder, KF_FLAG_DEFAULT, None) }?;
    let cursor: IEnumShellItems = unsafe { computer.BindToHandler(None, &BHID_EnumItems) }?;
    let mut entries = Vec::new();
    while !request.cancelled.load(Ordering::Acquire) {
        let mut item = [None];
        let mut fetched = 0;
        unsafe {
            cursor.Next(&mut item, Some(&mut fetched))?;
        }
        let [Some(item)] = item else { break };
        let label = unsafe { item.GetDisplayName(SIGDN_NORMALDISPLAY) }
            .ok()
            .and_then(owned);
        let Some(label) = label else { continue };
        let label = label.to_string_lossy().into_owned();
        if let Some(path) = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }
            .ok()
            .and_then(owned)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
        {
            entries.push(volume(path, label, false));
        } else if let Some(target) = unsafe { item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING) }
            .ok()
            .and_then(owned)
        {
            let mut address = OsString::from("shell:");
            address.push(target);
            entries.push(volume(PathBuf::from(address), label, true));
        }
    }
    Ok(entries)
}

fn volume(path: PathBuf, label: String, shell: bool) -> Entry {
    let kind = if shell {
        "Device"
    } else {
        let wide: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        match unsafe { GetDriveTypeW(wide.as_ptr()) } {
            2 => "Removable drive",
            4 => "Mapped network drive",
            5 => "Optical drive",
            _ => "Drive",
        }
    };
    let mut item = entry(path, label, true, None, None, false);
    item.row.kind = kind.into();
    item.shell = shell;
    item
}
