//! Phones and cameras that Windows reaches over USB. Velocity only reads from them.
//!
//! A place on a phone is written like `phone:\My phone\Internal storage\DCIM`, which never reaches Windows as a path.
use std::{
    collections::{HashMap, HashSet},
    fs, io,
    io::Write,
    path::{Component, Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex, MutexGuard, OnceLock, TryLockError,
    },
    time::{Duration, UNIX_EPOCH},
};

use crate::{
    archives::{tree::Held, unpack::Switches, valid_filename, HOLD},
    file_jobs::Identity,
};

mod wpd;

const SCHEME: &str = "phone:";
/// How phone places read for people, like in File Explorer.
const ABOVE: &str = "This PC";
/// Copies for the preview and for other apps. More than this many replace the oldest.
const COPIES: usize = 12;
const DEEPEST: usize = 64;

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Item {
    id: String,
    /// Usable as a file name in Windows, and used only once in its folder.
    pub name: String,
    pub folder: bool,
    pub size: Option<u64>,
    pub modified: Option<u64>,
}

/// Room on a phone, as far as it tells.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Room {
    pub free: u64,
    pub all: u64,
}

pub(crate) fn root(name: &str) -> PathBuf {
    Path::new(SCHEME).join(name)
}

pub(crate) fn is_phone(path: &Path) -> bool {
    matches!(path.components().next(), Some(Component::Normal(first)) if first == SCHEME)
}

/// The phone and the names that lead to a place on it.
fn parts(path: &Path) -> Option<(String, Vec<String>)> {
    let mut names = path.components().map(|part| part.as_os_str().to_string_lossy().into_owned());
    names.next().filter(|first| first == SCHEME)?;
    Some((names.next()?, names.collect()))
}

pub(crate) fn name(path: &Path) -> String {
    parts(path).map(|(name, _)| name).unwrap_or_default()
}

/// The storage, such as "Internal storage", is the first level.
pub(crate) fn above(path: &Path) -> Option<PathBuf> {
    parts(path).filter(|(_, inside)| !inside.is_empty())?;
    path.parent().map(Path::to_owned)
}

pub(crate) fn display(path: &Path) -> String {
    let rest = path.strip_prefix(SCHEME).unwrap_or(path);
    format!("{ABOVE}\\{}", rest.display())
}

/// Reads an address that `display` wrote.
pub(crate) fn typed(address: &str) -> Option<PathBuf> {
    let rest = address.trim_end_matches('\\').strip_prefix(ABOVE)?.strip_prefix('\\')?;
    let path = root(rest);
    let plain = path.components().all(|part| matches!(part, Component::Normal(_)));
    (plain && !rest.is_empty() && !rest.contains([':', '/'])).then_some(path)
}

/// This place and every place above it on the phone.
pub(crate) fn trail(path: &Path) -> Vec<PathBuf> {
    let mut trail: Vec<_> = path.ancestors().filter(|part| parts(part).is_some()).map(Path::to_owned).collect();
    trail.reverse();
    trail
}

fn gone() -> io::Error {
    io::Error::new(io::ErrorKind::NotConnected, "This phone is not connected. Connect its cable, unlock it and choose File transfer on it")
}

fn asleep() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "The phone does not show its files yet. Unlock it, open its USB notification and choose File transfer",
    )
}

fn canceled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "Canceled")
}

/// The phone is no longer there, so nothing else can be read from it.
pub(crate) fn lost(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotConnected
}

