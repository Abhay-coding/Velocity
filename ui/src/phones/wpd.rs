//! Reads phones through the portable device support of Windows.
use std::{
    collections::HashMap,
    ffi::c_void,
    io,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Mutex, OnceLock,
    },
    time::{Duration, Instant},
};

use chrono::{Local, NaiveDate, NaiveDateTime, TimeZone};
use windows::{
    core::{implement, Error, Interface, Result, GUID, HRESULT, HSTRING, PROPVARIANT, PWSTR},
    Win32::{
        Devices::PortableDevices::*,
        System::Com::{CoCreateInstance, CoIncrementMTAUsage, CoTaskMemFree, IStream, CLSCTX_INPROC_SERVER},
        UI::Shell::PropertiesSystem::PROPERTYKEY,
    },
};

use super::{asleep, canceled, gone, safe, Item, Room};

/// The object that holds the storages of every phone.
const DEVICE: &str = "DEVICE";
const READ_ONLY: u32 = 0x8000_0000;
/// More than any phone names in one folder.
const MOST: usize = 500_000;
const GROUP: usize = 48;
const SHOW_EVERY: Duration = Duration::from_millis(600);

pub(super) struct Phone {
    pub id: String,
    pub name: String,
}

pub(super) struct Device {
    id: String,
    /// The others only work while this one is open.
    _device: IPortableDevice,
    content: IPortableDeviceContent,
    properties: IPortableDeviceProperties,
}

// Windows makes these for use from any thread: the device is the free-threaded one, and `ready` keeps its home alive.
unsafe impl Send for Device {}
unsafe impl Sync for Device {}

/// Phone objects are used from several threads, so Windows keeps their home alive for as long as Velocity runs.
fn ready() {
    static READY: OnceLock<()> = OnceLock::new();
    READY.get_or_init(|| {
        if let Err(error) = unsafe { CoIncrementMTAUsage() } {
            tracing::warn!(%error, "Could not prepare for phones");
        }
    });
}

fn make<T: Interface>(class: &GUID) -> Result<T> {
    unsafe { CoCreateInstance(class, None, CLSCTX_INPROC_SERVER) }
}

fn owned(text: PWSTR) -> String {
    if text.is_null() {
        return String::new();
    }
    unsafe {
        let value = String::from_utf16_lossy(text.as_wide());
        CoTaskMemFree(Some(text.as_ptr().cast()));
        value
    }
}

pub(super) fn connected() -> Vec<Phone> {
    ready();
    find().unwrap_or_else(|error| {
        tracing::warn!(%error, "Could not look for phones");
        vec![]
    })
}

fn find() -> Result<Vec<Phone>> {
    let manager: IPortableDeviceManager = make(&PortableDeviceManager)?;
    let mut count = 0;
    unsafe { manager.GetDevices(std::ptr::null_mut(), &mut count) }?;
    let mut ids = vec![PWSTR::null(); count as usize];
    if count == 0 {
        return Ok(vec![]);
    }
    unsafe { manager.GetDevices(ids.as_mut_ptr(), &mut count) }?;
    let mut phones: Vec<Phone> = Vec::new();
    for id in ids.into_iter().take(count as usize).map(owned) {
        // Sticks and cards also show up here, but they already have a drive letter.
        if id.is_empty() || id.to_ascii_lowercase().contains("wpdbusenum") {
            continue;
        }
        let wide = HSTRING::from(&id);
        let ask = |kind: fn(&IPortableDeviceManager, &HSTRING, PWSTR, *mut u32) -> Result<()>| {
            let mut length = 0;
            kind(&manager, &wide, PWSTR::null(), &mut length).ok()?;
            let mut text = vec![0u16; length as usize + 1];
            kind(&manager, &wide, PWSTR(text.as_mut_ptr()), &mut length).ok()?;
            let end = text.iter().position(|&letter| letter == 0)?;
            Some(String::from_utf16_lossy(&text[..end])).filter(|text| !text.trim().is_empty())
        };
        let name = ask(|manager, id, text, length| unsafe { manager.GetDeviceFriendlyName(id, text, length) })
            .or_else(|| ask(|manager, id, text, length| unsafe { manager.GetDeviceDescription(id, text, length) }));
        let name = safe(name.as_deref().unwrap_or("Phone").trim());
        let taken = |name: &str| phones.iter().any(|phone| phone.name == name);
        let name = if taken(&name) { (2..).map(|number| format!("{name} ({number})")).find(|name| !taken(name)).unwrap_or_default() } else { name };
        phones.push(Phone { id, name });
    }
    Ok(phones)
}

