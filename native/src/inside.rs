//! The files inside archives, for searches that ask for them.
//!
//! All names lie back to back in one text, in the order of the main index. A file takes a few
//! numbers and its name, and nothing is allocated for a single file, so half a million fit easily.

use std::{
    cmp::Ordering as Order,
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
};

use velocity_core::index_provider::SearchResult;

use crate::{names::Names, path_key::crosses, query::Term, ranked::Rows};

const MAGIC: &[u8; 8] = b"VELARC01";
const NONE: u32 = u32::MAX;
const UNKNOWN: u64 = u64::MAX;

/// What one archive holds.
pub struct Listing {
    pub archive: PathBuf,
    /// The date and size that the index had for the archive when it was read.
    pub modified: u64,
    pub size: u64,
    pub files: Vec<InsideFile>,
}

pub struct InsideFile {
    /// The full name in the archive, such as `docs/letter.txt`.
    pub name: String,
    pub size: Option<u64>,
    /// Seconds since 1970.
    pub modified: Option<u64>,
}

struct Source {
    path: PathBuf,
    key: String,
    modified: u64,
    size: u64,
}

/// A folder of an archive. Both texts end with a NUL.
#[derive(Clone, Copy)]
struct Folder {
    archive: u32,
    name: u32,
    /// The lowercase path from the drive on, with a slash at the end.
    key: u32,
}

#[derive(Clone, Copy)]
struct Place {
    folder: u32,
    /// The name as it is written. `NONE` when it is all lowercase.
    name: u32,
    /// Seconds since 1970, or zero when the archive does not say.
    modified: u32,
}

#[derive(Default)]
pub struct Inside {
    /// Sorted by `key`.
    sources: Vec<Source>,
    folders: Vec<Folder>,
    names: Names,
    places: Vec<Place>,
    sizes: Vec<u64>,
    texts: String,
}

struct Added {
    key: String,
    /// Empty when `key` is the name as it is written.
    name: String,
    folder: u32,
    modified: u32,
    size: u64,
}

impl Inside {
    pub fn len(&self) -> usize {
        self.places.len()
    }

    pub fn is_empty(&self) -> bool {
        self.places.is_empty()
    }

    pub fn archives(&self) -> usize {
        self.sources.len()
    }

    /// The archives with the date and size they had when they were read.
    pub fn sources(&self) -> impl Iterator<Item = (&Path, u64, u64)> {
        self.sources.iter().map(|source| (source.path.as_path(), source.modified, source.size))
    }

    pub fn bytes(&self) -> usize {
        self.names.bytes()
            + self.texts.capacity()
            + self.places.capacity() * size_of::<Place>()
            + self.sizes.capacity() * size_of::<u64>()
            + self.folders.capacity() * size_of::<Folder>()
            + self.sources.iter().map(|source| size_of::<Source>() + source.path.as_os_str().len() + source.key.capacity()).sum::<usize>()
    }

    fn text(&self, at: u32) -> &str {
        let text = &self.texts[at as usize..];
        &text[..memchr::memchr(0, text.as_bytes()).unwrap_or(text.len())]
    }

    /// The lowercase folder of a file, archive included.
    pub(crate) fn directory(&self, index: usize) -> &str {
        self.text(self.folders[self.places[index].folder as usize].key)
    }

    /// The archive that a path leads into.
    pub fn archive_of(&self, path: &Path) -> Option<&Path> {
        path.ancestors().skip(1).find_map(|above| self.source(&crate::folder::path_key(above)))
    }

    fn source(&self, key: &str) -> Option<&Path> {
        let at = self.sources.binary_search_by(|source| source.key.as_str().cmp(key)).ok()?;
        Some(&self.sources[at].path)
    }

    pub(crate) fn name_key(&self, index: usize) -> &str {
        self.names.get(index)
    }

    pub(crate) fn position(&self, path: &Path) -> Option<usize> {
        let key = crate::folder::path_key(path);
        let (directory, name) = crate::path_key::split(&key);
        let (mut low, mut high) = (0, self.len());
        while low < high {
            let middle = low + (high - low) / 2;
            match order(self.names.get(middle), self.directory(middle), name, directory) {
                Order::Less => low = middle + 1,
                Order::Equal => return Some(middle),
                Order::Greater => high = middle,
            }
        }
        None
    }