/// Phones allow names that Windows does not.
fn safe(name: &str) -> String {
    let mut name: String = name.chars().map(|letter| if letter.is_control() || r#"<>:"/\|?*"#.contains(letter) { '_' } else { letter }).collect();
    let kept = name.trim_end_matches(['.', ' ']).len();
    if kept < name.len() {
        name.truncate(kept);
        name.push('_');
    }
    if valid_filename(&name) { name } else { format!("_{name}") }
}

fn safe_names(items: &mut [Item]) {
    let mut used = HashSet::new();
    for item in items {
        let wanted = safe(&item.name);
        item.name = wanted.clone();
        for number in 2.. {
            if used.insert(item.name.to_lowercase()) {
                break;
            }
            item.name = match wanted.rsplit_once('.').filter(|(stem, _)| !item.folder && !stem.is_empty()) {
                Some((stem, extension)) => format!("{stem} ({number}).{extension}"),
                None => format!("{wanted} ({number})"),
            };
        }
    }
}

enum Reach {
    Usb(wpd::Device),
    /// Tests use a folder in place of a phone.
    #[cfg(any(test, feature = "desktop-acceptance"))]
    Folder(pretend::Phone),
}

/// An open phone, with the folders that were read from it.
struct Link {
    name: String,
    reach: Reach,
    known: Mutex<HashMap<PathBuf, Arc<Vec<Item>>>>,
}

static OPEN: Mutex<Option<Arc<Link>>> = Mutex::new(None);

fn link(name: &str) -> io::Result<Arc<Link>> {
    let mut open = OPEN.lock().unwrap();
    if let Some(link) = open.as_ref().filter(|link| link.name == name) {
        return Ok(link.clone());
    }
    #[cfg(any(test, feature = "desktop-acceptance"))]
    if let Some(phone) = pretend::find(name) {
        let link = Arc::new(Link { name: name.into(), reach: Reach::Folder(phone), known: Mutex::default() });
        *open = Some(link.clone());
        return Ok(link);
    }
    let phone = wpd::connected().into_iter().find(|phone| phone.name == name).ok_or_else(gone)?;
    let device = wpd::Device::open(&phone.id)?;
    let link = Arc::new(Link { name: name.into(), reach: Reach::Usb(device), known: Mutex::default() });
    *open = Some(link.clone());
    Ok(link)
}

/// Lets go of a phone that was unplugged. The next look connects again.
pub(crate) fn forget_missing(there: &[String]) {
    OPEN.lock().unwrap().take_if(|link| !there.contains(&link.name));
}

impl Link {
    fn children(&self, id: &str, cancel: &AtomicBool, part: &mut dyn FnMut(Vec<Item>)) -> io::Result<Vec<Item>> {
        let mut items = match &self.reach {
            Reach::Usb(device) => device.children(id, cancel, &mut |items| {
                let mut items = items.to_vec();
                safe_names(&mut items);
                part(items);
            })?,
            #[cfg(any(test, feature = "desktop-acceptance"))]
            Reach::Folder(phone) => phone.children(id)?,
        };
        safe_names(&mut items);
        Ok(items)
    }

    fn read(&self, item: &Item, take: &mut dyn FnMut(&[u8]) -> io::Result<()>) -> io::Result<()> {
        match &self.reach {
            Reach::Usb(device) => device.read(&item.id, take),
            #[cfg(any(test, feature = "desktop-acceptance"))]
            Reach::Folder(phone) => phone.read(&item.id, take),
        }
    }

    fn list(&self, path: &Path, cancel: &AtomicBool, part: &mut dyn FnMut(&[Item])) -> io::Result<Arc<Vec<Item>>> {
        let id = match above(path) {
            Some(_) => self.find(path, cancel)?.id,
            None => String::new(),
        };
        // What is already on screen can be opened while the rest is read.
        let items = self.children(&id, cancel, &mut |items| {
            part(&items);
            self.known.lock().unwrap().insert(path.to_owned(), Arc::new(items));
        })?;
        let items = Arc::new(items);
        if id.is_empty() && items.is_empty() {
            return Err(asleep());
        }
        let mut known = self.known.lock().unwrap();
        if known.len() > 40 {
            known.clear();
        }
        known.insert(path.to_owned(), items.clone());
        Ok(items)
    }

    fn find(&self, path: &Path, cancel: &AtomicBool) -> io::Result<Item> {
        let (parent, name) = above(path).zip(path.file_name()).ok_or(io::ErrorKind::InvalidInput)?;
        let name = name.to_string_lossy();
        let child = |items: &[Item]| items.iter().find(|item| item.name == name).cloned();
        let known = self.known.lock().unwrap().get(&parent).and_then(|items| child(items));
        if let Some(item) = known {
            return Ok(item);
        }
        child(&self.list(&parent, cancel, &mut |_| {})?).ok_or_else(|| io::ErrorKind::NotFound.into())
    }
}

/// Runs work on the phone of a path. After trouble it is opened anew the next time.
fn reach<T>(path: &Path, work: impl FnOnce(&Link) -> io::Result<T>) -> io::Result<T> {
    let link = link(&parts(path).ok_or(io::ErrorKind::InvalidInput)?.0)?;
    let done = work(&link);
    let fine = |error: &io::Error| matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::Interrupted | io::ErrorKind::InvalidInput);
    // After it was unplugged for a moment, a phone only answers through a new connection.
    if done.as_ref().is_err_and(|error| !fine(error)) {
        OPEN.lock().unwrap().take_if(|open| Arc::ptr_eq(open, &link));
    }
    done
}