impl Device {
    pub fn open(id: &str) -> io::Result<Self> {
        ready();
        let open = || -> Result<Self> {
            let about: IPortableDeviceValues = make(&PortableDeviceValues)?;
            let device: IPortableDevice = make(&PortableDeviceFTM)?;
            unsafe {
                about.SetStringValue(&WPD_CLIENT_NAME, windows::core::w!("Velocity"))?;
                about.SetUnsignedIntegerValue(&WPD_CLIENT_DESIRED_ACCESS, READ_ONLY)?;
                device.Open(&HSTRING::from(id), &about)?;
                let content = device.Content()?;
                let properties = content.Properties()?;
                Ok(Self { id: id.into(), _device: device, content, properties })
            }
        };
        open().map_err(|error| told(id, &error))
    }

    fn told(&self, error: Error) -> io::Error {
        told(&self.id, &error)
    }

    /// Reads a folder. `part` gets everything that is known so far.
    pub fn children(&self, id: &str, cancel: &AtomicBool, part: &mut dyn FnMut(&[Item])) -> io::Result<Vec<Item>> {
        let ids = self.ids(id, cancel)?;
        let keys = keys(&[WPD_OBJECT_ORIGINAL_FILE_NAME, WPD_OBJECT_CONTENT_TYPE, WPD_OBJECT_SIZE, WPD_OBJECT_DATE_MODIFIED]).map_err(|error| self.told(error))?;
        let bulk = self.properties.cast::<IPortableDevicePropertiesBulk>().ok();
        let mut items = Vec::with_capacity(ids.len());
        let mut last = Instant::now();
        for group in ids.chunks(GROUP) {
            if cancel.load(Ordering::Acquire) {
                return Err(canceled());
            }
            let mut found = bulk.as_ref().filter(|_| group.len() > 3).and_then(|bulk| together(bulk, group, &keys).ok()).unwrap_or_default();
            for id in group {
                if let Some(item) = found.remove(id) {
                    items.push(item);
                    continue;
                }
                // Nothing may be left out quietly, because a copy would miss it.
                match self.one(id, &keys).or_else(|_| self.one(id, &keys)).map_err(|error| self.told(error)) {
                    Ok(item) => items.push(item),
                    // It was deleted on the phone while the folder was read.
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
            }
            if last.elapsed() > SHOW_EVERY && items.len() < ids.len() {
                part(&items);
                last = Instant::now();
            }
        }
        Ok(items)
    }

    fn one(&self, id: &str, keys: &IPortableDeviceKeyCollection) -> Result<Item> {
        let name = HSTRING::from(id);
        let mut item = item(id.into(), &unsafe { self.properties.GetValues(&name, keys) }?);
        if item.name.is_empty() {
            let keys = self::keys(&[WPD_OBJECT_NAME])?;
            item.name = unsafe { self.properties.GetValues(&name, &keys)?.GetStringValue(&WPD_OBJECT_NAME) }.map(owned).unwrap_or_default();
        }
        if item.name.is_empty() {
            item.name = "Unnamed".into();
        }
        Ok(item)
    }

    fn ids(&self, id: &str, cancel: &AtomicBool) -> io::Result<Vec<String>> {
        let parent = HSTRING::from(if id.is_empty() { DEVICE } else { id });
        let cursor = unsafe { self.content.EnumObjects(0, &parent, None) }.map_err(|error| self.told(error))?;
        let mut ids = Vec::new();
        loop {
            if cancel.load(Ordering::Acquire) {
                let _ = unsafe { cursor.Cancel() };
                return Err(canceled());
            }
            let mut batch = [PWSTR::null(); 64];
            let mut count = 0;
            let state = unsafe { cursor.Next(&mut batch, &mut count) };
            ids.extend(batch.iter().take(count as usize).map(|&id| owned(id)));
            state.ok().map_err(|error| self.told(error))?;
            if ids.len() > MOST {
                return Err(io::Error::other("This folder on the phone holds too many files"));
            }
            if count == 0 || state != HRESULT(0) {
                return Ok(ids);
            }
        }
    }

    pub fn read(&self, id: &str, take: &mut dyn FnMut(&[u8]) -> io::Result<()>) -> io::Result<()> {
        self.pour(id, &WPD_RESOURCE_DEFAULT, take)
    }

    fn pour(&self, id: &str, part: &PROPERTYKEY, take: &mut dyn FnMut(&[u8]) -> io::Result<()>) -> io::Result<()> {
        let (mut stream, mut best): (Option<IStream>, u32) = (None, 0);
        unsafe {
            let resources = self.content.Transfer().map_err(|error| self.told(error))?;
            resources.GetStream(&HSTRING::from(id), part, 0, &mut best, &mut stream).map_err(|error| self.told(error))?;
        }
        let stream = stream.ok_or_else(|| io::Error::other("The phone sent nothing"))?;
        let mut buffer = vec![0u8; best.clamp(64 << 10, 4 << 20) as usize];
        loop {
            let mut count = 0;
            let state = unsafe { stream.Read(buffer.as_mut_ptr().cast(), buffer.len() as u32, Some(&mut count)) };
            state.ok().map_err(|error| self.told(error))?;
            if count == 0 {
                return Ok(());
            }
            if let Err(error) = take(&buffer[..count as usize]) {
                // Without this the phone goes on sending a large video.
                if let Ok(stream) = stream.cast::<IPortableDeviceDataStream>() {
                    let _ = unsafe { stream.Cancel() };
                }
                return Err(error);
            }
        }
    }

    pub fn thumbnail(&self, id: &str) -> Option<Vec<u8>> {
        let mut picture = Vec::new();
        let read = self.pour(id, &WPD_RESOURCE_THUMBNAIL, &mut |bytes| {
            picture.extend_from_slice(bytes);
            if picture.len() > 8 << 20 { Err(io::ErrorKind::FileTooLarge.into()) } else { Ok(()) }
        });
        read.ok().map(|()| picture).filter(|picture| !picture.is_empty())
    }

    pub fn room(&self, storage: &str) -> Option<Room> {
        unsafe {
            let values = self.properties.GetValues(&HSTRING::from(storage), &keys(&[WPD_STORAGE_FREE_SPACE_IN_BYTES, WPD_STORAGE_CAPACITY]).ok()?).ok()?;
            let free = values.GetUnsignedLargeIntegerValue(&WPD_STORAGE_FREE_SPACE_IN_BYTES).ok()?;
            let all = values.GetUnsignedLargeIntegerValue(&WPD_STORAGE_CAPACITY).ok()?;
            (all > 0 && free <= all).then_some(Room { free, all })
        }
    }
}

/// What the phone told about an item. The name can be missing.
fn item(id: String, values: &IPortableDeviceValues) -> Item {
    unsafe {
        let kind = values.GetGuidValue(&WPD_OBJECT_CONTENT_TYPE).unwrap_or_default();
        let folder = kind == WPD_CONTENT_TYPE_FOLDER || kind == WPD_CONTENT_TYPE_FUNCTIONAL_OBJECT;
        let name = values.GetStringValue(&WPD_OBJECT_ORIGINAL_FILE_NAME).map(owned).unwrap_or_default();
        let size = values.GetUnsignedLargeIntegerValue(&WPD_OBJECT_SIZE).ok().filter(|_| !folder);
        let modified = values.GetValue(&WPD_OBJECT_DATE_MODIFIED).ok().and_then(|value| from_days(days(&value)?));
        Item { id, name, folder, size, modified }
    }
}

/// Gets the answers for many items. An empty message is the end.
#[implement(IPortableDevicePropertiesBulkCallback)]
struct Answers(Mutex<mpsc::Sender<Vec<Item>>>);

impl IPortableDevicePropertiesBulkCallback_Impl for Answers_Impl {
    fn OnStart(&self, _: *const GUID) -> Result<()> {
        Ok(())
    }

