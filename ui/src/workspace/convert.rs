use anyhow::{ensure, Context, Result};
use image::{
    codecs::jpeg::JpegEncoder, DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits,
};
use std::{
    fs::File,
    io::{BufReader, Read, Seek, Write},
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};
use zip::{write::SimpleFileOptions, ZipWriter};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Format {
    Zip,
    Compact,
    Jpeg,
    Png,
    Webp,
    Pdf,
    Word,
    Page,
}

impl Format {
    pub(super) fn options(files: &[PathBuf]) -> Vec<(Self, &'static str)> {
        let mut choices = vec![(Self::Zip, "Compress to ZIP")];
        let [file] = files else { return choices };
        let ext = file
            .extension()
            .unwrap_or_default()
            .to_string_lossy()
            .to_ascii_lowercase();
        match ext.as_str() {
            "jpg" | "jpeg" | "png" | "bmp" | "webp" => {
                choices.push((Self::Compact, "Smaller JPEG · quality 76"));
                if !matches!(ext.as_str(), "jpg" | "jpeg") {
                    choices.push((Self::Jpeg, "JPEG · quality 92"));
                }
                if ext != "png" {
                    choices.push((Self::Png, "PNG"));
                }
                if ext != "webp" {
                    choices.push((Self::Webp, "WebP · lossless"));
                }
                choices.push((Self::Pdf, "PDF · one image"));
            }
            "txt" | "md" | "csv" | "log" => choices.push((Self::Word, "Word · plain text to DOCX")),
            "pdf" => choices.push((Self::Page, "First page to PNG")),
            _ => {}
        }
        choices
    }
}

pub(super) fn run(paths: &[PathBuf], format: Format, cancel: &AtomicBool) -> Result<String> {
    let start = Instant::now();
    let source = paths.first().context("Select a file")?;
    let dir = source.parent().context("Missing source folder")?;
    ensure!(!cancel.load(Ordering::Acquire), "Cancelled");
    if format == Format::Zip {
        let archive = crate::archives::create_archive(paths, dir, 0, cancel)?;
        return Ok(format!(
            "Created {} · {} ms",
            archive.display(),
            start.elapsed().as_millis()
        ));
    }
    ensure!(
        paths.len() == 1 && Format::options(paths).iter().any(|(f, _)| *f == format),
        "Unsupported conversion"
    );
    let _pins = crate::file_jobs::pin_folders(dir)?;
    let input = crate::file_jobs::source_file(source)?;
    let size = input.metadata()?.len();
    ensure!(size <= 128 * 1024 * 1024, "File exceeds 128 MiB");
    let mut stage = tempfile::NamedTempFile::new_in(dir)?;
    let output = stage.as_file_mut();
    let ext = match format {
        Format::Zip => unreachable!(),
        Format::Word => {
            ensure!(size <= 2 * 1024 * 1024, "Text exceeds 2 MiB");
            let mut text = String::new();
            BufReader::new(input)
                .read_to_string(&mut text)
                .context("Expected UTF-8 text")?;
            word(&text, output)?;
            "docx"
        }
        Format::Page => {
            let page = crate::preview::pdf_cover(source, cancel)?;
            output.write_all(&page)?;
            "png"
        }
        _ => {
            let mut input = input;
            let mut reader = ImageReader::new(BufReader::new(&mut input)).with_guessed_format()?;
            let jpeg_source = reader.format() == Some(ImageFormat::Jpeg);
            let mut limits = Limits::default();
            limits.max_alloc = Some(256 * 1024 * 1024);
            reader.limits(limits);
            let mut decoder = reader.into_decoder()?;
            let (w, h) = decoder.dimensions();
            ensure!(
                u64::from(w) * u64::from(h) <= 40_000_000,
                "Image exceeds 40 megapixels"
            );
            let orientation = decoder.orientation()?;
            let passthrough = format == Format::Pdf
                && jpeg_source
                && orientation == image::metadata::Orientation::NoTransforms
                && decoder.color_type() == image::ColorType::Rgb8;
            let mut image = DynamicImage::from_decoder(decoder)?;
            image.apply_orientation(orientation);
            ensure!(!cancel.load(Ordering::Acquire), "Cancelled");
            match format {
                Format::Pdf if passthrough => {
                    // A validated RGB JPEG is already a PDF DCT stream. Preserve quality and EXIF.
                    drop(image);
                    input.rewind()?;
                    let mut original = Vec::with_capacity(size as usize);
                    input.read_to_end(&mut original)?;
                    pdf(output, &original, w, h)?;
                    "pdf"
                }
                Format::Png => {
                    image.write_to(&mut *output, ImageFormat::Png)?;
                    "png"
                }
                Format::Webp => {
                    image.to_rgba8().write_to(&mut *output, ImageFormat::WebP)?;
                    "webp"
                }
                _ => {
                    let mut rgb = image.to_rgb8();
                    if image.color().has_alpha() {
                        for (pixel, alpha) in rgb
                            .pixels_mut()
                            .zip(image.to_rgba8().pixels().map(|p| u16::from(p[3])))
                        {
                            for c in &mut pixel.0 {
                                *c = (255 - ((255 - u16::from(*c)) * alpha + 127) / 255) as u8;
                            }
                        }
                    }
                    let mut jpeg = Vec::new();
                    JpegEncoder::new_with_quality(
                        &mut jpeg,
                        if format == Format::Compact { 76 } else { 92 },
                    )
                    .encode_image(&rgb)?;
                    if format == Format::Pdf {
                        pdf(output, &jpeg, rgb.width(), rgb.height())?;
                        "pdf"
                    } else {
                        ensure!(
                            format != Format::Compact || (jpeg.len() as u64) < size,
                            "Already smaller · no copy saved"
                        );
                        output.write_all(&jpeg)?;
                        "jpg"
                    }
                }
            }
        }
    };
    let bytes = output.stream_position()?;
    ensure!(bytes > 0 && !cancel.load(Ordering::Acquire), "Cancelled");
    let stem = source.file_stem().context("Missing file name")?;
    for n in 0..1000 {
        let mut name = stem.to_owned();
        if format == Format::Compact {
            name.push(" - compressed");
        }
        if format == Format::Page {
            name.push(" - page 1");
        }
        if n > 0 {
            name.push(format!(" ({n})"));
        }
        name.push(format!(".{ext}"));
        let path = dir.join(name);
        match stage.persist_noclobber(&path) {
            Ok(_) => {
                return Ok(format!(
                    "Saved {} · {} KB · {} ms",
                    path.file_name().unwrap().to_string_lossy(),
                    bytes.div_ceil(1024),
                    start.elapsed().as_millis()
                ))
            }
            Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => stage = e.file,
            Err(e) => return Err(e.error.into()),
        }
    }
    anyhow::bail!("No unused output name")
}

