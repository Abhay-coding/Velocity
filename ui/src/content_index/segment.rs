//! One immutable part of the content index: files, words, and where each word is.

use std::{
    collections::HashMap,
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{atomic::{AtomicBool, Ordering}, Arc, RwLock},
};

use super::meaning::Meanings;

const MAGIC: &[u8; 8] = b"VCONTNT1";
const MAX_SEGMENT: u64 = 512 * 1024 * 1024;
const MAX_WORD: usize = 40;

#[derive(Debug)]
pub(super) struct Doc {
    pub path: PathBuf,
    pub modified: u64,
    pub size: u64,
    /// The file changed, moved or left the chosen folders.
    pub dead: AtomicBool,
}

struct Word {
    text: Box<str>,
    start: u32,
    files: u32,
}

pub(super) struct Segment {
    pub docs: Vec<Doc>,
    words: Vec<Word>,
    /// For each word: file step, number of places, then the step to each place.
    postings: Vec<u8>,
    /// What each file is about, while finding files by meaning is on.
    meanings: RwLock<Option<Arc<Meanings>>>,
}

/// Lowercase words with their position in the text.
pub(super) fn words(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(|word| word.chars().take(MAX_WORD).flat_map(char::to_lowercase).collect())
}

fn put(out: &mut Vec<u8>, mut value: u32) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn take(bytes: &mut &[u8]) -> Option<u32> {
    let mut value = 0_u32;
    for shift in (0..35).step_by(7) {
        let (&byte, rest) = bytes.split_first()?;
        *bytes = rest;
        value |= u32::from(byte & 0x7f).checked_shl(shift)?;
        if byte & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}

#[derive(Default)]
struct List {
    bytes: Vec<u8>,
    last: u32,
    files: u32,
}

impl List {
    fn add(&mut self, doc: u32, places: &[u32]) {
        put(&mut self.bytes, doc - self.last);
        put(&mut self.bytes, places.len() as u32);
        let mut previous = 0;
        for &place in places {
            put(&mut self.bytes, place - previous);
            previous = place;
        }
        self.last = doc;
        self.files += 1;
    }
}

#[derive(Default)]
pub(super) struct Builder {
    docs: Vec<Doc>,
    lists: HashMap<Box<str>, List>,
    pub bytes: usize,
    pub meanings: Option<Meanings>,
}

impl Builder {
    pub fn add(&mut self, path: PathBuf, modified: u64, size: u64, text: &str) {
        let mut places: HashMap<String, Vec<u32>> = HashMap::new();
        for (place, word) in words(text).enumerate() {
            places.entry(word).or_default().push(place as u32);
        }
        if let Some(meanings) = &mut self.meanings {
            let before = meanings.memory();
            meanings.add(&name(&path), text);
            self.bytes += meanings.memory() - before;
        }
        let doc = self.push(path, modified, size);
        for (word, places) in places {
            self.list(word.into(), doc, &places);
        }
    }

    fn push(&mut self, path: PathBuf, modified: u64, size: u64) -> u32 {
        self.docs.push(Doc { path, modified, size, dead: AtomicBool::new(false) });
        self.docs.len() as u32 - 1
    }

    fn list(&mut self, word: Box<str>, doc: u32, places: &[u32]) {
        let list = self.lists.entry(word).or_default();
        let before = list.bytes.len();
        list.add(doc, places);
        self.bytes += list.bytes.len() - before;
    }

    pub fn len(&self) -> usize {
        self.docs.len()
    }

    pub fn finish(self) -> Segment {
        let mut lists: Vec<_> = self.lists.into_iter().collect();
        lists.sort_unstable_by(|left, right| left.0.cmp(&right.0));
        let mut postings = Vec::with_capacity(self.bytes);
        let words = lists.into_iter().map(|(text, list)| {
            let start = postings.len() as u32;
            postings.extend(list.bytes);
            Word { text, start, files: list.files }
        }).collect();
        Segment { docs: self.docs, words, postings, meanings: RwLock::new(self.meanings.map(Arc::new)) }
    }
}

/// The name as words, without its extension.
pub(super) fn name(path: &Path) -> String {
    path.file_stem().unwrap_or_default().to_string_lossy().into_owned()
}

/// Files with the places a word was found in.
pub(super) type Found = HashMap<u32, Vec<u32>>;

impl Segment {
    pub fn live(&self, doc: usize) -> bool {
        !self.docs[doc].dead.load(Ordering::Relaxed)
    }

    pub fn meanings(&self) -> Option<Arc<Meanings>> {
        self.meanings.read().unwrap().clone()
    }

    pub fn set_meanings(&self, meanings: Option<Meanings>) {
        *self.meanings.write().unwrap() = meanings.map(Arc::new);
    }

    pub fn memory(&self) -> usize {
        self.meanings().map_or(0, |meanings| meanings.memory())
            + self.postings.len()
            + self.words.iter().map(|word| word.text.len() + size_of::<Word>()).sum::<usize>()
            + self.docs.iter().map(|doc| doc.path.as_os_str().len() + size_of::<Doc>()).sum::<usize>()
    }

    fn visit(&self, word: &Word, mut each: impl FnMut(u32, Vec<u32>)) {
        let mut bytes = &self.postings[word.start as usize..];
        let mut doc = 0;
        for _ in 0..word.files {
            let (Some(step), Some(count)) = (take(&mut bytes), take(&mut bytes)) else { return };
            doc += step;
            let mut place = 0;
            let mut places = Vec::with_capacity(count.min(1024) as usize);
            for _ in 0..count {
                let Some(step) = take(&mut bytes) else { return };
                place += step;
                places.push(place);
            }
            each(doc, places);
        }
    }

    /// Every live file with a word that `accept` allows, starting the scan at `from`.
    pub fn find(&self, from: &str, accept: impl Fn(&str) -> Option<bool>) -> Found {
        let mut found = Found::new();
        let start = self.words.partition_point(|word| &*word.text < from);
        for word in &self.words[start..] {
            match accept(&word.text) {
                None => break,
                Some(false) => {}
                Some(true) => self.visit(word, |doc, places| {
                    if (doc as usize) < self.docs.len() && self.live(doc as usize) {
                        found.entry(doc).or_default().extend(places);
                    }
                }),
            }
        }
        found
    }

    /// The live files with a word that `accept` allows, each once.
    pub fn having(&self, from: &str, accept: impl Fn(&str) -> Option<bool>) -> Vec<u32> {
        let start = self.words.partition_point(|word| &*word.text < from);
        let mut found = Vec::new();
        for word in &self.words[start..] {
            match accept(&word.text) {
                None => break,
                Some(false) => continue,
                Some(true) => {}
            }
            let mut bytes = &self.postings[word.start as usize..];
            let mut doc = 0;
            'files: for _ in 0..word.files {
                let (Some(step), Some(count)) = (take(&mut bytes), take(&mut bytes)) else { break };
                doc += step;
                for _ in 0..count {
                    // A place ends at the first byte without the high bit.
                    let Some(end) = bytes.iter().position(|byte| byte & 0x80 == 0) else { break 'files };
                    bytes = &bytes[end + 1..];
                }
                if (doc as usize) < self.docs.len() && self.live(doc as usize) { found.push(doc); }
            }
        }
        found.sort_unstable();
        found.dedup();
        found
    }

    /// Join parts and leave out files that are gone.
    pub fn merge(parts: &[std::sync::Arc<Self>]) -> Self {
        let mut builder = Builder::default();
        let meanings: Option<Vec<_>> = parts.iter().map(|part| part.meanings()).collect();
        builder.meanings = meanings.map(|meanings| {
            let mut joined = Meanings::default();
            for (part, meanings) in parts.iter().zip(meanings) {
                (0..part.docs.len()).filter(|doc| part.live(*doc)).for_each(|doc| joined.copy(&meanings, doc));
            }
            joined
        });
        for part in parts {
            let ids: Vec<_> = part.docs.iter().enumerate().map(|(index, doc)| {
                part.live(index).then(|| builder.push(doc.path.clone(), doc.modified, doc.size))
            }).collect();
            for word in &part.words {
                part.visit(word, |doc, places| {
                    if let Some(Some(id)) = ids.get(doc as usize) {
                        builder.list(word.text.clone(), *id, &places);
                    }
                });
            }
        }
        builder.finish()
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        let mut out = Vec::with_capacity(self.postings.len() + self.words.len() * 16 + self.docs.len() * 80);
        let text = |out: &mut Vec<u8>, value: &str| {
            put(out, value.len() as u32);
            out.extend(value.as_bytes());
        };
        put(&mut out, self.docs.len() as u32);
        for doc in &self.docs {
            // The index only takes paths that are valid text.
            text(&mut out, doc.path.to_str().unwrap_or_default());
            out.extend(doc.modified.to_le_bytes());
            out.extend(doc.size.to_le_bytes());
        }
        put(&mut out, self.words.len() as u32);
        for word in &self.words {
            text(&mut out, &word.text);
            put(&mut out, word.start);
            put(&mut out, word.files);
        }
        put(&mut out, self.postings.len() as u32);
        out.extend(&self.postings);
        let folder = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        let mut file = tempfile::NamedTempFile::new_in(folder)?;
        file.write_all(MAGIC)?;
        file.write_all(&checksum(&out).to_le_bytes())?;
        file.write_all(&out)?;
        file.persist(path).map_err(|error| error.error)?;
        Ok(())
    }

    pub fn load(path: &Path) -> Option<Self> {
        let mut bytes = Vec::new();
        fs::File::open(path).ok()?.take(MAX_SEGMENT).read_to_end(&mut bytes).ok()?;
        let (sum, body) = bytes.strip_prefix(MAGIC)?.split_first_chunk::<8>()?;
        if u64::from_le_bytes(*sum) != checksum(body) {
            return None;
        }
        let mut body = body;
        fn text<'a>(body: &mut &'a [u8]) -> Option<&'a str> {
            let length = take(body)? as usize;
            let (value, rest) = body.split_at_checked(length)?;
            *body = rest;
            std::str::from_utf8(value).ok()
        }
        fn number(body: &mut &[u8]) -> Option<u64> {
            let (value, rest) = body.split_first_chunk::<8>()?;
            *body = rest;
            Some(u64::from_le_bytes(*value))
        }
        let mut docs = Vec::new();
        for _ in 0..take(&mut body)? {
            docs.push(Doc { path: text(&mut body)?.into(), modified: number(&mut body)?, size: number(&mut body)?, dead: AtomicBool::new(false) });
        }
        let mut words = Vec::new();
        for _ in 0..take(&mut body)? {
            words.push(Word { text: text(&mut body)?.into(), start: take(&mut body)?, files: take(&mut body)? });
        }
        let length = take(&mut body)? as usize;
        if body.len() != length || words.iter().any(|word| word.start as usize > length) {
            return None;
        }
        Some(Self { docs, words, postings: body.to_vec(), meanings: RwLock::default() })
    }
}

pub(super) fn checksum(bytes: &[u8]) -> u64 {
    use sha2::{Digest, Sha256};
    u64::from_le_bytes(Sha256::digest(bytes)[..8].try_into().unwrap())
}