    /// The path of a file goes on behind the archive, as in `D:\old.zip\docs\letter.txt`.
    pub fn path(&self, index: usize) -> PathBuf {
        let folder = self.folders[self.places[index].folder as usize];
        // Joining the text keeps odd names inside the archive, which `PathBuf::push` would not.
        let mut path = self.sources[folder.archive as usize].path.clone().into_os_string();
        for part in self.text(folder.name).split('/').filter(|part| !part.is_empty()).chain([self.name(index)]) {
            path.push(std::path::MAIN_SEPARATOR_STR);
            path.push(part);
        }
        path.into()
    }

    fn name(&self, index: usize) -> &str {
        match self.places[index].name {
            NONE => self.names.get(index),
            at => self.text(at),
        }
    }

    /// The files in archives below these folders whose name has one of these endings, with date and size.
    /// An unknown size is the largest number there is.
    pub fn files(&self, folders: &[PathBuf], extensions: &[&str]) -> Vec<(PathBuf, u64, u64)> {
        let Ok(scope) = Term::scopes(folders.iter().map(PathBuf::as_path)) else { return Vec::new() };
        let kind = Term::Extension(extensions.iter().map(|extension| (*extension).to_owned()).collect());
        (0..self.len())
            .filter(|&index| kind.allows_name(self.names.get(index)) && self.matches(&scope, index, ""))
            .map(|index| (self.path(index), u64::from(self.places[index].modified), self.sizes[index]))
            .collect()
    }

    pub(crate) fn result(&self, index: usize) -> SearchResult {
        let name = self.name(index);
        SearchResult {
            name: name.to_owned(),
            previous_name: None,
            event: None,
            suggested_name: Vec::new(),
            path: self.path(index),
            size: Some(self.sizes[index]).filter(|&size| size != UNKNOWN),
            modified: Some(self.places[index].modified).filter(|&time| time != 0).map(u64::from),
            extension: Path::new(name).extension().map(|extension| extension.to_string_lossy().to_lowercase()),
            is_directory: false,
            archive: Some(self.sources[self.folders[self.places[index].folder as usize].archive as usize].path.clone()),
        }
    }

    /// A new list without the archives that are gone and with the ones just read.
    /// Archives that would need more than `most` bytes in total are left out, and the second value says so.
    pub fn with(&self, keep: impl Fn(&Path) -> bool, added: Vec<Listing>, most: usize) -> (Self, bool) {
        let mut next = Self::default();
        let mut full = false;
        let mut used = self.bytes();
        let mut sources: Vec<(Source, Result<u32, Vec<InsideFile>>)> = self
            .sources
            .iter()
            .enumerate()
            .filter(|(_, source)| keep(&source.path) && !added.iter().any(|listing| listing.archive == source.path))
            .map(|(old, source)| (Source { path: source.path.clone(), key: source.key.clone(), ..*source }, Ok(old as u32)))
            .collect();
        for listing in added {
            let need: usize = listing.files.iter().map(|file| file.name.len() * 2 + 32).sum();
            if used + need > most {
                full = true;
                continue;
            }
            used += need;
            let key = crate::folder::path_key(&listing.archive);
            sources.push((Source { path: listing.archive, key, modified: listing.modified, size: listing.size }, Err(listing.files)));
        }
        sources.sort_by(|a, b| a.0.key.cmp(&b.0.key));

        // Old numbers of archives become new ones, and folders follow in the same order.
        let mut moved = vec![NONE; self.sources.len()];
        let mut fresh = Vec::new();
        for (source, files) in sources {
            let archive = next.sources.len() as u32;
            match files {
                Ok(old) => moved[old as usize] = archive,
                Err(files) => fresh.push((archive, files)),
            }
            next.sources.push(source);
        }
        let folders: Vec<u32> = self
            .folders
            .iter()
            .map(|folder| match moved[folder.archive as usize] {
                NONE => NONE,
                archive => next.folder(archive, self.text(folder.name)),
            })
            .collect();
        let mut waiting = Vec::new();
        for (archive, files) in fresh {
            let mut known: HashMap<String, u32> = HashMap::new();
            for file in files {
                let (above, name) = file.name.rsplit_once('/').unwrap_or(("", &file.name));
                if name.is_empty() || file.name.contains('\0') || file.name.split('/').any(|part| part == "..") {
                    continue;
                }
                let folder = match known.get(above) {
                    Some(&folder) => folder,
                    None => {
                        let folder = next.folder(archive, above);
                        known.insert(above.to_owned(), folder);
                        folder
                    }
                };
                let key = name.to_lowercase();
                waiting.push(Added {
                    name: if key == name { String::new() } else { name.to_owned() },
                    key,
                    folder,
                    modified: file.modified.and_then(|time| u32::try_from(time).ok()).unwrap_or_default(),
                    size: file.size.unwrap_or(UNKNOWN),
                });
            }
        }
        waiting.sort_unstable_by(|a, b| order(&a.key, next.text(next.folders[a.folder as usize].key), &b.key, next.text(next.folders[b.folder as usize].key)));

        // Both lists are sorted, so one pass joins them.
        let total = self.len() + waiting.len();
        next.places.reserve_exact(total);
        next.sizes.reserve_exact(total);
        let mut waiting = waiting.into_iter().peekable();
        for index in 0..=self.len() {
            let old = (index < self.len()).then(|| folders[self.places[index].folder as usize]);
            if old == Some(NONE) {
                continue;
            }
            while let Some(file) = waiting.next_if(|file| {
                old.is_none_or(|folder| {
                    let directory = |folder: u32| next.text(next.folders[folder as usize].key);
                    order(&file.key, directory(file.folder), self.names.get(index), directory(folder)).is_lt()
                })
            }) {
                next.push(&file.key, &file.name, file.folder, file.modified, file.size);
            }
            if let Some(folder) = old {
                let place = self.places[index];
                let name = if place.name == NONE { "" } else { self.text(place.name) };
                next.push(self.names.get(index), name, folder, place.modified, self.sizes[index]);
            }
        }
        next.names.close();
        next.places.shrink_to_fit();
        next.sizes.shrink_to_fit();
        next.folders.shrink_to_fit();
        next.texts.shrink_to_fit();
        (next, full)
    }

