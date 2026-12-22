use std::{
    cell::RefCell,
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Cursor, Read},
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant, UNIX_EPOCH},
};

use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, RgbaImage};
use slint::{ComponentHandle, Image, ModelRc, SharedPixelBuffer, VecModel};
use tokio::{runtime::Runtime, sync::watch, task::JoinSet};
use windows_sys::Win32::Storage::FileSystem::{
    GetDriveTypeW, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
    FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
};

use crate::{format_bytes, format_timestamp, PreviewKind, PreviewLine, PreviewView, SearchBar};

mod media;
mod document;
pub(crate) mod host;
mod styled;
pub(crate) use document::worker as run_document_worker;

const TEXT_BYTES: usize = 32 * 1024;
const TEXT_LINES: usize = 200;
const MEDIA_BYTES: u64 = 24 * 1024 * 1024;
const ARCHIVE_BYTES: u64 = 8 * 1024 * 1024;
const IMAGE_PIXELS: u64 = 16 * 1024 * 1024;
const OFFLINE: u32 =
    FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS | FILE_ATTRIBUTE_RECALL_ON_OPEN;
const DRIVE_FIXED: u32 = 3;
const DRIVE_REMOVABLE: u32 = 2;

struct Request {
    path: PathBuf,
    label: String,
    cancelled: Arc<AtomicBool>,
}

pub(crate) struct Loaded {
    native_path: String,
    content: Content,
    metadata: String,
}

