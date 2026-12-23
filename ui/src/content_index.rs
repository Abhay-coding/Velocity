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

use crate::{folder_setup, SearchBar};

mod extract;
mod segment;

use segment::{words, Builder, Found, Segment};

/// Files in one part. A part is saved as soon as it is complete.
const PART_FILES: usize = 1000;
const PART_BYTES: usize = 8 * 1024 * 1024;
const MAX_PARTS: usize = 8;
/// The index stops growing here and says so.
const MAX_MEMORY: usize = 192 * 1024 * 1024;
const MAX_FOLDERS: usize = 20;
/// Changes are collected for this long between updates.
const PAUSE: Duration = Duration::from_secs(8);

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Settings {
    pub enabled: bool,
    /// Also find words with a related meaning.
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
    settings_path: Option<PathBuf>,
    folder: Option<PathBuf>,
    settings: Mutex<Settings>,
    parts: RwLock<Vec<Arc<Segment>>>,
    /// Files that could not be read, with the date and size they had then.
    unreadable: Mutex<HashMap<PathBuf, (u64, u64)>>,
    status: Mutex<Status>,
    /// A worker stops when this moves past the value it started with.
    run: AtomicU64,
    /// Goes up whenever the searchable contents change.
    changes: AtomicU64,
    /// Held while parts are saved or deleted, so neither can undo the other.
    storage: Mutex<()>,
    wake: (Mutex<bool>, Condvar),
}

impl ContentIndex {
    pub fn open(provider: Arc<FolderProvider>, settings_path: Option<PathBuf>, folder: Option<PathBuf>) -> Arc<Self> {
        let settings = settings_path.as_deref().and_then(|path| fs::read_to_string(path).ok())
            .and_then(|text| toml::from_str::<Settings>(&text).ok()).unwrap_or_default();
        let index = Arc::new(Self {
            provider, settings_path, folder,
            settings: Mutex::new(settings.clone()),
            parts: RwLock::default(), unreadable: Mutex::default(), status: Mutex::default(),
            run: AtomicU64::new(0), changes: AtomicU64::new(0), storage: Mutex::default(), wake: Default::default(),
        });
        if settings.enabled {
            index.start();
        } else if let Some(folder) = &index.folder {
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
            folder_setup::save(path, &next).map_err(|error| error.to_string())?;
        }
        let was = std::mem::replace(&mut *self.settings.lock().unwrap(), next.clone());
        if next.enabled {
            if !was.enabled { self.start(); } else { self.wake(); }
            return Ok(());
        }
        self.stop();
        let _storage = self.storage.lock().unwrap();
        self.parts.write().unwrap().clear();
        self.unreadable.lock().unwrap().clear();
        *self.status.lock().unwrap() = Status::default();
        match self.folder.as_deref().map(fs::remove_dir_all) {
            Some(Err(error)) if error.kind() != std::io::ErrorKind::NotFound => Err(format!("Could not delete the content index: {error}")),
            _ => Ok(()),
        }
    }

    pub fn stop(&self) {
        self.run.fetch_add(1, Ordering::AcqRel);
        self.wake();
    }

    fn wake(&self) {
        *self.wake.0.lock().unwrap() = true;
        self.wake.1.notify_all();
    }

