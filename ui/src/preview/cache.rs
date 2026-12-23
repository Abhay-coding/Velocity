//! One byte-limited store for finished previews and rendered pages.
use std::{
    collections::HashMap,
    fs::Metadata,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
};

use super::{Loaded, Pixels};

const LIMIT: usize = 96 * 1024 * 1024;

/// A file as it was when it was read. Any edit gives a different key.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct FileKey {
    pub path: PathBuf,
    size: u64,
    modified: u64,
    created: u64,
}

impl FileKey {
    pub fn new(path: &Path, metadata: &Metadata) -> Self {
        Self {
            path: path.to_owned(),
            size: metadata.len(),
            modified: metadata.last_write_time(),
            created: metadata.creation_time(),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum Key {
    File(FileKey),
    Page(FileKey, u32, u32),
}

#[derive(Clone)]
enum Value {
    File(Loaded),
    Page(Pixels),
}

struct Entry {
    value: Value,
    cost: usize,
    used: u64,
}

struct Store {
    entries: HashMap<Key, Entry>,
    bytes: usize,
    clock: u64,
    limit: usize,
}

static STORE: LazyLock<Mutex<Store>> = LazyLock::new(|| Mutex::new(Store::new(LIMIT)));

impl Store {
    fn new(limit: usize) -> Self {
        Self { entries: HashMap::new(), bytes: 0, clock: 0, limit }
    }

    fn get(&mut self, key: &Key) -> Option<Value> {
        self.clock += 1;
        let entry = self.entries.get_mut(key)?;
        entry.used = self.clock;
        Some(entry.value.clone())
    }

    fn put(&mut self, key: Key, value: Value, cost: usize) {
        // One huge item must not empty the whole cache.
        if cost > self.limit / 2 {
            return;
        }
        self.clock += 1;
        let entry = Entry { value, cost, used: self.clock };
        if let Some(old) = self.entries.insert(key, entry) {
            self.bytes -= old.cost;
        }
        self.bytes += cost;
        while self.bytes > self.limit {
            let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.used)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            if let Some(entry) = self.entries.remove(&oldest) {
                self.bytes -= entry.cost;
            }
        }
    }
}

pub(super) fn file(key: &FileKey) -> Option<Loaded> {
    match STORE.lock().unwrap().get(&Key::File(key.clone()))? {
        Value::File(loaded) => Some(loaded),
        Value::Page(_) => None,
    }
}

pub(super) fn keep_file(key: FileKey, loaded: &Loaded) {
    let cost = loaded.cost();
    STORE.lock().unwrap().put(Key::File(key), Value::File(loaded.clone()), cost);
}

pub(super) fn page(key: &FileKey, page: u32, width: u32) -> Option<Pixels> {
    match STORE.lock().unwrap().get(&Key::Page(key.clone(), page, width))? {
        Value::Page(pixels) => Some(pixels),
        Value::File(_) => None,
    }
}

pub(super) fn keep_page(key: FileKey, page: u32, width: u32, pixels: Pixels) {
    let cost = pixels.as_bytes().len();
    STORE.lock().unwrap().put(Key::Page(key, page, width), Value::Page(pixels), cost);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_stays_inside_its_byte_limit_and_drops_the_oldest() {
        let file = FileKey { path: "C:\\a.pdf".into(), size: 1, modified: 1, created: 1 };
        let key = |page| Key::Page(file.clone(), page, 100);
        let page = || Value::Page(Pixels::new(10, 10));
        let mut store = Store::new(1000);
        store.put(key(1), page(), 400);
        store.put(key(2), page(), 400);
        assert!(store.get(&key(1)).is_some());
        store.put(key(3), page(), 400);
        assert!(store.bytes <= 1000);
        assert!(store.get(&key(2)).is_none(), "The least recently used page goes first");
        assert!(store.get(&key(1)).is_some() && store.get(&key(3)).is_some());
        store.put(key(4), page(), 900);
        assert!(store.get(&key(4)).is_none(), "Oversized items are not kept");
        let edited = FileKey { modified: 2, ..file.clone() };
        assert!(store.get(&Key::Page(edited, 1, 100)).is_none());
    }
}
