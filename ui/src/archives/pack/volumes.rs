//! An archive in parts of a fixed size, written as if it was one file.
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Seek, SeekFrom, Write},
    os::windows::fs::FileExt,
    path::{Path, PathBuf},
};

pub(in crate::archives) struct Volumes {
    folder: PathBuf,
    name: String,
    /// None keeps everything in one file.
    part: Option<u64>,
    files: Vec<(PathBuf, File)>,
    at: u64,
    length: u64,
}

impl Volumes {
    pub fn new(folder: &Path, name: &str, part: Option<u64>) -> Self {
        Self { folder: folder.into(), name: name.into(), part, files: vec![], at: 0, length: 0 }
    }

    fn file(&mut self, index: usize) -> io::Result<&File> {
        while self.files.len() <= index {
            if self.files.len() as u64 >= super::MOST_PARTS {
                return Err(io::Error::other(super::TOO_MANY));
            }
            let name = if self.part.is_some() { format!("{}.{:03}", self.name, self.files.len() + 1) } else { self.name.clone() };
            let path = self.folder.join(name);
            let file = OpenOptions::new().write(true).create_new(true).open(&path)?;
            self.files.push((path, file));
        }
        Ok(&self.files[index].1)
    }

    /// Forgets everything behind this place.
    pub fn cut(&mut self, length: u64) {
        self.length = length;
    }

    /// Makes sure that everything is on the drive. Returns the parts in order.
    pub fn finish(mut self) -> io::Result<Vec<PathBuf>> {
        let part = self.part.unwrap_or(u64::MAX);
        let count = self.length.div_ceil(part).max(1) as usize;
        self.file(count - 1)?;
        for (path, file) in self.files.drain(count..) {
            drop(file);
            fs::remove_file(path)?;
        }
        for (index, (_, file)) in self.files.iter().enumerate() {
            file.set_len((self.length - index as u64 * part).min(part))?;
            file.sync_all()?;
        }
        Ok(self.files.into_iter().map(|(path, _)| path).collect())
    }
}

impl Write for Volumes {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let part = self.part.unwrap_or(u64::MAX);
        let (index, at) = ((self.at / part) as usize, self.at % part);
        let count = bytes.len().min(usize::try_from(part - at).unwrap_or(usize::MAX));
        let count = self.file(index)?.seek_write(&bytes[..count], at)?;
        self.at += count as u64;
        self.length = self.length.max(self.at);
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for Volumes {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let place = match to {
            SeekFrom::Start(place) => Some(place),
            SeekFrom::End(step) => self.length.checked_add_signed(step),
            SeekFrom::Current(step) => self.at.checked_add_signed(step),
        };
        self.at = place.ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        Ok(self.at)
    }
}
