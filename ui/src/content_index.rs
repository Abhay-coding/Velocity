//! An optional index of the words inside documents.
//!
//! It is off until someone turns it on, covers only the folders they choose, and
//! deletes its files when it is turned off. Nothing in it leaves the computer.

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Condvar, Mutex, RwLock,
    },
    time::Duration,
};

use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use velocity_core::query_syntax::{tokenize, Operator};
use velocity_native::FolderProvider;

use crate::{archives::{index::{self as inside, ArchiveIndex}, unpack::{self, Pick, Shape, Switches}}, folder_setup, preview::windows_text::WindowsText, SearchBar};

mod extract;
mod meaning;
mod segment;

use meaning::Meanings;
use segment::{words, Builder, Found, Segment};

/// Words that say nothing about the subject of a request.
const SMALL_WORDS: &str = " a about all am an and any are as at be been but by can could did do does find for from get had has have he her his how i if in into is it its me my no not of on or our she should show so some that the their them there these they this to up us was we were what when where which who why will with would you your ";

/// Files in one part. A part is saved as soon as it is complete.
const PART_FILES: usize = 1000;
const PART_BYTES: usize = 8 * 1024 * 1024;
const MAX_PARTS: usize = 8;
/// The index stops growing here and says so.
const MAX_MEMORY: usize = 192 * 1024 * 1024;
const MAX_FOLDERS: usize = 20;
/// Files found by meaning have to be this close, and not much further than the closest one.
const CLOSE: f32 = 0.3;
const CLOSE_SHARE: f32 = 0.6;
const MAX_CLOSE: usize = 50;
/// What a file gains for having all the words of a request, in any order.
const SAME_WORDS: f32 = 0.5;
/// The most time Windows may spend on reading one file.
const READ_LIMIT: Duration = Duration::from_secs(10);
/// Documents that are unpacked together, and the most room they take for a moment.
const TOGETHER: usize = 500;
const TOGETHER_BYTES: u64 = 256 * 1024 * 1024;
/// The most time for unpacking them, and the largest one that is unpacked to show its line.
const UNPACK_LIMIT: Duration = Duration::from_secs(120);
const MAX_SHOWN_MEMBER: u64 = 64 * 1024 * 1024;
/// Changes are collected for this long between updates.
const PAUSE: Duration = Duration::from_secs(8);

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Settings {
    pub enabled: bool,
    /// Also find files that say the same in other words.
    pub related: bool,
    pub folders: Vec<PathBuf>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Status {
    pub files: usize,
    pub waiting: usize,
    pub unreadable: usize,
    pub memory: usize,
    pub full: bool,
    pub ready: bool,
}

pub(crate) struct ContentIndex {
    provider: Arc<FolderProvider>,
    /// Knows the files in archives while that search is on.
    archives: Option<Arc<ArchiveIndex>>,
    settings_path: Option<PathBuf>,
    folder: Option<PathBuf>,
    settings: Mutex<Settings>,
    parts: RwLock<Vec<Arc<Segment>>>,
    /// Files that could not be read, with the date and size they had then.
    unreadable: Mutex<HashMap<PathBuf, (u64, u64)>>,
    status: Mutex<Status>,
    /// A worker stops when this moves past the value it started with.
    run: AtomicU64,
    /// Counts changed settings, so turning something off and on again is noticed too.
    choices: AtomicU64,
    /// Ends the unpacking that belongs to the run.
    halt: Mutex<Arc<AtomicBool>>,
    /// Goes up whenever the searchable contents change.
    changes: AtomicU64,
    /// Held while parts are saved or deleted, so neither can undo the other.
    storage: Mutex<()>,
    wake: (Mutex<bool>, Condvar),
}

impl ContentIndex {
    pub fn open(provider: Arc<FolderProvider>, settings_path: Option<PathBuf>, folder: Option<PathBuf>, archives: Option<Arc<ArchiveIndex>>) -> Arc<Self> {
        let saved = folder_setup::index_settings::<Settings>(settings_path.as_deref());
        let can_clean = saved.is_ok();
        let settings = saved.unwrap_or_else(|error| {
            tracing::warn!(%error, "Index paused. Existing data retained");
            Settings::default()
        });
        let index = Arc::new(Self {
            provider, archives, settings_path, folder,
            settings: Mutex::new(settings.clone()),
            parts: RwLock::default(), unreadable: Mutex::default(), status: Mutex::default(),
            run: AtomicU64::new(0), choices: AtomicU64::new(0), halt: Mutex::default(), changes: AtomicU64::new(0), storage: Mutex::default(), wake: Default::default(),
        });
        if settings.enabled {
            index.start();
        } else if let Some(folder) = index.folder.as_ref().filter(|_| can_clean) {
            // A crash while turning it off must not leave words behind.
            let _ = fs::remove_dir_all(folder);
        }
        index
    }

    pub fn settings(&self) -> Settings {
        self.settings.lock().unwrap().clone()
    }

    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }

    /// Save new settings. Turning the index off removes everything it stored.
    pub fn change(self: &Arc<Self>, mut next: Settings) -> Result<(), String> {
        next.folders.sort();
        next.folders.dedup();
        next.folders.truncate(MAX_FOLDERS);
        if let Some(path) = &self.settings_path {
            folder_setup::save_index(path, &next)?;
        }
        let was = std::mem::replace(&mut *self.settings.lock().unwrap(), next.clone());
        if next.enabled {
            if was.related && !next.related { self.forget_meanings(); }
            self.choices.fetch_add(1, Ordering::AcqRel);
            if !was.enabled { self.start(); } else { self.wake(); }
            return Ok(());
        }
        self.stop();
        SHOWN.lock().unwrap().clear();
        let _storage = self.storage.lock().unwrap();
        self.parts.write().unwrap().clear();
        self.unreadable.lock().unwrap().clear();
        *self.status.lock().unwrap() = Status::default();
        match self.folder.as_deref().map(fs::remove_dir_all) {
            Some(Err(error)) if error.kind() != std::io::ErrorKind::NotFound => Err(format!("Could not delete the content index: {error}")),
            _ => Ok(()),
        }
    }

    /// Delete what files are about and keep their words.
    fn forget_meanings(&self) {
        let _storage = self.storage.lock().unwrap();
        for part in self.parts.read().unwrap().iter() { part.set_meanings(None); }
        for entry in self.folder.iter().filter_map(|folder| fs::read_dir(folder).ok()).flatten().flatten() {
            if entry.path().extension().is_some_and(|extension| extension == "meaning") {
                if let Err(error) = fs::remove_file(entry.path()) { tracing::warn!(%error, "Could not delete stored meanings"); }
            }
        }
        self.status.lock().unwrap().memory = self.memory();
    }

    pub fn stop(&self) {
        self.run.fetch_add(1, Ordering::AcqRel);
        self.halt.lock().unwrap().store(true, Ordering::Release);
        self.wake();
    }

    fn wake(&self) {
        *self.wake.0.lock().unwrap() = true;
        self.wake.1.notify_all();
    }

    fn start(self: &Arc<Self>) {
        let run = self.run.fetch_add(1, Ordering::AcqRel) + 1;
        std::mem::take(&mut *self.halt.lock().unwrap()).store(true, Ordering::Release);
        let index = Arc::downgrade(self);
        let _ = std::thread::Builder::new().name("velocity-content-index".into()).spawn(move || {
            use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN};
            // Background mode also lowers disk and memory priority.
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) };
            if let Some(index) = index.upgrade() { index.restore(run); }
            let mut seen = None;
            while let Some(index) = index.upgrade() {
                if index.stopped(run) { return; }
                let status = index.provider.status();
                let choices = index.choices.load(Ordering::Acquire);
                let settings = index.settings();
                let state = (status.revision, status.metadata_revision, settings.folders, settings.related, choices);
                // Without the saved names it would look as if every archive had gone.
                let named = index.archives.as_ref().is_none_or(|archives| archives.loaded());
                if named && status.searchable && !status.scanning && seen.as_ref() != Some(&state) {
                    index.update(run);
                    seen = Some(state);
                }
                let (lock, ready) = &index.wake;
                let mut woken = ready.wait_timeout_while(lock.lock().unwrap(), PAUSE, |woken| !*woken).unwrap().0;
                *woken = false;
            }
        });
    }

    fn stopped(&self, run: u64) -> bool {
        self.run.load(Ordering::Acquire) != run
    }

    fn restore(&self, run: u64) {
        let Some(folder) = &self.folder else { return };
        let _storage = self.storage.lock().unwrap();
        let mut files: Vec<_> = fs::read_dir(folder).into_iter().flatten().flatten().map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|extension| extension == "part")).collect();
        files.sort();
        let parts: Vec<_> = files.iter().filter_map(|path| Segment::load(path)).map(Arc::new).collect();
        if self.settings().related {
            for part in &parts {
                part.set_meanings(Meanings::load(&folder.join(format!("{:016x}.meaning", identity(part))), part.docs.len()));
            }
        }
        if !self.stopped(run) { *self.parts.write().unwrap() = parts; }
    }

    /// Read files that are new or changed and forget the ones that are gone.
    fn update(&self, run: u64) {
        let folders = self.settings().folders;
        let mut wanted: HashMap<_, _> = self.provider.files_in(&folders, &extract::extensions())
            .into_iter().filter(|(path, ..)| path.to_str().is_some())
            .map(|(path, modified, size)| (path, (modified, size))).collect();
        // Files with an unknown or impossible size are left out before anything is unpacked.
        let archives = self.provider.inside();
        wanted.extend(archives.files(&folders, &extract::extensions()).into_iter()
            .filter(|(path, _, size)| *size <= extract::most(path))
            .map(|(path, modified, size)| (path, (modified, size))));
        let related = self.settings().related;
        let mut known = HashSet::new();
        for part in self.parts.read().unwrap().iter().rev() {
            for (index, doc) in part.docs.iter().enumerate() {
                // Meanings are added by reading a file again, which for an archive means unpacking it here.
                let again = related && part.meanings().is_none() && archives.archive_of(&doc.path).is_some();
                let current = wanted.get(&doc.path) == Some(&(doc.modified, doc.size)) && !again;
                if part.live(index) && !(current && known.insert(doc.path.clone())) {
                    doc.dead.store(true, Ordering::Relaxed);
                }
            }
        }
        let mut unreadable = self.unreadable.lock().unwrap();
        unreadable.retain(|path, seen| wanted.get(path) == Some(seen));
        let mut waiting: Vec<_> = wanted.into_iter()
            .filter(|(path, _)| !known.contains(path) && !unreadable.contains_key(path)).collect();
        drop(unreadable);
        // Recent files are the likeliest to be searched for, so they come first.
        waiting.sort_unstable_by(|left, right| right.1 .0.cmp(&left.1 .0).then_with(|| left.0.cmp(&right.0)));
        let fresh = || {
            let mut builder = Builder::default();
            builder.meanings = self.settings().related.then(Meanings::default);
            builder
        };
        let mut packed: HashMap<PathBuf, Vec<(PathBuf, (u64, u64))>> = HashMap::new();
        let mut queue: Vec<(PathBuf, (u64, u64), Option<PathBuf>)> = Vec::new();
        for (path, seen) in waiting {
            match archives.archive_of(&path) {
                Some(archive) => packed.entry(archive.to_owned()).or_default().push((path, seen)),
                None => queue.push((path, seen, None)),
            }
        }
        drop(archives);
        let mut left = queue.len() + packed.values().map(Vec::len).sum::<usize>();
        let mut packed = packed.into_iter().flat_map(|(archive, files)| together(files).into_iter().map(move |files| (archive.clone(), files)));
        let mut builder = fresh();
        let mut hold = None;
        let mut reader = WindowsText::new(READ_LIMIT);
        self.report(left, false, false);
        let mut queue = queue.into_iter();
        loop {
            if self.stopped(run) { return; }
            let Some((path, (modified, size), copy)) = queue.next() else {
                // Everything from the last archive is read, so its copies can go.
                hold.take();
                let Some((archive, files)) = packed.next() else { break };
                let (folder, files) = self.take_out(&archive, files);
                hold = folder;
                queue = files.into_iter();
                continue;
            };
            if self.memory() + builder.bytes > MAX_MEMORY {
                self.keep(builder, run);
                self.report(left, true, true);
                return;
            }
            match extract::text(copy.as_deref().unwrap_or(&path), &mut reader) {
                Ok(text) => builder.add(path, modified, size, &text),
                Err(error) => {
                    tracing::debug!(%error, "Left a document out of the content index");
                    self.unreadable.lock().unwrap().insert(path, (modified, size));
                }
            }
            left -= 1;
            if builder.len() >= PART_FILES || builder.bytes >= PART_BYTES {
                self.keep(std::mem::replace(&mut builder, fresh()), run);
            }
            if left.is_multiple_of(100) { self.report(left, false, false); }
        }
        self.keep(builder, run);
        let full = !self.learn(run);
        self.tidy(run);
        if !self.stopped(run) { self.report(0, full, true); }
    }

    /// Unpacks documents of one archive for a moment. What could not be unpacked leads to a missing file.
    #[allow(clippy::type_complexity)]
    fn take_out(&self, archive: &Path, files: Vec<(PathBuf, (u64, u64))>) -> (Option<(unpack::Unpacked, tempfile::TempDir)>, Vec<(PathBuf, (u64, u64), Option<PathBuf>)>) {
        let names: Vec<_> = files.iter().map(|(path, _)| inside::inside(archive, path).unwrap_or_default()).collect();
        let pick = Arc::new(Pick::new(names.iter().cloned()));
        let switches = Switches {
            cancel: self.halt.lock().unwrap().clone(), until: Some(std::time::Instant::now() + UNPACK_LIMIT),
            only: Some(pick.clone()), ..Switches::default()
        };
        let bytes = files.iter().map(|(_, (_, size))| size).sum();
        let taken = (|| {
            let folder = tempfile::Builder::new().prefix(crate::archives::HOLD).tempdir()?;
            let outcome = unpack::unpack(archive, folder.path(), Shape::Here, Some(bytes), &switches)?;
            anyhow::Ok(outcome.unpacked.map(|unpacked| (unpacked, folder)))
        })();
        let hold = taken.unwrap_or_else(|error| {
            tracing::debug!(%error, "Left the documents of an archive out of the content index");
            None
        });
        let places: HashMap<_, _> = pick.places().collect();
        let files = files.into_iter().zip(names).map(|((path, seen), name)| {
            let copy = hold.as_ref().zip(places.get(&name)).map(|((unpacked, _), place)| unpacked.root().join(place));
            (path, seen, copy)
        }).collect();
        (hold, files)
    }

    /// Read files again that were indexed before finding by meaning was turned on.
    /// Their words stay searchable meanwhile. Returns false when the index is full.
    fn learn(&self, run: u64) -> bool {
        let parts: Vec<_> = self.parts.read().unwrap().iter().filter(|part| part.meanings().is_none()).cloned().collect();
        let mut left: usize = parts.iter().map(|part| part.docs.len()).sum();
        let mut reader = WindowsText::new(READ_LIMIT);
        for part in parts {
            if self.memory() > MAX_MEMORY { return !self.settings().related; }
            let mut meanings = Meanings::default();
            for (index, doc) in part.docs.iter().enumerate() {
                if self.stopped(run) || !self.settings().related { return true; }
                if left.is_multiple_of(100) { self.report(left, false, false); }
                left -= 1;
                match part.live(index).then(|| extract::text(&doc.path, &mut reader)) {
                    Some(Ok(text)) => meanings.add(&segment::name(&doc.path), &text),
                    _ => meanings.skip(),
                }
            }
            part.set_meanings(Some(meanings));
            self.store(run, |_| {});
        }
        true
    }

    fn memory(&self) -> usize {
        self.parts.read().unwrap().iter().map(|part| part.memory()).sum()
    }

    fn report(&self, waiting: usize, full: bool, ready: bool) {
        let parts = self.parts.read().unwrap().clone();
        let next = Status {
            files: parts.iter().map(|part| (0..part.docs.len()).filter(|doc| part.live(*doc)).count()).sum(),
            waiting, full, ready,
            unreadable: self.unreadable.lock().unwrap().len(),
            memory: parts.iter().map(|part| part.memory()).sum(),
        };
        *self.status.lock().unwrap() = next;
    }

    fn keep(&self, builder: Builder, run: u64) {
        if builder.len() == 0 { return; }
        let part = Arc::new(builder.finish());
        self.store(run, |parts| parts.push(part));
    }

    /// Join small parts and drop files that are gone.
    fn tidy(&self, run: u64) {
        let parts = self.parts.read().unwrap().clone();
        let total: usize = parts.iter().map(|part| part.docs.len()).sum();
        let dead: usize = parts.iter().map(|part| (0..part.docs.len()).filter(|doc| !part.live(*doc)).count()).sum();
        if parts.len() <= MAX_PARTS && dead * 4 <= total { return; }
        let merged = Arc::new(Segment::merge(&parts));
        self.store(run, |parts| *parts = if merged.docs.is_empty() { Vec::new() } else { vec![merged] });
    }

    fn store(&self, run: u64, change: impl FnOnce(&mut Vec<Arc<Segment>>)) {
        let _storage = self.storage.lock().unwrap();
        // The index may have been turned off while this part was being built.
        if self.stopped(run) { return; }
        let parts = {
            let mut parts = self.parts.write().unwrap();
            change(&mut parts);
            parts.clone()
        };
        // Finding by meaning may have been turned off in the meantime too.
        if !self.settings().related { parts.iter().for_each(|part| part.set_meanings(None)); }
        self.changes.fetch_add(1, Ordering::Relaxed);
        let Some(folder) = &self.folder else { return };
        let saved = (|| {
            fs::create_dir_all(folder)?;
            let mut names = HashSet::new();
            for part in &parts {
                let name = format!("{:016x}.part", identity(part));
                let path = folder.join(&name);
                if !path.exists() { part.save(&path)?; }
                names.insert(name);
                if let Some(meanings) = part.meanings() {
                    let name = format!("{:016x}.meaning", identity(part));
                    let path = folder.join(&name);
                    if !path.exists() { meanings.save(&path)?; }
                    names.insert(name);
                }
            }
            for entry in fs::read_dir(folder)?.flatten() {
                if entry.file_name().to_str().is_some_and(|name| (name.ends_with(".part") || name.ends_with(".meaning")) && !names.contains(name)) {
                    fs::remove_file(entry.path())?;
                }
            }
            std::io::Result::Ok(())
        })();
        if let Err(error) = saved { tracing::warn!(%error, "Could not save the content index"); }
    }

    /// Files that contain every word of `text`, in the same order when it is a phrase.
    pub fn search(&self, text: &str, cancel: &AtomicBool) -> Option<Vec<PathBuf>> {
        let settings = self.settings();
        if !settings.enabled { return None; }
        let wanted: Vec<_> = words(text).take(16).collect();
        let parts = self.parts.read().unwrap().clone();
        let mut paths = Vec::new();
        for part in parts {
            if cancel.load(Ordering::Acquire) { return Some(Vec::new()); }
            paths.extend(matching(&part, &wanted).into_iter().map(|doc| part.docs[doc as usize].path.clone()));
        }
        Some(paths)
    }

    /// Files about the same thing as `text`, and how close each one is.
    fn close(&self, text: &str, cancel: &AtomicBool) -> HashMap<PathBuf, f32> {
        if !self.settings().related { return HashMap::new(); }
        let parts = self.parts.read().unwrap().clone();
        rank(&parts, text, cancel).into_iter().map(|(value, part, doc)| (parts[part].docs[doc].path.clone(), value)).collect()
    }
}

