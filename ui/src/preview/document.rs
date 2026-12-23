//! Reads documents, large photos and media details. Everything here runs in a helper process.
use std::{
    fs::File,
    io::{self, Read, Write},
    path::Path,
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use windows::{
    core::{Interface, HSTRING},
    Data::Pdf::{PdfDocument, PdfPageRenderOptions},
    Graphics::Imaging::{
        BitmapAlphaMode, BitmapDecoder, BitmapInterpolationMode, BitmapPixelFormat,
        BitmapTransform, ColorManagementMode, ExifOrientationMode,
    },
    Storage::{
        FileAccessMode,
        FileProperties::{ThumbnailMode, ThumbnailType},
        StorageFile,
        Streams::{DataReader, IRandomAccessStream, InMemoryRandomAccessStream},
    },
    Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED},
};

use super::{office, slides, worker, Line, Pixels, Table, IMAGE_EDGE};

const TEXT_LIMIT: usize = 24 * 1024 * 1024;
const ANSWER_LIMIT: u64 = 80 * 1024 * 1024;
const WRONG_PASSWORD: i32 = 0x8007_052bu32 as i32;

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Answer {
    pub lines: Vec<Line>,
    pub tables: Vec<Table>,
    pub facts: Vec<(String, String)>,
    pub note: String,
    pub clipped: bool,
    /// The size of the original picture or video.
    pub size: (u32, u32),
    /// The size of the pixels that follow, if any.
    pub image: (u32, u32),
}

/// Asks a helper process about a file. The reply is checked before use.
pub(super) fn ask(path: &Path, cancelled: &AtomicBool) -> io::Result<Option<(Answer, Option<Pixels>)>> {
    let Some(bytes) = worker::ask("answer", path, ANSWER_LIMIT, cancelled)? else { return Ok(None) };
    Ok(parse(&bytes))
}

fn parse(bytes: &[u8]) -> Option<(Answer, Option<Pixels>)> {
    let length = u32::from_le_bytes(bytes.get(..4)?.try_into().ok()?) as usize;
    let end = length.checked_add(4)?;
    let answer: Answer = serde_json::from_slice(bytes.get(4..end)?).ok()?;
    let (width, height) = answer.image;
    let pixels = &bytes[end..];
    if width == 0 || height == 0 {
        return Some((answer, None));
    }
    if width.checked_mul(height)?.checked_mul(4)? as usize != pixels.len() {
        return None;
    }
    Some((answer, Some(Pixels::clone_from_slice(pixels, width, height))))
}

pub(super) fn cover(path: &Path, cancelled: &AtomicBool) -> io::Result<Option<Vec<u8>>> {
    worker::ask("cover", path, 16 * 1024 * 1024, cancelled)
}

/// Entry point of the helper process.
pub(crate) fn run(mode: &str, path: &Path) -> Result<()> {
    let folder = path.parent().context("Missing document directory")?;
    let _folders = crate::file_jobs::pin_folders(folder)?;
    let source = crate::file_jobs::source_file(path)?;
    unsafe { RoInitialize(RO_INIT_MULTITHREADED)? };
    let extension = super::extension(path);
    match mode {
        "pages" if extension == "pdf" => pdf_pages(path),
        "pages" => slide_pages(source),
        "cover" => {
            let document = open_pdf(path)?;
            let size = document.GetPage(0)?.Size()?;
            let scale = 1400. / size.Width.max(size.Height);
            let png = render_page(&document, 0, (size.Width * scale) as u32, (size.Height * scale) as u32, false)?;
            Ok(io::stdout().lock().write_all(&png)?)
        }
        "answer" => {
            let (mut answer, image) = match extension.as_str() {
                "docx" | "docm" => (office::document(source)?, None),
                "xlsx" | "xlsm" => (office::workbook(source)?, None),
                "ppt" | "pps" => thumbnail(path, ThumbnailMode::SingleItem)?.map(|image| (Answer::default(), Some(image))).context("No slide picture")?,
                extension if super::is_media(extension) => media(path, extension)?,
                _ => picture(path)?,
            };
            if let Some((width, height, _)) = &image {
                answer.image = (*width, *height);
            }
            let text = serde_json::to_vec(&answer)?;
            ensure!(text.len() <= TEXT_LIMIT, "Preview text is too large");
            let mut output = io::stdout().lock();
            output.write_all(&(text.len() as u32).to_le_bytes())?;
            output.write_all(&text)?;
            if let Some((_, _, pixels)) = image {
                output.write_all(&pixels)?;
            }
            Ok(output.flush()?)
        }
        _ => bail!("Unknown preview mode"),
    }
}

