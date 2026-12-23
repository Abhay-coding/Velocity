use std::{
    fs::File,
    io::BufReader,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

use image::ImageFormat;

use super::{format_bytes, photo, styled::cell, Content, Table};

const MEMBERS: usize = 5_000;

/// Lists a ZIP from its directory. Nothing is unpacked.
pub(super) fn archive_listing(file: File, cancelled: &AtomicBool) -> Option<Content> {
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut archive = zip::ZipArchive::new(BufReader::new(file)).ok()?;
    if archive.is_empty() {
        return Some(Content::Details("Empty ZIP archive".into()));
    }
    let total = archive.len();
    let mut rows = vec![vec!["Name".to_owned(), "Size".to_owned(), "Modified".to_owned()]];
    for index in 0..total.min(MEMBERS) {
        if cancelled.load(Ordering::Acquire) {
            return None;
        }
        if Instant::now() > deadline {
            break;
        }
        // Raw access reads details without decompressing or needing a password.
        let Ok(member) = archive.by_index_raw(index) else { continue };
        let name: String = member.name().map(|name| cell(&name)).unwrap_or_else(|_| "Unreadable name".into());
        let size = if member.is_dir() { "Folder".into() } else { format_bytes(member.size()) };
        let time = member.last_modified().filter(|time| time.year() > 1980).map_or_else(String::new, |time| {
            format!("{}-{:02}-{:02} {:02}:{:02}", time.year(), time.month(), time.day(), time.hour(), time.minute())
        });
        rows.push(vec![name + if member.encrypted() { "  (locked)" } else { "" }, size, time]);
    }
    let mut table = Table::new(String::new(), rows, true);
    table.columns = vec![260., 78., 128.];
    Some(Content::Listing { table: Arc::new(vec![table]), total })
}

/// Read the first JPEG frame of a Motion JPEG stream in a bounded RIFF AVI.
pub(super) fn avi_frame(bytes: &[u8], cancelled: &AtomicBool) -> Option<Content> {
    let (id, riff) = chunks(bytes).next()?;
    if id != b"RIFF" {
        return None;
    }
    let avi = riff.strip_prefix(b"AVI ")?;
    let headers = list(avi, b"hdrl")?;
    let stream = chunks(headers)
        .filter(|(id, _)| *id == b"LIST")
        .filter_map(|(_, data)| data.strip_prefix(b"strl"))
        .take(100)
        .position(|stream| {
            chunks(stream).any(|(id, header)| id == b"strh" && header.starts_with(b"vidsMJPG"))
        })?;
    let id = [
        b'0' + (stream / 10) as u8,
        b'0' + (stream % 10) as u8,
        b'd',
        b'c',
    ];
    let mut frame = None;
    for (chunk, data) in chunks(list(avi, b"movi")?) {
        if cancelled.load(Ordering::Acquire) {
            return None;
        }
        if chunk == &id {
            frame = Some(data);
        } else if chunk == b"LIST" {
            frame = data.strip_prefix(b"rec ").and_then(|record| {
                chunks(record).find_map(|(chunk, data)| (chunk == &id).then_some(data))
            });
        }
        if frame.is_some_and(|data| !data.is_empty()) {
            break;
        }
    }
    photo(frame?, ImageFormat::Jpeg, super::IMAGE_PIXELS, cancelled).0.map(|(pixels, _)| Content::Frame(pixels))
}

fn list<'a>(bytes: &'a [u8], name: &[u8; 4]) -> Option<&'a [u8]> {
    chunks(bytes)
        .filter(|(id, _)| *id == b"LIST")
        .find_map(|(_, data)| data.strip_prefix(name))
}

fn chunks(mut bytes: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    std::iter::from_fn(move || {
        let rest = std::mem::take(&mut bytes);
        let size = u32::from_le_bytes(rest.get(4..8)?.try_into().ok()?) as usize;
        let end = 8usize.checked_add(size)?;
        let data = rest.get(8..end)?;
        bytes = rest.get(end..)?.get(size % 2..).unwrap_or_default();
        Some((rest.get(..4)?, data))
    })
}
