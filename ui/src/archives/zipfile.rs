//! The directory of a ZIP file: reading it exactly as it is stored, and writing a new one.
//!
//! The `zip` crate unpacks the data. It gets a directory of our own, because it cannot say how names
//! were stored, drops entries with equal names and does not read split sets.
use std::{
    collections::HashSet,
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{ensure, Context, Result};
use flate2::{write::DeflateEncoder, Compression};

use super::{
    disc::Disc,
    names::Encoding,
    unpack::{from_filetime, from_unix},
};
use crate::file_jobs;

const LOCAL: u32 = 0x0403_4b50;
const CENTRAL: u32 = 0x0201_4b50;
const END: u32 = 0x0605_4b50;
const END_64: u32 = 0x0606_4b50;
const LOCATOR_64: u32 = 0x0706_4b50;
const DESCRIPTOR: u32 = 0x0807_4b50;
/// The end record and the longest comment.
const TAIL: u64 = 22 + 65_535;
const FULL: u32 = u32::MAX;

pub(super) const STORED: u16 = 0;
pub(super) const DEFLATED: u16 = 8;
pub(super) const AES: u16 = 99;
pub(super) const ENCRYPTED: u16 = 1;
const DESCRIBED: u16 = 1 << 3;
pub(super) const UTF8: u16 = 1 << 11;

/// One entry as the directory stores it.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Record {
    pub made_by: u16,
    pub flags: u16,
    pub method: u16,
    /// Date and time in the old form, in local time.
    pub time: u32,
    pub crc: u32,
    pub packed: u64,
    pub size: u64,
    pub internal: u16,
    pub attributes: u32,
    /// Where its local header starts, counted from the first byte of the first part.
    pub offset: u64,
    pub name: Vec<u8>,
    /// Extra fields without the ZIP64 one, which only repeats sizes.
    pub extra: Vec<u8>,
    pub comment: Vec<u8>,
}

/// One entry in a form that the app can use.
#[derive(Clone, Debug)]
pub(super) struct Entry {
    pub record: Record,
    pub name: String,
    pub folder: bool,
    /// A link or a device.
    pub special: bool,
    pub modified: Option<SystemTime>,
}

impl Entry {
    pub fn encrypted(&self) -> bool {
        self.record.flags & ENCRYPTED != 0
    }

    /// Strong encryption proves a password with far more certainty than the old kind.
    pub fn aes(&self) -> bool {
        self.record.method == AES
    }
}

#[derive(Clone, Default)]
pub(super) struct Directory {
    pub entries: Vec<Entry>,
    pub comment: Vec<u8>,
    /// Where the data ends and the directory starts.
    pub start: u64,
}

/// Reads numbers from the front of a record.
struct Fields<'a>(&'a [u8]);

impl<'a> Fields<'a> {
    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let (now, rest) = self.0.split_at_checked(count)?;
        self.0 = rest;
        Some(now)
    }
    fn u16(&mut self) -> Option<u16> {
        self.take(2).map(|bytes| u16::from_le_bytes(bytes.try_into().unwrap()))
    }
    fn u32(&mut self) -> Option<u32> {
        self.take(4).map(|bytes| u32::from_le_bytes(bytes.try_into().unwrap()))
    }
    fn u64(&mut self) -> Option<u64> {
        self.take(8).map(|bytes| u64::from_le_bytes(bytes.try_into().unwrap()))
    }
}

/// The parts of the extra data with their numbers.
fn extras(extra: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
    let mut fields = Fields(extra);
    std::iter::from_fn(move || {
        let id = fields.u16()?;
        let size = fields.u16()?;
        Some((id, fields.take(size.into())?))
    })
}

fn put_extra(extra: &mut Vec<u8>, id: u16, data: &[u8]) {
    extra.extend(id.to_le_bytes());
    extra.extend((data.len() as u16).to_le_bytes());
    extra.extend(data);
}

struct End {
    /// The place of the end record.
    at: u64,
    disk: u32,
    directory_disk: u32,
    count: u64,
    size: u64,
    offset: u64,
    comment: Vec<u8>,
}