/// Splits the documents of one archive into groups that can be unpacked together.
fn together(files: Vec<(PathBuf, (u64, u64))>) -> Vec<Vec<(PathBuf, (u64, u64))>> {
    let mut groups: Vec<Vec<_>> = Vec::new();
    let mut bytes = 0;
    for file in files {
        let size = file.1 .1;
        match groups.last_mut().filter(|group| group.len() < TOGETHER && bytes + size <= TOGETHER_BYTES) {
            Some(group) => { group.push(file); bytes += size; }
            None => { groups.push(vec![file]); bytes = size; }
        }
    }
    groups
}

/// The closest files to `text` as closeness, part and file. Two things count: what a
/// file is about, and which words of the request it has. Rare words, such as names, count most.
fn rank(parts: &[Arc<Segment>], text: &str, cancel: &AtomicBool) -> Vec<(f32, usize, usize)> {
    let mut stems: Vec<_> = words(text).filter(|word| !small(word)).take(16).map(stem).collect();
    stems.sort_unstable();
    stems.dedup();
    let total: usize = parts.iter().map(|part| part.docs.len()).sum();
    let mut shares: Vec<_> = parts.iter().map(|part| vec![(0_f32, 0_usize); part.docs.len()]).collect();
    let mut sum = 0.;
    for stem in &stems {
        if cancel.load(Ordering::Acquire) { return Vec::new(); }
        let found: Vec<_> = parts.iter().map(|part| part.having(stem, |word| same(stem, word))).collect();
        let files: usize = found.iter().map(Vec::len).sum();
        let weight = (1. + total as f32 / (files as f32 + 1.)).ln();
        sum += weight;
        for (share, found) in shares.iter_mut().zip(found) {
            for doc in found {
                let (value, count) = &mut share[doc as usize];
                *value += weight;
                *count += 1;
            }
        }
    }
    let about = meaning::of(text);
    let mut found = Vec::new();
    for (index, part) in parts.iter().enumerate() {
        if cancel.load(Ordering::Acquire) { return Vec::new(); }
        let mut values: Vec<_> = shares[index].iter().map(|(weight, count)| {
            // One word out of several says little: "weights" is not about "weight loss".
            if *count == 0 || *count == 1 && stems.len() > 1 { 0. } else { SAME_WORDS * weight / sum }
        }).collect();
        if let (Some(about), Some(meanings)) = (&about, part.meanings()) {
            meanings.compare(about, |doc, value| values[doc] += value);
        }
        found.extend(values.iter().enumerate().filter(|(doc, value)| **value >= CLOSE && part.live(*doc)).map(|(doc, value)| (*value, index, doc)));
    }
    found.sort_unstable_by(|left, right| right.0.total_cmp(&left.0));
    let least = found.first().map_or(CLOSE, |best| best.0 * CLOSE_SHARE);
    found.into_iter().take_while(|item| item.0 >= least).take(MAX_CLOSE).collect()
}