type Bitmap = (u32, u32, Vec<u8>);

fn storage(path: &Path) -> Result<StorageFile> {
    // Windows storage accepts backslashes only.
    let path = path.to_str().context("Unusual file name")?.replace('/', "\\");
    Ok(StorageFile::GetFileFromPathAsync(&HSTRING::from(path))?.get()?)
}

fn open_pdf(path: &Path) -> Result<PdfDocument> {
    let file = storage(path).map_err(|_| anyhow::anyhow!("Windows could not open this PDF."))?;
    PdfDocument::LoadFromFileAsync(&file)?.get().map_err(|error| {
        anyhow::anyhow!(if error.code().0 == WRONG_PASSWORD {
            "This PDF needs a password. Open it to enter one."
        } else {
            "This PDF is damaged and cannot be read."
        })
    })
}

fn pdf_pages(path: &Path) -> Result<()> {
    let document = match open_pdf(path) {
        Ok(document) => document,
        Err(error) => return worker::serve(Err(error), |_, _| bail!("closed")),
    };
    let started = Instant::now();
    let mut sizes = Vec::new();
    let count = document.PageCount()?.min(20_000);
    for index in 0..count {
        // Very long documents assume the last measured size for the rest.
        let size = if started.elapsed() < Duration::from_millis(250) || sizes.is_empty() {
            document.GetPage(index).and_then(|page| page.Size()).ok().map(|size| (size.Width, size.Height))
        } else {
            None
        };
        let usable = |size: &(f32, f32)| [size.0, size.1].iter().all(|side| side.is_finite() && (1. ..50_000.).contains(side));
        sizes.push(size.filter(usable).or(sizes.last().copied()).unwrap_or((816., 1056.)));
    }
    if sizes.is_empty() {
        return worker::serve(Err(anyhow::anyhow!("This PDF has no pages.")), |_, _| bail!("closed"));
    }
    let shapes = sizes.clone();
    worker::serve(Ok(sizes), |page, width| {
        let shape = shapes[page as usize];
        let height = (f64::from(width) * f64::from(shape.1) / f64::from(shape.0)).round().max(1.) as u32;
        bitmap(&render_page(&document, page, width, height, true)?)
    })
}

/// Windows draws the page. BMP avoids compressing pixels that are read back at once.
fn render_page(document: &PdfDocument, index: u32, width: u32, height: u32, bmp: bool) -> Result<Vec<u8>> {
    let page = document.GetPage(index)?;
    let stream = InMemoryRandomAccessStream::new()?;
    let options = PdfPageRenderOptions::new()?;
    options.SetDestinationWidth(width.max(1))?;
    options.SetDestinationHeight(height.max(1))?;
    // High contrast must not repaint the page in system colors.
    options.SetIsIgnoringHighContrast(true)?;
    if bmp {
        options.SetBitmapEncoderId(windows::Graphics::Imaging::BitmapEncoder::BmpEncoderId()?)?;
    }
    page.RenderWithOptionsToStreamAsync(&stream, &options)?.get()?;
    let size = stream.Size()?;
    ensure!(size > 0 && size <= 80 * 1024 * 1024, "Rendered page exceeds the preview limit");
    let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0)?)?;
    ensure!(reader.LoadAsync(size as u32)?.get()? == size as u32, "Incomplete rendered page");
    let mut bytes = vec![0; size as usize];
    reader.ReadBytes(&mut bytes)?;
    Ok(bytes)
}