/// Names of connected phones. USB sticks are drives and not listed here.
pub(crate) fn connected() -> Vec<(String, Option<String>)> {
    #[allow(unused_mut)]
    let mut phones: Vec<_> = wpd::connected().into_iter().map(|phone| (phone.name, Some(phone.id))).collect();
    #[cfg(any(test, feature = "desktop-acceptance"))]
    phones.extend(pretend::names().into_iter().map(|name| (name, None)));
    phones
}

/// Reads a folder. A long one takes a while, so `part` gets what is known so far.
pub(crate) fn list(path: &Path, cancel: &AtomicBool, part: &mut dyn FnMut(&[Item])) -> io::Result<Arc<Vec<Item>>> {
    reach(path, |link| link.list(path, cancel, part))
}

/// Folders beside this one, only if they were read before.
pub(crate) fn beside(path: &Path) -> Option<Arc<Vec<Item>>> {
    let open = OPEN.lock().unwrap().clone()?;
    let known = open.known.lock().unwrap();
    known.get(&above(path)?).cloned()
}

pub(crate) fn room(path: &Path) -> Option<Room> {
    let (_, inside) = parts(path)?;
    let storage = root(&name(path)).join(inside.first()?);
    reach(path, |link| {
        let item = link.find(&storage, &AtomicBool::new(false))?;
        Ok(match &link.reach {
            Reach::Usb(device) => device.room(&item.id),
            #[cfg(any(test, feature = "desktop-acceptance"))]
            Reach::Folder(_) => Some(Room { free: 64 << 30, all: 256 << 30 }),
        })
    })
    .ok()
    .flatten()
}

/// The small picture that the phone keeps for a photo or video.
pub(crate) fn thumbnail(path: &Path, stop: &AtomicBool) -> Option<Vec<u8>> {
    reach(path, |link| {
        let item = link.find(path, stop)?;
        let _turn = turn(true, &|| stop.load(Ordering::Acquire))?;
        Ok(match &link.reach {
            Reach::Usb(device) => device.thumbnail(&item.id),
            #[cfg(any(test, feature = "desktop-acceptance"))]
            Reach::Folder(phone) => phone.whole(&item.id),
        })
    })
    .ok()
    .flatten()
}

/// A phone sends one file at a time. What the user looks at goes between the files of a long copy.
struct Turn(#[allow(dead_code)] MutexGuard<'static, ()>);

fn turn(urgent: bool, stop: &dyn Fn() -> bool) -> io::Result<Turn> {
    static LINE: Mutex<()> = Mutex::new(());
    static URGENT: AtomicUsize = AtomicUsize::new(0);
    struct Waits(bool);
    impl Drop for Waits {
        fn drop(&mut self) {
            URGENT.fetch_sub(usize::from(self.0), Ordering::AcqRel);
        }
    }
    URGENT.fetch_add(usize::from(urgent), Ordering::AcqRel);
    let _waits = Waits(urgent);
    loop {
        if stop() {
            return Err(canceled());
        }
        if urgent || URGENT.load(Ordering::Acquire) == 0 {
            match LINE.try_lock() {
                Ok(line) => return Ok(Turn(line)),
                Err(TryLockError::Poisoned(line)) => return Ok(Turn(line.into_inner())),
                Err(TryLockError::WouldBlock) => {}
            }
        }
        std::thread::sleep(Duration::from_millis(15));
    }
}

/// Something to copy from a phone.
pub(crate) struct Found {
    pub path: PathBuf,
    pub item: Item,
}

/// An item with everything in it. Folders come before what they hold.
pub(crate) fn walk(path: &Path, cancel: &AtomicBool) -> io::Result<Vec<Found>> {
    reach(path, |link| {
        let mut found = vec![Found { path: path.to_owned(), item: link.find(path, cancel)? }];
        let mut at = 0;
        while at < found.len() {
            if found[at].item.folder {
                let folder = found[at].path.clone();
                if parts(&folder).is_some_and(|(_, inside)| inside.len() > DEEPEST) {
                    return Err(io::Error::other("Its folders are too deep"));
                }
                let items = link.list(&folder, cancel, &mut |_| {})?;
                found.extend(items.iter().map(|item| Found { path: folder.join(&item.name), item: item.clone() }));
            }
            at += 1;
        }
        Ok(found)
    })
}

/// Phones report this size for files that are too large for their answer.
const UNSURE: u64 = u32::MAX as u64;

/// Copies one file into a new file and compares its size. Nothing stays behind when that fails.
pub(crate) fn fetch(from: &Found, target: &Path, switches: &Switches) -> io::Result<()> {
    receive(from, target, switches, false)
}

fn receive(from: &Found, target: &Path, switches: &Switches, urgent: bool) -> io::Result<()> {
    let _turn = turn(urgent, &|| switches.halted())?;
    let mut file = fs::OpenOptions::new().write(true).create_new(true).open(target)?;
    let mut written = 0u64;
    let done = reach(&from.path, |link| {
        link.read(&from.item, &mut |bytes| {
            if switches.halted() {
                return Err(canceled());
            }
            file.write_all(bytes)?;
            written += bytes.len() as u64;
            switches.progress.copied.fetch_add(bytes.len() as u64, Ordering::Relaxed);
            Ok(())
        })
    });
    let done = done.and_then(|()| match from.item.size.filter(|size| *size != UNSURE) {
        Some(size) if size != written => Err(io::Error::new(io::ErrorKind::UnexpectedEof, "The phone sent only a part of this file")),
        _ => {
            if let Some(time) = from.item.modified {
                let _ = file.set_times(fs::FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(time)));
            }
            Ok(())
        }
    });
    drop(file);
    match done {
        Ok(()) => {
            switches.progress.files.fetch_add(1, Ordering::Relaxed);
        }
        Err(_) => {
            // A second try starts from zero again.
            switches.progress.copied.fetch_sub(written, Ordering::Relaxed);
            let _ = fs::remove_file(target);
        }
    }
    done
}

