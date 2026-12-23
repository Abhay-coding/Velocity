//! Reads the words out of one document. PDFs are read in a helper process, the
//! rest here. Nothing is written, sent or run.

use std::{fs::File, io::Read, path::Path};

use anyhow::{bail, ensure, Context, Result};
use quick_xml::{events::Event, Reader};

use crate::preview::pdf_text::PdfText;

const MAX_TEXT_FILE: u64 = 4 * 1024 * 1024;
const MAX_OFFICE_FILE: u64 = 32 * 1024 * 1024;
const MAX_PDF_FILE: u64 = 256 * 1024 * 1024;
const MAX_PART: u64 = 32 * 1024 * 1024;
/// Text kept from one document.
const MAX_CHARS: usize = 2_000_000;

pub(super) const OFFICE: [&str; 7] = ["docx", "docm", "xlsx", "xlsm", "pptx", "odt", "ods"];
pub(super) const TEXT: [&str; 43] = [
    "txt", "md", "markdown", "csv", "tsv", "log", "tex", "json", "xml", "yaml", "yml", "toml", "ini", "html",
    "htm", "css", "scss", "js", "jsx", "ts", "tsx", "vue", "rs", "py", "java", "kt", "c", "h", "cpp", "hpp", "cs",
    "go", "rb", "php", "swift", "lua", "sql", "sh", "ps1", "bat", "slint", "srt", "org",
];

pub(super) fn extensions() -> Vec<&'static str> {
    TEXT.iter().chain(&OFFICE).chain(&["pdf"]).copied().collect()
}

pub(super) fn text(path: &Path, pdf: &mut PdfText) -> Result<String> {
    let extension = path.extension().and_then(|value| value.to_str()).unwrap_or_default().to_ascii_lowercase();
    let metadata = std::fs::symlink_metadata(path)?;
    ensure!(metadata.is_file(), "Not a file");
    ensure!(stored_here(&metadata), "The contents are only in the cloud");
    if extension == "pdf" {
        ensure!(metadata.len() <= MAX_PDF_FILE, "The PDF is too large");
        return pdf.read(path);
    }
    if OFFICE.contains(&extension.as_str()) {
        ensure!(metadata.len() <= MAX_OFFICE_FILE, "The document is too large");
        return office(File::open(path)?, &extension);
    }
    ensure!(metadata.len() <= MAX_TEXT_FILE, "The file is too large");
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    File::open(path)?.take(MAX_TEXT_FILE).read_to_end(&mut bytes)?;
    decode(&bytes).context("This is not text")
}

/// Opening a cloud-only file would download it.
fn stored_here(metadata: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const OFFLINE: u32 = 0x1000;
    const RECALL_ON_OPEN: u32 = 0x4_0000;
    const RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
    metadata.file_attributes() & (OFFLINE | RECALL_ON_OPEN | RECALL_ON_DATA_ACCESS) == 0
}

fn decode(bytes: &[u8]) -> Option<String> {
    let wide = |body: &[u8], read: fn([u8; 2]) -> u16| {
        String::from_utf16_lossy(&body.chunks_exact(2).map(|unit| read([unit[0], unit[1]])).collect::<Vec<_>>())
    };
    if let Some(body) = bytes.strip_prefix(&[0xff, 0xfe]) {
        return Some(wide(body, u16::from_le_bytes));
    }
    if let Some(body) = bytes.strip_prefix(&[0xfe, 0xff]) {
        return Some(wide(body, u16::from_be_bytes));
    }
    // Programs and pictures have zero bytes early on. Text never does.
    if bytes.iter().take(8192).any(|byte| *byte == 0) {
        return None;
    }
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    Some(String::from_utf8_lossy(bytes).into_owned())
}

fn office(file: File, extension: &str) -> Result<String> {
    let mut zip = zip::ZipArchive::new(std::io::BufReader::new(file))?;
    let wanted = |name: &str| match extension {
        "docx" | "docm" => name == "word/document.xml" || name == "word/footnotes.xml" || name.starts_with("word/header") || name.starts_with("word/footer"),
        "xlsx" | "xlsm" => name == "xl/sharedStrings.xml" || name.starts_with("xl/worksheets/sheet"),
        "pptx" => name.starts_with("ppt/slides/slide") || name.starts_with("ppt/notesSlides/"),
        _ => name == "content.xml",
    };
    let mut names: Vec<_> = zip.file_names().filter_map(|name| name.ok())
        .filter(|name| wanted(name) && name.ends_with(".xml")).map(|name| name.into_owned()).collect();
    ensure!(!names.is_empty(), "This is not a readable Office document");
    // slide2 comes before slide10.
    names.sort_by_key(|name| (name.len(), name.clone()));
    let mut text = String::new();
    for name in names.into_iter().take(500) {
        if text.len() >= MAX_CHARS {
            break;
        }
        let part = zip.by_name(&name)?;
        ensure!(!part.encrypted(), "The document has a password");
        let mut xml = Vec::new();
        part.take(MAX_PART).read_to_end(&mut xml)?;
        // OpenDocument keeps text directly in its paragraphs. The others wrap it in "t".
        markup(&xml, extension.starts_with("od"), &mut text)?;
    }
    Ok(text)
}

