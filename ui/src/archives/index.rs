//! The names of files inside archives, for the main search.
//!
//! It is off until someone turns it on and covers only the folders they choose. A quiet thread reads
//! new and changed archives and hands the names to the search engine. Nothing is unpacked for this,
//! no password is used, and the saved names are deleted when it is turned off.
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Condvar, Mutex,
    },
    time::{Duration, Instant},
};

use anyhow::Context;
use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use velocity_native::{FolderProvider, Inside, InsideFile, Listing};

use super::{browse, formats, unpack::{self, Switches}};
use crate::{folder_setup, plural, SearchBar};

/// The list stops growing here and says so. Half a million names take about half of it.
const MAX_MEMORY: usize = 64 * 1024 * 1024;
const MAX_FOLDERS: usize = 20;
/// Archives such as a large `.tar.gz` have to be read to the end. Slower ones are left out.
const READ_LIMIT: Duration = Duration::from_secs(60);
/// Names that wait before the search engine gets them.
const BATCH: usize = 50_000;
/// Changes are collected for this long between updates.
const PAUSE: Duration = Duration::from_secs(8);

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Settings {
    pub enabled: bool,
    pub folders: Vec<PathBuf>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Status {
    pub waiting: usize,
    pub unreadable: usize,
    pub full: bool,
    pub ready: bool,
}

/// Why an archive has no names here.
#[derive(Clone, Copy, PartialEq)]
enum Reason {
    Unreadable,
    /// A later part of a split archive. The first part stands for all of them.
    Part,
    Full,
}

/// The date and size that the main index has for a file.
type Seen = (u64, u64);

pub(crate) struct ArchiveIndex {
    provider: Arc<FolderProvider>,
    settings_path: Option<PathBuf>,
    /// Where the names are saved.
    store: Option<PathBuf>,
    settings: Mutex<Settings>,
    left_out: Mutex<HashMap<PathBuf, (Seen, Reason)>>,
    status: Mutex<Status>,
    /// The saved names are back, or there were none.
    loaded: AtomicBool,
    /// Stops the thread that is running, together with the archive it reads.
    halt: Mutex<Arc<AtomicBool>>,
    /// Held while names are published, saved or deleted, so neither can undo the other.
    storage: Mutex<()>,
    wake: (Mutex<bool>, Condvar),
}

impl ArchiveIndex {
    pub fn open(provider: Arc<FolderProvider>, settings_path: Option<PathBuf>, folder: Option<PathBuf>) -> Arc<Self> {
        let saved = folder_setup::index_settings::<Settings>(settings_path.as_deref());
        let can_clean = saved.is_ok();
        let settings = saved.unwrap_or_else(|error| {
            tracing::warn!(%error, "Index paused. Existing data retained");
            Settings::default()
        });
        let index = Arc::new(Self {
            provider, settings_path,
            store: folder.map(|folder| folder.join("names")),
            settings: Mutex::new(settings.clone()),
            left_out: Mutex::default(), status: Mutex::default(), loaded: AtomicBool::new(!settings.enabled), halt: Mutex::default(), storage: Mutex::default(), wake: Default::default(),
        });
        if settings.enabled {
            index.start();
        } else if can_clean {
            // A crash while turning it off must not leave names behind.
            let _ = index.forget();
        }
        index
    }

    pub fn settings(&self) -> Settings {
        self.settings.lock().unwrap().clone()
    }

    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }

    pub fn loaded(&self) -> bool {
        self.loaded.load(Ordering::Acquire)
    }

    /// Saves new settings. Turning it off removes every name.
    pub fn change(self: &Arc<Self>, mut next: Settings) -> Result<(), String> {
        next.folders.sort();
        next.folders.dedup();
        next.folders.truncate(MAX_FOLDERS);
        if let Some(path) = &self.settings_path {
            folder_setup::save_index(path, &next)?;
        }
        let was = std::mem::replace(&mut *self.settings.lock().unwrap(), next.clone());
        if next.enabled {
            if was.enabled { self.wake(); } else { self.start(); }
            return Ok(());
        }
        self.stop();
        let _storage = self.storage.lock().unwrap();
        self.left_out.lock().unwrap().clear();
        *self.status.lock().unwrap() = Status::default();
        self.provider.set_inside(Arc::default());
        self.forget().map_err(|error| format!("Could not delete the saved names: {error}"))
    }

    fn forget(&self) -> std::io::Result<()> {
        match self.store.as_deref().and_then(Path::parent).map(fs::remove_dir_all) {
            Some(Err(error)) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    pub fn stop(&self) {
        self.halt.lock().unwrap().store(true, Ordering::Release);
        self.wake();
    }

    fn wake(&self) {
        *self.wake.0.lock().unwrap() = true;
        self.wake.1.notify_all();
    }

    fn start(self: &Arc<Self>) {
        let halt = Arc::new(AtomicBool::new(false));
        std::mem::replace(&mut *self.halt.lock().unwrap(), halt.clone()).store(true, Ordering::Release);
        let index = Arc::downgrade(self);
        let _ = std::thread::Builder::new().name("velocity-archive-index".into()).spawn(move || {
            use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN};
            // Background mode also lowers disk and memory priority.
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) };
            if let Some(index) = index.upgrade() {
                if let Some(saved) = index.store.as_deref().and_then(|path| Inside::load(path, MAX_MEMORY)) {
                    index.publish(saved, &halt);
                }
                index.loaded.store(true, Ordering::Release);
            }
            let mut seen = None;
            while let Some(index) = index.upgrade() {
                if halt.load(Ordering::Acquire) { return; }
                let status = index.provider.status();
                let state = (status.revision, status.metadata_revision, index.settings().folders);
                if status.searchable && !status.scanning && seen.as_ref() != Some(&state) {
                    index.update(&halt);
                    seen = Some(state);
                }
                let (lock, ready) = &index.wake;
                let mut woken = ready.wait_timeout_while(lock.lock().unwrap(), PAUSE, |woken| !*woken).unwrap().0;
                *woken = false;
            }
        });
    }

    /// False when it was turned off in the meantime.
    fn publish(&self, inside: Inside, halt: &AtomicBool) -> bool {
        let _storage = self.storage.lock().unwrap();
        let current = !halt.load(Ordering::Acquire);
        if current { self.provider.set_inside(Arc::new(inside)); }
        current
    }

    fn save(&self, halt: &AtomicBool) {
        let _storage = self.storage.lock().unwrap();
        let Some(path) = self.store.as_deref().filter(|_| !halt.load(Ordering::Acquire)) else { return };
        let saved = fs::create_dir_all(path.parent().unwrap_or(path)).and_then(|()| self.provider.inside().save(path));
        if let Err(error) = saved { tracing::warn!(%error, "Could not save the names of files in archives"); }
    }

    /// Reads archives that are new or changed and forgets the ones that are gone.
    fn update(&self, halt: &Arc<AtomicBool>) {
        let wanted: HashMap<PathBuf, Seen> = self.provider.files_in(&self.settings().folders, &formats::SEARCHED).into_iter()
            .filter(|(path, ..)| path.to_str().is_some() && formats::by_name(path).is_some())
            .map(|(path, modified, size)| (path, (modified, size))).collect();
        let inside = self.provider.inside();
        let known: HashMap<&Path, Seen> = inside.sources().map(|(path, modified, size)| (path, (modified, size))).collect();
        let gone = known.iter().any(|(path, _)| !wanted.contains_key(*path));
        {
            let mut left_out = self.left_out.lock().unwrap();
            // Archives that did not fit get another chance once something else has gone.
            left_out.retain(|path, (seen, reason)| wanted.get(path) == Some(seen) && !(gone && *reason == Reason::Full));
        }
        let mut waiting: Vec<_> = {
            let left_out = self.left_out.lock().unwrap();
            wanted.iter().filter(|(path, seen)| known.get(path.as_path()) != Some(seen) && !left_out.contains_key(*path)).map(|(path, seen)| (path.clone(), *seen)).collect()
        };
        drop(known);
        drop(inside);
        if !gone && waiting.is_empty() {
            return self.report(0, true);
        }
        // Recent archives are the likeliest to be searched for, so they come first.
        waiting.sort_unstable_by(|left, right| right.1 .0.cmp(&left.1 .0).then_with(|| left.0.cmp(&right.0)));
        let mut left = waiting.len();
        self.report(left, false);
        let (mut batch, mut names, mut last, mut cost) = (Vec::new(), 0, Instant::now(), Duration::from_millis(50));
        let hand_over = |batch: Vec<Listing>| {
            let seen: Vec<_> = batch.iter().map(|listing: &Listing| (listing.archive.clone(), (listing.modified, listing.size))).collect();
            let (next, full) = self.provider.inside().with(|path| wanted.contains_key(path), batch, MAX_MEMORY);
            if full {
                let held: std::collections::HashSet<_> = next.sources().map(|(path, ..)| path).collect();
                let mut left_out = self.left_out.lock().unwrap();
                left_out.extend(seen.into_iter().filter(|(path, _)| !held.contains(path.as_path())).map(|(path, seen)| (path, (seen, Reason::Full))));
            }
            self.publish(next, halt)
        };
        for (path, seen) in waiting {
            if halt.load(Ordering::Acquire) { return; }
            match read(&path, halt) {
                Ok(files) => {
                    names += files.len();
                    batch.push(Listing { archive: path, modified: seen.0, size: seen.1, files });
                }
                Err(reason) => { self.left_out.lock().unwrap().insert(path, (seen, reason)); }
            }
            left -= 1;
            // Each round copies the whole list, so rounds stay rare when it is long.
            if names >= BATCH || (last.elapsed() > Duration::from_secs(2).max(cost * 20) && !batch.is_empty()) {
                let started = Instant::now();
                if !hand_over(std::mem::take(&mut batch)) { return; }
                (names, last, cost) = (0, Instant::now(), started.elapsed());
            }
            if left.is_multiple_of(20) { self.report(left, false); }
        }
        if (gone || !batch.is_empty()) && !hand_over(batch) { return; }
        self.save(halt);
        if !halt.load(Ordering::Acquire) { self.report(0, true); }
    }

    fn report(&self, waiting: usize, ready: bool) {
        let left_out = self.left_out.lock().unwrap();
        let count = |wanted: Reason| left_out.values().filter(|(_, reason)| *reason == wanted).count();
        *self.status.lock().unwrap() = Status { waiting, ready, unreadable: count(Reason::Unreadable), full: count(Reason::Full) > 0 };
    }
}