struct Copy {
    path: PathBuf,
    item: Item,
    held: Arc<Held>,
    as_made: Option<Identity>,
}

static HELD: Mutex<Vec<Copy>> = Mutex::new(Vec::new());

/// A copy of a phone file on this PC, for the preview or another app. It is used again while it is unchanged.
pub(crate) fn hold(path: &Path, switches: &Switches, most: u64) -> io::Result<Arc<Held>> {
    let item = reach(path, |link| link.find(path, &switches.cancel))?;
    let now = |path: &Path| crate::file_jobs::file_identity(path).ok();
    if let Some(copy) = HELD.lock().unwrap().iter().find(|copy| copy.path == path && copy.item == item) {
        if copy.as_made.is_some() && now(&copy.held.path) == copy.as_made {
            return Ok(copy.held.clone());
        }
    }
    if item.size.is_some_and(|size| size > most) {
        return Err(io::Error::other(format!("{} is too large to show from the phone. Copy it first", crate::format_bytes(item.size.unwrap_or(0)))));
    }
    let hold = tempfile::Builder::new().prefix(HOLD).tempdir()?;
    let target = hold.path().join(&item.name);
    receive(&Found { path: path.to_owned(), item: item.clone() }, &target, switches, true)?;
    protect(&target);
    let held = Arc::new(Held::new(target, hold));
    let mut all = HELD.lock().unwrap();
    all.retain(|copy| copy.path != path);
    all.push(Copy { path: path.to_owned(), item, as_made: now(&held.path), held: held.clone() });
    if all.len() > COPIES {
        all.remove(0);
    }
    Ok(held)
}

/// Changes in a copy would never reach the phone, so other apps can only read it.
fn protect(path: &Path) {
    if let Ok(mut access) = path.metadata().map(|data| data.permissions()) {
        access.set_readonly(true);
        let _ = fs::set_permissions(path, access);
    }
}

static LENT: Mutex<Vec<Held>> = Mutex::new(Vec::new());

/// Keeps a large copy that another app has open.
pub(crate) fn keep(held: Held) {
    protect(&held.path);
    let mut lent = LENT.lock().unwrap();
    lent.push(held);
    if lent.len() > 4 {
        lent.remove(0);
    }
}

/// Removes the copies and lets go of the phone.
pub(crate) fn close() {
    for copy in HELD.lock().unwrap().drain(..) {
        copy.held.discard();
    }
    LENT.lock().unwrap().drain(..).for_each(|held| held.discard());
    OPEN.lock().unwrap().take();
}

/// Tells when a phone is connected or removed. The work happens on a thread of Windows.
pub(crate) fn watch(changed: impl Fn() + Send + Sync + 'static) {
    static WATCH: OnceLock<()> = OnceLock::new();
    WATCH.get_or_init(|| wpd::watch(Box::new(changed)));
}

#[cfg(any(test, feature = "desktop-acceptance"))]
pub(crate) mod pretend;
#[cfg(test)]
mod tests;
