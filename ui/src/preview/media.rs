use std::{
    io::Cursor,
    sync::atomic::{AtomicBool, Ordering},
};

use image::ImageFormat;

use super::{preview_image, Content};

pub(super) fn archive_listing(bytes: &[u8]) -> Option<Content> {
    let archive = zip::ZipArchive::new(Cursor::new(bytes)).ok()?;
    if archive.is_empty() {
        return Some(Content::Details("Empty ZIP archive"));
    }
    const MAX_MEMBERS: usize = 32;
    let mut listing = String::new();
    for name in archive.file_names().take(MAX_MEMBERS) {
        let name = name.ok()?;
        listing.extend(name.chars().take(220).map(|ch| match ch {
            '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => '\u{fffd}',
            _ if ch.is_control() => '\u{fffd}',
            _ => ch,
        }));
        listing.push('\n');
    }
    Some(Content::Listing {
        entries: listing,
        total: archive.len(),
        shown: archive.len().min(MAX_MEMBERS),
    })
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
    preview_image(frame?, ImageFormat::Jpeg, cancelled).map(Content::Frame)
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