fn small(word: &str) -> bool {
    SMALL_WORDS.split(' ').any(|small| small == word)
}

const ENDINGS: [&str; 6] = ["ing", "es", "ed", "s", "e", ""];

/// A word without its ending, so "repairs" and "repaired" are the same.
fn stem(word: String) -> String {
    let fits = |end: &&&str| word.ends_with(**end) && word.len() >= end.len() + if **end == "s" { 3 } else { 4 };
    let end = ENDINGS.iter().find(fits).map_or(0, |end| end.len());
    word[..word.len() - end].to_owned()
}

/// Whether an indexed word is the stem with some ending. `None` ends the scan.
fn same(stem: &str, word: &str) -> Option<bool> {
    let end = word.strip_prefix(stem)?;
    // "Car" may become "cars" and never "care".
    Some(end.is_empty() || end == "s" || stem.len() > 3 && ENDINGS.contains(&end))
}

/// Files that contain the words, then files about the same thing with the closest first.
#[derive(Debug, PartialEq)]
pub(crate) struct Matches {
    pub files: Arc<Vec<PathBuf>>,
    pub close: usize,
}

impl ContentIndex {
    /// Files that contain every phrase, or `None` while content search is off.
    pub async fn find(self: Arc<Self>, phrases: Vec<String>) -> Option<Matches> {
        struct Cancel(Arc<AtomicBool>);
        impl Drop for Cancel {
            fn drop(&mut self) { self.0.store(true, Ordering::Release); }
        }
        // A newer search drops this one, and that stops the thread too.
        let guard = Cancel(Arc::default());
        let cancel = guard.0.clone();
        tokio::task::spawn_blocking(move || {
            // `None` marks a file with the words themselves.
            let mut found: Option<HashMap<PathBuf, Option<f32>>> = None;
            for phrase in phrases {
                let mut next: HashMap<_, _> = self.close(&phrase, &cancel).into_iter().map(|(path, value)| (path, Some(value))).collect();
                next.extend(self.search(&phrase, &cancel)?.into_iter().map(|path| (path, None)));
                found = Some(match found {
                    None => next,
                    Some(before) => before.into_iter().filter_map(|(path, one)| {
                        let two = next.get(&path)?;
                        let value = match (one, *two) { (Some(one), Some(two)) => Some(one.min(two)), (one, two) => one.or(two) };
                        Some((path, value))
                    }).collect(),
                });
            }
            let (mut close, exact): (Vec<_>, Vec<_>) = found?.into_iter().partition(|(_, value)| value.is_some());
            close.sort_unstable_by(|left, right| right.1.unwrap_or_default().total_cmp(&left.1.unwrap_or_default()).then_with(|| left.0.cmp(&right.0)));
            Some(Matches { close: close.len(), files: Arc::new(exact.into_iter().chain(close).map(|(path, _)| path).collect()) })
        }).await.ok().flatten()
    }
}