fn find_end(file: &mut (impl Read + Seek), length: u64) -> Result<Option<End>> {
    let from = length.saturating_sub(TAIL);
    let mut tail = Vec::new();
    file.seek(SeekFrom::Start(from))?;
    Read::by_ref(file).take(TAIL).read_to_end(&mut tail)?;
    let fits = |&at: &usize| {
        tail[at..].starts_with(&END.to_le_bytes())
            && tail.get(at + 20..at + 22).is_some_and(|size| at + 22 + usize::from(u16::from_le_bytes([size[0], size[1]])) <= tail.len())
    };
    let Some(at) = (0..tail.len().saturating_sub(21)).rev().find(fits) else { return Ok(None) };
    let mut fields = Fields(&tail[at + 4..]);
    let read = (|| {
        let (disk, directory_disk) = (fields.u16()?, fields.u16()?);
        let (_, count) = (fields.u16()?, fields.u16()?);
        let (size, offset, comment) = (fields.u32()?, fields.u32()?, fields.u16()?);
        Some(End {
            at: from + at as u64,
            disk: disk.into(),
            directory_disk: directory_disk.into(),
            count: count.into(),
            size: size.into(),
            offset: offset.into(),
            comment: fields.take(comment.into())?.to_vec(),
        })
    })();
    Ok(read)
}

/// How many parts come before this last one.
pub(super) fn earlier_parts(end: &Path) -> Result<usize> {
    let mut file = file_jobs::source_file(end)?;
    let length = file.metadata()?.len();
    let Some(found) = find_end(&mut file, length)? else { return Ok(0) };
    Ok(match found.disk {
        disk if disk == u32::from(u16::MAX) => wide_end(&mut file, &found)?.map_or(0, |(_, disk)| disk as usize),
        disk => disk as usize,
    })
}

/// The larger end record of big archives and the number of the disk that holds it.
fn wide_end(file: &mut (impl Read + Seek), end: &End) -> Result<Option<(u64, u32)>> {
    let Some(at) = end.at.checked_sub(20) else { return Ok(None) };
    let mut locator = [0; 20];
    file.seek(SeekFrom::Start(at))?;
    file.read_exact(&mut locator)?;
    let mut fields = Fields(&locator);
    if fields.u32() != Some(LOCATOR_64) {
        return Ok(None);
    }
    let (Some(_), Some(offset), Some(disks)) = (fields.u32(), fields.u64(), fields.u32()) else { return Ok(None) };
    Ok(Some((offset, disks.saturating_sub(1))))
}

const DAMAGED: &str = "This ZIP file is damaged or incomplete";

