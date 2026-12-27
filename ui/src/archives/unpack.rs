//! Writes the files of an archive to disk, whatever the format.
//!
//! Everything goes into a hidden folder next to its final place. A file only gets there under a safe
//! name, and nothing leaves the hidden folder before the archive was read to its end.
use std::{
    collections::{HashMap, HashSet},
    ffi::{OsStr, OsString},
    fs::{self, File, FileTimes, OpenOptions},
    io::{self, Read, Write},
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{ensure, Context, Result};

use super::{
    browse::safe_part,
    disc,
    engines::{self, Fit},
    Secret,
};
use crate::file_jobs::{self, Conflict, Problem, Progress, Question, Receipt, TransferControl};

/// Archives that unpack to more than this many times their size are questioned.
const HUGE_RATIO: u64 = 100;
/// Smaller results are harmless at any ratio.
const HUGE_FROM: u64 = if cfg!(test) { 1 << 20 } else { 1 << 30 };
const MOST_LEVELS: usize = 128;
/// Windows cannot use longer paths. The rest is left for the folder that holds them.
const LONGEST_NAME: usize = 30_000;

/// Where the files of one archive go.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Shape {
    /// One item goes straight in. Several get a folder with the name of the archive.
    Smart,
    Here,
    Folder,
}

/// What the window and a running job share.
#[derive(Clone, Default)]
pub(crate) struct Switches {
    pub cancel: Arc<AtomicBool>,
    pub pause: Arc<AtomicBool>,
    pub progress: Arc<Progress>,
    pub secret: Secret,
    /// Nobody waits longer than this. Such work happens unseen, so it cannot ask anything.
    pub until: Option<Instant>,
    /// A new archive is read again, which counts as checking.
    pub checking: bool,
    /// None takes the whole archive.
    pub only: Option<Arc<Pick>>,
}

/// Chosen files and folders of an archive, and the name each one gets on disk.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Pick(HashMap<String, String>);

impl Pick {
    /// Names are paths in the archive, with `/`. The folders above them stay in the archive.
    pub fn new(names: impl IntoIterator<Item = String>) -> Self {
        let mut used = HashSet::new();
        let mut places = HashMap::new();
        for name in names {
            let last = name.rsplit('/').next().unwrap_or_default().to_owned();
            // Files from different folders can have the same name.
            let free = (2..).map(|number| numbered(OsStr::new(&last), number, false).to_string_lossy().into_owned());
            let place = std::iter::once(last.clone()).chain(free).find(|place| used.insert(place.to_lowercase()));
            places.insert(name, place.unwrap_or_default());
        }
        Self(places)
    }

    pub fn count(&self) -> usize {
        self.0.len()
    }

    pub fn names(&self) -> impl Iterator<Item = &String> {
        self.0.keys()
    }

    /// Every chosen name with the one it gets outside.
    pub fn places(&self) -> impl Iterator<Item = (&String, &String)> {
        self.0.iter()
    }

    /// Where a file goes, or None when neither it nor a folder above it was chosen.
    pub(super) fn place(&self, name: &str) -> Option<String> {
        let ends = name.match_indices('/').map(|(at, _)| at).chain(Some(name.len()));
        ends.into_iter().find_map(|end| self.0.get(&name[..end]).map(|place| format!("{place}{}", &name[end..])))
    }
}

impl Switches {
    pub(super) fn stopped(&self) -> bool {
        self.cancel.load(Ordering::Acquire) || self.until.is_some_and(|until| Instant::now() > until)
    }

    /// Waits while paused. True when nothing more should be done.
    pub(crate) fn halted(&self) -> bool {
        while self.pause.load(Ordering::Acquire) && !self.stopped() {
            std::thread::sleep(Duration::from_millis(35));
        }
        self.stopped()
    }