/// What a search asks to find inside files.
pub(crate) fn phrases(query: &str) -> Vec<String> {
    tokenize(query).0.iter().filter_map(|token| token.filter())
        .filter(|(operator, argument)| *operator == Operator::Content && !argument.trim().is_empty())
        .map(|(_, argument)| argument.to_owned()).collect()
}

/// The matching line of each file, for as many files as two seconds allow.
pub(crate) async fn excerpts(paths: Vec<(PathBuf, Option<PathBuf>)>, phrase: String, close: bool) -> Vec<(usize, PathBuf, String)> {
    tokio::task::spawn_blocking(move || {
        let started = std::time::Instant::now();
        let mut reader = WindowsText::new(Duration::from_secs(1));
        paths.into_iter().enumerate().take_while(|_| started.elapsed() < Duration::from_secs(2))
            .filter_map(|(index, (path, archive))| excerpt((&path, archive.as_deref()), &phrase, close, &mut reader).map(|text| (index, path, text))).collect()
    }).await.unwrap_or_default()
}

pub(crate) fn wire(ui: &SearchBar, index: Option<Arc<ContentIndex>>) {
    let Some(index) = index else { return };
    show(ui, &index);
    let weak = ui.as_weak();
    ui.on_content_action(move |command, row| {
        let (weak, index) = (weak.clone(), index.clone());
        // The folder window must not open inside this click.
        slint::Timer::single_shot(Duration::ZERO, move || {
            let Some(ui) = weak.upgrade() else { return };
            if command == 0 {
                folder_setup::pick(&ui, "Choose a folder to look inside", true, move |ui, result| match result {
                    Ok(Some(folder)) => {
                        let mut next = index.settings();
                        next.folders.push(folder);
                        next.enabled = true;
                        ui.set_filter_error(index.change(next).err().unwrap_or_default().into());
                        show(ui, &index);
                        ui.invoke_refresh_search();
                    }
                    Ok(None) => {}
                    Err(error) => ui.set_filter_error(format!("Could not open the folder picker: {error}").into()),
                });
                return;
            }
            let mut next = index.settings();
            match command {
                1 if (row as usize) < next.folders.len() => {
                    next.folders.remove(row as usize);
                    next.enabled = !next.folders.is_empty();
                }
                2 => next.related = !next.related,
                3 => next = Settings::default(),
                #[cfg(feature = "desktop-acceptance")]
                9 => {
                    next.folders.extend(std::env::var_os("VELOCITY_CONTENT_FOLDER").map(PathBuf::from));
                    next.enabled = true;
                }
                _ => return,
            }
            ui.set_filter_error(index.change(next).err().unwrap_or_default().into());
            show(&ui, &index);
            ui.invoke_refresh_search();
        });
    });
}

/// Show the current state and return a number that changes with the contents.
pub(crate) fn show(ui: &SearchBar, index: &ContentIndex) -> u64 {
    let (settings, status) = (index.settings(), index.status());
    if ui.get_content_enabled() != settings.enabled { ui.set_content_enabled(settings.enabled); }
    if ui.get_content_related() != settings.related { ui.set_content_related(settings.related); }
    let folders: Vec<slint::SharedString> = settings.folders.iter().map(|folder| folder.to_string_lossy().into_owned().into()).collect();
    if !ui.get_content_folders().iter().eq(folders.iter().cloned()) { ui.set_content_folders(ModelRc::new(VecModel::from(folders))); }
    let mut text = format!("{} files ready · {}", status.files, crate::format_bytes(status.memory as u64));
    if status.full {
        text.push_str(" · The index is full. Remove a folder to add more files.");
    } else if status.waiting > 0 {
        text.push_str(&format!(" · Reading {} more", status.waiting));
    } else if !status.ready {
        text.push_str(" · Starting");
    }
    if status.unreadable > 0 { text.push_str(&format!(" · {} could not be read", status.unreadable)); }
    if ui.get_content_status() != text.as_str() { ui.set_content_status(text.into()); }
    index.changes.load(Ordering::Relaxed)
}