/// Reads the directory. The places in it count from the start of the first part.
pub(super) fn read(disc: &mut Disc) -> Result<Directory> {
    let (length, starts) = (disc.length(), disc.starts());
    let mut end = find_end(disc, length)?.context(DAMAGED)?;
    let start_of = |disk: u32| starts.get(disk as usize).copied().or((starts.len() == 1).then_some(0));
    let mut tail_at = end.at;
    if let Some((offset, disk)) = wide_end(disc, &end)? {
        // The locator can be off when something was put in front of the archive.
        let places = [start_of(disk).unwrap_or(0).saturating_add(offset), end.at.saturating_sub(20 + 56)];
        for at in places {
            let mut record = [0; 56];
            disc.seek(SeekFrom::Start(at))?;
            if disc.read_exact(&mut record).is_err() || !record.starts_with(&END_64.to_le_bytes()) {
                continue;
            }
            let mut fields = Fields(&record[16..]);
            let read = (|| Some((fields.u32()?, fields.u32()?, fields.u64()?, fields.u64()?, fields.u64()?, fields.u64()?)))();
            let (_, directory_disk, _, count, size, offset) = read.context(DAMAGED)?;
            (end.directory_disk, end.count, end.size, end.offset) = (directory_disk, count, size, offset);
            tail_at = at;
            break;
        }
    }
    ensure!(end.size <= tail_at, DAMAGED);
    let told = start_of(end.directory_disk).context(DAMAGED)?.saturating_add(end.offset);
    let real = tail_at - end.size;
    let mut sign = [0; 4];
    disc.seek(SeekFrom::Start(told))?;
    let right = end.size == 0 || (told.saturating_add(end.size) <= tail_at && disc.read_exact(&mut sign).is_ok() && sign == CENTRAL.to_le_bytes());
    // Something in front of the archive, like a program that unpacks itself, moves everything.
    let (start, moved) = if right { (told, 0) } else { (real, real.checked_sub(told).context(DAMAGED)?) };

    let mut directory = Vec::new();
    disc.seek(SeekFrom::Start(start))?;
    Read::by_ref(disc).take(end.size).read_to_end(&mut directory)?;
    ensure!(directory.len() as u64 == end.size, DAMAGED);
    let mut fields = Fields(&directory);
    let mut records = Vec::new();
    while fields.0.starts_with(&CENTRAL.to_le_bytes()) {
        let (mut record, disk) = record(&mut fields).context(DAMAGED)?;
        record.offset = start_of(disk).context(DAMAGED)?.saturating_add(record.offset).saturating_add(moved);
        ensure!(record.offset < length, DAMAGED);
        records.push(record);
    }
    // Old programs count only up to 65,535.
    ensure!(records.len() as u64 == end.count || records.len() as u64 & 0xFFFF == end.count, DAMAGED);
    let encoding = Encoding::of(records.iter().filter(|record| record.flags & UTF8 == 0).map(|record| record.name.as_slice()));
    let entries = records.into_iter().map(|record| entry(record, encoding)).collect();
    Ok(Directory { entries, comment: end.comment, start })
}

/// Reads one record and the number of the disk that holds its data.
fn record(fields: &mut Fields<'_>) -> Option<(Record, u32)> {
    fields.u32()?;
    let made_by = fields.u16()?;
    fields.u16()?;
    let (flags, method, time, crc) = (fields.u16()?, fields.u16()?, fields.u32()?, fields.u32()?);
    let (packed, size) = (fields.u32()?, fields.u32()?);
    let (name, extra, comment) = (fields.u16()?, fields.u16()?, fields.u16()?);
    let (disk, internal, attributes, offset) = (fields.u16()?, fields.u16()?, fields.u32()?, fields.u32()?);
    let name = fields.take(name.into())?.to_vec();
    let stored = fields.take(extra.into())?;
    let comment = fields.take(comment.into())?.to_vec();
    let mut record = Record {
        made_by,
        flags,
        method,
        time,
        crc,
        packed: packed.into(),
        size: size.into(),
        internal,
        attributes,
        offset: offset.into(),
        name,
        extra: vec![],
        comment,
    };
    let mut disk = u32::from(disk);
    for (id, data) in extras(stored) {
        if id != 1 {
            put_extra(&mut record.extra, id, data);
            continue;
        }
        // Only the values that did not fit are here, always in this order.
        let mut wide = Fields(data);
        if size == FULL {
            record.size = wide.u64()?;
        }
        if packed == FULL {
            record.packed = wide.u64()?;
        }
        if offset == FULL {
            record.offset = wide.u64()?;
        }
        if disk == u32::from(u16::MAX) {
            disk = wide.u32()?;
        }
    }
    Some((record, disk))
}

fn entry(record: Record, encoding: Encoding) -> Entry {
    let better = extras(&record.extra).find(|(id, _)| *id == 0x7075).and_then(|(_, data)| {
        let mut fields = Fields(data);
        let known = fields.take(1) == Some(&[1]) && fields.u32() == Some(crc32fast::hash(&record.name));
        known.then(|| String::from_utf8(fields.0.to_vec()).ok()).flatten()
    });
    let name = better.unwrap_or_else(|| {
        if record.flags & UTF8 != 0 { String::from_utf8_lossy(&record.name).into_owned() } else { encoding.read(&record.name) }
    });
    let unix = matches!(record.made_by >> 8, 3 | 19);
    let mode = if unix { record.attributes >> 16 & 0o170000 } else { 0 };
    let folder = name.ends_with(['/', '\\']) || mode == 0o040000 || (!unix && record.size == 0 && record.attributes & 0x10 != 0);
    let special = !matches!(mode, 0 | 0o040000 | 0o100000) || (!unix && record.attributes & 0x400 != 0);
    Entry { modified: modified(&record), name, folder, special, record }
}

