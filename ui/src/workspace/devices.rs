//! Phones and drives under This PC in the sidebar.
use std::{
    fs::File,
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle},
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

use slint::ComponentHandle;

use windows_sys::Win32::{
    Devices::DeviceAndDriverInstallation::{
        CM_Get_Parent, CM_Request_Device_EjectW, PNP_VetoWindowsApp, PNP_VetoWindowsService, SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces,
        SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW, CR_SUCCESS, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, SP_DEVICE_INTERFACE_DATA,
        SP_DEVICE_INTERFACE_DETAIL_DATA_W, SP_DEVINFO_DATA,
    },
    Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW},
    System::{
        Diagnostics::Debug::{SetThreadErrorMode, SEM_FAILCRITICALERRORS},
        Ioctl::{GUID_DEVINTERFACE_DISK, IOCTL_STORAGE_GET_DEVICE_NUMBER, IOCTL_STORAGE_QUERY_PROPERTY, STORAGE_DEVICE_DESCRIPTOR, STORAGE_DEVICE_NUMBER, STORAGE_PROPERTY_QUERY},
        IO::DeviceIoControl,
    },
};

use super::{places::{Destination, Place}, Browser, Location, WorkspaceWindow};
use crate::phones;

/// Operations exposed by a location. Filesystem access and archive editing are
/// still checked for the individual entry and destination.
pub(super) struct Access {
    pub list: bool,
    pub preview: bool,
    pub copy_out: bool,
    pub send: bool,
    pub write_destination: bool,
    pub recycle: bool,
    pub eject: bool,
}

impl Access {
    const EXTERNAL: Self = Self { list: false, preview: false, copy_out: false, send: false, write_destination: false, recycle: false, eject: false };
    const READABLE: Self = Self { list: true, preview: true, copy_out: true, ..Self::EXTERNAL };
    pub fn folder(path: &Path) -> Self {
        Self {
            send: true,
            write_destination: true,
            recycle: true,
            eject: ejectable(path),
            ..Self::READABLE
        }
    }

    pub fn at(location: &Location) -> Self {
        match location {
            Location::Folder { path } => Self::folder(path),
            Location::Phone { .. } | Location::Archive { .. } => Self::READABLE,
            Location::Home => Self::EXTERNAL,
            // An indexed hit can refer to an offline or replaced file.
            Location::Indexed | Location::Computer | Location::Namespace { .. } | Location::Tag { .. } => {
                Self { list: true, ..Self::EXTERNAL }
            }
        }
    }
}

/// What was connected at the last look.
static THERE: Mutex<Vec<Place>> = Mutex::new(Vec::new());

pub(super) fn all() -> Vec<Place> {
    THERE.lock().unwrap().clone()
}

pub(super) fn phone_is_there(name: &str) -> bool {
    THERE.lock().unwrap().iter().any(|place| place.destination == Destination::Phone(name.into()))
}

/// Whether this is a drive that can be unplugged. Only what the last look found counts, so it takes no time.
pub(super) fn ejectable(drive: &Path) -> bool {
    drive.parent().is_none()
        && THERE.lock().unwrap().iter().any(|place| place.glyph == "usb" && matches!(&place.destination, Destination::Folder(path) if path == drive))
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
            // Large external drives call themselves fixed.
            _ if on_cable(&path) => ("usb", "External drive"),
            _ => ("drive", "Local Disk"),
        };
        let name = label.filter(|label| !label.is_empty()).unwrap_or_else(|| plain.into());
        found.push(place(format!("{name} ({letter}:)"), glyph, Destination::Folder(path)));
    }
    unsafe { SetThreadErrorMode(before, std::ptr::null_mut()) };
    found
}

/// Drives that are part of this PC and can be read now.
pub(crate) fn built_in_drives() -> Vec<PathBuf> {
    drives().into_iter().filter_map(|place| match place.destination {
        Destination::Folder(path) if place.glyph == "drive" => Some(path),
        _ => None,
    }).filter(|path| crate::file_jobs::has_recycle_bin(path) && std::fs::read_dir(path).is_ok()).collect()
}

/// Opens a drive or disk to ask about it. That needs no rights and wakes nothing.
fn ask(name: &str) -> Option<File> {
    std::fs::OpenOptions::new().access_mode(0).share_mode(7).open(name).ok()
}

fn volume(drive: &Path) -> Option<File> {
    let letter = drive.to_str()?.chars().next().filter(char::is_ascii_alphabetic)?;
    ask(&format!(r"\\.\{letter}:"))
}

fn control<Q, A>(device: &File, code: u32, question: Option<&Q>, answer: &mut A) -> bool {
    let mut length = 0;
    let (from, size) = question.map_or((std::ptr::null(), 0), |question| (std::ptr::from_ref(question).cast(), size_of::<Q>() as u32));
    unsafe {
        DeviceIoControl(device.as_raw_handle(), code, from, size, std::ptr::from_mut(answer).cast(), size_of::<A>() as u32, &mut length, std::ptr::null_mut()) != 0
    }
}