impl Drop for ContentIndex {
    fn drop(&mut self) { self.stop(); }
}

fn identity(part: &Segment) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hash = std::hash::DefaultHasher::new();
    for doc in &part.docs { (&doc.path, doc.modified, doc.size).hash(&mut hash); }
    hash.finish()
}

fn matching(part: &Segment, wanted: &[String]) -> Vec<u32> {
    let mut found: Option<Found> = None;
    for (index, word) in wanted.iter().enumerate() {
        let last = index + 1 == wanted.len();
        // The last word may still be half typed.
        let mut next = if last && word.chars().count() >= if index == 0 { 3 } else { 1 } {
            part.find(word, |text| text.starts_with(word.as_str()).then_some(true))
        } else {
            part.find(word, |text| (text == word).then_some(true))
        };
        found = Some(match found {
            None => next,
            Some(before) => before.into_iter().filter_map(|(doc, places)| {
                let after = next.remove(&doc)?;
                let after: HashSet<_> = after.into_iter().collect();
                let places: Vec<_> = places.into_iter().map(|place| place + 1).filter(|place| after.contains(place)).collect();
                (!places.is_empty()).then_some((doc, places))
            }).collect(),
        });
        if found.as_ref().is_some_and(HashMap::is_empty) { return Vec::new(); }
    }
    let mut found: Vec<_> = found.unwrap_or_default().into_keys().collect();
    found.sort_unstable();
    found
}

/// Files read by Windows take a moment, so the ones just shown are kept while someone types.
static SHOWN: Mutex<Vec<(PathBuf, fs::Metadata, Arc<str>)>> = Mutex::new(Vec::new());
const MAX_SHOWN: usize = 8 * 1024 * 1024;

fn shown((path, archive): (&Path, Option<&Path>), reader: &mut WindowsText) -> Option<Arc<str>> {
    if archive.is_none() && !extract::slow(path) {
        return extract::text(path, reader).ok().map(Arc::from);
    }
    let now = fs::symlink_metadata(archive.unwrap_or(path)).ok()?;
    let mut kept = SHOWN.lock().unwrap();
    kept.retain(|(name, then, _)| name != path || (then.len(), then.modified().ok()) == (now.len(), now.modified().ok()));
    if let Some((.., text)) = kept.iter().find(|item| item.0 == path) { return Some(text.clone()); }
    drop(kept);
    let text: Arc<str> = match archive {
        None => extract::text(path, reader).ok()?.into(),
        Some(archive) => {
            let switches = Switches { until: Some(std::time::Instant::now() + Duration::from_secs(2)), ..Switches::default() };
            let taken = inside::take(archive, path, &switches, MAX_SHOWN_MEMBER).ok()?;
            extract::text(&taken.path, reader).ok()?.into()
        }
    };
    let mut kept = SHOWN.lock().unwrap();
    kept.push((path.to_owned(), now, text.clone()));
    while kept.iter().map(|item| item.2.len()).sum::<usize>() > MAX_SHOWN { kept.remove(0); }
    Some(text)
}

