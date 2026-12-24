//! The files of an archive as one piece, also when it was split into parts.
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    os::windows::fs::FileExt,
    path::{Path, PathBuf},
    sync::{atomic::Ordering, Arc},
};

use anyhow::{bail, ensure, Context, Result};

use super::unpack::Switches;
use crate::file_jobs;

enum Piece {
    File(File),
    Bytes(Vec<u8>),
}

/// Several workers can read it at once. It stops when the job does.
pub(super) struct Disc {
    /// Every piece with the place where it starts.
    pieces: Arc<Vec<(u64, Piece)>>,
    switches: Switches,
    length: u64,
    position: u64,
    /// Data around the last small read, so headers do not cost one read each.
    near: Vec<u8>,
    near_at: u64,
}

impl Disc {
    pub fn open(parts: &[PathBuf], switches: &Switches) -> Result<Self> {
        let mut pieces = Vec::with_capacity(parts.len());
        let mut length = 0;
        for part in parts {
            let file = file_jobs::source_file(part)?;
            let size = file.metadata()?.len();
            pieces.push((length, Piece::File(file)));
            length += size;
        }
        Ok(Self { pieces: Arc::new(pieces), switches: switches.clone(), length, position: 0, near: vec![], near_at: 0 })
    }

    pub fn length(&self) -> u64 {
        self.length
    }

    /// Where the parts begin.
    pub fn starts(&self) -> Vec<u64> {
        self.pieces.iter().map(|(start, _)| *start).collect()
    }

    /// The same data with something new behind it.
    pub fn followed_by(self, bytes: Vec<u8>) -> Self {
        let Ok(mut pieces) = Arc::try_unwrap(self.pieces) else { unreachable!("nothing else reads yet") };
        let length = self.length + bytes.len() as u64;
        pieces.push((self.length, Piece::Bytes(bytes)));
        Self { pieces: Arc::new(pieces), switches: self.switches, length, position: 0, near: vec![], near_at: 0 }
    }

    fn read_at(&self, output: &mut [u8], at: u64) -> io::Result<usize> {
        // Empty parts share their start with the next one, which has the data.
        let mut index = self.pieces.partition_point(|(start, _)| *start <= at).saturating_sub(1);
        while let Some((start, piece)) = self.pieces.get(index) {
            let end = self.pieces.get(index + 1).map_or(self.length, |(next, _)| *next);
            let count = usize::try_from(end.saturating_sub(at)).unwrap_or(usize::MAX).min(output.len());
            if count > 0 {
                return match piece {
                    Piece::File(file) => file.seek_read(&mut output[..count], at - start),
                    Piece::Bytes(bytes) => {
                        let from = (at - start) as usize;
                        output[..count].copy_from_slice(&bytes[from..from + count]);
                        Ok(count)
                    }
                };
            }
            index += 1;
        }
        Ok(0)
    }
}

impl Clone for Disc {
    fn clone(&self) -> Self {
        Self { pieces: self.pieces.clone(), switches: self.switches.clone(), near: vec![], ..*self }
    }
}

impl Read for Disc {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        const NEAR: usize = 64 * 1024;
        if self.switches.cancel.load(Ordering::Acquire) {
            return Err(io::Error::other("Canceled"));
        }
        let cached = |disc: &Self| disc.position.checked_sub(disc.near_at).filter(|&at| at < disc.near.len() as u64);
        let count = if output.len() >= NEAR && cached(self).is_none() {
            self.read_at(output, self.position)?
        } else {
            if cached(self).is_none() {
                let mut near = std::mem::take(&mut self.near);
                near.resize(NEAR, 0);
                let count = self.read_at(&mut near, self.position)?;
                near.truncate(count);
                self.near = near;
                self.near_at = self.position;
            }
            let rest = cached(self).map_or(&[][..], |at| &self.near[at as usize..]);
            let count = rest.len().min(output.len());
            output[..count].copy_from_slice(&rest[..count]);
            count
        };
        self.position += count as u64;
        Ok(count)
    }
}

impl Seek for Disc {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let place = match to {
            SeekFrom::Start(place) => Some(place),
            SeekFrom::End(step) => self.length.checked_add_signed(step),
            SeekFrom::Current(step) => self.position.checked_add_signed(step),
        };
        self.position = place.ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        Ok(self.position)
    }
}

/// The number at the end of names like `trip.7z.003`, and the name without it.
pub(super) fn numbered(name: &str) -> Option<(&str, usize)> {
    let (rest, digits) = name.rsplit_once('.')?;
    let number = digits.len() >= 3 && digits.bytes().all(|digit| digit.is_ascii_digit());
    (number && !rest.is_empty()).then(|| digits.parse().ok()).flatten().filter(|&number| number > 0).map(|number| (rest, number))
}

/// The number of names like `trip.z02`.
fn spanned(name: &str) -> Option<(&str, usize)> {
    let (rest, ext) = name.rsplit_once('.')?;
    let digits = ext.strip_prefix(['z', 'Z'])?;
    let number = digits.len() >= 2 && digits.bytes().all(|digit| digit.is_ascii_digit());
    number.then(|| digits.parse().ok()).flatten().filter(|&number| number > 0).map(|number| (rest, number))
}

pub(super) fn missing(name: &str) -> anyhow::Error {
    anyhow::anyhow!("{name} is missing. Put all parts of this archive in one folder")
}