/// The most exact date that an entry has. The oldest kind is in local time.
fn modified(record: &Record) -> Option<SystemTime> {
    let mut exact = None;
    for (id, data) in extras(&record.extra) {
        let mut fields = Fields(data);
        match id {
            0x000A => {
                fields.u32();
                while let (Some(tag), Some(size)) = (fields.u16(), fields.u16()) {
                    let Some(times) = fields.take(size.into()) else { break };
                    if let (1, Some(time)) = (tag, Fields(times).u64()) {
                        return from_filetime(time);
                    }
                }
            }
            0x5455 if fields.take(1).is_some_and(|flags| flags[0] & 1 != 0) => exact = fields.u32(),
            _ => {}
        }
    }
    match exact {
        Some(seconds) => from_unix((seconds as i32).into(), 0),
        None => from_dos(record.time),
    }
}

fn from_dos(time: u32) -> Option<SystemTime> {
    use chrono::TimeZone;
    let (date, time) = (time >> 16, time & 0xFFFF);
    let year = 1980 + (date >> 9) as i32;
    chrono::Local
        .with_ymd_and_hms(year, date >> 5 & 15, date & 31, time >> 11, time >> 5 & 63, (time & 31) * 2)
        .earliest()
        .map(Into::into)
}

/// The old form cannot hold dates before 1980 or after 2107.
fn to_dos(time: SystemTime) -> u32 {
    use chrono::{Datelike, Timelike};
    let local = chrono::DateTime::<chrono::Local>::from(time);
    match local.year() {
        ..1980 => 1 << 21 | 1 << 16,
        year @ 1980..=2107 => {
            let date = (year as u32 - 1980) << 9 | local.month() << 5 | local.day();
            date << 16 | local.hour() << 11 | local.minute() << 5 | local.second().min(59) / 2
        }
        _ => 127 << 25 | 12 << 21 | 31 << 16,
    }
}

impl Record {
    /// A new entry. Names are always stored in the modern way.
    pub fn new(name: &str, size: u64, attributes: u32, modified: Option<SystemTime>) -> Self {
        let mut extra = Vec::new();
        if let Some(ticks) = modified.and_then(to_filetime) {
            let mut times = vec![0; 4];
            times.extend(1u16.to_le_bytes());
            times.extend(24u16.to_le_bytes());
            for _ in 0..3 {
                times.extend(ticks.to_le_bytes());
            }
            put_extra(&mut extra, 0x000A, &times);
        }
        Self {
            made_by: 63,
            flags: if name.is_ascii() { 0 } else { UTF8 },
            time: to_dos(modified.unwrap_or(UNIX_EPOCH)),
            size,
            attributes,
            name: name.as_bytes().to_vec(),
            extra,
            ..Self::default()
        }
    }

    /// Marks the entry as encrypted with AES-256. `method` says how the data was packed before that.
    pub fn lock(&mut self, method: u16) {
        self.flags |= ENCRYPTED;
        self.method = AES;
        // Version 2 leaves the checksum out, because it would tell something about small files.
        self.crc = 0;
        let mut data = vec![2, 0, b'A', b'E', 3];
        data.extend(method.to_le_bytes());
        put_extra(&mut self.extra, 0x9901, &data);
    }

    pub fn rename(&mut self, name: &str) {
        self.name = name.as_bytes().to_vec();
        self.flags = if name.is_ascii() { self.flags & !UTF8 } else { self.flags | UTF8 };
        self.keep_extras(|id| id != 0x7075);
    }