    /// For readers that only know a flag. Work with a time limit gets one that is set in time.
    pub(super) fn stop_flag(&self) -> Arc<AtomicBool> {
        if self.until.is_none() {
            return self.cancel.clone();
        }
        let flag = Arc::new(AtomicBool::new(self.stopped()));
        let (switches, seen) = (self.clone(), Arc::downgrade(&flag));
        std::thread::spawn(move || {
            while let Some(flag) = seen.upgrade() {
                if switches.stopped() {
                    flag.store(true, Ordering::Release);
                    break;
                }
                drop(flag);
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        flag
    }

    fn count(&self, bytes: u64) {
        let counter = if self.checking { &self.progress.checked } else { &self.progress.copied };
        counter.fetch_add(bytes, Ordering::Relaxed);
    }
}

/// What can be said about an archive before it is unpacked.
#[derive(Default)]
pub(super) struct Listing {
    /// Size of all files together. None when only unpacking can tell.
    pub bytes: Option<u64>,
    /// The first part of every name.
    pub tops: Option<HashSet<String>>,
}

/// Plans one archive without unpacking it.
pub(crate) struct Forecast {
    /// The size to count progress with: of the files if it is known, else of the archive.
    pub work: u64,
    /// Space the files need, if it is known.
    pub needed: Option<u64>,
    /// Names in the destination that are already taken.
    pub taken: usize,
}

pub(crate) fn forecast(archive: &Path, folder: Option<(&Path, Shape)>, switches: &Switches) -> Result<Forecast> {
    let listing = guarded(|| engines::list(archive, switches))?;
    let taken = match (folder, &listing.tops) {
        (Some((folder, shape)), Some(tops)) => {
            let stem = stem(archive);
            let names: Vec<&str> = match shape {
                Shape::Here => tops.iter().map(String::as_str).collect(),
                Shape::Smart if tops.len() == 1 => tops.iter().map(String::as_str).collect(),
                _ => vec![&stem],
            };
            names.iter().filter(|name| folder.join(name).symlink_metadata().is_ok()).count()
        }
        _ => 0,
    };
    Ok(Forecast {
        work: listing.bytes.unwrap_or_else(|| disc::parts(archive).map_or(0, |parts| size_of(&parts))),
        needed: listing.bytes,
        taken,
    })
}

pub(super) fn size_of(files: &[PathBuf]) -> u64 {
    files.iter().filter_map(|file| file.metadata().ok()).map(|data| data.len()).sum()
}

/// The name of an archive without its extensions, for the folder that gets its files.
pub(crate) fn stem(archive: &Path) -> String {
    let name = archive.file_name().unwrap_or_default().to_string_lossy();
    let mut stem = disc::numbered(&name).map_or(&*name, |(stem, _)| stem);
    stem = stem.rsplit_once('.').map_or(stem, |(stem, _)| stem);
    if let Some((first, last)) = stem.rsplit_once('.') {
        let last = last.to_ascii_lowercase();
        let part = last.strip_prefix("part").is_some_and(|number| !number.is_empty() && number.bytes().all(|digit| digit.is_ascii_digit()));
        if last == "tar" || part {
            stem = first;
        }
    }
    let stem = stem.trim_end_matches(['.', ' ']);
    if safe_part(stem) { stem.into() } else { "Archive".into() }
}

/// Makes a name from an archive usable, or says why it is refused.
fn clean(name: &str) -> Result<String, &'static str> {
    let name = name.replace('\\', "/");
    let mut name = name.as_str();
    while let Some(rest) = name.strip_prefix("./") {
        name = rest;
    }
    let name = name.trim_end_matches('/');
    let drive = name.as_bytes().get(1) == Some(&b':');
    if name.starts_with('/') || drive || name.split('/').any(|part| part == "..") {
        return Err("Its path leads outside the folder");
    }
    if name.len() > LONGEST_NAME || name.split('/').count() > MOST_LEVELS {
        return Err("Its path is too long");
    }
    if !name.split('/').all(safe_part) {
        return Err("Windows cannot use this name");
    }
    Ok(name.into())
}

/// Collects what comes out of one archive. Without a root the files are only checked.
pub(super) struct Output {
    root: Option<PathBuf>,
    /// The folder that people know, for messages.
    place: PathBuf,
    archive: PathBuf,
    switches: Switches,
    /// Marks files that came from the internet. Windows asks before it opens those.
    mark: Option<Vec<u8>>,
    packed: u64,
    /// The size was known before, and accepted.
    measured: bool,
    written: AtomicU64,
    consumed: AtomicU64,
    folders: Mutex<HashSet<String>>,
    /// Something that was chosen is in the archive.
    found: AtomicBool,
    problems: Mutex<Vec<Problem>>,
    /// The drive failed, so nothing else can work.
    fault: Mutex<Option<io::Error>>,
    faulted: AtomicBool,
}

impl Output {
    fn new(root: Option<PathBuf>, place: &Path, archive: &Path, measured: bool, switches: &Switches) -> Arc<Self> {
        Arc::new(Self {
            mark: root.as_ref().and_then(|_| read_mark(archive)),
            root,
            place: place.into(),
            packed: disc::parts(archive).map_or(0, |parts| size_of(&parts)),
            archive: archive.into(),
            switches: switches.clone(),
            measured,
            written: AtomicU64::new(0),
            consumed: AtomicU64::new(0),
            folders: Mutex::default(),
            found: AtomicBool::new(false),
            problems: Mutex::default(),
            fault: Mutex::default(),
            faulted: AtomicBool::new(false),
        })
    }

    /// Waits while paused. True when nothing more should be done.
    pub fn halted(&self) -> bool {
        self.switches.halted() || self.ended()
    }

    /// The same without waiting.
    pub fn ended(&self) -> bool {
        self.switches.stopped() || self.faulted.load(Ordering::Acquire)
    }

    pub fn switches(&self) -> &Switches {
        &self.switches
    }

    fn go(&self) -> io::Result<()> {
        if self.halted() { Err(io::Error::other("Canceled")) } else { Ok(()) }
    }

    fn fail(&self, error: io::Error) -> io::Error {
        let copy = error.raw_os_error().map_or_else(|| io::Error::other(error.to_string()), io::Error::from_raw_os_error);
        self.fault.lock().unwrap().get_or_insert(error);
        self.faulted.store(true, Ordering::Release);
        copy
    }

    /// False for files that were not chosen.
    pub fn wants(&self, name: &str) -> bool {
        self.switches.only.is_none() || self.chosen(&super::edit::tidy(name)).is_some()
    }

    fn chosen(&self, name: &str) -> Option<String> {
        let Some(only) = &self.switches.only else { return Some(name.into()) };
        let place = only.place(name)?;
        self.found.store(true, Ordering::Release);
        Some(place)
    }

    pub fn problem(&self, name: &str, reason: impl Into<String>) {
        if !self.wants(name) {
            return;
        }
        self.problems.lock().unwrap().push(Problem {
            source: self.archive.join(name.trim_end_matches(['/', '\\'])),
            folder: self.place.clone(),
            reason: reason.into(),
            retry: false,
        });
    }

    /// Counts archive bytes that were read so far, for archives that do not tell their size.
    pub fn consumed(&self, bytes: u64) {
        if !self.measured {
            let before = self.consumed.swap(bytes, Ordering::Relaxed);
            self.switches.count(bytes.saturating_sub(before));
        }
    }

    pub fn folder(&self, name: &str) -> io::Result<()> {
        if matches!(name.trim_end_matches(['/', '\\']).trim_start_matches("./"), "" | ".") {
            return Ok(());
        }
        self.go()?;
        match clean(name) {
            Ok(name) => match self.chosen(&name).map_or(Ok(()), |place| self.make(&place)) {
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    self.problem(&name, "The archive has a file with the same name");
                    Ok(())
                }
                done => done,
            },
            Err(reason) => {
                self.problem(name, reason);
                Ok(())
            }
        }
    }

    fn make(&self, name: &str) -> io::Result<()> {
        let Some(root) = &self.root else { return Ok(()) };
        let mut made = self.folders.lock().unwrap();
        if made.contains(name) {
            return Ok(());
        }
        let mut path = root.clone();
        for (at, part) in name.split('/').enumerate() {
            path.push(part);
            let reached: String = name.split('/').take(at + 1).collect::<Vec<_>>().join("/");
            if made.contains(&reached) {
                continue;
            }
            match fs::create_dir(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    // Names that differ only in case share one folder, like everywhere in Windows.
                    if !path.is_dir() {
                        return Err(error);
                    }
                }
                Err(error) => return Err(self.fail(error)),
            }
            made.insert(reached);
        }
        Ok(())
    }