    fn write(&mut self, text: &str) -> u32 {
        let at = self.texts.len() as u32;
        self.texts.push_str(text);
        self.texts.push('\0');
        at
    }

    fn folder(&mut self, archive: u32, name: &str) -> u32 {
        let above = self.sources[archive as usize].key.clone();
        let key = if name.is_empty() { format!("{above}/") } else { format!("{above}/{}/", name.to_lowercase()) };
        let folder = Folder { archive, name: self.write(name), key: self.write(&key) };
        self.folders.push(folder);
        self.folders.len() as u32 - 1
    }

    fn push(&mut self, key: &str, name: &str, folder: u32, modified: u32, size: u64) {
        self.names.push(key);
        let name = if name.is_empty() { NONE } else { self.write(name) };
        self.places.push(Place { folder, name, modified });
        self.sizes.push(size);
    }

    /// Writes the list to a new file and puts it in place of the old one.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let mut data = Vec::with_capacity(self.bytes() + 1024);
        data.extend_from_slice(MAGIC);
        let number = |data: &mut Vec<u8>, value: usize| data.extend_from_slice(&(value as u64).to_le_bytes());
        for count in [self.sources.len(), self.folders.len(), self.places.len(), self.names.text().len(), self.texts.len()] {
            number(&mut data, count);
        }
        for source in &self.sources {
            let path = source.path.to_str().ok_or(io::ErrorKind::InvalidData)?;
            number(&mut data, path.len());
            number(&mut data, source.modified as usize);
            number(&mut data, source.size as usize);
            data.extend_from_slice(path.as_bytes());
        }
        for folder in &self.folders {
            [folder.archive, folder.name, folder.key].iter().for_each(|value| data.extend_from_slice(&value.to_le_bytes()));
        }
        for place in &self.places {
            [place.folder, place.name, place.modified].iter().for_each(|value| data.extend_from_slice(&value.to_le_bytes()));
        }
        self.sizes.iter().for_each(|size| data.extend_from_slice(&size.to_le_bytes()));
        data.extend_from_slice(self.names.text().as_bytes());
        data.extend_from_slice(self.texts.as_bytes());
        let check = checksum(&data);
        data.extend_from_slice(&check.to_le_bytes());
        let temporary = path.with_extension("new");
        fs::write(&temporary, &data)?;
        fs::rename(&temporary, path)
    }

    /// Reads a saved list. A damaged file gives nothing, and the archives are then read again.
    pub fn load(path: &Path, most: usize) -> Option<Self> {
        if path.metadata().ok()?.len() > most as u64 * 2 {
            return None;
        }
        let data = fs::read(path).ok()?;
        let (data, check) = data.split_at_checked(data.len().checked_sub(8)?)?;
        if checksum(data) != u64::from_le_bytes(check.try_into().ok()?) {
            return None;
        }
        let mut reader = Reader(data);
        if reader.take(8)? != MAGIC {
            return None;
        }
        let [sources, folders, places, names, texts] = [reader.count()?, reader.count()?, reader.count()?, reader.count()?, reader.count()?];
        let mut next = Self::default();
        for _ in 0..sources {
            let (length, modified, size) = (reader.count()?, reader.count()? as u64, reader.count()? as u64);
            let path = PathBuf::from(std::str::from_utf8(reader.take(length)?).ok()?);
            next.sources.push(Source { key: crate::folder::path_key(&path), path, modified, size });
        }
        let folders = reader.take(folders.checked_mul(12)?)?;
        let rows = reader.take(places.checked_mul(12)?)?;
        let sizes = reader.take(places.checked_mul(8)?)?;
        next.names = Names::read(std::str::from_utf8(reader.take(names)?).ok()?)?;
        next.texts = std::str::from_utf8(reader.take(texts)?).ok()?.to_owned();
        let three = |row: &[u8]| [0, 4, 8].map(|at| u32::from_le_bytes([row[at], row[at + 1], row[at + 2], row[at + 3]]));
        let starts = |at: u32| at == 0 || next.texts.as_bytes().get(at as usize - 1) == Some(&0);
        next.folders = folders.chunks_exact(12).map(three).map(|[archive, name, key]| Folder { archive, name, key }).collect();
        next.places = rows.chunks_exact(12).map(three).map(|[folder, name, modified]| Place { folder, name, modified }).collect();
        next.sizes = sizes.chunks_exact(8).map(|size| u64::from_le_bytes(size.try_into().unwrap_or_default())).collect();
        let sound = reader.0.is_empty()
            && next.names.len() == places
            && next.sources.is_sorted_by(|a, b| a.key < b.key)
            && next.folders.iter().all(|folder| (folder.archive as usize) < sources && starts(folder.name) && starts(folder.key))
            && next.places.iter().all(|place| (place.folder as usize) < next.folders.len() && (place.name == NONE || starts(place.name)));
        sound.then_some(next)
    }
}