// One page with a single JPEG XObject. PDF offsets are byte positions, including the binary stream.
fn pdf(out: &mut File, jpeg: &[u8], w: u32, h: u32) -> Result<()> {
    let scale = 792.0 / f64::from(w.max(h));
    let (pw, ph) = (f64::from(w) * scale, f64::from(h) * scale);
    let draw = format!("q {pw:.4} 0 0 {ph:.4} 0 0 cm /Photo Do Q\n");
    out.write_all(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n")?;
    let mut offsets = Vec::new();
    for (i,obj) in [
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Count 1 /Kids [3 0 R] >>".into(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {pw:.4} {ph:.4}] /Resources << /XObject << /Photo 4 0 R >> >> /Contents 5 0 R >>"),
        format!("<< /Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>",jpeg.len()),
        format!("<< /Length {} >>\nstream\n{draw}endstream", draw.len()),
    ].iter().enumerate(){
        offsets.push(out.stream_position()?);
        writeln!(out,"{} 0 obj\n{obj}",i+1)?;
        if i==3 { out.write_all(b"stream\n")?;out.write_all(jpeg)?;out.write_all(b"\nendstream\n")?; }
        writeln!(out,"endobj")?;
    }
    let xref = out.stream_position()?;
    write!(out, "xref\n0 6\n0000000000 65535 f \n")?;
    for offset in offsets {
        writeln!(out, "{offset:010} 00000 n ")?;
    }
    writeln!(
        out,
        "trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF"
    )?;
    Ok(())
}

fn word(text: &str, out: &mut File) -> Result<()> {
    ensure!(
        text.chars().all(|c| matches!(c, '\t' | '\r' | '\n')
            || (c >= ' ' && !matches!(c, '\u{fffe}' | '\u{ffff}'))),
        "Invalid text characters"
    );
    let mut zip = ZipWriter::new(out);
    let opt = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    zip.start_file("[Content_Types].xml", opt)?;
    zip.write_all(br#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#)?;
    zip.start_file("_rels/.rels", opt)?;
    zip.write_all(br#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#)?;
    zip.start_file("word/document.xml", opt)?;
    zip.write_all(br#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#)?;
    for line in text.trim_start_matches('\u{feff}').lines() {
        write!(
            zip,
            r#"<w:p><w:r><w:t xml:space="preserve">{}</w:t></w:r></w:p>"#,
            quick_xml::escape::escape(line)
        )?;
    }
    zip.write_all(b"</w:body></w:document>")?;
    zip.finish()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn image_outputs_roundtrip_and_existing_files_survive() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let root = folder.path();
        let photo = root.join("cover.bmp");
        DynamicImage::new_rgb8(320, 240).save(&photo)?;
        fs::write(root.join("cover.png"), b"keep")?;
        let cancel = AtomicBool::new(false);
        for format in [
            Format::Compact,
            Format::Png,
            Format::Webp,
            Format::Pdf,
            Format::Jpeg,
            Format::Zip,
        ] {
            println!("{}", run(std::slice::from_ref(&photo), format, &cancel)?);
        }
        for name in [
            "cover (1).png",
            "cover - compressed.jpg",
            "cover.webp",
            "cover.jpg",
        ] {
            assert_eq!(image::image_dimensions(root.join(name))?, (320, 240));
        }
        assert_eq!(fs::read(root.join("cover.png"))?, b"keep");
        let data = fs::read(root.join("cover.pdf"))?;
        assert!(data.starts_with(b"%PDF-1.4"));
        let offset = String::from_utf8_lossy(&data)
            .lines()
            .rev()
            .nth(1)
            .unwrap()
            .parse::<usize>()?;
        assert!(data[offset..].starts_with(b"xref"));
        Ok(())
    }

    #[test]
    fn word_preserves_text_and_cancellation_publishes_nothing() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("notes.txt");
        fs::write(&source, "Hello <team> & café")?;
        let files = [source];
        assert!(run(&files, Format::Word, &AtomicBool::new(true)).is_err());
        assert_eq!(fs::read_dir(dir.path())?.count(), 1);
        println!("{}", run(&files, Format::Word, &AtomicBool::new(false))?);
        let mut archive = zip::ZipArchive::new(File::open(dir.path().join("notes.docx"))?)?;
        let mut body = String::new();
        archive
            .by_name("word/document.xml")?
            .read_to_string(&mut body)?;
        assert!(body.contains("Hello &lt;team&gt; &amp; café"));
        assert!(run(&files, Format::Png, &AtomicBool::new(false)).is_err());
        Ok(())
    }
}