    /// Opens the next file. None when it was refused, which is then noted.
    pub fn file(self: &Arc<Self>, name: &str, size: Option<u64>, modified: Option<SystemTime>) -> io::Result<Option<Target>> {
        self.go()?;
        let clean = match clean(name) {
            Ok(name) => name,
            Err(reason) => {
                self.problem(name, reason);
                return Ok(None);
            }
        };
        let Some(chosen) = self.chosen(&clean) else { return Ok(None) };
        let short = clean.rsplit('/').next().unwrap_or_default();
        short.clone_into(&mut self.switches.progress.current.lock().unwrap());
        let mut target = Target { output: self.clone(), file: None, path: PathBuf::new(), size, written: 0, modified, done: false };
        let Some(root) = &self.root else { return Ok(Some(target)) };
        if let Some((folder, _)) = chosen.rsplit_once('/') {
            match self.make(folder) {
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    self.problem(&clean, "The archive has a file with the name of its folder");
                    return Ok(None);
                }
                made => made?,
            }
        }
        target.path = root.join(&chosen);
        match OpenOptions::new().write(true).create_new(true).open(&target.path) {
            Ok(file) => target.file = Some(file),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists || target.path.is_dir() => {
                target.done = true;
                self.problem(&clean, "The archive has this name twice. The first one was kept");
                return Ok(None);
            }
            Err(error) => {
                target.done = true;
                return Err(self.fail(error));
            }
        }
        Ok(Some(target))
    }

    /// Reads one file into its place. What goes wrong with the data is noted and the next file can follow.
    /// An error means that nothing can follow.
    pub fn pour(self: &Arc<Self>, name: &str, size: Option<u64>, modified: Option<SystemTime>, data: &mut dyn Read, buffer: &mut [u8]) -> io::Result<bool> {
        let mut target = self.file(name, size, modified)?;
        loop {
            let count = match data.read(buffer) {
                Ok(0) => break,
                Ok(count) => count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => {
                    self.go()?;
                    self.problem(name, damage(&error));
                    return Ok(false);
                }
            };
            match &mut target {
                Some(open) => {
                    if let Err(error) = open.write_all(&buffer[..count]) {
                        self.go()?;
                        self.problem(name, error.to_string());
                        return Ok(false);
                    }
                }
                None => self.go()?,
            }
        }
        if let Some(target) = target {
            if let Err(error) = target.finish() {
                self.go()?;
                self.problem(name, error.to_string());
            }
        }
        Ok(true)
    }

    /// Archives keep equal files once and name the others. Those become copies.
    pub fn copy(self: &Arc<Self>, name: &str, original: &str, modified: Option<SystemTime>) -> io::Result<()> {
        let Some(root) = &self.root else { return Ok(()) };
        if !self.wants(name) {
            return Ok(());
        }
        if !self.wants(original) {
            self.problem(name, format!("It is a copy of {original}. Choose both"));
            return Ok(());
        }
        // No link can exist below the root, so a clean name stays inside.
        let source = clean(original).ok().and_then(|original| File::open(root.join(self.chosen(&original)?)).ok());
        let Some(mut source) = source.filter(|file| file.metadata().is_ok_and(|data| data.is_file())) else {
            self.problem(name, "It is a copy of a file that is missing");
            return Ok(());
        };
        let size = source.metadata()?.len();
        // A one-byte buffer still detects unexpected data in an empty member.
        let chunk = size.clamp(1, 256 * 1024) as usize;
        self.pour(name, Some(size), modified, &mut source, &mut vec![0; chunk])?;
        Ok(())
    }

    /// Asks before an archive fills the drive with far more than its own size.
    pub fn weigh(&self, bytes: u64) -> io::Result<()> {
        // A test writes nothing, so its size does not matter.
        if self.root.is_some() && bytes >= HUGE_FROM && bytes / HUGE_RATIO >= self.packed.max(1) {
            if self.switches.until.is_some() {
                return Err(io::Error::other("Too large to unpack without asking"));
            }
            self.switches.progress.ask(bytes, &self.switches.pause);
        }
        self.go()
    }

    fn count(&self, bytes: u64) -> io::Result<()> {
        let before = self.written.fetch_add(bytes, Ordering::Relaxed);
        if self.measured {
            self.switches.count(bytes);
        } else {
            self.weigh(before + bytes)?;
        }
        self.go()
    }
}