pub(crate) struct Reader<'a>(pub(crate) &'a [u8]);

impl<'a> Reader<'a> {
    pub(crate) fn take(&mut self, length: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(length)?;
        self.0 = rest;
        Some(taken)
    }

    pub(crate) fn count(&mut self) -> Option<usize> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?) as usize)
    }
}

/// Finds damage on the disk. It is no protection against someone who changes the file on purpose,
/// and `load` checks every number for that reason.
pub(crate) fn checksum(data: &[u8]) -> u64 {
    data.chunks(8).fold(data.len() as u64, |sum, part| {
        let mut word = [0; 8];
        word[..part.len()].copy_from_slice(part);
        (sum.rotate_left(5) ^ u64::from_le_bytes(word)).wrapping_mul(0x517c_c1b7_2722_0a95)
    })
}

/// The order of the main index: by name, then by the full path.
pub(crate) fn order(name: &str, directory: &str, other: &str, other_directory: &str) -> Order {
    name.cmp(other).then_with(|| directory.bytes().chain(name.bytes()).cmp(other_directory.bytes().chain(other.bytes())))
}

impl Rows for Inside {
    fn len(&self) -> usize {
        self.places.len()
    }

    fn names(&self) -> Option<&Names> {
        Some(&self.names)
    }

    fn name(&self, index: usize) -> &str {
        self.names.get(index)
    }

    fn matches(&self, term: &Term, index: usize, name: &str) -> bool {
        match term {
            Term::Name { .. } | Term::Exclude(_) | Term::Extension(_) => term.allows_name(name),
            Term::Path(finder) => crosses(self.directory(index), name, finder),
            Term::Scope(prefixes) => prefixes.iter().any(|prefix| self.directory(index).starts_with(prefix)),
            Term::Folder(wanted) => self.directory(index).split('/').any(|part| part == wanted),
            Term::Modified(from, end) => self.places[index].modified != 0 && (*from..*end).contains(&self.details(index).0),
            Term::Size(range) => self.sizes[index] != UNKNOWN && range.contains(self.sizes[index]),
            Term::Type { extensions, .. } => crate::query::has_extension(name, extensions),
            Term::Kind { directory } => !directory,
        }
    }

