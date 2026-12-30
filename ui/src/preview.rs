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
        atomic::{AtomicBool, AtomicI32, Ordering},
        Arc,
    },
    time::{Duration, Instant, UNIX_EPOCH},
};

use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, RgbaImage};
use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, Image, Model, ModelRc, ModelTracker, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel};
use tokio::{runtime::Runtime, sync::watch, task::JoinSet};
use windows_sys::Win32::Storage::FileSystem::{
    GetDriveTypeW, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
    FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
};

use crate::{
    format_bytes, format_timestamp, PreviewFact, PreviewHost, PreviewKind, PreviewLine,
    PreviewPage, PreviewRow, PreviewSpan, PreviewTable, PreviewView, SearchBar,
};

pub(crate) mod shell_picture;
mod cache;
mod code;
mod document;
mod exif;
pub(crate) mod host;
pub(crate) mod layout;
mod media;
pub(crate) mod office;
mod pages;
pub(crate) mod windows_text;
mod player;
pub(crate) mod slides;
mod styled;
#[cfg(test)]
mod trials;
mod worker;

#[cfg(feature = "desktop-acceptance")]
pub(crate) fn verify_pdf_delete_sharing(path: &Path) -> anyhow::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };

    let cancelled = AtomicBool::new(false);
    let mut worker = worker::Pages::open(path, &cancelled)?;
    anyhow::ensure!(
        matches!(worker.wait(std::time::Duration::from_secs(8), &cancelled), Some(worker::Reply::Sizes(_))),
        "The PDF worker did not open the test document"
    );
    for target in [path, path.parent().expect("PDF fixture parent")] {
        std::fs::OpenOptions::new()
            .access_mode(DELETE)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(target)?;
    }
    anyhow::ensure!(worker.render(0, 192, &cancelled).is_some(), "The PDF worker did not render the test document");
    Ok(())
}

const TEXT_BYTES: usize = 512 * 1024;
const TEXT_LINES: usize = 5_000;
const LINE_CHARS: usize = 1_000;
const EXCERPT_LINES: usize = 200;
const MEDIA_BYTES: u64 = 24 * 1024 * 1024;
const IMAGE_BYTES: u64 = 96 * 1024 * 1024;
const IMAGE_PIXELS: u64 = 24 * 1024 * 1024;
/// Bigger photos go to the Windows decoder, which can shrink them while reading.
const PHOTO_PIXELS: u64 = 8 * 1024 * 1024;
/// Larger photos are shown at this size, which still allows a close look.
const IMAGE_EDGE: u32 = 3200;
const OFFLINE: u32 =
    FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS | FILE_ATTRIBUTE_RECALL_ON_OPEN;
const DRIVE_FIXED: u32 = 3;
const DRIVE_REMOVABLE: u32 = 2;

type Pixels = SharedPixelBuffer<Rgba8Pixel>;

