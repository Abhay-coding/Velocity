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

#[derive(Clone, PartialEq)]
pub(super) enum Destination {
    Folder(PathBuf),
    /// By its name.
    Phone(String),
    Computer,
    Shell(OsString),
    Tag(u32),
}

#[derive(Clone, PartialEq)]
pub(super) struct Place {
    pub name: String,
    pub glyph: String,
    /// Of a tag.
    pub color: i32,
    pub destination: Destination,
}

pub(super) fn section(glyph: &str) -> i32 {
    match glyph {
        "pin" => 1,
        "cloud" => 2,
        "computer" | "phone" | "drive" | "usb" | "network" | "library" | "gallery" | "trash" => 3,
        "tag" => 4,
        "settings" => 5,
        _ => 0,
    }
}

pub(super) fn address_path(address: &str) -> Option<PathBuf> {
    if Path::new(address).is_absolute() {
        return Some(address.into());
    }
    let mut expanded = OsString::new();
    let mut rest = address;
    while let Some((prefix, tail)) = rest.split_once('%') {
        expanded.push(prefix);
        let Some((name, suffix)) = tail.split_once('%') else {
            expanded.push("%");
            rest = tail;
            break;
        };
        expanded.push(std::env::var_os(name)?);
        rest = suffix;
    }
    expanded.push(rest);
    if let Some(drive) = expanded
        .to_str()
        .filter(|s| s.len() == 2 && s.ends_with(':') && s.as_bytes()[0].is_ascii_alphabetic())
    {
        return Some(PathBuf::from(format!("{drive}\\")));
    }
    let path = PathBuf::from(expanded);
    path.is_absolute().then_some(path)
}

pub(super) fn launch(action: crate::commands::Action, path: &Path) -> io::Result<()> {
    use crate::commands::Action;
    use std::{os::windows::process::CommandExt, process::Command};
    use windows_sys::Win32::System::Threading::CREATE_NEW_CONSOLE;
    let system = PathBuf::from(std::env::var_os("SystemRoot").ok_or(io::ErrorKind::NotFound)?)
        .join("System32");
    match action {
        Action::PowerShell => Command::new(system.join(r"WindowsPowerShell\v1.0\powershell.exe"))
            .creation_flags(CREATE_NEW_CONSOLE)
            .arg("-NoProfile")
            .current_dir(path)
            .spawn()?,
        Action::Terminal => {
            let local = std::env::var_os("LOCALAPPDATA").ok_or(io::ErrorKind::NotFound)?;
            Command::new(PathBuf::from(local).join(r"Microsoft\WindowsApps\wt.exe"))
                .current_dir(path)
                .args(["-d", "."])
                .spawn()?
        }
        Action::Notepad => Command::new(system.join("notepad.exe")).arg(path).spawn()?,
        _ => return Err(io::ErrorKind::InvalidInput.into()),
    };
    Ok(())
}

#[test]
fn addresses_preserve_literal_paths_and_never_run_commands() {
    assert_eq!(address_path("D:"), Some(PathBuf::from("D:\\")));
    assert_eq!(
        address_path(r"%SystemRoot%\System32"),
        Some(PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32"))
    );
    assert_eq!(
        address_path(r"C:\100% ready"),
        Some(PathBuf::from(r"C:\100% ready"))
    );
    assert_eq!(address_path("cmd /c dir"), None);
    assert_eq!(address_path(r"%VELOCITY_MISSING_TEST_VAR%\x"), None);
}

pub(crate) fn home_folder(name: &str) -> Option<PathBuf> {
    use windows::Win32::UI::Shell::{
        FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Music, FOLDERID_Pictures, FOLDERID_Videos,
    };
    known_path(&match name {
        "Desktop" => FOLDERID_Desktop,
        "Downloads" => FOLDERID_Downloads,
        "Documents" => FOLDERID_Documents,
        "Pictures" => FOLDERID_Pictures,
        "Music" => FOLDERID_Music,
        "Videos" => FOLDERID_Videos,
        _ => return None,
    })
}

pub(super) fn downloads_address() -> Option<PathBuf> {
    known_path(&FOLDERID_Downloads)
}

pub(super) fn list() -> Vec<Place> {
    let mut places = Vec::new();
    if let Some(home) = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        push(&mut places, "Home", "home", Destination::Folder(home));
    }
    for (name, glyph) in [
        ("Desktop", "desktop"),
        ("Downloads", "download"),
        ("Documents", "document"),
        ("Pictures", "picture"),
        ("Music", "music"),
        ("Videos", "video"),
    ] {
        if let Some(path) = home_folder(name) {
            push(&mut places, name, glyph, Destination::Folder(path));
        }
    }
    for favorite in crate::quick_access::favorites() {
        push(&mut places, &favorite.label(), "pin", Destination::Folder(favorite.path));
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
    places.extend(super::devices::all());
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
    if let Ok(_apartment) = Apartment::enter() {
        let wide: Vec<_> = GALLERY.encode_utf16().chain(Some(0)).collect();
        if unsafe { SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(wide.as_ptr()), None) }
            .is_ok()
        {
            push(
                &mut places,
                "Gallery",
                "gallery",
                Destination::Shell(format!("shell:{GALLERY}").into()),
            );
        }
    }
    push(
        &mut places,
        "Recycle Bin",
        "trash",
        Destination::Shell("shell:RecycleBinFolder".into()),
    );
    for tag in super::tags::all() {
        push(&mut places, &tag.name, "tag", Destination::Tag(tag.id));
        places.last_mut().unwrap().color = tag.color;
    }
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
        color: 0,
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
    for (phone, id) in super::phones::devices() {
        // Windows lists the phone too, but only its own windows can open that entry.
        if let Some(id) = id.map(|id| id.to_lowercase()) {
            entries.retain(|entry| !entry.shell || !entry.path.to_string_lossy().to_lowercase().contains(&id));
        }
        entries.push(phone);
    }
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
    Ok(Listing { entries, ..Listing::default() })
}