    fn start(self: &Arc<Self>) {
        let run = self.run.fetch_add(1, Ordering::AcqRel) + 1;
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
                let state = (status.revision, status.metadata_revision, index.settings().folders);
                if status.searchable && !status.scanning && seen.as_ref() != Some(&state) {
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
        if !self.stopped(run) { *self.parts.write().unwrap() = parts; }
    }

    /// Read files that are new or changed and forget the ones that are gone.
    fn update(&self, run: u64) {
        let folders = self.settings().folders;
        let wanted: HashMap<_, _> = self.provider.files_in(&folders, &extract::extensions())
            .into_iter().filter(|(path, ..)| path.to_str().is_some())
            .map(|(path, modified, size)| (path, (modified, size))).collect();
        let mut known = HashSet::new();
        for part in self.parts.read().unwrap().iter().rev() {
            for (index, doc) in part.docs.iter().enumerate() {
                let current = wanted.get(&doc.path) == Some(&(doc.modified, doc.size));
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
        let mut builder = Builder::default();
        let mut left = waiting.len();
        self.report(left, false, false);
        for (path, (modified, size)) in waiting {
            if self.stopped(run) { return; }
            if self.memory() + builder.bytes > MAX_MEMORY {
                self.keep(builder, run);
                self.report(left, true, true);
                return;
            }
            match extract::text(&path) {
                Ok(text) => builder.add(path, modified, size, &text),
                Err(error) => {
                    tracing::debug!(%error, "Left a document out of the content index");
                    self.unreadable.lock().unwrap().insert(path, (modified, size));
                }
            }
            left -= 1;
            if builder.len() >= PART_FILES || builder.bytes >= PART_BYTES {
                self.keep(std::mem::take(&mut builder), run);
            }
            if left.is_multiple_of(100) { self.report(left, false, false); }
        }
        self.keep(builder, run);
        self.tidy(run);
        self.report(0, false, true);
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
            }
            for entry in fs::read_dir(folder)?.flatten() {
                if entry.file_name().to_str().is_some_and(|name| name.ends_with(".part") && !names.contains(name)) {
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
            paths.extend(matching(&part, &wanted, settings.related).into_iter().map(|doc| part.docs[doc as usize].path.clone()));
        }
        Some(paths)
    }
}

impl ContentIndex {
    /// Files that contain every phrase, or `None` while content search is off.
    pub async fn find(self: Arc<Self>, phrases: Vec<String>) -> Option<Arc<Vec<PathBuf>>> {
        struct Cancel(Arc<AtomicBool>);
        impl Drop for Cancel {
            fn drop(&mut self) { self.0.store(true, Ordering::Release); }
        }
        // A newer search drops this one, and that stops the thread too.
        let guard = Cancel(Arc::default());
        let cancel = guard.0.clone();
        tokio::task::spawn_blocking(move || {
            let mut found: Option<HashSet<PathBuf>> = None;
            for phrase in phrases {
                let next: HashSet<_> = self.search(&phrase, &cancel)?.into_iter().collect();
                found = Some(match found {
                    None => next,
                    Some(before) => before.intersection(&next).cloned().collect(),
                });
            }
            Some(Arc::new(found?.into_iter().collect()))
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
pub(crate) async fn excerpts(paths: Vec<PathBuf>, phrase: String) -> Vec<(usize, PathBuf, String)> {
    tokio::task::spawn_blocking(move || {
        let started = std::time::Instant::now();
        paths.into_iter().enumerate().take_while(|_| started.elapsed() < Duration::from_secs(2))
            .filter_map(|(index, path)| excerpt(&path, &phrase).map(|text| (index, path, text))).collect()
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
            let mut next = index.settings();
            match command {
                0 => match folder_setup::choose_titled(ui.window(), windows::core::w!("Choose a folder to look inside")) {
                    Ok(Some(folder)) => {
                        next.folders.push(folder);
                        next.enabled = true;
                    }
                    Ok(None) => return,
                    Err(error) => {
                        ui.set_filter_error(format!("Could not open the folder picker: {error}").into());
                        return;
                    }
                },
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

fn matching(part: &Segment, wanted: &[String], related: bool) -> Vec<u32> {
    let mut found: Option<Found> = None;
    for (index, word) in wanted.iter().enumerate() {
        let last = index + 1 == wanted.len();
        // The last word may still be half typed.
        let mut next = if last && word.chars().count() >= if index == 0 { 3 } else { 1 } {
            part.find(word, |text| text.starts_with(word.as_str()).then_some(true))
        } else {
            part.find(word, |text| (text == word).then_some(true))
        };
        if related {
            if let Some(concept) = crate::discovery::concept(word) {
                for (doc, places) in part.find("", |text| Some(crate::discovery::concept(text) == Some(concept))) {
                    next.entry(doc).or_default().extend(places);
                }
            }
        }
        found = Some(match found {
            None => next,
            Some(before) => before.into_iter().filter_map(|(doc, places)| {
                let after = next.remove(&doc)?;
                // Related words rarely keep the order, so then being in the same file is enough.
                if related { return Some((doc, after)); }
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

/// The first line that holds the phrase, read from the file as it is now.
pub(crate) fn excerpt(path: &Path, text: &str) -> Option<String> {
    let wanted: Vec<_> = words(text).collect();
    let body = extract::text(path).ok()?;
    let (number, line) = body.lines().enumerate().find(|(_, line)| {
        let line: Vec<_> = words(line).collect();
        line.windows(wanted.len().max(1)).any(|window| window.iter().zip(&wanted).enumerate().all(|(index, (left, right))| {
            left == right || index + 1 == wanted.len() && left.starts_with(right.as_str())
        }))
    })?;
    let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
    let line = line.trim_start_matches(['-', '*', '#', '>', ' ']);
    let lower = line.to_lowercase();
    let at = wanted.first().and_then(|word| lower.find(word.as_str())).map_or(0, |at| lower[..at].chars().count());
    let from = at.saturating_sub(24);
    let piece: String = line.chars().skip(from).take(96).filter(|ch| !ch.is_control() && !matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')).collect();
    Some(format!("Line {} · {}{piece}", number + 1, if from > 0 { "…" } else { "" }))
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

    fn find(part: &Segment, text: &str, related: bool) -> Vec<u32> {
        matching(part, &words(text).collect::<Vec<_>>(), related)
    }

    #[test]
    fn finds_words_phrases_and_half_typed_words() {
        let part = part(&["The payment terms are net 30.", "Terms of payment", "Überweisung für März", "prepayment"]);
        assert_eq!(find(&part, "payment", false), [0, 1]);
        assert_eq!(find(&part, "Payment Terms", false), [0]);
        assert_eq!(find(&part, "payment te", false), [0]);
        assert_eq!(find(&part, "paym", false), [0, 1]);
        assert_eq!(find(&part, "märz", false), [2]);
        assert!(find(&part, "pay te", false).is_empty());
        assert!(find(&part, "", false).is_empty());
    }

    #[test]
    fn related_words_are_only_used_when_allowed() {
        let part = part(&["Relocate the PostgreSQL cluster", "Picnic plans"]);
        assert!(find(&part, "database migration", false).is_empty());
        assert_eq!(find(&part, "database migration", true), [0]);
    }

    #[test]
    fn merging_and_saving_keep_the_same_answers() {
        let (first, second) = (part(&["alpha beta", "beta gamma", "gone beta"]), part(&["beta beta alpha", "delta"]));
        first.docs[2].dead.store(true, Ordering::Relaxed);
        let merged = Segment::merge(&[first.clone(), second.clone()]);
        assert_eq!(merged.docs.len(), 4);
        for text in ["beta", "alpha beta", "beta gamma", "delta", "gone", "beta beta"] {
            assert_eq!(find(&merged, text, false).len(), find(&first, text, false).len() + find(&second, text, false).len(), "{text}");
        }
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.part");
        merged.save(&path).unwrap();
        let loaded = Segment::load(&path).unwrap();
        assert_eq!(find(&loaded, "alpha beta", false), find(&merged, "alpha beta", false));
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
        let index = ContentIndex::open(provider.clone(), Some(settings.clone()), Some(folder.clone()));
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
        assert_eq!(index.status().files, 2);
        fs::write(chosen.join("a.txt"), "a shopping list with more words").unwrap();
        fs::write(chosen.join("e.txt"), "new invoice").unwrap();
        fs::remove_file(chosen.join("b.md")).unwrap();
        provider.reindex().await.unwrap();
        settle(&|| hits("invoice") == [chosen.join("e.txt")] && hits("shopping") == [chosen.join("a.txt")] && hits("holiday").is_empty());
        // A second start reads the saved index.
        let again = ContentIndex::open(provider.clone(), Some(settings), Some(folder.clone()));
        let started = std::time::Instant::now();
        while again.search("invoice", &never).unwrap().is_empty() {
            assert!(started.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(20));
        }
        again.stop();
        assert!(folder.exists());
        index.change(Settings { enabled: false, ..index.settings() }).unwrap();
        assert!(!folder.exists(), "turning it off removes the stored words");
        assert!(index.search("invoice", &never).is_none());
        std::thread::sleep(Duration::from_millis(100));
        assert!(!folder.exists());
    }

    #[test]
    fn shows_the_line_that_matched() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.txt");
        fs::write(&path, "one\ntwo\nThe Payment terms are net 30").unwrap();
        assert_eq!(excerpt(&path, "payment ter").unwrap(), "Line 3 · The Payment terms are net 30");
        assert!(excerpt(&path, "missing").is_none());
    }

    /// cargo test --release -p velocity-ui measure_content -- --ignored --nocapture
    #[tokio::test]
    #[ignore = "measures 20,000 generated documents"]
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
        for number in 0..20_000 {
            let folder = files.path().join(format!("{:03}", number / 200));
            if number % 200 == 0 { fs::create_dir(&folder).unwrap(); }
            let mut text = String::new();
            for word in 0..300 {
                // A few words are common and most are rare, as in real writing.
                let share = (next() % 1_000_000) as f64 / 1e6;
                text.push_str(&format!("w{}{}", (30_000f64.powf(share)) as u32, if word % 12 == 11 { ".\n" } else { " " }));
            }
            if number % 400 == 0 { text.push_str("the signed payment terms\n"); }
            if number % 500 == 0 { text.push_str("moving the postgres cluster\n"); }
            bytes += text.len();
            fs::write(folder.join(format!("{number}.txt")), text).unwrap();
        }
        let provider = Arc::new(FolderProvider::new(vec![files.path().to_owned()], &[]).unwrap());
        provider.initialize().await.unwrap();
        let before = used();
        let started = std::time::Instant::now();
        let index = ContentIndex::open(provider, Some(store.path().join("content.toml")), Some(store.path().join("content")));
        index.change(Settings { enabled: true, related: false, folders: vec![files.path().to_owned()] }).unwrap();
        while !index.status().ready { std::thread::sleep(Duration::from_millis(20)); }
        let after = used();
        let disk: u64 = fs::read_dir(store.path().join("content")).unwrap().flatten().map(|file| file.metadata().unwrap().len()).sum();
        println!("built files={} source_mb={:.1} wall_s={:.1} cpu_s={:.1} index_mb={:.1} disk_mb={:.1} private_mb={:.1}->{:.1} peak_mb={:.1}",
            index.status().files, bytes as f64 / 1048576., started.elapsed().as_secs_f64(), after.0 - before.0,
            index.status().memory as f64 / 1048576., disk as f64 / 1048576., before.1, after.1, after.2);
        let never = AtomicBool::new(false);
        for related in [false, true] {
            index.change(Settings { related, ..index.settings() }).unwrap();
            for text in ["w7", "w2500", "payment terms", "w3 w9 w40", "database migration", "missingword"] {
                let cpu = used().0;
                let mut times: Vec<_> = (0..200).map(|_| {
                    let started = std::time::Instant::now();
                    std::hint::black_box(index.search(text, &never));
                    started.elapsed().as_secs_f64() * 1000.
                }).collect();
                let first = times[0];
                times.sort_unstable_by(f64::total_cmp);
                println!("related={related} {text:?} hits={} first_ms={first:.2} p50_ms={:.2} p95_ms={:.2} cpu_ms={:.2}",
                    index.search(text, &never).unwrap().len(), times[99], times[189], (used().0 - cpu) * 5.);
            }
        }
        index.change(Settings::default()).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        assert!(!store.path().join("content").exists() && index.search("w7", &never).is_none());
        println!("turned off private_mb={:.1}", used().1);

        // Wording people might use for a document that says it differently.
        let pairs = [
            ("database migration", "Moving Postgres to the new cluster"), ("vendor costs", "Supplier expenses for March"),
            ("server outage", "Downtime on the main server"), ("staff orientation", "Onboarding for new staff"),
            ("password rotation", "Renew the credentials each quarter"), ("launch deadline", "The release is due on Friday"),
            ("holiday booking", "Vacation reservation for two"), ("car repair", "The automobile was fixed by the mechanic"),
            ("doctor visit", "Appointment with the physician"), ("house rent", "Monthly lease payment for the apartment"),
            ("job application", "Applying for the open position"), ("tax return", "Annual income filing"),
            ("salary increase", "The pay raise starts in May"), ("customer complaint", "The client was unhappy with the service"),
            ("flight ticket", "Boarding pass and airline itinerary"), ("insurance claim", "Compensation request after the storm"),
        ];
        let texts: Vec<_> = pairs.iter().map(|(_, text)| *text).collect();
        let part = part(&texts);
        for related in [false, true] {
            let found = pairs.iter().enumerate().filter(|(index, (query, _))| find(&part, query, related).contains(&(*index as u32))).count();
            let wrong: usize = pairs.iter().enumerate().map(|(index, (query, _))| find(&part, query, related).iter().filter(|doc| **doc != index as u32).count()).sum();
            println!("meaning related={related} found={found}/{} wrong={wrong}", pairs.len());
        }
    }
}
