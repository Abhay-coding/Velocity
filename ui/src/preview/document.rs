use std::{
    fs::{self, File},
    io::{self, BufReader, Read},
    os::windows::process::CommandExt,
    path::Path,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use anyhow::{ensure, Context, Result};
use quick_xml::{events::Event, Reader};
use windows::{
    core::HSTRING,
    Data::Pdf::{PdfDocument, PdfPageRenderOptions},
    Storage::{
        StorageFile,
        Streams::{DataReader, InMemoryRandomAccessStream},
    },
    Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED},
};

use super::{preview_image, Content};

const RESPONSE_LIMIT: u64 = 8 * 1024 * 1024;

pub(super) fn render(
    path: &Path,
    extension: &str,
    cancel: &AtomicBool,
) -> io::Result<Option<Content>> {
    let Some(bytes) = worker_bytes(path, cancel)? else {
        return Ok(None);
    };
    if extension == "pdf"
        || matches!(extension, "ppt" | "pptx") && image::guess_format(&bytes).is_ok()
    {
        let Some(format) = image::guess_format(&bytes).ok() else {
            return Ok(None);
        };
        return Ok(preview_image(&bytes, format, cancel).map(Content::Picture));
    }
    Ok(String::from_utf8(bytes).ok().map(|excerpt| Content::Text {
        excerpt,
        clipped: true,
    }))
}

pub(super) fn worker_bytes(path: &Path, cancel: &AtomicBool) -> io::Result<Option<Vec<u8>>> {
    let stage = tempfile::tempdir()?;
    let output = stage.path().join("preview");
    let mut worker = Command::new(std::env::current_exe()?)
        .arg("--document-preview-worker")
        .arg(path)
        .arg(&output)
        .creation_flags(0x08000000) // CREATE_NO_WINDOW
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        if cancel.load(Ordering::Acquire) || Instant::now() >= deadline {
            let _ = worker.kill();
            let _ = worker.wait();
            return Ok(None);
        }
        if let Some(status) = worker.try_wait()? {
            if !status.success() {
                return Ok(None);
            }
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    let file = File::open(output)?;
    let mut bytes = Vec::new();
    file.take(RESPONSE_LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > RESPONSE_LIMIT {
        return Ok(None);
    }
    Ok(Some(bytes))
}

pub(crate) fn worker(path: &Path, output: &Path) -> Result<()> {
    let folder = path.parent().context("Missing document directory")?;
    let _folders = crate::file_jobs::pin_folders(folder)?;
    let _source = crate::file_jobs::source_file(path)?;
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let body = match extension.as_str() {
        "pdf" => pdf(path)?,
        "docx" => office(_source, "word/document.xml", b"t")?.into_bytes(),
        "pptx" => presentation(_source)?,
        "ppt" => windows_thumbnail(path)?,

        "xlsx" => spreadsheet(_source)?.into_bytes(),
        _ => anyhow::bail!("Format unavailable for this worker"),
    };
    ensure!(
        body.len() as u64 <= RESPONSE_LIMIT,
        "Preview response too large"
    );
    use std::io::Write;
    fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(output)?
        .write_all(&body)?;
    Ok(())
}

fn presentation(file: File) -> Result<Vec<u8>> {
    let mut zip = zip::ZipArchive::new(file)?;
    // Prefer the cover saved by PowerPoint. Never launch Office or follow external links.
    for part in [
        "docProps/thumbnail.jpeg",
        "docProps/thumbnail.png",
        "docProps/thumbnail.jpg",
    ] {
        if let Ok(data) = xml_part(&mut zip, part) {
            if image::guess_format(&data).is_ok() {
                return Ok(data);
            }
        }
    }
    let mut numbers: Vec<u32> = zip
        .file_names()
        .filter_map(|name| {
            name.ok()?
                .strip_prefix("ppt/slides/slide")?
                .strip_suffix(".xml")?
                .parse()
                .ok()
        })
        .collect();
    numbers.sort_unstable();
    let mut outline = String::new();
    for n in numbers.into_iter().take(12) {
        let xml = xml_part(&mut zip, &format!("ppt/slides/slide{n}.xml"))?;
        let text = values(&xml, b"t")?.join("\n");
        outline.push_str(&format!("Slide {n}\n{text}\n\n"));
    }
    ensure!(!outline.is_empty(), "No slides");
    Ok(outline.into_bytes())
}

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() };
    }
}