/// Converts an uncompressed 32-bit BMP to RGBA.
fn bitmap(bytes: &[u8]) -> Result<Bitmap> {
    let field = |at: usize| -> Result<u32> { Ok(u32::from_le_bytes(bytes.get(at..at + 4).context("Short bitmap")?.try_into()?)) };
    let (start, width, height) = (field(10)? as usize, field(18)?, field(22)? as i32);
    let rows = height.unsigned_abs();
    ensure!(bytes.starts_with(b"BM") && width > 0 && rows > 0 && width.checked_mul(rows).is_some_and(|area| area <= worker::PAGE_PIXELS), "Unexpected bitmap");
    let depth = field(28)? & 0xffff;
    ensure!(depth == 32 || depth == 24, "Unexpected bitmap");
    let step = depth as usize / 8;
    let stride = (width as usize * step).next_multiple_of(4);
    let body = bytes.get(start..start + stride * rows as usize).context("Short bitmap")?;
    let mut pixels = Vec::with_capacity(width as usize * rows as usize * 4);
    for row in 0..rows as usize {
        let row = if height > 0 { rows as usize - 1 - row } else { row };
        for pixel in body[row * stride..][..width as usize * step].chunks_exact(step) {
            pixels.extend_from_slice(&[pixel[2], pixel[1], pixel[0], 255]);
        }
    }
    Ok((width, rows, pixels))
}

fn slide_pages(source: File) -> Result<()> {
    let mut deck = match slides::Deck::open(source) {
        Ok(deck) => deck,
        Err(_) => return worker::serve(Err(anyhow::anyhow!("This presentation is protected or damaged.")), |_, _| bail!("closed")),
    };
    let sizes = vec![deck.size(); deck.count()];
    worker::serve(Ok(sizes), |page, width| deck.render(page as usize, width))
}

fn decode(stream: &IRandomAccessStream) -> Result<((u32, u32), Bitmap)> {
    let decoder = BitmapDecoder::CreateAsync(stream)?.get()?;
    let (width, height) = (decoder.PixelWidth()?, decoder.PixelHeight()?);
    ensure!(width > 0 && height > 0 && u64::from(width) * u64::from(height) <= 400_000_000, "Picture is too large");
    let real = (decoder.OrientedPixelWidth()?, decoder.OrientedPixelHeight()?);
    let scale = (f64::from(IMAGE_EDGE) / f64::from(width.max(height))).min(1.);
    let shrink = |side: u32| ((f64::from(side) * scale).round() as u32).max(1);
    let transform = BitmapTransform::new()?;
    transform.SetScaledWidth(shrink(width))?;
    transform.SetScaledHeight(shrink(height))?;
    transform.SetInterpolationMode(BitmapInterpolationMode::Fant)?;
    let data = decoder.GetPixelDataTransformedAsync(
        BitmapPixelFormat::Rgba8,
        BitmapAlphaMode::Straight,
        &transform,
        ExifOrientationMode::RespectExifOrientation,
        ColorManagementMode::ColorManageToSRgb,
    )?.get()?;
    let pixels = data.DetachPixelData()?.to_vec();
    let turned = real.0 != width;
    let size = if turned { (shrink(height), shrink(width)) } else { (shrink(width), shrink(height)) };
    ensure!(pixels.len() == size.0 as usize * size.1 as usize * 4, "Unexpected picture data");
    Ok((real, (size.0, size.1, pixels)))
}

fn picture(path: &Path) -> Result<(Answer, Option<Bitmap>)> {
    let stream = storage(path)?.OpenAsync(FileAccessMode::Read)?.get()?;
    let (size, image) = decode(&stream)?;
    Ok((Answer { size, ..Answer::default() }, Some(image)))
}