    fn keep_extras(&mut self, keep: impl Fn(u16) -> bool) {
        let mut kept = Vec::new();
        for (id, data) in extras(&self.extra).filter(|(id, _)| keep(*id)) {
            put_extra(&mut kept, id, data);
        }
        self.extra = kept;
    }

    fn version(&self, wide: bool) -> u16 {
        match self.method {
            AES => 51,
            _ if wide => 45,
            _ => 20,
        }
    }

    /// The header in front of the data. `wide` reserves room for sizes beyond 4 GB, so that they can
    /// still be filled in later.
    pub fn local(&self, wide: bool) -> Vec<u8> {
        let mut extra = Vec::new();
        let (mut packed, mut size) = (self.packed as u32, self.size as u32);
        if wide {
            put_extra(&mut extra, 1, &[self.size.to_le_bytes(), self.packed.to_le_bytes()].concat());
            (packed, size) = (FULL, FULL);
        }
        for (id, data) in extras(&self.extra).filter(|(id, _)| *id == 0x9901) {
            put_extra(&mut extra, id, data);
        }
        let mut out = Vec::with_capacity(30 + self.name.len() + extra.len());
        out.extend(LOCAL.to_le_bytes());
        out.extend(self.version(wide).to_le_bytes());
        out.extend(self.flags.to_le_bytes());
        out.extend(self.method.to_le_bytes());
        for value in [self.time, self.crc, packed, size] {
            out.extend(value.to_le_bytes());
        }
        out.extend((self.name.len() as u16).to_le_bytes());
        out.extend((extra.len() as u16).to_le_bytes());
        out.extend(&self.name);
        out.extend(extra);
        out
    }

    pub fn is_wide(&self) -> bool {
        self.size.max(self.packed) >= FULL.into()
    }

    /// The old encryption checks a password against the time when this is set, so it has to stay.
    pub fn descriptor(&self) -> Option<Vec<u8>> {
        (self.flags & DESCRIBED != 0).then(|| {
            let mut out = DESCRIPTOR.to_le_bytes().to_vec();
            out.extend(self.crc.to_le_bytes());
            if self.is_wide() {
                out.extend(self.packed.to_le_bytes());
                out.extend(self.size.to_le_bytes());
            } else {
                out.extend((self.packed as u32).to_le_bytes());
                out.extend((self.size as u32).to_le_bytes());
            }
            out
        })
    }

    /// Sizes are written in front of copied data, so nothing has to follow it.
    pub fn settle(&mut self) {
        if self.flags & ENCRYPTED == 0 || self.method == AES {
            self.flags &= !DESCRIBED;
        }
    }

    fn central(&self, out: &mut Vec<u8>) {
        let mut wide = Vec::new();
        let mut short = |value: u64| {
            if value >= FULL.into() {
                wide.extend(value.to_le_bytes());
                FULL
            } else {
                value as u32
            }
        };
        let (size, packed, offset) = (short(self.size), short(self.packed), short(self.offset));
        let mut extra = Vec::new();
        if !wide.is_empty() {
            put_extra(&mut extra, 1, &wide);
        }
        extra.extend(&self.extra);
        out.extend(CENTRAL.to_le_bytes());
        for value in [self.made_by, self.version(!wide.is_empty()), self.flags, self.method] {
            out.extend(value.to_le_bytes());
        }
        for value in [self.time, self.crc, packed, size] {
            out.extend(value.to_le_bytes());
        }
        for value in [self.name.len(), extra.len(), self.comment.len()] {
            out.extend((value as u16).to_le_bytes());
        }
        out.extend(0u16.to_le_bytes());
        out.extend(self.internal.to_le_bytes());
        out.extend(self.attributes.to_le_bytes());
        out.extend(offset.to_le_bytes());
        out.extend(&self.name);
        out.extend(extra);
        out.extend(&self.comment);
    }
}

fn to_filetime(time: SystemTime) -> Option<u64> {
    const START: Duration = Duration::from_secs(11_644_473_600);
    let since = match time.duration_since(UNIX_EPOCH) {
        Ok(after) => START.checked_add(after)?,
        Err(before) => START.checked_sub(before.duration())?,
    };
    u64::try_from(since.as_nanos() / 100).ok()
}

