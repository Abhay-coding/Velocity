//! Keeps the finished list of a search folder, so that the next start can search at once.
//! A saved list is only shown while the folder is scanned again. The scan always decides.

use std::{
    collections::HashMap,
    fs, io,
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex, Weak},
    time::{SystemTime, UNIX_EPOCH},
};

use crate::{
    folder::{self, Exclusions},
    inside::{checksum, Reader},
    Entry, Metadata, RootCoverage, RootState,
};

const MAGIC: &[u8; 8] = b"VLIST001";
const LARGEST_FILE: u64 = 1 << 30;

type List = Vec<Arc<Entry>>;

pub(crate) struct Lists {
    directory: PathBuf,
    /// What the file of each folder holds. It does not keep an old list alive.
    current: Mutex<HashMap<PathBuf, Weak<List>>>,
}

impl Lists {
    pub(crate) fn new(directory: PathBuf) -> Self {
        Self { directory, current: Mutex::default() }
    }

    fn file(&self, root: &Path) -> PathBuf {
        self.directory.join(format!("{:016x}.list", checksum(folder::path_key(root).as_bytes())))
    }

    pub(crate) fn holds(&self, root: &Path, entries: &Arc<List>) -> bool {
        self.current.lock().unwrap().get(root).is_some_and(|known| Weak::ptr_eq(known, &Arc::downgrade(entries)))
    }

    pub(crate) fn remove(&self, root: &Path) {
        self.current.lock().unwrap().remove(root);
        match fs::remove_file(self.file(root)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => tracing::warn!(%error, "Could not delete a saved folder list"),
            _ => {}
        }
    }

    /// Writes a new file and puts it in place of the old one.
    pub(crate) fn save(&self, coverage: &RootCoverage, entries: &Arc<List>, exclusions: &Exclusions) {
        let root = &coverage.root;
        let write = || {
            let data = encode(coverage, entries, exclusions).ok_or(io::ErrorKind::InvalidData)?;
            fs::create_dir_all(&self.directory)?;
            let target = self.file(root);
            // Two windows of Velocity may write at the same time.
            let pending = target.with_extension(format!("{}.new", std::process::id()));
            fs::write(&pending, data).and_then(|()| fs::rename(&pending, &target)).inspect_err(|_| {
                let _ = fs::remove_file(&pending);
            })
        };
        match write() {
            Ok(()) => {
                self.current.lock().unwrap().insert(root.clone(), Arc::downgrade(entries));
            }
            Err(error) => tracing::debug!(root = %root.display(), %error, "Could not save the folder list"),
        }
    }

    /// The saved list, when it belongs to this folder on this drive with these exclusions
    /// and the folder can be opened now.
    pub(crate) fn load(&self, root: &Path, exclusions: &Exclusions) -> Option<(RootCoverage, Arc<List>)> {
        let file = self.file(root);
        if fs::metadata(&file).ok()?.len() > LARGEST_FILE {
            return None;
        }
        let (canonical, _) = folder::open_root(root, exclusions, &mut Default::default()).ok()??;
        let mut coverage = RootCoverage::new(root.to_owned(), RootState::Ready);
        coverage.canonical = Some(canonical);
        coverage.volume = crate::windows::volume(root);
        let entries = Arc::new(decode(&fs::read(file).ok()?, &mut coverage, exclusions)?);
        coverage.entries = entries.len() as u64;
        self.current.lock().unwrap().insert(root.to_owned(), Arc::downgrade(&entries));
        Some((coverage, entries))
    }
}

/// Everything that has to be the same for a list to be used again.
fn scope(coverage: &RootCoverage, exclusions: &Exclusions) -> Option<String> {
    let volume = coverage.volume.as_ref()?;
    Some(format!("{:?}", (coverage.root.to_str()?, volume.serial, &volume.identity, exclusions.scope())))
}

/// Each folder is its name and the place of the folder above it, which always comes first.
/// Place 0 is the search folder itself.
struct Folders<'a> {
    root: &'a Path,
    known: HashMap<&'a Path, u32>,
    rows: Vec<u32>,
    names: String,
}

impl<'a> Folders<'a> {
    fn add(&mut self, folder: &'a Path) -> Option<u32> {
        // Folders can be hundreds of levels deep, so this does not call itself.
        let mut missing = Vec::new();
        let mut above = folder;
        let mut place = loop {
            if above == self.root {
                break 0;
            }
            if let Some(place) = self.known.get(above) {
                break *place;
            }
            missing.push(above);
            above = above.parent()?;
        };
        for folder in missing.into_iter().rev() {
            self.names.push_str(folder.file_name()?.to_str()?);
            self.names.push('\0');
            self.rows.push(place);
            place = u32::try_from(self.rows.len()).ok()?;
            self.known.insert(folder, place);
        }
        Some(place)
    }
}