fn thumbnail(path: &Path, mode: ThumbnailMode) -> Result<Option<Bitmap>> {
    let thumb = storage(path)?.GetThumbnailAsyncOverloadDefaultOptions(mode, 1024)?.get()?;
    if thumb.Type()? != ThumbnailType::Image {
        return Ok(None);
    }
    Ok(Some(decode(&thumb.cast()?)?.1))
}

fn media(path: &Path, extension: &str) -> Result<(Answer, Option<Bitmap>)> {
    // A playlist with a media extension could point to the internet.
    let mut head = [0; 16];
    let read = File::open(path)?.read(&mut head)?;
    let head = String::from_utf8_lossy(&head[..read]).trim_start_matches(['\u{feff}', ' ', '\n', '\r']).to_ascii_lowercase();
    ensure!(read > 0 && !head.starts_with('<') && !head.starts_with('#') && !head.starts_with('['), "Not a media file");
    let properties = storage(path)?.Properties()?;
    let mut answer = Answer::default();
    let mut fact = |name: &str, value: String| {
        let value = value.trim().to_owned();
        if !value.is_empty() {
            answer.facts.push((name.to_owned(), super::styled::cell(&value)));
        }
    };
    let time = |duration: windows::Foundation::TimeSpan| {
        let seconds = duration.Duration / 10_000_000;
        if seconds <= 0 { String::new() }
        else if seconds >= 3600 { format!("{}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60) }
        else { format!("{}:{:02}", seconds / 60, seconds % 60) }
    };
    let rate = |bits: u32| if bits == 0 { String::new() } else if bits >= 1_000_000 { format!("{:.1} Mbps", f64::from(bits) / 1e6) } else { format!("{} kbps", bits / 1000) };
    let video = super::is_video(extension);
    if video {
        if let Ok(info) = properties.GetVideoPropertiesAsync().and_then(|job| job.get()) {
            let size = (info.Width().unwrap_or(0), info.Height().unwrap_or(0));
            fact("Title", info.Title().unwrap_or_default().to_string_lossy());
            fact("Length", info.Duration().map(time).unwrap_or_default());
            if size.0 > 0 { fact("Resolution", format!("{} × {}", size.0, size.1)); }
            fact("Bit rate", info.Bitrate().map(rate).unwrap_or_default());
            answer.size = size;
        }
    } else if let Ok(info) = properties.GetMusicPropertiesAsync().and_then(|job| job.get()) {
        fact("Title", info.Title().unwrap_or_default().to_string_lossy());
        fact("Artist", info.Artist().unwrap_or_default().to_string_lossy());
        fact("Album", info.Album().unwrap_or_default().to_string_lossy());
        fact("Length", info.Duration().map(time).unwrap_or_default());
        fact("Bit rate", info.Bitrate().map(rate).unwrap_or_default());
    }
    let mode = if video { ThumbnailMode::VideosView } else { ThumbnailMode::MusicView };
    let image = thumbnail(path, if video { ThumbnailMode::SingleItem } else { mode }).ok().flatten();
    Ok((answer, image))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helper_answers_with_wrong_sizes_are_refused() {
        let answer = |image, extra: usize| {
            let text = serde_json::to_vec(&Answer { image, ..Answer::default() }).unwrap();
            let mut bytes = (text.len() as u32).to_le_bytes().to_vec();
            bytes.extend(text);
            bytes.resize(bytes.len() + extra, 7);
            bytes
        };
        assert!(parse(&answer((2, 2), 16)).unwrap().1.is_some());
        assert!(parse(&answer((2, 2), 15)).is_none());
        assert!(parse(&answer((u32::MAX, 9), 16)).is_none());
        assert!(parse(&u32::MAX.to_le_bytes()).is_none());
        assert!(parse(b"").is_none());
    }
}