/// A short reason for data that cannot be read.
pub(super) fn damage(error: &dyn std::fmt::Display) -> String {
    let text = error.to_string();
    let lower = text.to_ascii_lowercase();
    if lower.contains("password") || lower.contains("encrypt") {
        LOCKED.into()
    } else if ["checksum", "crc", "corrupt", "hash"].iter().any(|word| lower.contains(word)) {
        "Damaged. Its data does not match its checksum".into()
    } else {
        tracing::debug!("Archive data could not be read: {text}");
        "Damaged or incomplete".into()
    }
}

pub(super) const LOCKED: &str = "Needs a password";

/// One file on its way to disk. It is removed again unless it is finished.
pub(super) struct Target {
    output: Arc<Output>,
    file: Option<File>,
    path: PathBuf,
    size: Option<u64>,
    written: u64,
    modified: Option<SystemTime>,
    done: bool,
}

impl Write for Target {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.written += bytes.len() as u64;
        if self.size.is_some_and(|size| self.written > size) {
            return Err(io::Error::other("Damaged. It holds more than the archive says"));
        }
        self.output.count(bytes.len() as u64)?;
        if let Some(file) = &mut self.file {
            #[cfg(test)]
            if self.output.archive.ends_with("full.zip") && self.output.written.load(Ordering::Relaxed) > 3 << 20 {
                return Err(self.output.fail(io::Error::from_raw_os_error(112)));
            }
            file.write_all(bytes).map_err(|error| self.output.fail(error))?;
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Target {
    /// Call this when all data has arrived and its checksum was right.
    pub fn finish(mut self) -> io::Result<()> {
        if self.size.is_some_and(|size| self.written != size) {
            return Err(io::Error::other("Damaged. It holds less than the archive says"));
        }
        if let Some(file) = &self.file {
            if let Some(mark) = &self.output.mark {
                // Drives without room for marks still get the file.
                let _ = fs::write(mark_of(&self.path), mark);
            }
            if let Some(modified) = self.modified {
                let _ = file.set_times(FileTimes::new().set_modified(modified));
            }
        }
        self.done = true;
        self.output.switches.progress.files.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

impl Drop for Target {
    fn drop(&mut self) {
        if self.file.take().is_some() && !self.done {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn mark_of(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(":Zone.Identifier");
    name.into()
}

/// Files from the internet stay marked as such, so Windows can warn about them.
pub(super) fn mark(archive: &Path, file: &Path) {
    if let Some(mark) = read_mark(archive) {
        let _ = fs::write(mark_of(file), mark);
    }
}

fn read_mark(archive: &Path) -> Option<Vec<u8>> {
    let mut mark = Vec::new();
    File::open(mark_of(archive)).ok()?.take(4096).read_to_end(&mut mark).ok()?;
    (!mark.is_empty()).then_some(mark)
}

/// Archives count time in steps of 100 nanoseconds since the year 1601.
pub(super) fn from_filetime(ticks: u64) -> Option<SystemTime> {
    const START: u64 = 116_444_736_000_000_000;
    let step = |ticks: u64| Duration::new(ticks / 10_000_000, (ticks % 10_000_000) as u32 * 100);
    match ticks {
        0 => None,
        START.. => UNIX_EPOCH.checked_add(step(ticks - START)),
        _ => UNIX_EPOCH.checked_sub(step(START - ticks)),
    }
}

pub(super) fn from_unix(seconds: i64, nanoseconds: u32) -> Option<SystemTime> {
    let whole = Duration::from_secs(seconds.unsigned_abs());
    let time = if seconds < 0 { UNIX_EPOCH.checked_sub(whole) } else { UNIX_EPOCH.checked_add(whole) }?;
    time.checked_add(Duration::from_nanos(nanoseconds.into()))
}

/// What came out of an archive, still in its hidden folder.
pub(crate) struct Unpacked {
    _hidden: tempfile::TempDir,
    root: PathBuf,
    folder: PathBuf,
    /// The folder for the files. None puts them straight into the destination.
    wrap: Option<String>,
}

/// How unpacking went. Problems with single files do not stop the others.
pub(crate) struct Outcome {
    pub unpacked: Option<Unpacked>,
    pub problems: Vec<Problem>,
    /// The archive could not be read to its end.
    pub failure: Option<anyhow::Error>,
}

/// Damaged data can break a reader in ways it did not expect. That must not break the job.
pub(super) fn guarded<T>(read: impl FnOnce() -> Result<T>) -> Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(read)).unwrap_or_else(|_| Err(anyhow::anyhow!("This archive is damaged and cannot be read")))
}

fn run(output: &Arc<Output>, measured: Option<u64>) -> Result<()> {
    if let Some(bytes) = measured {
        output.weigh(bytes)?;
    }
    let result = guarded(|| engines::unpack(&output.archive, output));
    if let Some(error) = output.fault.lock().unwrap().take() {
        return Err(error).with_context(|| format!("Could not write to {}", output.place.display()));
    }
    if result.is_err() || !output.problems.lock().unwrap().is_empty() {
        output.archive.metadata().context("The archive is no longer there. Its drive may be disconnected")?;
    }
    if result.is_ok() && output.switches.only.is_some() && !output.found.load(Ordering::Acquire) {
        anyhow::bail!("The chosen files are no longer in this archive");
    }
    result
}

/// Makes a hidden folder in `folder` for files that get their place later.
pub(crate) fn hidden(folder: &Path) -> Result<Unpacked> {
    let hidden = tempfile::Builder::new()
        .prefix(".velocity-extract-")
        .tempdir_in(folder)
        .with_context(|| format!("Could not write to {}", folder.display()))?;
    hide(hidden.path());
    let root = hidden.path().join("files");
    fs::create_dir(&root)?;
    Ok(Unpacked { _hidden: hidden, root, folder: folder.into(), wrap: None })
}

/// Unpacks into a hidden folder in `folder`.
pub(crate) fn unpack(archive: &Path, folder: &Path, shape: Shape, measured: Option<u64>, switches: &Switches) -> Result<Outcome> {
    let _place = file_jobs::pin_folders(folder)?;
    let made = hidden(folder)?;
    let root = made.root.clone();
    let output = Output::new(Some(root.clone()), folder, archive, measured.is_some(), switches);
    let failure = run(&output, measured).err();
    let tops = fs::read_dir(&root).with_context(|| format!("{} is no longer there. Its drive may be disconnected", folder.display()))?;
    let tops = tops.take(2).count();
    let wrap = match shape {
        Shape::Here => None,
        Shape::Smart if tops == 1 => None,
        _ => Some(stem(archive)),
    };
    let problems = std::mem::take(&mut *output.problems.lock().unwrap());
    let unpacked = (tops > 0).then_some(Unpacked { wrap, ..made });
    Ok(Outcome { unpacked, problems, failure })
}

/// Reads everything and compares every checksum, without writing anything.
pub(crate) fn test(archive: &Path, measured: Option<u64>, switches: &Switches) -> Outcome {
    let place = archive.parent().unwrap_or(archive);
    let output = Output::new(None, place, archive, measured.is_some(), switches);
    let failure = run(&output, None).err();
    let problems = std::mem::take(&mut *output.problems.lock().unwrap());
    Outcome { unpacked: None, problems, failure }
}

pub(crate) fn hide(folder: &Path) {
    use windows_sys::Win32::Storage::FileSystem::{SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN};
    let name: Vec<u16> = folder.as_os_str().encode_wide().chain(Some(0)).collect();
    unsafe { SetFileAttributesW(name.as_ptr(), FILE_ATTRIBUTE_HIDDEN) };
}

/// What reached its final place.
#[derive(Default)]
pub(crate) struct Placed {
    pub arrived: Vec<PathBuf>,
    pub receipts: Vec<Receipt>,
    /// Files that stayed out because their names are taken.
    pub skipped: usize,
}

impl Unpacked {
    /// Where the files are until they get their place.
    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    fn items(&self) -> io::Result<Vec<(PathBuf, OsString)>> {
        match &self.wrap {
            Some(name) => Ok(vec![(self.root.clone(), name.into())]),
            None => fs::read_dir(&self.root)?.map(|entry| entry.map(|entry| (entry.path(), entry.file_name()))).collect(),
        }
    }

    /// Names in the destination that are already taken.
    pub fn taken(&self) -> usize {
        let items = self.items().unwrap_or_default();
        items.iter().filter(|(_, name)| self.folder.join(name).symlink_metadata().is_ok()).count()
    }

    /// Gives everything its final place.
    pub fn place(&self, conflict: Conflict, control: &TransferControl<'_>, placed: &mut Placed) -> Result<()> {
        let _place = file_jobs::pin_folders(&self.folder)?;
        for (source, name) in self.items()? {
            place(&source, &self.folder, &name, conflict, control, placed, true)?;
        }
        Ok(())
    }
}

fn place(source: &Path, folder: &Path, name: &OsStr, conflict: Conflict, control: &TransferControl<'_>, placed: &mut Placed, top: bool) -> Result<()> {
    let mut target = folder.join(name);
    let directory = source.symlink_metadata()?.is_dir();
    for number in 2..10_000 {
        let there = match target.symlink_metadata() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            found => Some(found?),
        };
        if let Some(there) = there {
            match conflict {
                Conflict::KeepBoth => {
                    target = folder.join(numbered(name, number, directory));
                    continue;
                }
                _ if there.is_dir() && directory => {
                    let _inside = file_jobs::pin_folders(&target)?;
                    for child in fs::read_dir(source)? {
                        let child = child?;
                        if let Err(error) = place(&child.path(), &target, &child.file_name(), conflict, control, placed, false) {
                            anyhow::ensure!(!file_jobs::drive_lost(&error), "{error:#}");
                            note(control, &child.path(), &target, &error);
                        }
                    }
                    if top {
                        placed.arrived.push(target);
                    }
                    return Ok(());
                }
                Conflict::Skip => {
                    placed.skipped += 1;
                    return Ok(());
                }
                Conflict::Replace => {
                    anyhow::ensure!(
                        !there.is_dir() && !directory,
                        "A {} with this name is already there",
                        if there.is_dir() { "folder" } else { "file" }
                    );
                    anyhow::ensure!(
                        file_jobs::has_recycle_bin(&target) || cfg!(test),
                        "This drive has no Recycle Bin, so the existing file was left in place"
                    );
                    (control.set_aside)(&target, file_jobs::file_identity(&target)?, control.cancel)
                        .context("The existing file could not be moved to the Recycle Bin")?;
                }
            }
        }
        match Receipt::publish_new(source, &target) {
            Ok(receipt) => {
                placed.receipts.push(receipt);
                if top {
                    placed.arrived.push(target);
                }
                return Ok(());
            }
            // Someone else took the name after the check. Look again.
            Err(_) if there_now(source) && there_now(&target) => {}
            // Some program holds a file inside, which keeps the whole folder where it is. The others can go.
            Err(_) if directory && there_now(source) => {
                fs::create_dir(&target)?;
                let mut inside = Placed::default();
                for child in fs::read_dir(source)? {
                    let child = child?;
                    if let Err(error) = place(&child.path(), &target, &child.file_name(), Conflict::KeepBoth, control, &mut inside, false) {
                        note(control, &child.path(), &target, &error);
                    }
                }
                placed.receipts.push(Receipt::adopt(&target)?);
                if top {
                    placed.arrived.push(target);
                }
                return Ok(());
            }
            Err(error) => return Err(error).with_context(|| format!("Could not create {}", target.display())),
        }
    }
    anyhow::bail!("Could not find an unused name for {}", name.to_string_lossy())
}

fn there_now(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

fn note(control: &TransferControl<'_>, source: &Path, folder: &Path, error: &anyhow::Error) {
    if let Some(problems) = control.problems {
        let (source, folder) = (source.to_owned(), folder.to_owned());
        problems.lock().unwrap().push(Problem { source, folder, reason: format!("{error:#}"), retry: false });
    }
}

/// "notes (2).txt" for files, "v1.2 (2)" for folders.
fn numbered(name: &OsStr, number: usize, folder: bool) -> OsString {
    let path = Path::new(name);
    let (stem, ext) = if folder { (name, None) } else { (path.file_stem().unwrap_or(name), path.extension()) };
    let mut next = stem.to_owned();
    next.push(format!(" ({number})"));
    if let Some(ext) = ext {
        next.push(".");
        next.push(ext);
    }
    next
}

/// Whether the archive opens with the password that is set.
pub(super) fn fits(archive: &Path, switches: &Switches) -> Result<bool> {
    guarded(|| engines::fit(archive, switches)).map(|fit| fit == Fit::Open)
}

/// Finds the password of an archive among the known ones, or asks for it. An empty one means that
/// nothing is locked, or that the locked files are to be left out.
pub(crate) fn unlock(archive: &Path, known: &mut Vec<Secret>, switches: &Switches) -> Result<Secret> {
    let fits = |secret: &Secret| fits(archive, &Switches { secret: secret.clone(), ..switches.clone() });
    if fits(&Secret::default())? {
        return Ok(Secret::default());
    }
    for secret in known.iter() {
        if fits(secret)? {
            return Ok(secret.clone());
        }
    }
    let name = archive.file_name().unwrap_or_default().to_string_lossy();
    let mut wrong = false;
    loop {
        let secret = switches.progress.ask_password(&name, wrong, switches)?;
        if secret.is_empty() {
            return Ok(secret);
        }
        if fits(&secret)? {
            known.push(secret.clone());
            return Ok(secret);
        }
        wrong = true;
    }
}

impl Progress {
    fn ask_password(&self, archive: &str, wrong: bool, switches: &Switches) -> Result<Secret> {
        self.answer.lock().unwrap().take();
        *self.question.lock().unwrap() = Question::Password { archive: archive.into(), wrong };
        switches.pause.store(true, Ordering::Release);
        while matches!(*self.question.lock().unwrap(), Question::Password { .. }) {
            if switches.cancel.load(Ordering::Acquire) {
                *self.question.lock().unwrap() = Question::None;
                break;
            }
            std::thread::sleep(Duration::from_millis(35));
        }
        let answer = self.answer.lock().unwrap().take();
        ensure!(!switches.cancel.load(Ordering::Acquire), "Canceled");
        Ok(answer.unwrap_or_default())
    }

    /// Holds a job until someone agrees to go on. Asks only once.
    fn ask(&self, bytes: u64, pause: &AtomicBool) {
        let mut question = self.question.lock().unwrap();
        if *question == Question::None {
            *question = Question::Huge(bytes);
            pause.store(true, Ordering::Release);
        }
    }
}

/// The first part of a split archive, or the archive itself.
pub(crate) fn lead(path: &Path) -> PathBuf {
    disc::parts(path).ok().and_then(|parts| parts.into_iter().next()).unwrap_or_else(|| path.into())
}

/// True for errors that trying again cannot solve.
pub(crate) fn locked(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| cause.to_string() == LOCKED)
}

#[cfg(test)]
#[path = "unpack_tests.rs"]
pub(crate) mod tests;
