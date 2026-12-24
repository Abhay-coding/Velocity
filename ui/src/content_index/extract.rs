//! Reads the words out of one document. PDFs, older Office files and RTF are
//! read in a helper process, the rest here. Nothing is written, sent or run.

use std::{fs::File, io::Read, path::Path};

use anyhow::{bail, ensure, Context, Result};
use quick_xml::{events::Event, Reader};

use crate::preview::{office::{archive, attribute, sheets, Zip, SEARCH}, slides::text_parts, windows_text::{WindowsText, PAGE}};

const MAX_TEXT_FILE: u64 = 4 * 1024 * 1024;
/// Pictures make these large. Only the parts with text are unpacked.
const MAX_DOCUMENT: u64 = 256 * 1024 * 1024;
const MAX_PART: u64 = 32 * 1024 * 1024;
/// Text kept from one document.
const MAX_CHARS: usize = 2_000_000;

const OFFICE: [&str; 16] = [
    "docx", "docm", "dotx", "dotm", "xlsx", "xlsm", "xltx", "xltm", "pptx", "pptm", "ppsx", "ppsm", "potx", "odt", "ods", "odp",
];
/// Read by Windows in a helper process.
const WINDOWS: [&str; 9] = ["pdf", "ppt", "pps", "pot", "doc", "dot", "xls", "xlt", "rtf"];
const TEXT: [&str; 107] = [
    "txt", "text", "md", "markdown", "mdx", "rst", "adoc", "asciidoc", "org", "tex", "bib", "nfo", "log", "csv", "tsv", "srt", "vtt",
    "json", "jsonl", "ndjson", "json5", "jsonc", "ipynb", "xml", "xsd", "xsl", "opml", "yaml", "yml", "toml", "ini", "cfg", "conf", "properties", "reg", "inf",
    "html", "htm", "xhtml", "css", "scss", "sass", "less", "js", "mjs", "cjs", "jsx", "ts", "tsx", "vue", "svelte", "astro",
    "rs", "py", "pyw", "java", "kt", "kts", "groovy", "gradle", "scala", "c", "h", "cc", "cpp", "cxx", "hh", "hpp", "cs", "fs", "vb", "go", "rb", "php",
    "swift", "dart", "lua", "pl", "pm", "r", "jl", "ex", "exs", "erl", "hs", "clj", "asm", "sql", "graphql", "proto", "tf",
    "sh", "bash", "zsh", "fish", "ps1", "psm1", "bat", "cmd", "vbs", "ahk", "cmake", "slint", "diff", "patch", "tcl", "sol",
];

pub(super) fn extensions() -> Vec<&'static str> {
    TEXT.iter().chain(&OFFICE).chain(&WINDOWS).chain(&["epub"]).copied().collect()
}

fn extension(path: &Path) -> String {
    path.extension().and_then(|value| value.to_str()).unwrap_or_default().to_ascii_lowercase()
}

/// Whether reading the file takes a helper process.
pub(super) fn slow(path: &Path) -> bool {
    WINDOWS.contains(&extension(path).as_str())
}

/// The largest file of its kind that is read.
pub(super) fn most(path: &Path) -> u64 {
    let extension = extension(path);
    let document = extension == "epub" || OFFICE.contains(&extension.as_str()) || WINDOWS.contains(&extension.as_str());
    if document { MAX_DOCUMENT } else { MAX_TEXT_FILE }
}

/// Where a line of the text is, in the words people use for that kind of file.
pub(super) fn place(path: &Path, text: &str, line: usize) -> Option<String> {
    let extension = extension(path);
    let before = || text.lines().take(line + 1);
    let count = || before().map(|line| line.matches(PAGE).count()).sum::<usize>();
    Some(match extension.as_str() {
        "pdf" => format!("page {}", count() + 1),
        "pptx" | "pptm" | "ppsx" | "ppsm" | "potx" | "odp" => format!("slide {}", count() + 1),
        "xlsx" | "xlsm" | "xltx" | "xltm" | "ods" => format!("sheet {}", before().filter_map(|line| line.strip_prefix(PAGE)).last()?),
        "epub" => return None,
        extension if WINDOWS.contains(&extension) => return None,
        _ => format!("line {}", line + 1),
    })
}