fn on_cable(drive: &Path) -> bool {
    const FIREWIRE: i32 = 4;
    const USB: i32 = 7;
    bus(drive).is_some_and(|bus| matches!(bus, FIREWIRE | USB))
}

fn bus(drive: &Path) -> Option<i32> {
    // All zero asks for the description of the device.
    let question = STORAGE_PROPERTY_QUERY::default();
    let mut answer = STORAGE_DEVICE_DESCRIPTOR::default();
    control(&volume(drive)?, IOCTL_STORAGE_QUERY_PROPERTY, Some(&question), &mut answer).then_some(answer.BusType)
}

fn number(device: &File) -> Option<(u32, u32)> {
    let mut answer = STORAGE_DEVICE_NUMBER::default();
    control(device, IOCTL_STORAGE_GET_DEVICE_NUMBER, None::<&u32>, &mut answer).then_some((answer.DeviceType, answer.DeviceNumber))
}

/// The disk that holds a drive, as Windows numbers its devices.
fn disk(drive: &Path) -> Option<u32> {
    let wanted = number(&volume(drive)?)?;
    let list = unsafe { SetupDiGetClassDevsW(&GUID_DEVINTERFACE_DISK, std::ptr::null(), std::ptr::null_mut(), DIGCF_PRESENT | DIGCF_DEVICEINTERFACE) };
    let mut found = None;
    for index in 0.. {
        let mut item = SP_DEVICE_INTERFACE_DATA { cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32, ..Default::default() };
        if unsafe { SetupDiEnumDeviceInterfaces(list, std::ptr::null(), &GUID_DEVINTERFACE_DISK, index, &mut item) } == 0 {
            break;
        }
        // The name follows a four byte length.
        let mut detail = [0u32; 512];
        detail[0] = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
        let mut device = SP_DEVINFO_DATA { cbSize: size_of::<SP_DEVINFO_DATA>() as u32, ..Default::default() };
        let read = unsafe { SetupDiGetDeviceInterfaceDetailW(list, &item, detail.as_mut_ptr().cast(), size_of_val(&detail) as u32, std::ptr::null_mut(), &mut device) };
        if read == 0 {
            continue;
        }
        let name: Vec<u16> = detail[1..].iter().flat_map(|pair| [*pair as u16, (pair >> 16) as u16]).take_while(|&unit| unit != 0).collect();
        if ask(&String::from_utf16_lossy(&name)).and_then(|disk| number(&disk)) == Some(wanted) {
            found = Some(device.DevInst);
            break;
        }
    }
    unsafe { SetupDiDestroyDeviceInfoList(list) };
    found
}

/// All drives on the same disk. They leave together.
fn together(drive: &Path) -> Vec<PathBuf> {
    let wanted = volume(drive).and_then(|volume| number(&volume));
    let mut all: Vec<_> = self::all()
        .into_iter()
        .filter_map(|place| match place.destination {
            Destination::Folder(path) if path != drive && place.glyph == "usb" => Some(path),
            _ => None,
        })
        .filter(|path| wanted.is_some() && volume(path).and_then(|volume| number(&volume)) == wanted)
        .collect();
    all.push(drive.to_owned());
    all
}

/// Asks Windows to let go of the whole device. Windows refuses while anything on it is open, so nothing is cut off.
fn eject(drive: &Path) -> Result<(), String> {
    if !on_cable(drive) {
        return Err("Only drives on a USB cable can be ejected".into());
    }
    let mut device = 0;
    let disk = disk(drive).ok_or("This drive is not connected anymore")?;
    if unsafe { CM_Get_Parent(&mut device, disk, 0) } != CR_SUCCESS {
        return Err("Windows did not find the device of this drive".into());
    }
    let (mut veto, mut name) = (0, [0u16; 260]);
    // Virus scanners and thumbnails often keep a file open for a moment.
    for _ in 0..6 {
        (veto, name) = (0, [0; 260]);
        if unsafe { CM_Request_Device_EjectW(device, &mut veto, name.as_mut_ptr(), name.len() as u32, 0) } == CR_SUCCESS && veto == 0 {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(400));
    }
    let end = name.iter().position(|&unit| unit == 0).unwrap_or(0);
    let user = String::from_utf16_lossy(&name[..end]);
    Err(if [PNP_VetoWindowsApp, PNP_VetoWindowsService].contains(&veto) && !user.is_empty() {
        format!("{user} is still using it. Close that program and try again")
    } else {
        "Something on it is still open. Close the files and programs that use it and try again".into()
    })
}