fn windows_thumbnail(path: &Path) -> Result<Vec<u8>> {
    use windows::Storage::FileProperties::{ThumbnailMode, ThumbnailType};
    unsafe {
        RoInitialize(RO_INIT_MULTITHREADED)?;
    }
    let _apartment = Apartment;
    let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(path.as_os_str()))?.get()?;
    let thumb = file
        .GetThumbnailAsyncOverloadDefaultOptions(ThumbnailMode::SingleItem, 1024)?
        .get()?;
    ensure!(thumb.Type()? == ThumbnailType::Image, "No slide thumbnail");
    let size = thumb.Size()?;
    ensure!(size > 0 && size <= RESPONSE_LIMIT, "Invalid slide size");
    let reader = DataReader::CreateDataReader(&thumb.GetInputStreamAt(0)?)?;
    ensure!(
        reader.LoadAsync(size as u32)?.get()? == size as u32,
        "Incomplete slide"
    );
    let mut data = vec![0; size as usize];
    reader.ReadBytes(&mut data)?;
    Ok(data)
}

fn pdf(path: &Path) -> Result<Vec<u8>> {
    unsafe {
        RoInitialize(RO_INIT_MULTITHREADED)?;
    }
    let _apartment = Apartment;
    let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(path.as_os_str()))?.get()?;
    let document = PdfDocument::LoadFromFileAsync(&file)?.get()?;
    let page = document.GetPage(0)?;
    let size = page.Size()?;
    ensure!(
        size.Width.is_finite() && size.Height.is_finite() && size.Width > 0. && size.Height > 0.,
        "Invalid page size"
    );
    let scale = 1400. / size.Width.max(size.Height);
    let stream = InMemoryRandomAccessStream::new()?;
    let options = PdfPageRenderOptions::new()?;
    options.SetDestinationWidth((size.Width * scale).round().max(1.) as u32)?;
    options.SetDestinationHeight((size.Height * scale).round().max(1.) as u32)?;
    page.RenderWithOptionsToStreamAsync(&stream, &options)?
        .get()?;
    let size = stream.Size()?;
    ensure!(
        size > 0 && size <= RESPONSE_LIMIT,
        "Rendered page exceeds the preview limit"
    );
    let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0)?)?;
    ensure!(
        reader.LoadAsync(size as u32)?.get()? == size as u32,
        "Incomplete rendered page"
    );
    let mut bytes = vec![0; size as usize];
    reader.ReadBytes(&mut bytes)?;
    Ok(bytes)
}

fn xml_part(archive: &mut zip::ZipArchive<File>, name: &str) -> Result<Vec<u8>> {
    let part = archive.by_name(name)?;
    let mut bytes = Vec::new();
    part.take(2 * 1024 * 1024 + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= 2 * 1024 * 1024,
        "Document part exceeds the preview limit"
    );
    Ok(bytes)
}

fn values(xml: &[u8], key: &[u8]) -> Result<Vec<String>> {
    let mut reader = Reader::from_reader(BufReader::new(xml));
    let mut buffer = Vec::new();
    let mut rows = Vec::new();
    let mut value = None::<String>;
    loop {
        match reader.read_event_into(&mut buffer)? {
            Event::Start(tag) if tag.local_name().as_ref() == key => value = Some(String::new()),
            Event::Text(text) => {
                if let Some(value) = &mut value {
                    value.push_str(&text.decode()?);
                }
            }
            Event::GeneralRef(entity) => {
                if let Some(value) = &mut value {
                    if let Some(ch) = entity.resolve_char_ref()? {
                        value.push(ch);
                    } else if let Some(ch) =
                        quick_xml::escape::resolve_predefined_entity(&entity.decode()?)
                    {
                        value.push_str(ch);
                    }
                }
            }
            Event::End(tag) if tag.local_name().as_ref() == key => {
                if let Some(text) = value.take() {
                    rows.push(
                        text.chars()
                            .take(256)
                            .filter(|ch| !ch.is_control())
                            .collect(),
                    );
                    if rows.len() >= 160 {
                        break;
                    }
                }
            }
            Event::Eof => break,
            _ => {}
        }
        buffer.clear();
    }
    Ok(rows)
}

fn office(file: File, name: &str, field: &[u8]) -> Result<String> {
    let mut archive = zip::ZipArchive::new(file)?;
    Ok(values(&xml_part(&mut archive, name)?, field)?.join("\n"))
}

fn spreadsheet(file: File) -> Result<String> {
    let mut archive = zip::ZipArchive::new(file)?;
    let sheet = xml_part(&mut archive, "xl/worksheets/sheet1.xml")?;
    let cells = values(&sheet, b"v")?;
    // Shared values are shown separately when the workbook uses a string table.
    let mut result = cells.join("\n");
    if archive.index_for_name("xl/sharedStrings.xml").is_some() {
        result.push_str("\n\nShared text\n");
        result
            .push_str(&values(&xml_part(&mut archive, "xl/sharedStrings.xml")?, b"t")?.join("\n"));
    }
    Ok(result)
}