pub(super) fn text(path: &Path, reader: &mut WindowsText) -> Result<String> {
    let extension = extension(path);
    let extension = extension.as_str();
    let metadata = std::fs::symlink_metadata(path)?;
    ensure!(metadata.is_file(), "Not a file");
    ensure!(stored_here(&metadata), "The contents are only in the cloud");
    if WINDOWS.contains(&extension) {
        ensure!(metadata.len() <= MAX_DOCUMENT, "The document is too large");
        return reader.read(path);
    }
    if extension == "epub" || OFFICE.contains(&extension) {
        ensure!(metadata.len() <= MAX_DOCUMENT, "The document is too large");
        return office(File::open(path)?, extension);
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
    let text = String::from_utf8_lossy(bytes);
    // Older programs save text in the code page of the PC. A file with other letters that
    // are right is UTF-8 with a damaged spot.
    if text.contains('\u{fffd}') && !text.chars().any(|ch| !ch.is_ascii() && ch != '\u{fffd}') {
        return local(bytes).or(Some(text.into_owned()));
    }
    Some(text.into_owned())
}

fn local(bytes: &[u8]) -> Option<String> {
    use windows_sys::Win32::Globalization::{MultiByteToWideChar, CP_ACP};
    let length = i32::try_from(bytes.len()).ok()?;
    let mut wide = vec![0_u16; bytes.len()];
    // SAFETY: both lengths belong to their buffers, and no code page needs more units than bytes.
    let count = unsafe { MultiByteToWideChar(CP_ACP, 0, bytes.as_ptr(), length, wide.as_mut_ptr(), length) };
    (count > 0).then(|| String::from_utf16_lossy(&wide[..count as usize]))
}

fn office(file: File, extension: &str) -> Result<String> {
    let mut zip = archive(file)?;
    let mut text = String::new();
    match extension {
        "xlsx" | "xlsm" | "xltx" | "xltm" => {
            sheets(&mut zip, &SEARCH, |name, rows| {
                text.push(PAGE);
                text.push_str(&name);
                text.push('\n');
                for row in rows.iter().filter(|row| row.iter().any(|cell| !cell.is_empty())) {
                    for cell in row.iter().filter(|cell| !cell.is_empty()) {
                        text.push_str(cell);
                        text.push('\t');
                    }
                    text.push('\n');
                    if text.len() >= MAX_CHARS { return false; }
                }
                true
            })?;
        }
        "pptx" | "pptm" | "ppsx" | "ppsm" | "potx" => for (index, parts) in text_parts(&mut zip)?.iter().enumerate() {
            if index > 0 { text.push(PAGE); }
            for name in parts { read(&mut zip, name, extension, &mut text)?; }
        },
        _ => {
            let wanted = |name: &str| match extension {
                "docx" | "docm" | "dotx" | "dotm" => name.ends_with(".xml") && ["word/document.", "word/footnotes.", "word/header", "word/footer"].iter().any(|start| name.starts_with(start)),
                "epub" => [".xhtml", ".html", ".htm"].iter().any(|end| name.ends_with(end)),
                _ => name == "content.xml",
            };
            let mut names: Vec<_> = zip.file_names().filter_map(|name| name.ok()).filter(|name| wanted(name)).map(|name| name.into_owned()).collect();
            // chapter2 comes before chapter10.
            names.sort_by_key(|name| (name.len(), name.clone()));
            ensure!(!names.is_empty(), "This is not a readable document");
            for name in names.into_iter().take(2000) {
                let done = read(&mut zip, &name, extension, &mut text);
                // Books often have a page or two with careless markup.
                if extension != "epub" { done?; }
            }
        }
    }
    Ok(text)
}

fn read(zip: &mut Zip, name: &str, extension: &str, text: &mut String) -> Result<()> {
    if text.len() >= MAX_CHARS { return Ok(()); }
    let part = zip.by_name(name)?;
    ensure!(!part.encrypted(), "The document has a password");
    let mut xml = Vec::new();
    part.take(MAX_PART).read_to_end(&mut xml)?;
    markup(&xml, extension, text)
}

fn markup(xml: &[u8], extension: &str, text: &mut String) -> Result<()> {
    // Microsoft formats wrap text in "t". The others keep it directly in paragraphs.
    let everything = extension == "epub" || extension.starts_with("od");
    let mut reader = Reader::from_reader(xml);
    let mut buffer = Vec::new();
    let (mut inside, mut hidden, mut slides) = (0_usize, 0_usize, 0);
    loop {
        buffer.clear();
        let showing = hidden == 0 && (inside > 0 || everything);
        match reader.read_event_into(&mut buffer) {
            Ok(Event::Start(tag)) => match tag.local_name().as_ref() {
                b"t" => inside += 1,
                b"script" | b"style" | b"head" if extension == "epub" => hidden += 1,
                b"page" if extension == "odp" => {
                    if slides > 0 { text.push(PAGE); }
                    slides += 1;
                }
                b"table" if extension == "ods" => {
                    text.push(PAGE);
                    text.push_str(attribute(&tag, b"name").unwrap_or_default().trim());
                    text.push('\n');
                }
                _ => {}
            },
            Ok(Event::End(tag)) => match tag.local_name().as_ref() {
                b"t" => inside = inside.saturating_sub(1),
                b"script" | b"style" | b"head" if extension == "epub" => hidden = hidden.saturating_sub(1),
                b"p" if extension == "ods" => text.push('\t'),
                b"p" | b"h" | b"tc" | b"table-row" => text.push('\n'),
                b"h1" | b"h2" | b"h3" | b"h4" | b"h5" | b"h6" | b"li" | b"div" | b"td" | b"tr" | b"blockquote" => text.push('\n'),
                _ => {}
            },
            Ok(Event::Empty(tag)) if matches!(tag.local_name().as_ref(), b"tab" | b"br" | b"s" | b"line-break") => text.push(' '),
            Ok(Event::Text(value)) if showing => text.push_str(&String::from_utf8_lossy(&value).replace(PAGE, " ")),
            Ok(Event::GeneralRef(value)) if showing => match crate::preview::office::entity(&value) {
                // Names such as "nbsp" are not known here.
                known if known.is_empty() => text.push(' '),
                known => text.push_str(&known),
            },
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
        let text = |path: &Path| text(path, &mut WindowsText::new(std::time::Duration::ZERO));
        package(&at("a.docx"), &[("word/document.xml", "<w:document><w:p><w:r><w:t>Pay</w:t></w:r><w:r><w:t>ment &amp; terms</w:t></w:r></w:p><w:p><w:r><w:instrText>HIDDEN</w:instrText><w:t>Net 30</w:t></w:r></w:p></w:document>")]);
        assert_eq!(text(&at("a.docx")).unwrap(), "Payment & terms\nNet 30\n");
        package(&at("b.xlsx"), &[("xl/workbook.xml", r#"<workbook><sheets><sheet name="Travel" r:id="b"/><sheet name="Office" r:id="a"/></sheets></workbook>"#),
            ("xl/_rels/workbook.xml.rels", r#"<Relationships><Relationship Id="a" Target="worksheets/sheet1.xml"/><Relationship Id="b" Target="worksheets/sheet2.xml"/></Relationships>"#),
            ("xl/sharedStrings.xml", "<sst><si><t>Hotel &amp; train</t></si></sst>"),
            ("xl/worksheets/sheet1.xml", r#"<worksheet><row r="4"><c r="A4" t="inlineStr"><is><t>Paper</t></is></c></row></worksheet>"#),
            ("xl/worksheets/sheet2.xml", r#"<worksheet><row r="1"><c r="A1" t="s"><v>0</v></c><c r="C1"><v>10432</v></c></row></worksheet>"#)]);
        let sheet = text(&at("b.xlsx")).unwrap();
        assert_eq!(sheet, "\x0cTravel\nHotel & train\t10432\t\n\x0cOffice\nPaper\t\n");
        assert_eq!(place(&at("b.xlsx"), &sheet, 1).unwrap(), "sheet Travel");
        assert_eq!(place(&at("b.xlsx"), &sheet, 3).unwrap(), "sheet Office");
        package(&at("c.pptx"), &[("ppt/presentation.xml", r#"<p:presentation><p:sldIdLst><p:sldId r:id="x"/><p:sldId r:id="y"/></p:sldIdLst></p:presentation>"#),
            ("ppt/_rels/presentation.xml.rels", r#"<Relationships><Relationship Id="y" Target="slides/slide2.xml"/><Relationship Id="x" Target="slides/slide10.xml"/></Relationships>"#),
            ("ppt/slides/_rels/slide10.xml.rels", r#"<Relationships><Relationship Id="n" Type="x/notesSlide" Target="../notesSlides/notesSlide1.xml"/></Relationships>"#),
            ("ppt/notesSlides/notesSlide1.xml", "<a:p><a:t>Remark</a:t></a:p>"),
            ("ppt/slides/slide10.xml", "<a:p><a:t>Moved to the front</a:t></a:p>"), ("ppt/slides/slide2.xml", "<a:p><a:t>Second</a:t></a:p>")]);
        let slides = text(&at("c.pptx")).unwrap();
        assert_eq!(slides, "Moved to the front\nRemark\n\x0cSecond\n");
        assert_eq!((place(&at("c.pptx"), &slides, 1).unwrap(), place(&at("c.pptx"), &slides, 2).unwrap()), ("slide 1".into(), "slide 2".into()));
        package(&at("h.odp"), &[("content.xml", "<o><draw:page><text:p>One</text:p></draw:page><draw:page><text:p>Two</text:p></draw:page></o>")]);
        assert_eq!(text(&at("h.odp")).unwrap(), "One\n\x0cTwo\n");
        package(&at("i.ods"), &[("content.xml", r#"<o><table:table table:name="Costs"><table:table-row><c><text:p>Hotel</text:p></c><c><text:p>340</text:p></c></table:table-row></table:table></o>"#)]);
        assert_eq!(text(&at("i.ods")).unwrap(), "\x0cCosts\nHotel\t340\t\n");
        package(&at("j.epub"), &[("OEBPS/c1.xhtml", "<html><head><title>x</title><style>p{}</style></head><body><h1>Start</h1><p>It&#8217;s&nbsp;dark</p></body></html>"), ("OEBPS/c2.xhtml", "<p>bad</div>")]);
        assert!(text(&at("j.epub")).unwrap().starts_with("Start\nIt\u{2019}s dark\n"));
        package(&at("d.odt"), &[("content.xml", "<office:text><text:p>Open <text:span>document</text:span></text:p></office:text>")]);
        assert_eq!(text(&at("d.odt")).unwrap(), "Open document\n");
        std::fs::write(at("e.txt"), b"\xff\xfeh\0i\0").unwrap();
        assert_eq!(text(&at("e.txt")).unwrap(), "hi");
        std::fs::write(at("k.txt"), b"Gr\xf6\xdfe").unwrap();
        // The answer depends on the code page of this PC, and is never a damaged letter.
        assert!(!text(&at("k.txt")).unwrap().contains('\u{fffd}') || std::env::var_os("CI").is_some());
        std::fs::write(at("f.txt"), b"MZ\0\0binary").unwrap();
        std::fs::write(at("g.docx"), b"not a package").unwrap();
        assert!(text(&at("f.txt")).is_err());
        assert!(text(&at("g.docx")).is_err());
        assert!(text(&at("missing.txt")).is_err());
    }
}
