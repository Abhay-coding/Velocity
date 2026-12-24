//! What an archive holds, and single files out of it.
use std::{
    fs::{File, Metadata},
    io::{self, Write},
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, SystemTime},
};

use anyhow::{Context, Result};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN,
    FILE_ATTRIBUTE_REPARSE_POINT,
};

use super::{
    disc, engines,
    unpack::{guarded, Switches},
};

const UNAVAILABLE: u32 = FILE_ATTRIBUTE_REPARSE_POINT
    | FILE_ATTRIBUTE_OFFLINE
    | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
    | FILE_ATTRIBUTE_RECALL_ON_OPEN;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Member {
    pub index: usize,
    pub name: String,
    pub folder: bool,
    pub encrypted: bool,
    /// None when only unpacking can tell.
    pub size: Option<u64>,
    /// None when the archive packs several files together.
    pub packed: Option<u64>,
    /// Seconds since 1970.
    pub modified: Option<u64>,
    pub crc: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Stamp(u64, SystemTime, u64);

impl Archive {
    /// The archive is one file and has not changed.
    pub fn is(&self, stamp: Stamp) -> bool {
        matches!(self.volumes.as_slice(), [(_, known)] if *known == stamp)
    }

    /// Nothing has written to the archive since it was read.
    pub fn current(&self) -> bool {
        volumes(&self.path).is_ok_and(|volumes| volumes == self.volumes)
    }

    pub fn bytes(&self) -> u64 {
        self.volumes.iter().map(|(_, stamp)| stamp.0).sum()
    }

    #[cfg(test)]
    pub fn fake(members: Vec<Member>) -> Self {
        Self { members, ..Self::default() }
    }
}

impl Stamp {
    pub fn size(self) -> u64 {
        self.0
    }

    fn from_metadata(metadata: &Metadata) -> io::Result<Self> {
        Ok(Self(
            metadata.len(),
            metadata.modified()?,
            metadata.creation_time(),
        ))
    }
}

#[derive(Clone, Default)]
pub(super) struct Archive {
    pub path: PathBuf,
    pub members: Vec<Member>,
    pub skipped: usize,
    /// All files of the archive. None of them may change while it is shown.
    volumes: Vec<(PathBuf, Stamp)>,
}

pub(super) fn available(metadata: &Metadata) -> bool {
    metadata.file_attributes() & UNAVAILABLE == 0
}

pub(super) fn is_zip(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
}

pub(super) fn stamp(path: &Path) -> Option<Stamp> {
    let metadata = path.symlink_metadata().ok()?;
    (metadata.is_file() && available(&metadata))
        .then(|| Stamp::from_metadata(&metadata).ok())
        .flatten()
}

fn volumes(path: &Path) -> Result<Vec<(PathBuf, Stamp)>> {
    disc::parts(path)?
        .into_iter()
        .map(|part| {
            let stamp = stamp(&part).with_context(|| format!("{} is unavailable or is a link", part.display()))?;
            Ok((part, stamp))
        })
        .collect()
}

pub(super) fn list(path: PathBuf, switches: &Switches) -> Result<Archive> {
    let volumes = volumes(&path)?;
    let (members, skipped) = guarded(|| engines::members(&path, switches))?;
    Ok(Archive { path, members, skipped, volumes })
}

pub(super) fn safe_name(name: &str) -> bool {
    name.len() <= 4096 && name.split('/').count() <= 32 && name.split('/').all(safe_part)
}

/// One file or folder name that Windows can store as it is written.
pub(super) fn safe_part(part: &str) -> bool {
    if part.is_empty() || part.ends_with(['.', ' ']) || part.encode_utf16().count() > 255 ||
        part.chars().any(|ch| ch.is_control() || matches!(ch, ':' | '<' | '>' | '"' | '|' | '?' | '*' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')) {
        return false;
    }
    let stem = part.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
    !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        && !stem.strip_prefix("COM").or_else(|| stem.strip_prefix("LPT")).is_some_and(|suffix| {
            matches!(suffix, "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
        })
}

/// Takes the data of one file, up to a limit.
struct Bounded<T: Write> {
    output: T,
    written: Arc<AtomicU64>,
    limit: u64,
    /// The archive names no size, so the limit is ours.
    open: bool,
    switches: Switches,
}

pub(super) const TOO_LONG: &str = "It is too large for a preview. Extract it to open it";

impl<T: Write> Write for Bounded<T> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.switches.stopped() {
            return Err(io::Error::other(if self.switches.cancel.load(Ordering::Acquire) { "Canceled" } else { TOO_LONG }));
        }
        let written = self.written.fetch_add(bytes.len() as u64, Ordering::Relaxed) + bytes.len() as u64;
        if written > self.limit {
            return Err(io::Error::other(if self.open { TOO_LONG } else { "Damaged. It holds more than the archive says" }));
        }
        self.output.write_all(bytes)?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.output.flush()
    }
}

fn copy_member(archive: &Archive, member: &Member, switches: &Switches, limit: u64, output: impl Write + 'static) -> Result<()> {
    anyhow::ensure!(!member.folder && safe_name(&member.name), "Choose a file");
    anyhow::ensure!(!member.encrypted || !switches.secret.is_empty(), super::unpack::LOCKED);
    anyhow::ensure!(archive.current(), "The archive changed. Refresh and select the file again");
    let written = Arc::new(AtomicU64::new(0));
    let limit = limit.min(member.size.unwrap_or(u64::MAX));
    let output = Bounded { output, written: written.clone(), limit, open: member.size.is_none(), switches: switches.clone() };
    let result = guarded(|| engines::member(&archive.path, member, switches, Box::new(output)));
    anyhow::ensure!(!switches.cancel.load(Ordering::Acquire), "Canceled");
    result?;
    let written = written.load(Ordering::Relaxed);
    anyhow::ensure!(member.size.is_none_or(|size| size == written), "Damaged. It holds less than the archive says");
    Ok(())
}

/// Unpacks one file into a new, empty folder.
pub(super) fn take(archive: &Archive, member: &Member, switches: &Switches, folder: &Path, most: u64) -> Result<PathBuf> {
    let path = folder.join(member.name.rsplit('/').next().unwrap_or_default());
    let file = File::create_new(&path)?;
    copy_member(archive, member, switches, most, file.try_clone()?)?;
    super::unpack::mark(&archive.path, &path);
    if let Some(time) = member.modified {
        let _ = file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(time));
    }
    Ok(path)
}