enum Content {
    Text {
        excerpt: String,
        clipped: bool,
    },
    Styled {
        lines: Vec<PreviewLine>,
        excerpt: String,
        clipped: bool,
    },
    Picture(RgbaImage),
    Document(RgbaImage, &'static str),
    Frame(RgbaImage),
    Listing {
        entries: String,
        total: usize,
        shown: usize,
    },
    Details(&'static str),
}

impl Loaded {
    pub(crate) fn thumbnail(self) -> Option<RgbaImage> {
        let Content::Picture(image) = self.content else { return None };
        Some(DynamicImage::ImageRgba8(image).thumbnail(192, 136).into_rgba8())
    }

    fn details(message: &'static str, metadata: Option<&Metadata>) -> Self {
        Self::new(Content::Details(message), metadata)
    }

    fn new(content: Content, metadata: Option<&Metadata>) -> Self {
        let metadata = metadata.map_or_else(String::new, |data| {
            let kind = if data.is_dir() {
                "Folder".into()
            } else {
                format_bytes(data.len())
            };
            let modified = data
                .modified()
                .ok()
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map(|time| format_timestamp(time.as_secs()));
            match modified {
                Some(time) => format!("{kind} · Modified {time}"),
                None => kind,
            }
        });
        Self { content, metadata, native_path: String::new() }
    }

    pub(crate) fn view(self) -> PreviewView {
        let mut view = PreviewView {
            metadata: self.metadata.into(),
            native_path: self.native_path.into(),
            ..PreviewView::default()
        };
        match self.content {
            Content::Details(message) => {
                view.kind = PreviewKind::Metadata;
                view.status = message.into();
            }
            Content::Text { excerpt, clipped } => {
                view.kind = PreviewKind::Text;
                view.text = excerpt.into();
                view.status = if clipped {
                    "Beginning of file".into()
                } else {
                    "".into()
                };
            }
            Content::Styled { lines, excerpt, clipped } => {
                view.kind = PreviewKind::Text;
                view.text = excerpt.into();
                view.lines = ModelRc::new(VecModel::from(lines));
                if clipped { view.status = "Beginning of file".into(); }
            }
            Content::Listing {
                entries,
                total,
                shown,
            } => {
                view.kind = PreviewKind::Listing;
                view.text = entries.into();
                view.status = format!("ZIP archive · Showing {shown} of {total} entries").into();
            }
            Content::Document(ref image, label) => {
                view.kind = PreviewKind::Document;
                view.status = label.into();
                view.picture = Image::from_rgba8(SharedPixelBuffer::clone_from_slice(
                    image.as_raw(), image.width(), image.height(),
                ));
            }
            Content::Picture(ref image) | Content::Frame(ref image) => {
                view.kind = if matches!(self.content, Content::Frame(_)) {
                    view.status = "First video frame".into();
                    PreviewKind::Frame
                } else {
                    PreviewKind::Picture
                };
                view.picture = Image::from_rgba8(SharedPixelBuffer::clone_from_slice(
                    image.as_raw(),
                    image.width(),
                    image.height(),
                ));
            }
        }
        view
    }
}

#[derive(Default)]
pub(crate) struct PaintTiming(RefCell<Option<PendingPaint>>);

struct PendingPaint {
    path: slint::SharedString,
    started: Instant,
    trigger: &'static str,
}

impl PaintTiming {
    pub(crate) fn after_rendering(&self, ui: &SearchBar) {
        let mut pending = self.0.borrow_mut();
        let Some(sample) = pending.as_ref() else {
            return;
        };
        if !ui.get_preview_open()
            || ui.get_preview_path() != sample.path
            || ui.get_preview_response_path() != sample.path
        {
            return;
        }
        let view = ui.get_preview_view();
        let format = match view.kind {
            PreviewKind::Text if !view.text.trim().is_empty() => "source_text",
            PreviewKind::Listing if !view.text.is_empty() => "zip_listing",
            PreviewKind::Frame => "avi_mjpeg_frame",
            PreviewKind::Picture => match Path::new(sample.path.as_str())
                .extension()
                .and_then(|ext| ext.to_str())
                .unwrap_or_default()
                .to_ascii_lowercase()
                .as_str()
            {
                "jpg" | "jpeg" => "jpeg_image",
                "png" => "png_image",
                "bmp" => "bmp_image",
                "webp" => "webp_image",
                _ => "image",
            },
            PreviewKind::Metadata | PreviewKind::Text => "details",
            _ => return,
        };
        let elapsed = sample.started.elapsed();
        tracing::debug!(
            format,
            trigger = sample.trigger,
            elapsed_us = elapsed.as_micros(),
            "First preview painted"
        );
        #[cfg(feature = "desktop-acceptance")]
        crate::desktop_acceptance::record_preview_timing(
            sample.path.as_str(),
            format,
            sample.trigger,
            elapsed,
        );
        *pending = None;
    }
}

pub(crate) fn connect(
    ui: &SearchBar,
    runtime: &Runtime,
    max_size_mb: u64,
    resolve: impl Fn(i32) -> Option<PathBuf> + 'static,
) -> Rc<PaintTiming> {
    let (send, mut receive) = watch::channel::<Option<Arc<Request>>>(None);
    let window = ui.as_weak();
    runtime.spawn(async move {
        let mut jobs = JoinSet::new();
        while receive.changed().await.is_ok() {
            while jobs.try_join_next().is_some() {}
            // Keep a slot available for the next selection while an old decoder finishes.
            if jobs.len() >= 2 {
                let _ = jobs.join_next().await;
            }
            // Keep just the latest selection while keys are repeating.
            tokio::time::sleep(Duration::from_millis(35)).await;
            let request = receive.borrow_and_update().clone();
            let Some(request) = request else { continue };
            if request.cancelled.load(Ordering::Acquire) {
                continue;
            }
            let window = window.clone();
            jobs.spawn_blocking(move || {
                let Some(loaded) =
                    load(&request.path, max_size_mb * 1024 * 1024, &request.cancelled)
                else {
                    return;
                };
                let _ = window.upgrade_in_event_loop(move |ui| {
                    if request.cancelled.load(Ordering::Acquire)
                        || ui.get_preview_path() != request.label.as_str()
                    {
                        return;
                    }
                    ui.set_preview_view(loaded.view());
                    ui.set_preview_response_path(request.label.as_str().into());
                });
            });
        }
    });

    let timing = Rc::new(PaintTiming::default());
    let opening = timing.clone();
    ui.on_preview_opening(move |path| {
        *opening.0.borrow_mut() = Some(PendingPaint {
            path,
            started: Instant::now(),
            trigger: "open",
        });
    });
    let selection = timing.clone();
    let active = RefCell::new(None::<Arc<AtomicBool>>);
    let resolve = Rc::new(resolve);
    let weak = ui.as_weak();
    ui.on_preview_requested(move |label| {
        let Some(ui) = weak.upgrade() else { return };
        let mut pending = selection.0.borrow_mut();
        if !ui.get_preview_open() || label.is_empty() {
            *pending = None;
        } else if !pending.as_ref().is_some_and(|sample| sample.path == label) {
            *pending = Some(PendingPaint {
                path: label.clone(),
                started: Instant::now(),
                trigger: "selection",
            });
        }
        drop(pending);
        if let Some(previous) = active.borrow_mut().take() {
            previous.store(true, Ordering::Release);
        }
        ui.set_preview_response_path("".into());
        ui.set_preview_view(PreviewView::default());
        send.send_replace(None);
        if label.is_empty() {
            return;
        }

        // Model changes can call this handler while the search state is locked.
        // Resolve the actual path on the next event-loop turn.
        let (weak, resolve, send) = (weak.clone(), resolve.clone(), send.clone());
        let cancelled = Arc::new(AtomicBool::new(false));
        *active.borrow_mut() = Some(cancelled.clone());
        slint::Timer::single_shot(Duration::ZERO, move || {
            let Some(ui) = weak.upgrade() else { return };
            if cancelled.load(Ordering::Acquire) || ui.get_preview_path() != label {
                return;
            }
            let Some(path) = resolve(ui.get_detail().id) else {
                return;
            };
            send.send_replace(Some(Arc::new(Request {
                path,
                label: label.to_string(),
                cancelled,
            })));
        });
    });
    timing
}

pub(crate) fn pdf_cover(path: &Path, cancel: &AtomicBool) -> anyhow::Result<Vec<u8>> {
    let Some(page) = document::worker_bytes(path, cancel)? else {
        anyhow::bail!("Cannot render PDF cover or conversion cancelled");
    };
    anyhow::ensure!(image::guess_format(&page)? == ImageFormat::Png, "Expected a PNG page");
    Ok(page)
}

pub(crate) fn auto_document(path: &Path) -> bool {
    path.extension().and_then(|s| s.to_str()).is_some_and(|ext| {
        ["pdf", "ppt", "pptx"].iter().any(|e| ext.eq_ignore_ascii_case(e))
    })
}

pub(crate) fn load(path: &Path, max_bytes: u64, cancelled: &AtomicBool) -> Option<Loaded> {
    if cancelled.load(Ordering::Acquire) {
        return None;
    }
    let result = read_preview(path, max_bytes, cancelled);
    #[cfg(feature = "desktop-acceptance")]
    if matches!(
        &result,
        Ok(Loaded {
            content: Content::Frame(_),
            ..
        })
    ) {
        crate::desktop_acceptance::hold_test_video_frame(path);
    }
    if cancelled.load(Ordering::Acquire) {
        return None;
    }
    Some(result.unwrap_or_else(|error| Loaded::details(unavailable_message(&error), None)))
}

fn unavailable_message(error: &io::Error) -> &'static str {
    match (error.kind(), error.raw_os_error()) {
        (io::ErrorKind::NotFound, _) => "This item is no longer available.",
        (io::ErrorKind::PermissionDenied, _) | (_, Some(32 | 33)) => {
            "This item is locked or cannot be read."
        }
        _ => "This item could not be previewed.",
    }
}

fn attributes_block_preview(attributes: u32) -> bool {
    attributes & (OFFLINE | FILE_ATTRIBUTE_REPARSE_POINT) != 0
}

fn can_read_local(path: &Path) -> bool {
    let root = path.ancestors().last().filter(|root| root.has_root());
    root.is_some_and(|root| {
        let root: Vec<u16> = root.as_os_str().encode_wide().chain(Some(0)).collect();
        matches!(
            unsafe { GetDriveTypeW(root.as_ptr()) },
            DRIVE_FIXED | DRIVE_REMOVABLE
        )
    })
}

fn read_preview(path: &Path, max_bytes: u64, cancelled: &AtomicBool) -> io::Result<Loaded> {
    if !can_read_local(path) {
        return Ok(Loaded::details(
            "Content preview is available for local files.",
            None,
        ));
    }
    // Refuse symlinks, junctions and cloud placeholders before opening a file.
    // The open flags and second metadata check cover changes to the leaf.
    for ancestor in path.ancestors().skip(1) {
        if cancelled.load(Ordering::Acquire) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let metadata = fs::symlink_metadata(ancestor)?;
        if attributes_block_preview(metadata.file_attributes()) {
            return Ok(Loaded::details(
                "Content is unavailable offline or at this location.",
                None,
            ));
        }
    }
    let metadata = fs::symlink_metadata(path)?;
    let detail = |message| Ok(Loaded::details(message, Some(&metadata)));
    if attributes_block_preview(metadata.file_attributes()) {
        return detail("Content is unavailable offline or at this location.");
    }
    if metadata.is_dir() {
        return detail("Folder details");
    }
    if !metadata.is_file() {
        return detail("Content preview is unavailable for this item.");
    }
    if metadata.len() > max_bytes {
        return detail("This file exceeds the preview size limit.");
    }

    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let format = match extension.as_str() {
        "jpg" | "jpeg" => Some(ImageFormat::Jpeg),
        "png" => Some(ImageFormat::Png),
        "bmp" => Some(ImageFormat::Bmp),
        "webp" => Some(ImageFormat::WebP),
        _ => None,
    };
    let is_avi = extension == "avi";
    let is_zip = extension == "zip";
    if matches!(extension.as_str(), "pdf" | "docx" | "ppt" | "pptx" | "xlsx") {
        let mut loaded = match document::render(path, &extension, cancelled) {
            Ok(Some(Content::Picture(image))) => {
                let label = if extension == "pdf" { "PDF  ·  First page" } else { "PowerPoint  ·  Cover" };
                Loaded::new(Content::Document(image, label), Some(&metadata))
            }
            Ok(Some(content)) => Loaded::new(content, Some(&metadata)),
            _ if extension == "ppt" => Loaded::details("No Windows slide thumbnail. Save as PPTX with a preview image.", Some(&metadata)),
            _ => Loaded::details("Cannot preview this document. It may be protected, damaged, or slow to open.", Some(&metadata)),
        };
        if auto_document(path) {
            loaded.native_path = path.to_str().unwrap_or_default().to_owned();
        }
        return Ok(loaded);
    }
    let media = format.is_some() || is_avi || is_zip;
    let text = matches!(
        extension.as_str(),
        "" | "txt"
            | "md"
            | "log"
            | "csv"
            | "tsv"
            | "json"
            | "jsonl"
            | "toml"
            | "yaml"
            | "yml"
            | "xml"
            | "html"
            | "css"
            | "ini"
            | "rs"
            | "py"
            | "js"
            | "ts"
            | "ps1"
            | "sh"
            | "c"
            | "cpp"
            | "h"
            | "go"
            | "java"
            | "cs"
            | "sql"
    );
    if !text && !media { return detail("No preview available."); }
    let limit = if is_zip {
        ARCHIVE_BYTES.min(max_bytes)
    } else if media {
        MEDIA_BYTES.min(max_bytes)
    } else if text {
        TEXT_BYTES as u64
    } else {
        512
    };
    if media && metadata.len() > limit {
        return detail("This file exceeds the preview size limit.");
    }

    let mut file = match OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
    {
        Ok(file) => file,
        Err(error) => return detail(unavailable_message(&error)),
    };
    let actual = file.metadata()?;
    if attributes_block_preview(actual.file_attributes()) || !actual.is_file() {
        return detail("Content is unavailable offline or at this location.");
    }
    if actual.len() > max_bytes {
        return detail("This file exceeds the preview size limit.");
    }
    let bytes = read_prefix(&mut file, limit as usize + 1, cancelled)?;
    drop(file);
    if cancelled.load(Ordering::Acquire) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    if media && bytes.len() as u64 > limit {
        return detail("This file exceeds the preview size limit.");
    }
    let content = if let Some(format) = format {
        preview_image(&bytes, format, cancelled)
            .map(Content::Picture)
            .unwrap_or(Content::Details(
                "This image is invalid or too large to preview.",
            ))
    } else if is_avi {
        media::avi_frame(&bytes, cancelled).unwrap_or(Content::Details(
            "A Motion JPEG frame could not be read from this AVI.",
        ))
    } else if is_zip {
        media::archive_listing(&bytes)
            .unwrap_or(Content::Details("This ZIP listing could not be read."))
    } else {
        preview_text(&bytes).map_or(Content::Details("No preview available."), |content| styled::format(content, &extension))
    };
    Ok(Loaded::new(content, Some(&actual)))
}

fn read_prefix(file: &mut File, limit: usize, cancelled: &AtomicBool) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut chunk = [0; 16 * 1024];
    while bytes.len() < limit {
        if cancelled.load(Ordering::Acquire) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let size = chunk.len().min(limit - bytes.len());
        let read = file.read(&mut chunk[..size])?;
        if read == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..read]);
    }
    Ok(bytes)
}