    fn OnProgress(&self, _: *const GUID, results: Option<&IPortableDeviceValuesCollection>) -> Result<()> {
        let Some(results) = results else { return Ok(()) };
        let mut items = Vec::new();
        unsafe {
            let count = 0;
            results.GetCount(&count)?;
            for index in 0..count {
                let values = results.GetAt(index)?;
                let Ok(id) = values.GetStringValue(&WPD_OBJECT_ID).map(owned) else { continue };
                items.push(item(id, &values));
            }
        }
        if !items.is_empty() {
            let _ = self.0.lock().unwrap().send(items);
        }
        Ok(())
    }

    fn OnEnd(&self, _: *const GUID, _: HRESULT) -> Result<()> {
        let _ = self.0.lock().unwrap().send(vec![]);
        Ok(())
    }
}

/// Asks for many items at once, which takes half as long as one by one.
fn together(bulk: &IPortableDevicePropertiesBulk, ids: &[String], keys: &IPortableDeviceKeyCollection) -> Result<HashMap<String, Item>> {
    let list: IPortableDevicePropVariantCollection = make(&PortableDevicePropVariantCollection)?;
    for id in ids {
        unsafe { list.Add(&PROPVARIANT::from(id.as_str())) }?;
    }
    let (send, answers) = mpsc::channel();
    let told: IPortableDevicePropertiesBulkCallback = Answers(Mutex::new(send)).into();
    let mut found = HashMap::new();
    unsafe {
        let work = bulk.QueueGetValuesByObjectList(&list, keys, &told)?;
        bulk.Start(&work)?;
        // Items that are missing here are asked for one by one.
        while let Ok(items) = answers.recv_timeout(Duration::from_secs(10)) {
            if items.is_empty() {
                return Ok(found);
            }
            found.extend(items.into_iter().filter(|item| !item.name.is_empty()).map(|item| (item.id.clone(), item)));
        }
        let _ = bulk.Cancel(&work);
    }
    Ok(found)
}

fn keys(list: &[PROPERTYKEY]) -> Result<IPortableDeviceKeyCollection> {
    let keys: IPortableDeviceKeyCollection = make(&PortableDeviceKeyCollection)?;
    for key in list {
        unsafe { keys.Add(key) }?;
    }
    Ok(keys)
}

fn told(id: &str, error: &Error) -> io::Error {
    const NOT_FOUND: [u32; 3] = [0x8007_0490, 0x8007_0002, 0x8007_0003];
    const DENIED: u32 = 0x8007_0005;
    const BUSY: u32 = 0x8007_00AA;
    let code = error.code().0 as u32;
    let there = || connected().iter().any(|phone| phone.id.eq_ignore_ascii_case(id));
    // Windows needs a moment to notice a pulled cable.
    if !there() || (!NOT_FOUND.contains(&code) && { std::thread::sleep(Duration::from_millis(400)); !there() }) {
        return gone();
    }
    tracing::debug!(%error, "A phone answered with an error");
    match code {
        code if NOT_FOUND.contains(&code) => io::ErrorKind::NotFound.into(),
        DENIED => asleep(),
        BUSY => io::Error::other("The phone is busy. Wait a moment and try again"),
        _ => io::Error::other("The phone did not answer. Unlock it and try again"),
    }
}

/// The number in a value that holds a date.
fn days(value: &PROPVARIANT) -> Option<f64> {
    const DATE: u16 = 7;
    let raw = (value as *const PROPVARIANT).cast::<u8>();
    // A PROPVARIANT starts with its type, and its value follows after eight bytes.
    unsafe { (raw.cast::<u16>().read() == DATE).then(|| raw.add(8).cast::<f64>().read()) }
}

fn unix(time: NaiveDateTime) -> Option<u64> {
    // Phones tell their own local time.
    u64::try_from(Local.from_local_datetime(&time).earliest()?.timestamp()).ok().filter(|&time| time > 0)
}

fn from_days(days: f64) -> Option<u64> {
    if !(1.0..200_000.0).contains(&days) {
        return None;
    }
    let start = NaiveDate::from_ymd_opt(1899, 12, 30)?.and_hms_opt(0, 0, 0)?;
    unix(start + chrono::Duration::seconds((days * 86_400.).round() as i64))
}

type Changed = Box<dyn Fn() + Send + Sync>;

/// Windows calls this for every phone, stick and card that comes or goes.
pub(super) fn watch(changed: Changed) {
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
        CM_Register_Notification, CM_NOTIFY_ACTION, CM_NOTIFY_EVENT_DATA, CM_NOTIFY_FILTER, CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE, HCMNOTIFICATION,
    };
    static BUSY: AtomicBool = AtomicBool::new(false);
    unsafe extern "system" fn told(_: HCMNOTIFICATION, context: *const c_void, _: CM_NOTIFY_ACTION, _: *const CM_NOTIFY_EVENT_DATA, _: u32) -> u32 {
        // The closure lives as long as Velocity does.
        let changed: &'static Changed = unsafe { &*context.cast() };
        // Phones say several times that they are there, and need a moment before they answer.
        if !BUSY.swap(true, Ordering::AcqRel) {
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(700));
                BUSY.store(false, Ordering::Release);
                changed();
                // Some phones and drives get their name or letter later.
                std::thread::sleep(Duration::from_millis(2500));
                changed();
            });
        }
        0
    }
    let changed: &'static Changed = Box::leak(Box::new(changed));
    // Phones, and every drive that Windows can open.
    for class in [0x6ac27878_a6fa_4155_ba85_f98f491d4f33, 0x53f5630d_b6bf_11d0_94f2_00a0c91efb8b] {
        let mut filter: CM_NOTIFY_FILTER = unsafe { std::mem::zeroed() };
        filter.cbSize = std::mem::size_of::<CM_NOTIFY_FILTER>() as u32;
        filter.FilterType = CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE;
        filter.u.DeviceInterface.ClassGuid = windows_sys::core::GUID::from_u128(class);
        let mut handle: HCMNOTIFICATION = std::ptr::null_mut();
        let state = unsafe { CM_Register_Notification(&filter, (changed as *const Changed).cast(), Some(told), &mut handle) };
        if state != 0 {
            tracing::warn!(state, "Could not watch for devices");
        }
    }
}

#[test]
fn dates_of_phones_become_the_same_moment() {
    let noon = Local.with_ymd_and_hms(2025, 12, 24, 12, 0, 0).unwrap().timestamp() as u64;
    assert_eq!(from_days(46015.5), Some(noon));
    assert_eq!(from_days(0.), None);
    assert_eq!(from_days(f64::NAN), None);
}