impl Drop for ArchiveIndex {
    fn drop(&mut self) { self.stop(); }
}

/// The names in one archive. Folders are left out, because the search shows files.
fn read(path: &Path, halt: &Arc<AtomicBool>) -> Result<Vec<InsideFile>, Reason> {
    // Only names like these can be a later part, and asking costs a look at the drive.
    let split = path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("rar") || ext == "001");
    if split && unpack::lead(path) != path {
        return Err(Reason::Part);
    }
    let switches = Switches { cancel: halt.clone(), until: Some(Instant::now() + READ_LIMIT), ..Switches::default() };
    let archive = browse::list(path.to_owned(), &switches).map_err(|error| {
        tracing::debug!(%error, "Left an archive out of the search");
        Reason::Unreadable
    })?;
    Ok(archive.members.into_iter().filter(|member| !member.folder).map(|member| InsideFile {
        name: member.name,
        size: member.size,
        // ZIP files without dates say 1 January 1980.
        modified: member.modified.filter(|&time| time > 315_619_200),
    }).collect())
}

/// A file in an archive that may be a copy of another file.
pub(crate) struct Twin {
    pub name: String,
    pub size: u64,
    /// None when only unpacking can tell.
    pub crc: Option<u32>,
}

/// The files of an archive that have one of these sizes and need no password.
pub(crate) fn twins(archive: &Path, sizes: impl Fn(u64) -> bool, switches: &Switches) -> anyhow::Result<Vec<Twin>> {
    let listed = browse::list(archive.to_owned(), switches)?;
    Ok(listed.members.into_iter().filter(|member| !member.folder && !member.encrypted).filter_map(|member| {
        let size = member.size.filter(|&size| size > 0 && sizes(size))?;
        Some(Twin { name: member.name, size, crc: (member.crc != 0).then_some(member.crc) })
    }).collect())
}