pub(crate) fn archive_member(name: &str, bytes: &[u8], cancelled: &AtomicBool) -> Loaded {
    let format = Path::new(name).extension().and_then(|ext| ext.to_str()).map(str::to_ascii_lowercase);
    let image = match format.as_deref() {
        Some("png") => Some(ImageFormat::Png),
        Some("jpg" | "jpeg") => Some(ImageFormat::Jpeg),
        Some("bmp") => Some(ImageFormat::Bmp),
        Some("webp") => Some(ImageFormat::WebP),
        _ => None,
    };
    let content = if let Some(format) = image {
        preview_image(bytes, format, cancelled).map(Content::Picture)
    } else {
        preview_text(bytes)
    }.unwrap_or(Content::Details("No supported preview for this member."));
    Loaded { content, native_path: String::new(), metadata: format_bytes(bytes.len() as u64) }
}

fn preview_text(bytes: &[u8]) -> Option<Content> {
    let clipped = bytes.len() > TEXT_BYTES;
    let bytes = &bytes[..bytes.len().min(TEXT_BYTES)];
    let mut text = if let Some(body) = bytes.strip_prefix(&[0xff, 0xfe]) {
        let words: Vec<_> = body
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16(&words).ok()?
    } else {
        let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
        match std::str::from_utf8(bytes) {
            Ok(text) => text.to_owned(),
            Err(error) if clipped && error.error_len().is_none() => {
                std::str::from_utf8(&bytes[..error.valid_up_to()])
                    .ok()?
                    .to_owned()
            }
            Err(_) => return None,
        }
    };
    if text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\t' | '\r' | '\n'))
    {
        return None;
    }
    if text.is_empty() {
        return Some(Content::Details("Empty file"));
    }
    let end = text
        .match_indices('\n')
        .nth(TEXT_LINES - 1)
        .map(|(end, _)| end);
    if let Some(end) = end {
        text.truncate(end);
    }
    Some(Content::Text {
        excerpt: text,
        clipped: clipped || end.is_some(),
    })
}