fn encode(coverage: &RootCoverage, entries: &[Arc<Entry>], exclusions: &Exclusions) -> Option<Vec<u8>> {
    let scope = scope(coverage, exclusions)?;
    let mut folders = Folders { root: &coverage.root, known: HashMap::new(), rows: Vec::new(), names: String::new() };
    let mut names = String::new();
    // Files of one folder share its path in memory, which is quicker to look up than the text.
    let mut places = HashMap::<*const u8, Option<u32>>::new();
    let mut rows = Vec::with_capacity(entries.len());
    for entry in entries {
        // The next scan adds the few names that are not valid text.
        let (Some(name), Some(parent)) = (
            entry.name.to_str(),
            *places.entry(Arc::as_ptr(&entry.parent).cast()).or_insert_with(|| folders.add(&entry.parent)),
        ) else { continue };
        names.push_str(name);
        names.push('\0');
        rows.push((parent, entry));
    }
    let time = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_secs());
    let mut data = Vec::with_capacity(names.len() + folders.names.len() + folders.rows.len() * 4 + rows.len() * 21 + scope.len() + 128);
    data.extend_from_slice(MAGIC);
    for number in [time, coverage.skipped, scope.len() as u64, folders.rows.len() as u64, folders.names.len() as u64, rows.len() as u64, names.len() as u64] {
        data.extend_from_slice(&number.to_le_bytes());
    }
    data.extend_from_slice(scope.as_bytes());
    folders.rows.iter().for_each(|parent| data.extend_from_slice(&parent.to_le_bytes()));
    data.extend_from_slice(folders.names.as_bytes());
    for (parent, entry) in rows {
        data.extend_from_slice(&parent.to_le_bytes());
        data.push(entry.is_directory.into());
        data.extend_from_slice(&entry.modified().to_le_bytes());
        data.extend_from_slice(&entry.size().to_le_bytes());
    }
    data.extend_from_slice(names.as_bytes());
    let check = checksum(&data);
    data.extend_from_slice(&check.to_le_bytes());
    Some(data)
}

/// Checks every part, because anything could be in the file.
fn decode(data: &[u8], coverage: &mut RootCoverage, exclusions: &Exclusions) -> Option<List> {
    let (data, check) = data.split_at_checked(data.len().checked_sub(8)?)?;
    let mut reader = Reader(data);
    if reader.take(8)? != MAGIC || checksum(data) != u64::from_le_bytes(check.try_into().ok()?) {
        return None;
    }
    let (time, skipped) = (reader.count()?, reader.count()?);
    let [scope_length, folders, folder_names, rows, names] = [reader.count()?, reader.count()?, reader.count()?, reader.count()?, reader.count()?];
    if reader.take(scope_length)? != scope(coverage, exclusions)?.as_bytes() {
        return None;
    }
    let above = reader.take(folders.checked_mul(4)?)?;
    let mut folder_names = std::str::from_utf8(reader.take(folder_names)?).ok()?.split_terminator('\0');
    let table = reader.take(rows.checked_mul(21)?)?;
    let mut names = std::str::from_utf8(reader.take(names)?).ok()?.split_terminator('\0');
    if !reader.0.is_empty() {
        return None;
    }
    // One plain name, so that nothing can point out of the search folder.
    let plain = |name: &str| {
        let mut parts = Path::new(name).components();
        matches!((parts.next(), parts.next()), (Some(Component::Normal(part)), None) if part == name)
    };
    let folder = |path: PathBuf| {
        let key = folder::normalized_parent_key(&path);
        (Arc::<Path>::from(path), key)
    };
    let mut parents = Vec::with_capacity(folders + 1);
    parents.push(folder(coverage.root.clone()));
    for above in above.chunks_exact(4) {
        let name = folder_names.next().filter(|name| plain(name))?;
        let (above, _) = parents.get(u32::from_le_bytes(above.try_into().ok()?) as usize)?;
        parents.push(folder(above.join(name)));
    }
    if folder_names.next().is_some() {
        return None;
    }
    let mut entries = Vec::with_capacity(rows);
    for row in table.chunks_exact(21) {
        let number = |at: usize| u64::from_le_bytes(row[at..at + 8].try_into().unwrap_or_default());
        let (parent, key) = parents.get(u32::from_le_bytes(row[..4].try_into().ok()?) as usize)?;
        let name = names.next().filter(|name| plain(name))?;
        let metadata = Metadata { modified: number(5), size: number(13) };
        entries.push(folder::entry_with_parent_key(parent, Some(key), name.into(), row[4] != 0, metadata));
    }
    let sound = names.next().is_none() && entries.is_sorted_by(|a, b| crate::compare_entries(a, b).is_lt());
    coverage.skipped = skipped as u64;
    coverage.last_successful_update = Some(time as u64);
    sound.then_some(entries)
}