/// Unpacks these files for a moment to work out their checksums.
pub(crate) fn checksums(archive: &Path, names: &[String], bytes: u64, switches: &Switches) -> anyhow::Result<HashMap<String, u32>> {
    let pick = Arc::new(unpack::Pick::new(names.iter().cloned()));
    let folder = tempfile::Builder::new().prefix(super::HOLD).tempdir()?;
    let switches = Switches { only: Some(pick.clone()), ..switches.clone() };
    let outcome = unpack::unpack(archive, folder.path(), unpack::Shape::Here, Some(bytes), &switches)?;
    if let Some(error) = outcome.failure {
        return Err(error);
    }
    let unpacked = outcome.unpacked.context("Nothing was unpacked")?;
    let mut found = HashMap::new();
    for (name, place) in pick.places() {
        let Ok(mut file) = fs::File::open(unpacked.root().join(place)) else { continue };
        let mut sum = crc32fast::Hasher::new();
        let mut buffer = [0u8; 64 * 1024];
        loop {
            let count = std::io::Read::read(&mut file, &mut buffer)?;
            if count == 0 { break; }
            sum.update(&buffer[..count]);
        }
        found.insert(name.clone(), sum.finalize());
    }
    Ok(found)
}

/// Whether the search looks into archives of this name.
pub(crate) fn searched(path: &Path) -> bool {
    path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| formats::SEARCHED.contains(&ext.to_ascii_lowercase().as_str())) && formats::by_name(path).is_some()
}