/// The name after the last part of a set: `trip.7z.004`, `trip.part4.rar` or `trip.r02`.
pub(super) fn next(parts: &[PathBuf]) -> Option<String> {
    let name = parts.last()?.file_name()?.to_string_lossy().into_owned();
    let (stem, ext) = name.rsplit_once('.')?;
    let after = |digits: &str| Some(format!("{:0width$}", digits.parse::<u32>().ok()? + 1, width = digits.len()));
    if numbered(&name).is_some() {
        return Some(format!("{stem}.{}", after(ext)?));
    }
    let digits = stem.len() - stem.trim_end_matches(|letter: char| letter.is_ascii_digit()).len();
    let (front, digits) = stem.split_at(stem.len() - digits);
    if front.to_ascii_lowercase().ends_with(".part") && !digits.is_empty() {
        return Some(format!("{front}{}.{ext}", after(digits)?));
    }
    match ext.to_ascii_lowercase().strip_prefix('r')? {
        "ar" => Some(format!("{stem}.r00")),
        digits => Some(format!("{stem}.r{}", after(digits)?)),
    }
}

/// All files that belong to one archive, in the order of their data.
pub(super) fn parts(path: &Path) -> Result<Vec<PathBuf>> {
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    if let Some((base, chosen)) = numbered(&name) {
        let digits = name.len() - base.len() - 1;
        let part = |number: usize| path.with_file_name(format!("{base}.{number:0digits$}"));
        let last = (chosen..).take_while(|&number| part(number + 1).is_file()).last().unwrap_or(chosen);
        // A gap is only known to be one when a later part is there.
        let last = (last + 1..last + 20).filter(|&number| part(number).is_file()).last().unwrap_or(last);
        let parts: Vec<_> = (1..=last).map(part).collect();
        if let Some(gap) = parts.iter().find(|part| !part.is_file()) {
            return Err(missing(&gap.file_name().unwrap_or_default().to_string_lossy()));
        }
        return Ok(parts);
    }
    let lower = name.to_ascii_lowercase();
    let set = spanned(&name).map(|(base, _)| base).or_else(|| lower.ends_with(".zip").then(|| &name[..name.len() - 4]));
    if let Some(base) = set {
        let end = if lower.ends_with(".zip") { path.to_owned() } else { path.with_file_name(format!("{base}.zip")) };
        if !end.is_file() {
            return Err(missing(&format!("{base}.zip")));
        }
        let before = super::zipfile::earlier_parts(&end)?;
        let mut parts = Vec::with_capacity(before + 1);
        for number in 1..=before {
            let name = format!("{base}.z{number:02}");
            let part = path.with_file_name(&name);
            if !part.is_file() {
                return Err(missing(&name));
            }
            parts.push(part);
        }
        parts.push(end);
        return Ok(parts);
    }
    let old_rar = lower.rsplit_once('.').is_some_and(|(_, ext)| {
        ext == "rar" || (ext.len() == 3 && ext.starts_with('r') && ext[1..].bytes().all(|digit| digit.is_ascii_digit()))
    });
    if old_rar { rar_volumes(path) } else { Ok(vec![path.to_owned()]) }
}

fn rar_volumes(path: &Path) -> Result<Vec<PathBuf>> {
    let name = path.file_name().context("Invalid RAR filename")?.to_string_lossy().into_owned();
    let lower = name.to_ascii_lowercase();
    let stem = lower.rsplit_once('.').context("Invalid RAR filename")?.0;
    let split = |stem: &str| -> Option<(usize, u32)> {
        let (base, number) = stem.rsplit_once(".part")?;
        (!number.is_empty() && number.bytes().all(|digit| digit.is_ascii_digit())).then_some(())?;
        Some((base.len(), number.parse().ok()?))
    };
    let new = split(stem);
    let parent = path.parent().context("RAR has no containing folder")?;
    let mut volumes = Vec::new();
    for entry in std::fs::read_dir(parent)?.take(75_000) {
        let entry = entry?;
        let other = entry.file_name().to_string_lossy().to_ascii_lowercase();
        let Some((base, ext)) = other.rsplit_once('.') else { continue };
        let number = match new {
            Some((length, _)) => {
                split(base).filter(|(other, _)| ext == "rar" && base[..*other] == stem[..length]).map(|(_, number)| number)
            }
            None if base != stem => None,
            None if ext == "rar" => Some(1),
            None => ext.strip_prefix('r').filter(|digits| digits.len() == 2).and_then(|digits| digits.parse().ok()).map(|index: u32| index + 2),
        };
        volumes.extend(number.map(|number| (number, entry.path())));
    }
    volumes.sort_unstable_by_key(|volume| volume.0);
    ensure!(!volumes.is_empty(), "This archive is no longer there");
    for (position, (number, _)) in volumes.iter().enumerate() {
        let wanted = position as u32 + 1;
        if *number > wanted {
            return Err(missing(&match new {
                Some((length, _)) => {
                    let digits = stem.len() - length - ".part".len();
                    format!("{}.part{wanted:0digits$}.rar", &name[..length])
                }
                None if wanted == 1 => format!("{}.rar", &name[..stem.len()]),
                None => format!("{}.r{:02}", &name[..stem.len()], wanted - 2),
            }));
        }
        if *number < wanted {
            bail!("Part {number} of this archive is there twice");
        }
    }
    Ok(volumes.into_iter().map(|(_, path)| path).collect())
}