fn markup(xml: &[u8], everything: bool, text: &mut String) -> Result<()> {
    let mut reader = Reader::from_reader(xml);
    let mut buffer = Vec::new();
    let mut inside = 0_usize;
    loop {
        buffer.clear();
        match reader.read_event_into(&mut buffer) {
            Ok(Event::Start(tag)) if tag.local_name().as_ref() == b"t" => inside += 1,
            Ok(Event::End(tag)) => match tag.local_name().as_ref() {
                b"t" => inside = inside.saturating_sub(1),
                b"p" | b"h" | b"si" | b"is" | b"tc" => text.push('\n'),
                _ => {}
            },
            Ok(Event::Empty(tag)) if matches!(tag.local_name().as_ref(), b"tab" | b"br" | b"s" | b"line-break") => text.push(' '),
            Ok(Event::Text(value)) if inside > 0 || everything => text.push_str(&String::from_utf8_lossy(&value)),
            Ok(Event::GeneralRef(value)) if inside > 0 || everything => text.push_str(match std::str::from_utf8(&value).unwrap_or_default() {
                "amp" => "&", "lt" => "<", "gt" => ">", "quot" => "\"", "apos" => "'", _ => " ",
            }),
            Ok(Event::Eof) => return Ok(()),
            Err(error) => bail!("Damaged document: {error}"),
            _ => {}
        }
        if text.len() >= MAX_CHARS {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn package(path: &Path, parts: &[(&str, &str)]) {
        let mut zip = zip::ZipWriter::new(File::create(path).unwrap());
        for (name, body) in parts {
            zip.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(body.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
    }

    #[test]
    fn reads_documents_sheets_slides_and_refuses_other_files() {
        let folder = tempfile::tempdir().unwrap();
        let at = |name: &str| folder.path().join(name);
        let text = |path: &Path| text(path, &mut PdfText::new(std::time::Duration::ZERO));
        package(&at("a.docx"), &[("word/document.xml", "<w:document><w:p><w:r><w:t>Pay</w:t></w:r><w:r><w:t>ment &amp; terms</w:t></w:r></w:p><w:p><w:r><w:instrText>HIDDEN</w:instrText><w:t>Net 30</w:t></w:r></w:p></w:document>")]);
        assert_eq!(text(&at("a.docx")).unwrap(), "Payment & terms\nNet 30\n");
        package(&at("b.xlsx"), &[("xl/sharedStrings.xml", "<sst><si><t>Travel</t></si><si><t>Hotel</t></si></sst>"), ("xl/worksheets/sheet1.xml", "<worksheet><c><v>1</v></c><c><is><t>Inline</t></is></c></worksheet>")]);
        assert_eq!(text(&at("b.xlsx")).unwrap().split_whitespace().collect::<Vec<_>>(), ["Travel", "Hotel", "Inline"]);
        package(&at("c.pptx"), &[("ppt/slides/slide10.xml", "<a:p><a:t>Last</a:t></a:p>"), ("ppt/slides/slide2.xml", "<a:p><a:t>First</a:t></a:p>")]);
        assert_eq!(text(&at("c.pptx")).unwrap().split_whitespace().collect::<Vec<_>>(), ["First", "Last"]);
        package(&at("d.odt"), &[("content.xml", "<office:text><text:p>Open <text:span>document</text:span></text:p></office:text>")]);
        assert_eq!(text(&at("d.odt")).unwrap(), "Open document\n");
        std::fs::write(at("e.txt"), b"\xff\xfeh\0i\0").unwrap();
        assert_eq!(text(&at("e.txt")).unwrap(), "hi");
        std::fs::write(at("f.txt"), b"MZ\0\0binary").unwrap();
        std::fs::write(at("g.docx"), b"not a package").unwrap();
        assert!(text(&at("f.txt")).is_err());
        assert!(text(&at("g.docx")).is_err());
        assert!(text(&at("missing.txt")).is_err());
    }
}