/// One file out of an archive in a folder of its own, for a moment. It asks for no password.
pub(crate) struct Taken {
    pub path: PathBuf,
    _folder: tempfile::TempDir,
}

pub(crate) fn take(archive: &Path, file: &Path, switches: &Switches, most: u64) -> anyhow::Result<Taken> {
    let name = inside(archive, file).context("Not in this archive")?;
    let listed = browse::list(archive.to_owned(), switches)?;
    let member = listed.members.iter().find(|member| !member.folder && member.name == name).context("The archive changed")?;
    let folder = tempfile::Builder::new().prefix(super::HOLD).tempdir()?;
    let path = browse::take(&listed, member, switches, folder.path(), most)?;
    Ok(Taken { path, _folder: folder })
}

/// The name in the archive that a path such as `D:\old.zip\docs\letter.txt` stands for.
pub(crate) fn inside(archive: &Path, file: &Path) -> Option<String> {
    Some(file.strip_prefix(archive).ok()?.to_str()?.replace('\\', "/")).filter(|name| !name.is_empty())
}

pub(crate) fn wire(ui: &SearchBar, index: Option<Arc<ArchiveIndex>>) {
    let Some(index) = index else { return };
    show(ui, &index);
    let weak = ui.as_weak();
    ui.on_archives_action(move |command, row| {
        let (weak, index) = (weak.clone(), index.clone());
        // The folder window must not open inside this click.
        slint::Timer::single_shot(Duration::ZERO, move || {
            let Some(ui) = weak.upgrade() else { return };
            if command == 0 {
                folder_setup::pick(&ui, "Choose a folder with archives", true, move |ui, result| match result {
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
                    next.enabled &= !next.folders.is_empty();
                }
                2 => next.enabled = !next.folders.is_empty(),
                // The folders stay in the list, so turning it on again is one click.
                3 => next.enabled = false,
                #[cfg(feature = "desktop-acceptance")]
                9 => {
                    next.folders.extend(std::env::var_os("VELOCITY_ARCHIVE_FOLDER").map(PathBuf::from));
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

/// Shows the current state in the panel.
pub(crate) fn show(ui: &SearchBar, index: &ArchiveIndex) {
    let (settings, status, inside) = (index.settings(), index.status(), index.provider.inside());
    if ui.get_archives_enabled() != settings.enabled { ui.set_archives_enabled(settings.enabled); }
    let folders: Vec<slint::SharedString> = settings.folders.iter().map(|folder| folder.to_string_lossy().into_owned().into()).collect();
    if !ui.get_archives_folders().iter().eq(folders.iter().cloned()) { ui.set_archives_folders(ModelRc::new(VecModel::from(folders))); }
    let mut text = format!("{} in {} · {}", plural(inside.len(), "file"), plural(inside.archives(), "archive"), crate::format_bytes(inside.bytes() as u64));
    if status.waiting > 0 {
        text.push_str(&format!(" · Reading {} more", status.waiting));
    } else if status.full {
        text.push_str(" · The list is full. Remove a folder to make room.");
    } else if !status.ready {
        text.push_str(" · Starting");
    }
    if status.unreadable > 0 { text.push_str(&format!(" · {} could not be read or hide their names", status.unreadable)); }
    if ui.get_archives_status() != text.as_str() { ui.set_archives_status(text.into()); }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use velocity_core::{IndexProvider, SearchQuery};

    fn zip(path: &Path, files: &[(&str, &str)]) {
        let mut out = zip::ZipWriter::new(fs::File::create(path).unwrap());
        for (name, data) in files {
            out.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            out.write_all(data.as_bytes()).unwrap();
        }
        out.finish().unwrap();
    }

    #[tokio::test]
    #[ignore = "measures a folder of archives. VELOCITY_ARCHIVE_NAMES names it"]
    async fn time_to_read_the_names() {
        let folder = PathBuf::from(std::env::var_os("VELOCITY_ARCHIVE_NAMES").unwrap());
        let provider = Arc::new(FolderProvider::new(vec![folder.clone()], &[]).unwrap());
        provider.initialize().await.unwrap();
        let store = tempfile::tempdir().unwrap();
        let index = ArchiveIndex::open(provider.clone(), Some(store.path().join("a.toml")), Some(store.path().join("archives")));
        for round in ["first start", "second start"] {
            let started = Instant::now();
            if round == "first start" { index.change(Settings { enabled: true, folders: vec![folder.clone()] }).unwrap(); } else { index.start(); }
            while !index.status().ready || provider.inside().is_empty() { std::thread::sleep(Duration::from_millis(5)); }
            println!("{round}: {} names in {} archives after {:?}, {} bytes, {:?}", provider.inside().len(), provider.inside().archives(), started.elapsed(), provider.inside().bytes(), index.status());
            index.stop();
            std::thread::sleep(Duration::from_millis(300));
            provider.set_inside(Arc::default());
            *index.status.lock().unwrap() = Status::default();
        }
        println!("saved: {} bytes", fs::metadata(store.path().join("archives").join("names")).unwrap().len());
    }

    #[tokio::test]
    async fn follows_archives_and_forgets_everything_when_turned_off() {
        let (files, store) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (chosen, other) = (files.path().join("chosen"), files.path().join("other"));
        fs::create_dir_all(&chosen).unwrap();
        fs::create_dir_all(&other).unwrap();
        zip(&chosen.join("photos.zip"), &[("2024/beach.jpg", "sand"), ("notes.txt", "hello")]);
        zip(&chosen.join("app.jar"), &[("beach.class", "x")]);
        zip(&other.join("secret.zip"), &[("beach.png", "x")]);
        fs::write(chosen.join("broken.zip"), "not an archive").unwrap();
        let provider = Arc::new(FolderProvider::new(vec![files.path().to_owned()], &[]).unwrap());
        provider.initialize().await.unwrap();
        // Folders chosen in an earlier version are remembered, and nothing starts by itself.
        let (settings, folder) = (store.path().join("archive-projects.toml"), store.path().join("archives"));
        folder_setup::save(&settings, &HashMap::from([("folders", vec![chosen.clone()])])).unwrap();
        let index = ArchiveIndex::open(provider.clone(), Some(settings.clone()), Some(folder.clone()));
        assert_eq!(index.settings(), Settings { enabled: false, folders: vec![chosen.clone()] });
        index.change(Settings { enabled: true, ..index.settings() }).unwrap();
        let settle = |check: &dyn Fn() -> bool| {
            let started = Instant::now();
            while !check() {
                assert!(started.elapsed() < Duration::from_secs(20), "{:?}", index.status());
                index.wake();
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        settle(&|| index.status() == Status { ready: true, unreadable: 1, ..Status::default() } && provider.inside().len() == 2);
        let find = |text: &str| {
            let query = SearchQuery { inside: true, ..SearchQuery::new(text, 10) };
            let provider = provider.clone();
            async move { provider.search(query).await.unwrap().results.into_iter().map(|found| found.path).collect::<Vec<_>>() }
        };
        let beach = chosen.join("photos.zip").join("2024").join("beach.jpg");
        assert_eq!(find("beach.jpg").await, [beach.clone()]);
        let soon = Switches { until: Some(Instant::now() + Duration::from_secs(5)), ..Switches::default() };
        assert_eq!(fs::read(take(&chosen.join("photos.zip"), &beach, &soon, 100).unwrap().path).unwrap(), b"sand");
        assert!(take(&chosen.join("photos.zip"), &beach, &soon, 3).is_err());
        let twins = twins(&chosen.join("photos.zip"), |size| size == 4, &soon).unwrap();
        assert_eq!(twins.iter().map(|twin| (twin.name.as_str(), twin.crc)).collect::<Vec<_>>(), [("2024/beach.jpg", Some(crc32fast::hash(b"sand")))]);
        let sums = checksums(&chosen.join("photos.zip"), &["2024/beach.jpg".into()], 4, &soon).unwrap();
        assert_eq!(sums["2024/beach.jpg"], crc32fast::hash(b"sand"));

        // Nothing changes, so the search engine is left alone.
        std::thread::sleep(Duration::from_millis(100));
        index.wake();
        std::thread::sleep(Duration::from_millis(200));
        let revision = provider.status().revision;
        index.wake();
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(provider.status().revision, revision);

        fs::remove_file(chosen.join("photos.zip")).unwrap();
        zip(&chosen.join("new.zip"), &[("forest.jpg", "tree")]);
        provider.reindex().await.unwrap();
        settle(&|| provider.inside().archive_of(&chosen.join("new.zip").join("forest.jpg")).is_some() && provider.inside().len() == 1);
        settle(&|| folder.join("names").exists() && index.status().ready);
        index.stop();
        // A second start has the names before it reads anything.
        provider.set_inside(Arc::default());
        let again = ArchiveIndex::open(provider.clone(), Some(settings), Some(folder.clone()));
        settle(&|| provider.inside().len() == 1);
        again.change(Settings { enabled: false, ..again.settings() }).unwrap();
        assert!(provider.inside().is_empty() && !folder.exists());
        std::thread::sleep(Duration::from_millis(100));
        assert!(provider.inside().is_empty() && !folder.exists(), "Nothing comes back afterwards");
    }
}