struct Request {
    path: PathBuf,
    /// Set for a file that has to be unpacked first.
    archive: Option<PathBuf>,
    label: String,
    cancelled: Arc<AtomicBool>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Span {
    text: String,
    kind: i32,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Line {
    text: String,
    kind: i32,
    number: i32,
    spans: Vec<Span>,
    /// Escaped markup for paragraphs. Source lines use spans instead.
    rich: String,
}

#[derive(Clone, Serialize, Deserialize)]
struct Table {
    name: String,
    columns: Vec<f32>,
    header: bool,
    rows: Vec<Vec<String>>,
}

impl Table {
    fn new(name: String, rows: Vec<Vec<String>>, header: bool) -> Self {
        let count = rows.iter().map(Vec::len).max().unwrap_or(0);
        let mut columns = vec![6; count];
        for row in rows.iter().take(200) {
            for (width, cell) in columns.iter_mut().zip(row) {
                *width = cell.chars().count().max(*width);
            }
        }
        let columns = columns.into_iter().map(|chars| (chars as f32 * 7. + 22.).min(320.)).collect();
        Self { name, columns, header, rows }
    }
}

#[derive(Clone)]
struct Text {
    lines: Arc<Vec<Line>>,
    width: usize,
    numbered: bool,
    clipped: bool,
}

/// A finished preview. Cloning shares the pixels and text.
#[derive(Clone)]
pub(crate) struct Loaded {
    native_path: String,
    content: Content,
    metadata: String,
    facts: Vec<(String, String)>,
}

#[derive(Clone)]
enum Content {
    Text(Text),
    Tables { tables: Arc<Vec<Table>>, clipped: bool, note: String },
    Picture { pixels: Pixels, size: (u32, u32) },
    Document(Arc<pages::Book>),
    /// A single picture that stands for a document.
    Cover(Pixels, &'static str),
    Frame(Pixels),
    Listing { table: Arc<Vec<Table>>, total: usize },
    Media { path: String, video: bool, cover: Option<Pixels> },
    Details(String),
}

impl Loaded {
    pub(crate) fn thumbnail(self, edge: u32) -> Option<RgbaImage> {
        let (Content::Picture { pixels, .. } | Content::Frame(pixels) | Content::Cover(pixels, _) | Content::Media { cover: Some(pixels), .. }) = self.content else {
            return None;
        };
        shrink(&pixels, edge)
    }

    fn details(message: impl Into<String>, metadata: Option<&Metadata>) -> Self {
        Self::new(Content::Details(message.into()), metadata)
    }

    fn new(content: Content, metadata: Option<&Metadata>) -> Self {
        let metadata = metadata.map_or_else(String::new, |data| {
            let kind = if data.is_dir() { "Folder".into() } else { format_bytes(data.len()) };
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
        Self { content, metadata, native_path: String::new(), facts: Vec::new() }
    }

    /// Approximate bytes kept alive by this preview.
    fn cost(&self) -> usize {
        1024 + match &self.content {
            Content::Text(text) => text.lines.iter().map(|line| {
                160 + line.text.len() + line.rich.len() + line.spans.iter().map(|span| 48 + span.text.len()).sum::<usize>()
            }).sum(),
            Content::Tables { tables, .. } | Content::Listing { table: tables, .. } => {
                tables.iter().flat_map(|table| &table.rows).flatten().map(|cell| 40 + cell.len()).sum()
            }
            Content::Picture { pixels, .. } | Content::Frame(pixels) | Content::Cover(pixels, _) => pixels.as_bytes().len(),
            Content::Media { cover, .. } => cover.as_ref().map_or(0, |pixels| pixels.as_bytes().len()),
            Content::Document(book) => book.sizes.len() * 8,
            Content::Details(_) => 0,
        }
    }

    pub(crate) fn view(self) -> PreviewView {
        static TOKEN: AtomicI32 = AtomicI32::new(1);
        let mut view = PreviewView {
            token: TOKEN.fetch_add(1, Ordering::Relaxed),
            metadata: self.metadata.into(),
            native_path: self.native_path.into(),
            ..PreviewView::default()
        };
        let mut facts = self.facts;
        let single = |view: &mut PreviewView, pixels: Pixels, (width, height): (u32, u32)| {
            view.picture = Image::from_rgba8(pixels);
            let (width, height) = (width as f32, height as f32);
            (view.widest, view.page_width, view.page_height) = (width, width, height);
            view.pages = ModelRc::new(VecModel::from(vec![PreviewPage {
                top: 0., width, height, image: view.picture.clone(), ready: true, failed: false,
            }]));
        };
        match self.content {
            Content::Details(message) => {
                view.kind = PreviewKind::Metadata;
                view.status = message.into();
            }
            Content::Text(text) => {
                view.kind = PreviewKind::Text;
                view.text = text.lines.iter().take(EXCERPT_LINES).map(|line| line.text.as_str()).collect::<Vec<_>>().join("\n").into();
                view.line_chars = text.width as i32;
                view.numbered = text.numbered;
                view.status = if text.clipped { "Beginning of file" } else { "" }.into();
                view.lines = ModelRc::new(Lines(text.lines));
            }
            Content::Tables { tables, clipped, note } => {
                view.kind = PreviewKind::Table;
                view.status = if clipped { "Beginning of file".into() } else { note.into() };
                view.text = tables.iter().flat_map(|table| &table.rows).take(20).map(|row| row.join(" ")).collect::<Vec<_>>().join("\n").into();
                view.tables = show_tables(&tables);
            }
            Content::Listing { table, total } => {
                view.kind = PreviewKind::Listing;
                let rows = &table[0].rows[1..];
                view.text = rows.iter().take(EXCERPT_LINES).map(|row| row[0].as_str()).collect::<Vec<_>>().join("\n").into();
                view.status = if rows.len() < total { format!("Showing {} of {total} items", rows.len()) }
                    else { format!("{total} item{}", if total == 1 { "" } else { "s" }) }.into();
                view.tables = show_tables(&table);
            }
            Content::Document(book) => {
                view.kind = PreviewKind::Document;
                view.slides = book.slides;
                view.widest = book.sizes.iter().map(|size| size.0).fold(1., f32::max);
(view.page_width, view.page_height) = common(&book.sizes);
                view.pages = pages::PageModel::show(book);
                view.picture = view.pages.row_data(0).map(|page| page.image).unwrap_or_default();
            }
            Content::Cover(pixels, label) => {
                view.kind = PreviewKind::Document;
                view.slides = true;
                view.status = label.into();
                let size = (pixels.width(), pixels.height());
                single(&mut view, pixels, size);
            }
            Content::Picture { pixels, size } => {
                view.kind = PreviewKind::Picture;
                view.status = format!("{} × {}", size.0, size.1).into();
                facts.insert(0, ("Dimensions".into(), format!("{} × {}  ·  {:.1} MP", size.0, size.1, f64::from(size.0) * f64::from(size.1) / 1e6)));
                single(&mut view, pixels, size);
            }
            Content::Frame(pixels) => {
                view.kind = PreviewKind::Frame;
                view.status = "First video frame".into();
                view.picture = Image::from_rgba8(pixels);
            }
            Content::Media { path, video, cover } => {
                view.kind = PreviewKind::Media;
                view.media_path = path.into();
                view.video = video;
                view.picture = cover.map(Image::from_rgba8).unwrap_or_default();
            }
        }
        view.facts = ModelRc::new(VecModel::from(facts.into_iter().map(|(label, value)| PreviewFact { label: label.into(), value: value.into() }).collect::<Vec<_>>()));
        view
    }
}

/// The page size used most often, so one wide page does not shrink the others.
fn common(sizes: &[(f32, f32)]) -> (f32, f32) {
    let mut counts = std::collections::HashMap::new();
    for (index, size) in sizes.iter().enumerate() {
        counts.entry((size.0 as i32, size.1 as i32)).or_insert((0usize, index)).0 += 1;
    }
    counts.into_values().max_by_key(|(count, first)| (*count, std::cmp::Reverse(*first))).map_or((1., 1.), |(_, index)| sizes[index])
}

/// Builds rows only when they scroll into view.
struct Lines(Arc<Vec<Line>>);

impl Model for Lines {
    type Data = PreviewLine;
    fn row_count(&self) -> usize { self.0.len() }
    fn model_tracker(&self) -> &dyn ModelTracker { &() }
    fn row_data(&self, row: usize) -> Option<PreviewLine> {
        let line = self.0.get(row)?;
        let tabs = |text: &str| SharedString::from(text.replace('\t', "    "));
        Some(PreviewLine {
            text: tabs(&line.text),
            kind: line.kind,
            number: line.number,
            spans: if line.spans.is_empty() { ModelRc::default() } else {
                ModelRc::new(VecModel::from(line.spans.iter().map(|span| PreviewSpan { text: tabs(&span.text), kind: span.kind }).collect::<Vec<_>>()))
            },
            rich: if line.rich.is_empty() { Default::default() } else {
                slint::StyledText::from_markdown(&line.rich).unwrap_or_else(|_| slint::StyledText::from_plain_text(&line.text))
            },
        })
    }
}

/// The rows below the header, which the list never sees as a row of its own.
struct Rows(Arc<Vec<Table>>, usize);

impl Rows {
    fn body(&self) -> &[Vec<String>] {
        let table = &self.0[self.1];
        &table.rows[usize::from(table.header).min(table.rows.len())..]
    }
}

impl Model for Rows {
    type Data = PreviewRow;
    fn row_count(&self) -> usize { self.body().len() }
    fn model_tracker(&self) -> &dyn ModelTracker { &() }
    fn row_data(&self, row: usize) -> Option<PreviewRow> {
        let cells: Vec<SharedString> = self.body().get(row)?.iter().map(Into::into).collect();
        Some(PreviewRow { cells: ModelRc::new(VecModel::from(cells)) })
    }
}

fn show_tables(tables: &Arc<Vec<Table>>) -> ModelRc<PreviewTable> {
    ModelRc::new(VecModel::from(tables.iter().enumerate().map(|(index, table)| PreviewTable {
        name: (&table.name).into(),
        width: table.columns.iter().sum(),
        columns: ModelRc::new(VecModel::from(table.columns.clone())),
        titles: match table.rows.first().filter(|_| table.header) {
            Some(titles) => ModelRc::new(VecModel::from(titles.iter().map(SharedString::from).collect::<Vec<_>>())),
            None => ModelRc::default(),
        },
        rows: ModelRc::new(Rows(tables.clone(), index)),
    }).collect::<Vec<_>>()))
}

/// Connects the viewer controls of any window that shows previews.
pub(crate) fn connect_viewer<T: ComponentHandle + 'static>(ui: &T, host: fn(&T) -> PreviewHost<'_>) {
    host(ui).on_page_at(|pages, position| pages::page_at(&pages, position));
    host(ui).on_show_pages(|pages, first, last, scale| pages::want(&pages, first, last, scale));
    layout::connect(ui, host);
    host::connect(ui, host);
    player::connect(ui, host);
}

/// The app starts itself again to read untrusted files in another process.
pub(crate) fn program() -> io::Result<PathBuf> {
    let current = std::env::current_exe()?;
    if cfg!(test) {
        let built = current.ancestors().map(|folder| folder.join("velocity-ui.exe")).find(|path| path.is_file());
        return built.ok_or_else(|| io::ErrorKind::NotFound.into());
    }
    Ok(current)
}

/// Entry point for helper processes. They never create a window of their own.
pub(crate) fn run_worker(mut args: impl Iterator<Item = std::ffi::OsString>) -> anyhow::Result<()> {
    let (Some(mode), Some(path)) = (args.next(), args.next()) else { anyhow::bail!("Invalid preview request") };
    let path = PathBuf::from(path);
    match mode.to_str() {
        Some("text") => windows_text::serve(path.to_str().unwrap_or_default()),
        Some("play") => player::run(&path, args.collect()),
        Some(mode) => document::run(mode, &path),
        None => anyhow::bail!("Invalid preview request"),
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
            PreviewKind::Document if ui.get_preview_view().slides => "slides",
            PreviewKind::Document => "pdf",
            PreviewKind::Table => "table",
            PreviewKind::Media => "media",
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

/// Takes a file out of its archive, or says why there is no preview.
fn archived(archive: &Path, request: &Request, limit: u64) -> Result<crate::archives::index::Taken, String> {
    use crate::archives::{index, unpack};
    let switches = unpack::Switches { cancel: request.cancelled.clone(), ..unpack::Switches::default() };
    index::take(archive, &request.path, &switches, limit).map_err(|error| {
        if unpack::locked(&error) { "This file needs a password. Open it to enter one".into() } else { format!("No preview · {error:#}") }
    })
}

pub(crate) fn connect(
    ui: &SearchBar,
    runtime: &Runtime,
    max_size_mb: u64,
    resolve: impl Fn(i32) -> Option<(PathBuf, Option<PathBuf>)> + 'static,
) -> Rc<PaintTiming> {
    let (send, mut receive) = watch::channel::<Option<Arc<Request>>>(None);
    let window = ui.as_weak();
    // The displayed document or media may still read the unpacked file.
    let kept = Arc::new(std::sync::Mutex::new(None));
    let displayed = kept.clone();
    runtime.spawn(async move {
        let mut jobs = JoinSet::new();
        while receive.changed().await.is_ok() {
            while jobs.try_join_next().is_some() {}
            // Keep a slot available for the next selection while an old decoder finishes.
            if jobs.len() >= 2 {
                let _ = jobs.join_next().await;
            }
            // Read the latest request after a slot becomes free.
            let request = receive.borrow_and_update().clone();
            let Some(request) = request else { continue };
            if request.cancelled.load(Ordering::Acquire) {
                continue;
            }
            let (window, kept) = (window.clone(), kept.clone());
            jobs.spawn_blocking(move || {
                let limit = max_size_mb * 1024 * 1024;
                let (loaded, taken) = match &request.archive {
                    None => (load(&request.path, limit, &request.cancelled), None),
                    Some(archive) => match archived(archive, &request, limit) {
                        Ok(taken) => (load(&taken.path, limit, &request.cancelled), Some(taken)),
                        Err(message) => (Some(Loaded::details(message, None)), None),
                    },
                };
                let Some(loaded) = loaded else { return };
                let _ = window.upgrade_in_event_loop(move |ui| {
                    if request.cancelled.load(Ordering::Acquire)
                        || ui.get_preview_path() != request.label.as_str()
                    {
                        return;
                    }
                    *kept.lock().unwrap() = taken;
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
    let workers = runtime.handle().clone();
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
        if let Some(taken) = displayed.lock().unwrap().take() {
            workers.spawn_blocking(move || drop(taken));
        }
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
            let Some((path, archive)) = resolve(ui.get_detail().id) else {
                return;
            };
            send.send_replace(Some(Arc::new(Request {
                path,
                archive,
                label: label.to_string(),
                cancelled,
            })));
        });
    });
    timing
}

pub(crate) fn pdf_cover(path: &Path, cancel: &AtomicBool) -> anyhow::Result<Vec<u8>> {
    let Some(page) = document::cover(path, cancel)? else {
        anyhow::bail!("Cannot render PDF cover or conversion cancelled");
    };
    anyhow::ensure!(image::guess_format(&page)? == ImageFormat::Png, "Expected a PNG page");
    Ok(page)
}

fn extension(path: &Path) -> String {
    path.extension().and_then(|ext| ext.to_str()).unwrap_or_default().to_ascii_lowercase()
}

pub(crate) fn auto_document(path: &Path) -> bool {
    matches!(extension(path).as_str(), "pdf" | "ppt" | "pptx")
}

fn is_video(extension: &str) -> bool {
    matches!(extension, "mp4" | "m4v" | "mov" | "mkv" | "webm" | "avi" | "wmv" | "mpg" | "mpeg" | "3gp" | "m2ts" | "mts")
}

fn is_media(extension: &str) -> bool {
    is_video(extension) || matches!(extension, "mp3" | "m4a" | "aac" | "wav" | "flac" | "wma" | "ogg" | "opus" | "aif" | "aiff")
}

pub(crate) fn load(path: &Path, max_bytes: u64, cancelled: &AtomicBool) -> Option<Loaded> {
    load_with(path, max_bytes, cancelled, true)
}

fn shrink(pixels: &Pixels, edge: u32) -> Option<RgbaImage> {
    let image = RgbaImage::from_raw(pixels.width(), pixels.height(), pixels.as_bytes().to_vec())?;
    if image.width().max(image.height()) <= edge {
        return Some(image);
    }
    Some(DynamicImage::ImageRgba8(image).thumbnail(edge, edge).into_rgba8())
}

/// Reads a small picture that a phone made of one of its files.
pub(crate) fn small_picture(bytes: &[u8], edge: u32) -> Option<RgbaImage> {
    use image::ImageDecoder;
    let mut reader = image::ImageReader::new(io::Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    (limits.max_image_width, limits.max_image_height, limits.max_alloc) = (Some(8192), Some(8192), Some(128 << 20));
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    let turn = decoder.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut image = DynamicImage::from_decoder(decoder).ok()?;
    image.apply_orientation(turn);
    let large = image.width().max(image.height()) > edge;
    Some(if large { image.thumbnail(edge, edge) } else { image }.into_rgba8())
}

fn is_paged(extension: &str) -> bool {
    matches!(extension, "pdf" | "pptx" | "pptm" | "ppsx")
}

pub(crate) fn has_thumbnail(path: &Path) -> bool {
    let extension = extension(path);
    is_paged(&extension)
        || is_video(&extension)
        || image_format(&extension).is_some()
        || matches!(extension.as_str(), "gif" | "tif" | "tiff" | "ico" | "heic" | "heif" | "avif")
}

/// Thumbnails can reuse decoded previews, but never add to the shared store.
pub(crate) fn load_thumbnail(path: &Path, max_bytes: u64, edge: u32, cancelled: &AtomicBool) -> Option<RgbaImage> {
    if let Some(stored) = shell_picture::stored(path, edge) {
        return Some(stored);
    }
    if is_paged(&extension(path)) {
        if cancelled.load(Ordering::Acquire) || !can_read_local(path) {
            return None;
        }
        let blocked = path.ancestors().any(|part| {
            fs::symlink_metadata(part).map_or(true, |data| attributes_block_preview(data.file_attributes()))
        });
        if blocked || open_checked(path).is_err() {
            return None;
        }
        return shrink(&pages::cover(path, edge, cancelled)?, edge);
    }
    load_with(path, max_bytes, cancelled, false)?.thumbnail(edge)
}

fn load_with(path: &Path, max_bytes: u64, cancelled: &AtomicBool, keep: bool) -> Option<Loaded> {
    if cancelled.load(Ordering::Acquire) {
        return None;
    }
    let result = read_preview(path, max_bytes, cancelled, keep);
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

pub(crate) fn attributes_block_preview(attributes: u32) -> bool {
    attributes & (OFFLINE | FILE_ATTRIBUTE_REPARSE_POINT) != 0
}

pub(crate) fn can_read_local(path: &Path) -> bool {
    let root = path.ancestors().last().filter(|root| root.has_root());
    root.is_some_and(|root| {
        let root: Vec<u16> = root.as_os_str().encode_wide().chain(Some(0)).collect();
        matches!(
            unsafe { GetDriveTypeW(root.as_ptr()) },
            DRIVE_FIXED | DRIVE_REMOVABLE
        )
    })
}

fn read_preview(path: &Path, max_bytes: u64, cancelled: &AtomicBool, keep: bool) -> io::Result<Loaded> {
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
    // Another process can change the file while it is read. The key is checked again before keeping it.
    let key = cache::FileKey::new(path, &metadata);
    if let Some(loaded) = cache::file(&key) {
        return Ok(loaded);
    }
    let extension = extension(path);
    let (content, facts) = read_content(path, &extension, &key, &metadata, max_bytes, cancelled)?;
    if cancelled.load(Ordering::Acquire) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let failed = matches!(content, Content::Details(_));
    let mut loaded = Loaded::new(content, Some(&metadata));
    loaded.facts = facts;
    if host::available(&extension) {
        if from_internet(path) {
            if matches!(extension.as_str(), "doc" | "xls" | "rtf") {
                loaded.content = Content::Details("This file came from the internet. Open it to view it in Office's protected mode.".into());
            }
        } else {
            loaded.native_path = path.to_str().unwrap_or_default().to_owned();
        }
    }
    let unchanged = fs::symlink_metadata(path).is_ok_and(|now| cache::FileKey::new(path, &now) == key);
    if keep && !failed && unchanged {
        let mut shelved = loaded.clone();
        if let Content::Document(book) = &mut shelved.content {
            *book = book.shelved();
        }
        cache::keep_file(key, &shelved);
    }
    Ok(loaded)
}

/// Files marked by a browser or mail app are never handed to other apps' preview code.
fn from_internet(path: &Path) -> bool {
    let mut stream = path.as_os_str().to_owned();
    stream.push(":Zone.Identifier");
    let mut mark = Vec::new();
    match File::open(stream) {
        Ok(file) => {
            // A marker that cannot be read counts as one from the internet.
            file.take(4096).read_to_end(&mut mark).is_err()
                || String::from_utf8_lossy(&mark).lines().any(|line| matches!(line.trim(), "ZoneId=3" | "ZoneId=4"))
        }
        Err(error) => error.kind() == io::ErrorKind::PermissionDenied || matches!(error.raw_os_error(), Some(32 | 33)),
    }
}

type Facts = Vec<(String, String)>;

fn read_content(path: &Path, extension: &str, key: &cache::FileKey, metadata: &Metadata, max_bytes: u64, cancelled: &AtomicBool) -> io::Result<(Content, Facts)> {
    let details = |message: &str| Ok((Content::Details(message.into()), Vec::new()));
    const TOO_BIG: &str = "This file exceeds the preview size limit.";
    match extension {
        // Pages are streamed from disk, so size alone does not matter.
        "pdf" | "pptx" | "pptm" | "ppsx" => {
            if let Err(error) = open_checked(path) {
                return details(unavailable_message(&error));
            }
            return match pages::open(path, key.clone(), extension != "pdf", cancelled) {
                Ok(book) => Ok((Content::Document(book), Vec::new())),
                Err(reason) => details(&reason),
            };
        }
        "docx" | "docm" | "xlsx" | "xlsm" | "ppt" | "pps" => {
            if metadata.len() > max_bytes {
                return details(TOO_BIG);
            }
            if let Err(error) = open_checked(path) {
                return details(unavailable_message(&error));
            }
            return match document::ask(path, cancelled)? {
                Some((_, Some(image))) => Ok((Content::Cover(image, "Cover"), Vec::new())),
                Some((answer, None)) if !answer.tables.is_empty() && answer.tables.iter().all(|table| table.columns.len() < 100) => {
                    Ok((Content::Tables { tables: Arc::new(answer.tables), clipped: answer.clipped, note: answer.note }, answer.facts))
                }
                Some((answer, None)) if !answer.lines.is_empty() => {
                    Ok((Content::Text(Text { lines: Arc::new(answer.lines), width: 0, numbered: false, clipped: answer.clipped }), answer.facts))
                }
                _ if matches!(extension, "ppt" | "pps") => details("This older format needs PowerPoint. Save it as PPTX to preview it here."),
                _ => details("This document is protected, damaged or empty."),
            };
        }
        "doc" | "xls" | "rtf" => return details("This format needs Microsoft Office for a preview."),
        "zip" | "jar" | "nupkg" | "vsix" => {
            let file = match open_checked(path) {
                Ok(file) => file,
                Err(error) => return details(unavailable_message(&error)),
            };
            let content = media::archive_listing(file, cancelled);
            return Ok((content.unwrap_or(Content::Details("This ZIP listing could not be read.".into())), Vec::new()));
        }
        _ => {}
    }
    if is_media(extension) {
        let mut file = match open_checked(path) {
            Ok(file) => file,
            Err(error) => return details(unavailable_message(&error)),
        };
        if extension == "avi" && metadata.len() <= MEDIA_BYTES {
            let bytes = read_prefix(&mut file, MEDIA_BYTES as usize, cancelled)?;
            // Some small camera clips have no Windows codec, but their first frame is a JPEG.
            if let Some(frame) = media::avi_frame(&bytes, cancelled) {
                return Ok((frame, Vec::new()));
            }
        }
        drop(file);
        let Some((answer, cover)) = document::ask(path, cancelled)? else {
            return details("This media file is damaged or not supported.");
        };
        let content = Content::Media { path: path.to_str().unwrap_or_default().to_owned(), video: is_video(extension), cover };
        return Ok((content, answer.facts));
    }
    if let Some(format) = image_format(extension) {
        if metadata.len() > max_bytes.min(IMAGE_BYTES) {
            return details(TOO_BIG);
        }
        let mut file = match open_checked(path) {
            Ok(file) => file,
            Err(error) => return details(unavailable_message(&error)),
        };
        let bytes = read_prefix(&mut file, IMAGE_BYTES as usize + 1, cancelled)?;
        let (decoded, facts) = photo(&bytes, format, PHOTO_PIXELS, cancelled);
        if let Some((pixels, size)) = decoded {
            return Ok((Content::Picture { pixels, size }, facts));
        }
        drop(bytes);
        return windows_picture(path, facts, cancelled);
    }
    if matches!(extension, "gif" | "tif" | "tiff" | "ico" | "heic" | "heif" | "avif" | "jxr" | "dng" | "cr2" | "cr3" | "nef" | "arw" | "orf" | "rw2") {
        if metadata.len() > max_bytes.max(IMAGE_BYTES) {
            return details(TOO_BIG);
        }
        if let Err(error) = open_checked(path) {
            return details(unavailable_message(&error));
        }
        return windows_picture(path, Vec::new(), cancelled);
    }
    let mut file = match open_checked(path) {
        Ok(file) => file,
        Err(error) => return details(unavailable_message(&error)),
    };
    let head = read_prefix(&mut file, 4096, cancelled)?;
    if head.is_empty() {
        return details("Empty file");
    }
    // A quick look at the start avoids reading large binary files.
    if head.contains(&0) && !head.starts_with(&[0xff, 0xfe]) && !head.starts_with(&[0xfe, 0xff]) {
        return details("No preview available.");
    }
    let mut bytes = head;
    bytes.extend(read_prefix(&mut file, TEXT_BYTES + 1 - bytes.len().min(TEXT_BYTES), cancelled)?);
    let known = code::known(extension) || matches!(extension, "" | "txt" | "log" | "md" | "markdown" | "csv" | "tsv");
    let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default().trim_start_matches('.').to_ascii_lowercase();
    let style = if code::known(extension) || !code::known(&name) { extension } else { &name };
    Ok((decode_text(&bytes, known).map_or(Content::Details("No preview available.".into()), |(text, clipped)| styled::format(text, clipped, style)), Vec::new()))
}

fn image_format(extension: &str) -> Option<ImageFormat> {
    Some(match extension {
        "jpg" | "jpeg" | "jfif" => ImageFormat::Jpeg,
        "png" => ImageFormat::Png,
        "bmp" => ImageFormat::Bmp,
        "webp" => ImageFormat::WebP,
        _ => return None,
    })
}

fn windows_picture(path: &Path, facts: Facts, cancelled: &AtomicBool) -> io::Result<(Content, Facts)> {
    Ok(match document::ask(path, cancelled)? {
        Some((answer, Some(pixels))) => (Content::Picture { pixels, size: answer.size }, facts),
        _ => (Content::Details("This picture is damaged, or Windows has no codec for it.".into()), Vec::new()),
    })
}

/// Opens a file without following links and without blocking other apps.
fn open_checked(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new().read(true).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(path)?;
    let actual = file.metadata()?;
    if attributes_block_preview(actual.file_attributes()) || !actual.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(file)
}

pub(crate) fn detected_format(path: &Path) -> Option<&'static str> {
    if !can_read_local(path) { return None; }
    let _parents = crate::file_jobs::pin_folders(path.parent()?).ok()?;
    let file = open_checked(path).ok()?;
    let mut header = Vec::new();
    file.take(32).read_to_end(&mut header).ok()?;
    header_format(&header)
}

fn header_format(header: &[u8]) -> Option<&'static str> {
    let signatures: &[(&[u8], &str)] = &[
        (b"\x89PNG\r\n\x1a\n", "PNG image"),
        (b"\xff\xd8\xff", "JPEG image"),
        (b"GIF87a", "GIF image"),
        (b"GIF89a", "GIF image"),
        (b"II*\0", "TIFF image"),
        (b"MM\0*", "TIFF image"),
        (b"%PDF-", "PDF document"),
        (b"PK\x03\x04", "ZIP container"),
        (b"PK\x05\x06", "ZIP container"),
        (b"7z\xbc\xaf\x27\x1c", "7z archive"),
        (b"Rar!\x1a\x07\x00", "RAR archive"),
        (b"Rar!\x1a\x07\x01\x00", "RAR archive"),
        (b"fLaC", "FLAC audio"),
        (b"OggS", "Ogg container"),
    ];
    if let Some((_, label)) = signatures.iter().find(|(magic, _)| header.starts_with(magic)) {
        return Some(label);
    }
    if header.starts_with(b"RIFF") {
        return match header.get(8..12) {
            Some(b"WEBP") => Some("WebP image"),
            Some(b"WAVE") => Some("WAVE audio"),
            Some(b"AVI ") => Some("AVI video"),
            _ => None,
        };
    }
    match header.get(4..12) {
        Some(b"ftypavif" | b"ftypavis") => Some("AVIF image"),
        Some(b"ftypheic" | b"ftypheix") => Some("HEIC image"),
        Some(b"ftypisom" | b"ftypmp41" | b"ftypmp42") => Some("ISO media container"),
        _ => None,
    }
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

/// Text in UTF-8, UTF-16 or, for known text files, the older Windows encoding.
fn decode_text(bytes: &[u8], known: bool) -> Option<(String, bool)> {
    let mut clipped = bytes.len() > TEXT_BYTES;
    let bytes = &bytes[..bytes.len().min(TEXT_BYTES)];
    let wide = |body: &[u8], word: fn([u8; 2]) -> u16| String::from_utf16_lossy(&body.chunks_exact(2).map(|c| word([c[0], c[1]])).collect::<Vec<_>>());
    let mut text = if let Some(body) = bytes.strip_prefix(&[0xff, 0xfe]) {
        wide(body, u16::from_le_bytes)
    } else if let Some(body) = bytes.strip_prefix(&[0xfe, 0xff]) {
        wide(body, u16::from_be_bytes)
    } else {
        let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
        match std::str::from_utf8(bytes) {
            Ok(text) => text.to_owned(),
            Err(error) if clipped && error.error_len().is_none() => std::str::from_utf8(&bytes[..error.valid_up_to()]).ok()?.to_owned(),
            Err(_) if known => bytes.iter().map(|byte| char::from(*byte)).filter(|ch| !('\u{80}'..'\u{a0}').contains(ch)).collect(),
            Err(_) => return None,
        }
    };
    if text.contains('\0') || text.chars().take(4096).filter(|ch| ch.is_control() && !matches!(ch, '\t' | '\r' | '\n' | '\u{1b}' | '\u{c}')).count() > 0 {
        return None;
    }
    if let Some((end, _)) = text.match_indices('\n').nth(TEXT_LINES - 1) {
        clipped |= end + 1 < text.len();
        text.truncate(end);
    }
    (!text.is_empty()).then_some((text, clipped))
}

fn decoder(bytes: &[u8], format: ImageFormat) -> Option<impl ImageDecoder + '_> {
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    reader.into_decoder().ok()
}

fn decode_image(bytes: &[u8], format: ImageFormat) -> Option<RgbaImage> {
    let decoder = decoder(bytes, format)?;
    let (width, height) = decoder.dimensions();
    if u64::from(width) * u64::from(height) > IMAGE_PIXELS {
        return None;
    }
    Some(DynamicImage::from_decoder(decoder).ok()?.into_rgba8())
}

type Photo = (Pixels, (u32, u32));

/// Decodes a photo upright. Camera details survive even when the photo is too large.
fn photo(bytes: &[u8], format: ImageFormat, most: u64, cancelled: &AtomicBool) -> (Option<Photo>, Facts) {
    let Some(mut decoder) = decoder(bytes, format) else { return (None, Vec::new()) };
    let facts = decoder.exif_metadata().ok().flatten().map(|data| exif::facts(&data)).unwrap_or_default();
    let turn = decoder.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    let (width, height) = decoder.dimensions();
    if u64::from(width) * u64::from(height) > most || cancelled.load(Ordering::Acquire) {
        return (None, facts);
    }
    let Ok(mut image) = DynamicImage::from_decoder(decoder) else { return (None, facts) };
    if cancelled.load(Ordering::Acquire) {
        return (None, facts);
    }
    image.apply_orientation(turn);
    let size = (image.width(), image.height());
    let image = if width.max(height) > IMAGE_EDGE { image.thumbnail(IMAGE_EDGE, IMAGE_EDGE) } else { image }.into_rgba8();
    (Some((Pixels::clone_from_slice(image.as_raw(), image.width(), image.height()), size)), facts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detected_formats_use_headers_and_preserve_container_names() {
        assert_eq!(header_format(b"\x89PNG\r\n\x1a\n"), Some("PNG image"));
        assert_eq!(header_format(b"PK\x03\x04"), Some("ZIP container"));
        assert_eq!(header_format(b"RIFF\0\0\0\0WEBP"), Some("WebP image"));
        assert_eq!(header_format(b"RIFF"), None);
        assert_eq!(header_format(b"photo.jpg"), None);
    }

    #[test]
    fn one_wide_page_does_not_set_the_fit_size() {
        assert_eq!(common(&[(1200., 800.), (600., 800.), (600., 800.)]), (600., 800.));
        assert_eq!(common(&[(600., 800.), (800., 600.)]), (600., 800.));
    }

    #[test]
    fn table_headers_are_not_repeated_as_rows() {
        let rows = vec![vec!["Name".to_owned()], vec!["Oak".to_owned()]];
        let table = |header| Table::new(String::new(), rows.clone(), header);
        let tables = Arc::new(vec![table(true), table(false)]);
        assert_eq!(Rows(tables.clone(), 0).row_count(), 1);
        assert_eq!(Rows(tables, 1).row_count(), 2);
    }

    #[test]
    fn unusual_internet_markers_still_count() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("report.docx");
        fs::write(&path, b"x").unwrap();
        assert!(!from_internet(&path));
        let mark = |bytes: &[u8]| fs::write(dir.path().join("report.docx:Zone.Identifier"), bytes).unwrap();
        mark(b"[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=https://example.com/caf\xe9");
        assert!(from_internet(&path));
        mark(&[b"[ZoneTransfer]\nZoneId=3\nHostUrl=".as_slice(), "é".repeat(4000).as_bytes()].concat());
        assert!(from_internet(&path));
        mark(b"[ZoneTransfer]\r\nZoneId=1");
        assert!(!from_internet(&path));
    }

    #[test]
    fn unsupported_file_has_no_binary_dump_or_native_handler() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.exe");
        fs::write(&path, b"MZ\0\0").unwrap();
        let result = read_preview(&path, 1024, &AtomicBool::new(false), true).unwrap();
        assert!(matches!(result.content, Content::Details(text) if text == "No preview available."));
        assert!(result.native_path.is_empty());
    }

    #[test]
    fn text_is_bounded_and_binary_is_rejected() {
        let (text, clipped) = decode_text("line\n".repeat(6000).as_bytes(), true).unwrap();
        assert_eq!((text.lines().count(), clipped), (TEXT_LINES, true));
        assert!(decode_text(b"binary\0payload", true).is_none());
        assert_eq!(decode_text(&[0xff, 0xfe, b'A', 0], false).unwrap().0, "A");
        assert_eq!(decode_text(&[0xfe, 0xff, 0, b'A'], false).unwrap().0, "A");
        assert_eq!(decode_text(b"caf\xe9", true).unwrap().0, "caf\u{e9}");
        assert!(decode_text(b"caf\xe9", false).is_none());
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
