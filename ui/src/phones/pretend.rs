//! A folder that acts like a phone, with a cable that tests can pull.
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicI64, Ordering},
        Arc, Mutex,
    },
    time::UNIX_EPOCH,
};

use super::{gone, Item};

#[derive(Clone)]
pub(crate) struct Phone {
    name: String,
    folder: PathBuf,
    /// Bytes until the cable is pulled.
    left: Arc<AtomicI64>,
}

static PHONES: Mutex<Vec<Phone>> = Mutex::new(Vec::new());

/// Connects a phone. The folders in `folder` are its storages.
pub(crate) fn connect(name: &str, folder: &Path) -> Phone {
    let phone = Phone { name: name.into(), folder: folder.into(), left: Arc::new(AtomicI64::new(i64::MAX)) };
    let mut all = PHONES.lock().unwrap();
    all.retain(|old| old.name != name);
    all.push(phone.clone());
    phone
}

pub(super) fn names() -> Vec<String> {
    let all = PHONES.lock().unwrap();
    all.iter().filter(|phone| phone.plugged()).map(|phone| phone.name.clone()).collect()
}

pub(super) fn find(name: &str) -> Option<Phone> {
    PHONES.lock().unwrap().iter().find(|phone| phone.name == name && phone.plugged()).cloned()
}

impl Phone {
    /// Pulls the cable after so many more bytes.
    #[cfg(test)]
    pub fn pull_after(&self, bytes: i64) {
        self.left.store(bytes, Ordering::Release);
    }

    fn plugged(&self) -> bool {
        self.left.load(Ordering::Acquire) > 0
    }

    fn at(&self, id: &str) -> io::Result<PathBuf> {
        if self.plugged() { Ok(if id.is_empty() { self.folder.clone() } else { id.into() }) } else { Err(gone()) }
    }

    pub fn children(&self, id: &str) -> io::Result<Vec<Item>> {
        let mut items = Vec::new();
        for entry in fs::read_dir(self.at(id)?)? {
            let entry = entry?;
            let data = entry.metadata()?;
            items.push(Item {
                id: entry.path().to_string_lossy().into_owned(),
                name: entry.file_name().to_string_lossy().into_owned(),
                folder: data.is_dir(),
                size: (!data.is_dir()).then_some(data.len()),
                modified: data.modified()?.duration_since(UNIX_EPOCH).ok().map(|time| time.as_secs()),
            });
        }
        Ok(items)
    }

    pub fn read(&self, id: &str, take: &mut dyn FnMut(&[u8]) -> io::Result<()>) -> io::Result<()> {
        for bytes in fs::read(self.at(id)?)?.chunks(4096) {
            if self.left.fetch_sub(bytes.len() as i64, Ordering::AcqRel) <= bytes.len() as i64 {
                return Err(gone());
            }
            take(bytes)?;
        }
        Ok(())
    }

    pub fn whole(&self, id: &str) -> Option<Vec<u8>> {
        fs::read(self.at(id).ok()?).ok()
    }
}