impl Browser {
    /// Makes a drive safe to unplug.
    pub(super) fn eject(&self, ui: &WorkspaceWindow, drive: Option<&Path>) {
        let Some(drive) = drive.filter(|drive| ejectable(drive)) else {
            ui.set_action_notice("Open or select a USB drive first".into());
            return;
        };
        let name = all().into_iter().find(|place| place.destination == Destination::Folder(drive.into())).map(|place| place.name).unwrap_or_default();
        if self.services.transfers.queue.working() > 0 {
            ui.set_action_notice("Wait until the running transfers are done, then eject the drive".into());
            return;
        }
        let drives = together(drive);
        // Folders on the drive close first, because Velocity may be showing a file from there.
        self.edit(ui, |state| {
            for pane in state.tabs.iter_mut().flat_map(|tab| tab.panes.iter_mut()) {
                if pane.view().location.path().is_some_and(|path| drives.iter().any(|drive| path.starts_with(drive))) {
                    pane.visit_location(Location::Computer);
                }
            }
        });
        self.present(ui, None);
        ui.set_action_notice(format!("Ejecting {name}…").into());
        let (weak, drive) = (ui.as_weak(), drive.to_owned());
        self.services.runtime.spawn_blocking(move || {
            let result = let_go(&drive, drives);
            let _ = weak.upgrade_in_event_loop(move |ui| {
                ui.set_action_notice(match result {
                    Ok(()) => format!("{name} can be unplugged now"),
                    Err(problem) => format!("{name} was not ejected. {problem}"),
                }.into());
            });
        });
    }
}

fn let_go(drive: &Path, drives: Vec<PathBuf>) -> Result<(), String> {
    #[cfg(any(test, feature = "desktop-acceptance"))]
    if std::env::var_os("VELOCITY_REAL_WINDOWS").is_none() {
        crate::shell_windows::ASKED.lock().unwrap().push(("eject", drives));
        return Ok(());
    }
    // The search index watches its folders, which would keep the drive busy.
    velocity_native::let_go_of(drives);
    std::thread::sleep(Duration::from_millis(500));
    let result = eject(drive);
    velocity_native::let_go_of(vec![]);
    result
}

/// The name of a drive, or None when it holds nothing that Windows can read.
fn label(root: &[u16]) -> Option<String> {
    let mut name = [0u16; 261];
    let null = std::ptr::null_mut::<u32>;
    let read = unsafe { GetVolumeInformationW(root.as_ptr(), name.as_mut_ptr(), name.len() as u32, std::ptr::null_mut(), null(), null(), std::ptr::null_mut(), 0) };
    let end = name.iter().position(|&letter| letter == 0)?;
    (read != 0).then(|| String::from_utf16_lossy(&name[..end]).trim().to_owned())
}

#[cfg(test)]
pub(super) fn pretend(drive: &Path) {
    let letter = drive.display().to_string();
    THERE.lock().unwrap().push(place(format!("Sample stick ({})", letter.trim_end_matches('\\')), "usb", Destination::Folder(drive.into())));
}

#[test]
fn drives_know_their_disk_and_built_in_ones_stay() {
    let system = PathBuf::from(format!("{}\\", std::env::var("SystemDrive").unwrap()));
    assert!(bus(&system).is_some() && disk(&system).is_some());
    // This never reaches Windows for a drive that is built in.
    if !on_cable(&system) {
        assert!(!ejectable(&system));
        assert!(eject(&system).unwrap_err().contains("Only drives on a USB cable"));
    }
    assert!(volume(Path::new(r"\\server\share")).is_none());
}

/// Set VELOCITY_REAL_WINDOWS, and VELOCITY_EJECT_DRIVE to the letter of a USB drive. Nothing is written to it.
#[test]
#[ignore = "ejects a real USB drive"]
fn a_real_drive_stays_while_it_is_used_and_leaves_after() {
    let letter = std::env::var("VELOCITY_EJECT_DRIVE").unwrap();
    let drive = PathBuf::from(format!("{}:\\", letter.trim_end_matches([':', '\\'])));
    look();
    assert!(ejectable(&drive), "not a USB drive");
    let drives = together(&drive);
    println!("{} drive letters leave together", drives.len());
    let used = std::fs::OpenOptions::new().read(true).custom_flags(0x0200_0000).open(&drive).unwrap();
    let started = std::time::Instant::now();
    let refused = let_go(&drive, drives.clone());
    println!("while used, after {:?}: {refused:?}", started.elapsed());
    assert!(refused.is_err() && drive.exists());
    drop(used);
    let started = std::time::Instant::now();
    let ejected = let_go(&drive, drives.clone());
    println!("when free, after {:?}: {ejected:?}", started.elapsed());
    ejected.unwrap();
    std::thread::sleep(Duration::from_secs(1));
    assert!(drives.iter().all(|drive| !drive.exists()));
    look();
    assert!(!ejectable(&drive));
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