fn devices(request: &ReadRequest) -> windows::core::Result<Vec<Entry>> {
    let _apartment = Apartment::enter()?;
    let computer: IShellItem =
        unsafe { SHGetKnownFolderItem(&FOLDERID_ComputerFolder, KF_FLAG_DEFAULT, None) }?;
    enumerate(request, &computer, true, false)
}

/// What Windows calls its page with the pictures of all chosen folders.
const GALLERY: &str = "::{e88865ea-0e1c-4e20-9aa6-edcd0212c87c}";

impl super::model::Location {
    pub fn is_gallery(&self) -> bool {
        matches!(self, Self::Namespace { address, .. } if address.strip_prefix("shell:").unwrap_or(address).eq_ignore_ascii_case(GALLERY))
    }
}

pub(super) fn namespace(request: &ReadRequest, address: &str) -> io::Result<Listing> {
    let _apartment = Apartment::enter().map_err(io::Error::other)?;
    let target = address.strip_prefix("shell:").unwrap_or(address);
    let parsing = match target {
        "NetworkPlacesFolder" => "::{F02C1A0D-BE21-4350-88B0-7367FC96EF3C}",
        "Libraries" => "::{031E4825-7B94-4DC3-B131-E946B44C8DD5}",
        "RecycleBinFolder" => "::{645FF040-5081-101B-9F08-00AA002F954E}",
        other => other,
    };
    let wide: Vec<_> = parsing.encode_utf16().chain(Some(0)).collect();
    let root: IShellItem = unsafe { SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None) }
        .map_err(io::Error::other)?;
    let mut entries =
        enumerate(request, &root, false, target == "RecycleBinFolder").map_err(io::Error::other)?;
    let query = request.view.query.to_lowercase();
    entries.retain(|item| item.row.name.to_lowercase().contains(&query));
    sort(&mut entries, request.descending, &request.layout);
    Ok(Listing { entries, ..Listing::default() })
}

fn enumerate(
    request: &ReadRequest,
    root: &IShellItem,
    drives: bool,
    recycle: bool,
) -> windows::core::Result<Vec<Entry>> {
    use windows::Win32::System::SystemServices::SFGAO_FOLDER;
    let cursor: IEnumShellItems = unsafe { root.BindToHandler(None, &BHID_EnumItems) }?;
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
        let folder = unsafe { item.GetAttributes(SFGAO_FOLDER) }
            .is_ok_and(|flags| flags.0 & SFGAO_FOLDER.0 != 0);
        let path = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }
            .ok()
            .and_then(owned)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute());
        let library = path.as_ref().is_some_and(|p| {
            p.extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("library-ms"))
        });
        if let Some(path) = path.filter(|_| !recycle && !library) {
            entries.push(if drives {
                volume(path, label, false)
            } else {
                // Gallery is sorted by date. Elsewhere this could wait for a computer that is away.
                let data = request.view.location.is_gallery().then(|| std::fs::metadata(&path).ok()).flatten();
                let modified = data.as_ref().and_then(|data| data.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()).map(|time| time.as_secs());
                let mut found = entry(path, label, folder, data.as_ref().filter(|_| !folder).map(|data| data.len()), modified, false);
                if let Some(data) = &data {
                    found.set_created(data);
                }
                found
            });
        } else if let Some(target) = unsafe { item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING) }
            .ok()
            .and_then(owned)
        {
            let mut address = OsString::from("shell:");
            address.push(target);
            let mut row = entry(
                PathBuf::from(address),
                label,
                !recycle && (folder || library),
                None,
                None,
                false,
            );
            row.shell = true;
            row.row.kind = if recycle {
                "Deleted"
            } else if library {
                "Library"
            } else {
                "Windows item"
            }
            .into();
            entries.push(row);
        }
    }
    Ok(entries)
}

fn volume(path: PathBuf, label: String, shell: bool) -> Entry {
    let (kind, picture) = if shell {
        ("Device", "")
    } else {
        let wide: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        match unsafe { GetDriveTypeW(wide.as_ptr()) } {
            2 => ("Removable drive", "usb"),
            4 => ("Mapped network drive", "drive"),
            5 => ("Optical drive", "drive"),
            _ if super::devices::ejectable(&path) => ("External drive", "usb"),
            _ => ("Drive", "drive"),
        }
    };
    // Asking a network drive that is away could take half a minute.
    let room = matches!(kind, "Drive" | "Removable drive" | "External drive").then(|| crate::file_jobs::room(&path)).flatten().filter(|(_, total)| *total > 0);
    let mut item = entry(path, label, true, room.map(|(_, total)| total), None, false);
    if let Some((free, total)) = room {
        item.row.used = (1. - free as f64 / total as f64).clamp(0.001, 1.) as f32;
        item.row.parent = format!("{} free of {}", crate::format_bytes(free), crate::format_bytes(total)).into();
    }
    item.row.category = picture.into();
    item.row.kind = kind.into();
    item.shell = shell;
    item
}