/// The first line that holds the phrase, read from the file as it is now. With `close`,
/// a file without the phrase shows the line that is nearest in meaning.
pub(crate) fn excerpt((path, archive): (&Path, Option<&Path>), text: &str, close: bool, reader: &mut WindowsText) -> Option<String> {
    let wanted: Vec<_> = words(text).collect();
    let body = shown((path, archive), reader)?;
    let exact = body.lines().enumerate().find(|(_, line)| {
        let line: Vec<_> = words(line).collect();
        line.windows(wanted.len().max(1)).any(|window| window.iter().zip(&wanted).enumerate().all(|(index, (left, right))| {
            left == right || index + 1 == wanted.len() && left.starts_with(right.as_str())
        }))
    });
    let (similar, (number, line)) = match exact {
        Some(line) => (false, line),
        None if close => {
            let about = meaning::of(text);
            let mut stems: Vec<_> = wanted.iter().filter(|word| !small(word)).cloned().map(stem).collect();
            stems.dedup();
            let near = |line: &str| {
                let have: Vec<_> = words(line).collect();
                let count = stems.iter().filter(|stem| have.iter().any(|word| same(stem, word) == Some(true))).count();
                let about = about.as_ref().zip(meaning::of(line)).map_or(0., |(about, line)| meaning::closeness(about, &line));
                about + SAME_WORDS * count as f32 / stems.len().max(1) as f32
            };
            (true, body.lines().enumerate().take(2000).filter(|(_, line)| !line.trim().is_empty())
                .max_by(|left, right| near(left.1).total_cmp(&near(right.1)))?)
        }
        None => return None,
    };
    let place = extract::place(path, &body, number);
    let label = match (similar, place) {
        (true, Some(place)) => format!("Similar, {place} · "),
        (true, None) => "Similar · ".into(),
        (false, Some(place)) => place[..1].to_uppercase() + &place[1..] + " · ",
        (false, None) => String::new(),
    };
    let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
    let line = line.trim_start_matches(['-', '*', '#', '>', ' ']);
    let lower = line.to_lowercase();
    let at = wanted.first().and_then(|word| lower.find(word.as_str())).map_or(0, |at| lower[..at].chars().count());
    let from = at.saturating_sub(24);
    let piece: String = line.chars().skip(from).take(96).filter(|ch| !ch.is_control() && !matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')).collect();
    Some(format!("{label}{}{piece}", if from > 0 { "…" } else { "" }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use velocity_core::IndexProvider;

    fn part(texts: &[&str]) -> Arc<Segment> {
        let mut builder = Builder::default();
        for (index, text) in texts.iter().enumerate() { builder.add(format!("C:/{index}.txt").into(), 1, 1, text); }
        Arc::new(builder.finish())
    }

    fn find(part: &Segment, text: &str) -> Vec<u32> {
        matching(part, &words(text).collect::<Vec<_>>())
    }

    #[test]
    fn finds_words_phrases_and_half_typed_words() {
        let part = part(&["The payment terms are net 30.", "Terms of payment", "Überweisung für März", "prepayment"]);
        assert_eq!(find(&part, "payment"), [0, 1]);
        assert_eq!(find(&part, "Payment Terms"), [0]);
        assert_eq!(find(&part, "payment te"), [0]);
        assert_eq!(find(&part, "paym"), [0, 1]);
        assert_eq!(find(&part, "märz"), [2]);
        assert!(find(&part, "pay te").is_empty());
        assert!(find(&part, "").is_empty());
    }

    #[test]
    fn merging_and_saving_keep_the_same_answers() {
        let (first, second) = (part(&["alpha beta", "beta gamma", "gone beta"]), part(&["beta beta alpha", "delta"]));
        first.docs[2].dead.store(true, Ordering::Relaxed);
        let merged = Segment::merge(&[first.clone(), second.clone()]);
        assert_eq!(merged.docs.len(), 4);
        for text in ["beta", "alpha beta", "beta gamma", "delta", "gone", "beta beta"] {
            assert_eq!(find(&merged, text).len(), find(&first, text).len() + find(&second, text).len(), "{text}");
        }
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.part");
        merged.save(&path).unwrap();
        let loaded = Segment::load(&path).unwrap();
        assert_eq!(find(&loaded, "alpha beta"), find(&merged, "alpha beta"));
        let mut bytes = fs::read(&path).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        fs::write(&path, bytes).unwrap();
        assert!(Segment::load(&path).is_none(), "damaged files are ignored");
    }

    #[tokio::test]
    async fn follows_changes_and_deletes_everything_when_turned_off() {
        let files = tempfile::tempdir().unwrap();
        let store = tempfile::tempdir().unwrap();
        let (chosen, other) = (files.path().join("chosen"), files.path().join("other"));
        fs::create_dir_all(&chosen).unwrap();
        fs::create_dir_all(&other).unwrap();
        fs::write(chosen.join("a.txt"), "quarterly invoice").unwrap();
        fs::write(chosen.join("b.md"), "holiday plans").unwrap();
        fs::write(chosen.join("c.exe"), "invoice").unwrap();
        fs::write(other.join("d.txt"), "invoice").unwrap();
        let provider = Arc::new(FolderProvider::new(vec![files.path().to_owned()], &[]).unwrap());
        provider.initialize().await.unwrap();
        let (settings, folder) = (store.path().join("content.toml"), store.path().join("content"));
        let index = ContentIndex::open(provider.clone(), Some(settings.clone()), Some(folder.clone()), None);
        let never = AtomicBool::new(false);
        assert!(index.search("invoice", &never).is_none(), "off by default");
        assert!(!folder.exists());
        index.change(Settings { enabled: true, related: false, folders: vec![chosen.clone()] }).unwrap();
        let settle = |check: &dyn Fn() -> bool| {
            let started = std::time::Instant::now();
            while !check() {
                assert!(started.elapsed() < Duration::from_secs(20), "{:?}", index.status());
                index.wake();
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        let hits = |text: &str| index.search(text, &never).unwrap();
        settle(&|| hits("invoice") == [chosen.join("a.txt")]);
        // The count follows just after the words.
        settle(&|| index.status().files == 2);
        fs::write(chosen.join("a.txt"), "a shopping list with more words").unwrap();
        fs::write(chosen.join("e.txt"), "new invoice").unwrap();
        fs::remove_file(chosen.join("b.md")).unwrap();
        provider.reindex().await.unwrap();
        settle(&|| hits("invoice") == [chosen.join("e.txt")] && hits("shopping") == [chosen.join("a.txt")] && hits("holiday").is_empty());
        // A second start reads the saved index.
        let again = ContentIndex::open(provider.clone(), Some(settings), Some(folder.clone()), None);
        let started = std::time::Instant::now();
        while again.search("invoice", &never).unwrap().is_empty() {
            assert!(started.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(20));
        }
        again.stop();
        assert!(folder.exists());
        // Finding by meaning adds to the same index and can be removed on its own.
        let stored = || fs::read_dir(&folder).unwrap().flatten().filter(|file| file.path().extension().is_some_and(|extension| extension == "meaning")).count();
        assert!(index.close("bill to pay", &never).is_empty() && stored() == 0, "off by default");
        fs::write(chosen.join("f.txt"), "The automobile was fixed by the mechanic.").unwrap();
        provider.reindex().await.unwrap();
        settle(&|| hits("automobile").len() == 1);
        index.change(Settings { related: true, ..index.settings() }).unwrap();
        settle(&|| index.close("car repair", &never).contains_key(&chosen.join("f.txt")));
        settle(&|| stored() > 0);
        assert_eq!(hits("shopping"), [chosen.join("a.txt")], "words stay searchable");
        let found = index.clone().find(vec!["automobile".into()]).await.unwrap();
        assert_eq!(found.files[0], chosen.join("f.txt"));
        assert_eq!(found.close, found.files.len() - 1, "a file with the word is never only similar");
        let found = index.clone().find(vec!["car repair".into()]).await.unwrap();
        assert_eq!((found.close, &found.files[0]), (found.files.len(), &chosen.join("f.txt")));
        index.change(Settings { related: false, ..index.settings() }).unwrap();
        assert!(stored() == 0 && index.close("car repair", &never).is_empty());
        assert_eq!(hits("shopping"), [chosen.join("a.txt")]);
        index.change(Settings { related: true, ..index.settings() }).unwrap();
        settle(&|| stored() > 0);
        // Off and on again before the reader looks: what was forgotten is read again.
        for _ in 0..12 {
            index.change(Settings { related: false, ..index.settings() }).unwrap();
            index.change(Settings { related: true, ..index.settings() }).unwrap();
            settle(&|| stored() > 0);
        }
        index.change(Settings { enabled: false, ..index.settings() }).unwrap();
        assert!(!folder.exists(), "turning it off removes the stored words");
        assert!(index.search("invoice", &never).is_none());
        std::thread::sleep(Duration::from_millis(100));
        assert!(!folder.exists());
    }

    #[tokio::test]
    async fn finds_words_in_documents_that_are_in_archives() {
        let files = tempfile::tempdir().unwrap();
        let archive = files.path().join("papers.zip");
        let pack = |files: &[(&str, &str)]| {
            let mut out = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
            for (name, text) in files {
                out.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
                std::io::Write::write_all(&mut out, text.as_bytes()).unwrap();
            }
            out.finish().unwrap();
        };
        pack(&[("2024/invoice.txt", "first line\nThe payment terms are net 30"), ("plan.md", "holiday plans"), ("app.exe", "payment")]);
        fs::write(files.path().join("a.txt"), "payment").unwrap();
        let provider = Arc::new(FolderProvider::new(vec![files.path().to_owned()], &[]).unwrap());
        provider.initialize().await.unwrap();
        let archives = ArchiveIndex::open(provider.clone(), None, None);
        let index = ContentIndex::open(provider.clone(), None, None, Some(archives.clone()));
        let folders = vec![files.path().to_owned()];
        index.change(Settings { enabled: true, related: false, folders: folders.clone() }).unwrap();
        let never = AtomicBool::new(false);
        let settle = |what: &str, check: &dyn Fn() -> bool| {
            let started = std::time::Instant::now();
            while !check() {
                assert!(started.elapsed() < Duration::from_secs(30), "{what}: {:?} {:?}", index.status(), archives.status());
                index.wake();
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        let hits = |text: &str| { let mut found = index.search(text, &never).unwrap(); found.sort(); found };
        settle("the plain file only", &|| hits("payment") == [files.path().join("a.txt")] && index.status().files == 1);
        archives.change(inside::Settings { enabled: true, folders }).unwrap();
        let invoice = archive.join("2024").join("invoice.txt");
        settle("the document in the archive", &|| hits("payment terms") == [invoice.clone()] && hits("holiday") == [archive.join("plan.md")]);
        assert_eq!(hits("payment").len(), 2, "programs are not read");
        let mut reader = WindowsText::new(Duration::ZERO);
        assert_eq!(excerpt((&invoice, Some(&archive)), "payment terms", false, &mut reader).unwrap(), "Line 2 · The payment terms are net 30");
        // Meanings are added to documents in archives too.
        index.change(Settings { related: true, ..index.settings() }).unwrap();
        settle("the meaning", &|| index.close("bill to pay", &never).contains_key(&invoice));
        assert_eq!(hits("payment terms"), [invoice.clone()]);
        archives.change(inside::Settings { enabled: false, ..archives.settings() }).unwrap();
        settle("nothing from archives any more", &|| hits("payment") == [files.path().join("a.txt")] && hits("holiday").is_empty());
        archives.stop();
        index.stop();
    }

    #[test]
    fn shows_the_line_that_matched() {
        let folder = tempfile::tempdir().unwrap();
        let mut reader = WindowsText::new(Duration::ZERO);
        let path = folder.path().join("a.txt");
        fs::write(&path, "one\ntwo\nThe Payment terms are net 30").unwrap();
        assert_eq!(excerpt((&path, None), "payment ter", false, &mut reader).unwrap(), "Line 3 · The Payment terms are net 30");
        assert!(excerpt((&path, None), "missing", false, &mut reader).is_none());
        assert_eq!(excerpt((&path, None), "invoice due", true, &mut reader).unwrap(), "Similar, line 3 · The Payment terms are net 30");
    }

    #[test]
    fn word_endings_do_not_matter() {
        let same = |left: &str, right: &str| same(&stem(left.into()), right) == Some(true);
        for (left, right) in [("car", "cars"), ("cars", "car"), ("invoices", "invoice"), ("repaired", "repairs"), ("lease", "leasing"), ("übersetzungen", "übersetzungen")] {
            assert!(same(left, right), "{left} {right}");
        }
        for (left, right) in [("car", "care"), ("car", "career"), ("care", "car"), ("new", "newton"), ("rent", "rental")] {
            assert!(!same(left, right), "{left} {right}");
        }
    }

    #[test]
    fn all_the_words_in_any_order_are_enough() {
        let mut builder = Builder::default();
        builder.meanings = Some(Meanings::default());
        for (index, text) in ["Договор подписан. Аренда до июня.", "Zyxo: Qwrtl arrives Monday", "Bees visit the orchard"].iter().enumerate() {
            builder.add(format!("C:/{index}.txt").into(), 1, 1, text);
        }
        let parts = [Arc::new(builder.finish())];
        let found = |text: &str| rank(&parts, text, &AtomicBool::new(false)).into_iter().map(|item| item.2).collect::<Vec<_>>();
        assert_eq!(found("аренда договор"), [0], "words the table does not know");
        assert_eq!(found("the qwrtl of zyxo"), [1]);
        assert_eq!(found("buzzing bees in orchards"), [2], "other endings");
        assert!(found("the of and").is_empty() && found("").is_empty());
        parts[0].docs[1].dead.store(true, Ordering::Relaxed);
        assert!(found("qwrtl zyxo").is_empty());
    }

    /// How requests do on the whole ranking: first, in the first three, shown, and others shown.
    fn judge(pairs: &[(&str, &str)], others: &[&str]) -> [usize; 4] {
        let mut builder = Builder::default();
        builder.meanings = Some(Meanings::default());
        for (index, text) in pairs.iter().map(|pair| pair.1).chain(others.iter().copied()).enumerate() { builder.add(format!("C:/{index}").into(), 1, 1, text); }
        let parts = [Arc::new(builder.finish())];
        let mut result = [0; 4];
        for (index, (request, _)) in pairs.iter().enumerate() {
            let found = rank(&parts, request, &AtomicBool::new(false));
            let place = found.iter().position(|item| item.2 == index);
            for (result, hit) in result.iter_mut().zip([place == Some(0), place.is_some_and(|place| place < 3), place.is_some()]) { *result += usize::from(hit); }
            result[3] += found.len() - usize::from(place.is_some());
        }
        result
    }

    /// Thirty requests that mix names with loose descriptions, and forty in other words,
    /// among a hundred other texts.
    #[test]
    fn finds_what_people_half_remember() {
        let mixed = include_str!("content_index/mixed_pairs.txt").replace("\r\n", "\n");
        let reworded = include_str!("content_index/meaning_pairs.txt").replace("\r\n", "\n");
        let pairs = |text: &'static str| text.lines().map(|line| line.split_once('|').unwrap()).collect::<Vec<_>>();
        let mixed: Vec<&'static str> = Box::leak(mixed.into_boxed_str()).split("\n\n").collect();
        let reworded: Vec<&'static str> = Box::leak(reworded.into_boxed_str()).split("\n\n").collect();
        let others: Vec<_> = mixed[2].lines().chain(reworded[1].lines()).collect();
        let result = [pairs(mixed[0]), pairs(mixed[1]), pairs(reworded[0])].map(|pairs| judge(&pairs, &others));
        println!("first, first three, shown, others shown: {result:?}");
        assert!(result[0][2] + result[1][2] >= 27 && result[2][2] >= 30, "{result:?}");
    }

    fn pdf(pages: &[&str]) -> Vec<u8> {
        let kids: String = (0..pages.len()).map(|page| format!("{} 0 R ", 4 + page * 2)).collect();
        let mut objects = vec!["<</Type/Catalog/Pages 2 0 R>>".to_owned(), format!("<</Type/Pages/Count {}/Kids[{kids}]>>", pages.len()),
            "<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>".to_owned()];
        for (page, text) in pages.iter().enumerate() {
            objects.push(format!("<</Type/Page/Parent 2 0 R/MediaBox[0 0 612 792]/Resources<</Font<</F 3 0 R>>>>/Contents {} 0 R>>", 5 + page * 2));
            let draw = if text.is_empty() { String::new() } else { format!("BT /F 12 Tf 72 700 Td ({text}) Tj ET") };
            objects.push(format!("<</Length {}>>stream\n{draw}\nendstream", draw.len()));
        }
        let mut file = String::from("%PDF-1.4\n");
        let mut table = format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
        for (index, object) in objects.iter().enumerate() {
            table.push_str(&format!("{:010} 00000 n \n", file.len()));
            file.push_str(&format!("{} 0 obj{object}endobj\n", index + 1));
        }
        let start = file.len();
        format!("{file}{table}trailer<</Size {}/Root 1 0 R>>\nstartxref\n{start}\n%%EOF", objects.len() + 1).into_bytes()
    }

    /// cargo build -p velocity-ui, then cargo test -p velocity-ui reads_pdfs -- --ignored
    #[test]
    #[ignore = "needs a built app"]
    fn reads_pdfs_and_survives_damaged_ones() {
        let folder = tempfile::tempdir().unwrap();
        let at = |name: &str| folder.path().join(name);
        fs::write(at("a.pdf"), pdf(&["Minutes of the meeting.", "", "Everyone was on time. The payment terms are net 30."])).unwrap();
        fs::write(at("b.pdf"), b"%PDF-1.7\nnot really").unwrap();
        fs::write(at("c.pdf"), b"").unwrap();
        fs::write(at("Größe 東京.PDF"), pdf(&["Second file"])).unwrap();
        let mut reader = WindowsText::new(Duration::from_secs(5));
        assert!(extract::text(&at("b.pdf"), &mut reader).is_err());
        assert!(extract::text(&at("c.pdf"), &mut reader).is_err());
        assert!(extract::text(&at("missing.pdf"), &mut reader).is_err());
        let text = extract::text(&at("a.pdf"), &mut reader).unwrap();
        assert!(text.contains("Minutes of the meeting.") && text.matches('\x0c').count() == 2, "{text:?}");
        assert_eq!(extract::text(&at("Größe 東京.PDF"), &mut reader).unwrap().trim(), "Second file");
        assert_eq!(excerpt((&at("a.pdf"), None), "payment terms", false, &mut reader).unwrap(), "Page 3 · The payment terms are net 30.");
        assert_eq!(excerpt((&at("a.pdf"), None), "pay the bill", true, &mut reader).unwrap(), "Similar, page 3 · The payment terms are net 30.");
        // Word often saved RTF with a .doc name. Accents arrive intact.
        fs::write(at("d.doc"), br"{\rtf1\ansi\ansicpg1252{\fonttbl{\f0 Arial;}}\f0 Gr\'f6\'dfe\par The payment terms are net 30.\par}").unwrap();
        assert_eq!(extract::text(&at("d.doc"), &mut reader).unwrap(), "Größe\nThe payment terms are net 30.\n\n");
        assert_eq!(excerpt((&at("d.doc"), None), "payment terms", false, &mut reader).unwrap(), "The payment terms are net 30.");
        for (name, body) in [("e.ppt", &b"PK\x03\x04 not old"[..]), ("f.xls", b""), ("g.doc", b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1 damaged")] {
            fs::write(at(name), body).unwrap();
            assert!(extract::text(&at(name), &mut reader).is_err(), "{name}");
        }
        // A changed file is read again.
        fs::write(at("a.pdf"), pdf(&["Payment terms are now net 60 days."])).unwrap();
        assert_eq!(excerpt((&at("a.pdf"), None), "payment terms", false, &mut reader).unwrap(), "Page 1 · Payment terms are now net 60 days.");
    }

    /// Prints where `VELOCITY_TEXT_PHRASE` is in each file of the folder `VELOCITY_TEXT_TRIAL`.
    #[test]
    #[ignore = "needs a built app and a folder of documents"]
    fn reads_a_folder() {
        let Some(folder) = std::env::var_os("VELOCITY_TEXT_TRIAL") else { return };
        let phrase = std::env::var("VELOCITY_TEXT_PHRASE").unwrap_or_default();
        let mut reader = WindowsText::new(READ_LIMIT);
        for file in fs::read_dir(folder).unwrap().flatten() {
            let started = std::time::Instant::now();
            let letters = extract::text(&file.path(), &mut reader).map(|text| text.chars().count());
            println!("{:<16} {:>6.1} ms {letters:?} {:?}", file.file_name().to_string_lossy(), started.elapsed().as_secs_f64() * 1e3, excerpt((&file.path(), None), &phrase, false, &mut reader));
        }
    }

    /// cargo test --release -p velocity-ui measure_content -- --ignored --nocapture
    #[tokio::test]
    #[ignore = "measures 5,000 generated documents"]
    async fn measure_content_search() {
        use windows_sys::Win32::System::{ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS}, Threading::{GetCurrentProcess, GetProcessTimes}};
        let used = || unsafe {
            let (mut created, mut exited, mut kernel, mut user) = std::mem::zeroed();
            GetProcessTimes(GetCurrentProcess(), &mut created, &mut exited, &mut kernel, &mut user);
            let seconds = |time: windows_sys::Win32::Foundation::FILETIME| f64::from(time.dwLowDateTime) / 1e7 + f64::from(time.dwHighDateTime) * 429.4967296;
            let mut memory: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
            K32GetProcessMemoryInfo(GetCurrentProcess(), &mut memory, size_of::<PROCESS_MEMORY_COUNTERS>() as u32);
            (seconds(kernel) + seconds(user), memory.PagefileUsage as f64 / 1048576., memory.PeakPagefileUsage as f64 / 1048576.)
        };
        let files = tempfile::tempdir().unwrap();
        let store = tempfile::tempdir().unwrap();
        let mut seed = 7u64;
        let mut next = || { seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17; seed };
        let mut bytes = 0;
        for number in 0..5_000 {
            let folder = files.path().join(format!("{:03}", number / 200));
            if number % 200 == 0 { fs::create_dir(&folder).unwrap(); }
            let mut text = String::new();
            for word in 0..300 {
                // A few words are common and most are rare, as in real writing.
                let share = (next() % 1_000_000) as f64 / 1e6;
                text.push_str(meaning::sample(20_000f64.powf(share) as usize));
                text.push_str(if word % 12 == 11 { ".\n" } else { " " });
            }
            if number % 400 == 0 { text.push_str("the signed payment terms\n"); }
            if number % 500 == 0 { text.push_str("the automobile was fixed by the mechanic\n"); }
            bytes += text.len();
            fs::write(folder.join(format!("{number}.txt")), text).unwrap();
        }
        let provider = Arc::new(FolderProvider::new(vec![files.path().to_owned()], &[]).unwrap());
        provider.initialize().await.unwrap();
        let before = used();
        let started = std::time::Instant::now();
        let index = ContentIndex::open(provider, Some(store.path().join("content.toml")), Some(store.path().join("content")), None);
        index.change(Settings { enabled: true, related: false, folders: vec![files.path().to_owned()] }).unwrap();
        while !index.status().ready { std::thread::sleep(Duration::from_millis(20)); }
        let after = used();
        let disk: u64 = fs::read_dir(store.path().join("content")).unwrap().flatten().map(|file| file.metadata().unwrap().len()).sum();
        println!("built files={} source_mb={:.1} wall_s={:.1} cpu_s={:.1} index_mb={:.1} disk_mb={:.1} private_mb={:.1}->{:.1} peak_mb={:.1}",
            index.status().files, bytes as f64 / 1048576., started.elapsed().as_secs_f64(), after.0 - before.0,
            index.status().memory as f64 / 1048576., disk as f64 / 1048576., before.1, after.1, after.2);
        let never = AtomicBool::new(false);
        for related in [false, true] {
            if related {
                let (before, started) = (used(), std::time::Instant::now());
                index.change(Settings { related, ..index.settings() }).unwrap();
                while !index.parts.read().unwrap().iter().all(|part| part.meanings().is_some()) || index.status().waiting > 0 { std::thread::sleep(Duration::from_millis(20)); }
                let disk: u64 = fs::read_dir(store.path().join("content")).unwrap().flatten().filter(|file| file.path().extension().is_some_and(|extension| extension == "meaning")).map(|file| file.metadata().unwrap().len()).sum();
                println!("meaning added wall_s={:.1} cpu_s={:.1} index_mb={:.1} meaning_disk_mb={:.1} private_mb={:.1}->{:.1}", started.elapsed().as_secs_f64(), used().0 - before.0,
                    index.memory() as f64 / 1048576., disk as f64 / 1048576., before.1, used().1);
            }
            for text in ["invoice", "payment terms", "car repair", "how much did we pay the supplier in march", "missingword"] {
                let cpu = used().0;
                let mut times: Vec<_> = (0..200).map(|_| {
                    let started = std::time::Instant::now();
                    std::hint::black_box((index.search(text, &never), index.close(text, &never)));
                    started.elapsed().as_secs_f64() * 1000.
                }).collect();
                let first = times[0];
                times.sort_unstable_by(f64::total_cmp);
                println!("meaning={related} {text:?} hits={} close={} first_ms={first:.2} p50_ms={:.2} p95_ms={:.2} cpu_ms={:.2}",
                    index.search(text, &never).unwrap().len(), index.close(text, &never).len(), times[99], times[189], (used().0 - cpu) * 5.);
            }
        }
        index.change(Settings::default()).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        assert!(!store.path().join("content").exists() && index.search("invoice", &never).is_none());
        println!("turned off private_mb={:.1}", used().1);

    }
}