    fn details(&self, index: usize) -> (u64, u64) {
        let modified = match self.places[index].modified {
            0 => 0,
            time => crate::index_time(i64::from(time)),
        };
        (modified, if self.sizes[index] == UNKNOWN { 0 } else { self.sizes[index] })
    }

    fn is_directory(&self, _: usize) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listing(archive: &str, files: &[&str]) -> Listing {
        let files = files.iter().enumerate().map(|(index, name)| InsideFile { name: (*name).into(), size: Some(index as u64), modified: Some(1_700_000_000 + index as u64) });
        Listing { archive: archive.into(), modified: 1, size: 2, files: files.collect() }
    }

    fn paths(inside: &Inside) -> Vec<String> {
        (0..inside.len()).map(|index| inside.path(index).to_string_lossy().replace('\\', "/")).collect()
    }

    #[test]
    fn a_list_in_steps_equals_one_made_at_once() {
        let all = || vec![
            listing("C:/a/Photos.zip", &["2024/Beach.JPG", "2024/beach.jpg", "index.txt", "Ünder/ÄÖ.txt"]),
            listing("C:/a/old.7z", &["beach.jpg", "z.bin"]),
            listing("C:/b.tar.gz", &["Beach.jpg", "a", "sub/deep/index.txt"]),
        ];
        let (whole, full) = Inside::default().with(|_| true, all(), usize::MAX);
        assert!(!full);
        assert_eq!(whole.len(), 9);
        let mut steps = Inside::default();
        for one in all().into_iter().rev() {
            steps = steps.with(|_| true, vec![one], usize::MAX).0;
        }
        assert_eq!(paths(&steps), paths(&whole));
        for index in 1..whole.len() {
            assert!(order(whole.names.get(index - 1), whole.directory(index - 1), whole.names.get(index), whole.directory(index)).is_le());
        }
        for path in paths(&whole) {
            let at = whole.position(Path::new(&path)).unwrap();
            assert_eq!(paths(&whole)[at].to_lowercase(), path.to_lowercase());
        }
        assert_eq!(whole.archive_of(Path::new("C:/a/photos.zip/2024/beach.jpg")).unwrap(), Path::new("C:/a/Photos.zip"));
        assert!(whole.archive_of(Path::new("C:/a/photos.zip")).is_none());

        // An archive that changed replaces what it held, and one that is gone takes its files along.
        let (next, _) = whole.with(|path| !path.ends_with("old.7z"), vec![listing("C:/b.tar.gz", &["new.txt"])], usize::MAX);
        assert_eq!((next.archives(), next.len()), (2, 5));
        assert!(paths(&next).contains(&"C:/b.tar.gz/new.txt".to_owned()));
        // The limit leaves whole archives out.
        let (small, full) = Inside::default().with(|_| true, all(), 200);
        assert!(full && small.archives() < 3);
    }

    #[test]
    fn a_saved_list_comes_back_and_damage_is_noticed() {
        let file = std::env::temp_dir().join(format!("velocity-inside-{}", std::process::id()));
        let (inside, _) = Inside::default().with(|_| true, vec![listing("C:/a.zip", &["Docs/One.txt", "two.txt"])], usize::MAX);
        inside.save(&file).unwrap();
        let again = Inside::load(&file, 1 << 20).unwrap();
        assert_eq!((paths(&again), again.sizes, again.names.text()), (paths(&inside), inside.sizes.clone(), inside.names.text()));
        let good = fs::read(&file).unwrap();
        for at in 0..good.len() {
            let mut bad = good.clone();
            bad[at] ^= 0x41;
            fs::write(&file, &bad).unwrap();
            assert!(Inside::load(&file, 1 << 20).is_none(), "{at}");
            // With a matching checksum, wrong numbers still never lead outside the data.
            let end = bad.len() - 8;
            let check = checksum(&bad[..end]);
            bad[end..].copy_from_slice(&check.to_le_bytes());
            fs::write(&file, &bad).unwrap();
            if let Some(odd) = Inside::load(&file, 1 << 20) {
                paths(&odd);
            }
        }
        fs::write(&file, &good[..good.len() / 2]).unwrap();
        assert!(Inside::load(&file, 1 << 20).is_none());
        fs::remove_file(&file).unwrap();
    }
}