fn preview_image(bytes: &[u8], format: ImageFormat, cancelled: &AtomicBool) -> Option<RgbaImage> {
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let decoder = reader.into_decoder().ok()?;
    let (width, height) = decoder.dimensions();
    if u64::from(width) * u64::from(height) > IMAGE_PIXELS || cancelled.load(Ordering::Acquire) {
        return None;
    }
    let image = DynamicImage::from_decoder(decoder).ok()?;
    if cancelled.load(Ordering::Acquire) {
        return None;
    }
    Some(if width > 1600 || height > 1200 {
        image.thumbnail(1600, 1200).into_rgba8()
    } else {
        image.into_rgba8()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_file_has_no_binary_dump_or_native_handler() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.exe");
        fs::write(&path, b"MZ\0\0").unwrap();
        let result = read_preview(&path, 1024, &AtomicBool::new(false)).unwrap();
        assert!(matches!(result.content, Content::Details("No preview available.")));
        assert!(result.native_path.is_empty());
    }

    #[test]
    fn text_is_bounded_and_binary_is_rejected() {
        let input = "line\n".repeat(250);
        let Some(Content::Text { excerpt, clipped }) = preview_text(input.as_bytes()) else {
            panic!("expected text")
        };
        assert_eq!(excerpt.lines().count(), 200);
        assert!(clipped);
        assert!(preview_text(b"binary\0payload").is_none());
        assert!(
            matches!(preview_text(&[0xff, 0xfe, b'A', 0]), Some(Content::Text { excerpt, .. }) if excerpt == "A")
        );
    }

    #[test]
    fn cancellation_and_unavailable_attributes_prevent_content_reads() {
        assert!(load(Path::new(r"C:\missing.txt"), 1024, &AtomicBool::new(true)).is_none());
        for flag in [
            FILE_ATTRIBUTE_OFFLINE,
            FILE_ATTRIBUTE_RECALL_ON_OPEN,
            FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
            FILE_ATTRIBUTE_REPARSE_POINT,
        ] {
            assert!(attributes_block_preview(flag));
        }
        assert!(!attributes_block_preview(0x20));
    }
}