/// Everything after the data: the directory and the end records. `start` is where it begins.
pub(super) fn ending<'a>(records: impl Iterator<Item = &'a Record>, start: u64, comment: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut count = 0u64;
    for record in records {
        record.central(&mut out);
        count += 1;
    }
    let size = out.len() as u64;
    if count >= 0xFFFF || size >= FULL.into() || start >= FULL.into() {
        let at = start + size;
        out.extend(END_64.to_le_bytes());
        out.extend(44u64.to_le_bytes());
        out.extend(63u16.to_le_bytes());
        out.extend(45u16.to_le_bytes());
        out.extend([0; 8]);
        for value in [count, count, size, start] {
            out.extend(value.to_le_bytes());
        }
        out.extend(LOCATOR_64.to_le_bytes());
        out.extend(0u32.to_le_bytes());
        out.extend(at.to_le_bytes());
        out.extend(1u32.to_le_bytes());
    }
    out.extend(END.to_le_bytes());
    out.extend([0; 4]);
    let count = count.min(0xFFFF) as u16;
    out.extend(count.to_le_bytes());
    out.extend(count.to_le_bytes());
    out.extend((size.min(FULL.into()) as u32).to_le_bytes());
    out.extend((start.min(FULL.into()) as u32).to_le_bytes());
    out.extend((comment.len() as u16).to_le_bytes());
    out.extend(comment);
    out
}

/// The archive for the unpacking crate. Entry 7 has the name "7", whatever its real name is.
pub(super) fn data(disc: Disc, directory: &Directory) -> Result<zip::ZipArchive<Disc>> {
    let plain: Vec<_> = directory
        .entries
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let mut record = entry.record.clone();
            record.keep_extras(|id| id == 0x9901);
            record.rename(&index.to_string());
            record.comment.clear();
            record
        })
        .collect();
    let start = disc.length();
    let disc = disc.followed_by(ending(plain.iter(), start, &[]));
    let config = zip::read::Config { archive_offset: zip::read::ArchiveOffset::Known(0) };
    zip::ZipArchive::with_config(config, disc).context(DAMAGED)
}

/// Where the packed data of an entry starts.
pub(super) fn data_start(file: &mut (impl Read + Seek), record: &Record) -> Result<u64> {
    let mut header = [0; 30];
    file.seek(SeekFrom::Start(record.offset))?;
    file.read_exact(&mut header).context(DAMAGED)?;
    ensure!(header.starts_with(&LOCAL.to_le_bytes()), DAMAGED);
    let length = |at: usize| u64::from(u16::from_le_bytes([header[at], header[at + 1]]));
    Ok(record.offset + 30 + length(26) + length(28))
}

/// Makes a small ZIP in memory, such as the inside of a Word document.
pub(crate) fn small(parts: &[(&str, &[u8])]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut records = Vec::new();
    for (name, data) in parts {
        let mut pack = DeflateEncoder::new(Vec::new(), Compression::default());
        pack.write_all(data)?;
        let packed = pack.finish()?;
        let mut record = Record::new(name, data.len() as u64, 0, None);
        record.method = DEFLATED;
        record.crc = crc32fast::hash(data);
        record.packed = packed.len() as u64;
        record.offset = out.len() as u64;
        out.extend(record.local(false));
        out.extend(packed);
        records.push(record);
    }
    let end = ending(records.iter(), out.len() as u64, &[]);
    out.extend(end);
    Ok(out)
}

/// Whether two names are the same for Windows.
pub(super) fn repeated(entries: &[Entry]) -> bool {
    let mut seen = HashSet::new();
    entries.iter().any(|entry| !seen.insert(entry.name.to_lowercase()))
}

/// Opens a file that is known to be one whole ZIP.
#[cfg(test)]
pub(super) fn read_file(path: &Path) -> Result<Directory> {
    read(&mut Disc::open(&[path.to_owned()], &Default::default())?)
}
