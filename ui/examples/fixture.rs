//! Builds the same made-up folder every time, so measurements of different versions can be compared.
//! Names, sizes, contents and dates depend only on the number of entries.
//!
//! `fixture <new folder> <entries>`   makes the folder and prints a digest of everything in it
//! `fixture --check <folder>`         prints the digest of a folder that exists
use std::{
    fs::{self, File, FileTimes, OpenOptions},
    io::{self, Cursor, Write},
    os::windows::fs::{FileTimesExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use sha2::{Digest, Sha256};

/// 1 December 2026. Every date is this one or up to three years earlier.
const NEWEST: u64 = 1_796_083_200;
const YEARS: u64 = 3 * 365 * 86_400;
const GROUP: usize = 499;
const EXTENSIONS: [&str; 20] = [
    "txt", "md", "csv", "json", "log", "html", "rs", "py", "js", "css", "xml", "png", "jpg", "pdf", "docx", "xlsx",
    "pptx", "zip", "mp3", "mp4",
];
const WORDS: [&str; 16] = [
    "budget", "report", "river", "harbour", "invoice", "summary", "meeting", "photo", "travel", "design", "survey",
    "garden", "letter", "project", "quarter", "archive",
];

fn mix(value: u64) -> u64 {
    let mut value = value.wrapping_add(0x9e37_79b9_7f4a_7c15);
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

fn text(seed: u64, length: usize) -> String {
    let mut text = String::with_capacity(length + 12);
    let mut state = seed;
    while text.len() < length {
        state = mix(state);
        text.push_str(WORDS[state as usize % WORDS.len()]);
        text.push(if state.is_multiple_of(11) { '\n' } else { ' ' });
    }
    text.truncate(length);
    text
}

fn dated(file: &File, seed: u64) -> io::Result<()> {
    let time = SystemTime::UNIX_EPOCH + Duration::from_secs(NEWEST - mix(seed ^ 0xda7e) % YEARS);
    file.set_times(FileTimes::new().set_modified(time).set_accessed(time).set_created(time))
}

fn write(path: &Path, seed: u64, data: &[u8]) -> io::Result<()> {
    let mut file = File::create_new(path)?;
    file.write_all(data)?;
    dated(&file, seed)
}

type Failure = Box<dyn std::error::Error + Send + Sync>;

fn zip(files: &[(&str, &[u8])]) -> Result<Vec<u8>, Failure> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default().last_modified_time(zip::DateTime::default());
    for (name, data) in files {
        zip.start_file(*name, options)?;
        zip.write_all(data)?;
    }
    Ok(zip.finish()?.into_inner())
}

fn tar(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut tar = Vec::new();
    for (name, data) in files {
        let mut head = [0u8; 512];
        let mut put = |at: usize, text: &[u8]| head[at..at + text.len()].copy_from_slice(text);
        put(0, name.as_bytes());
        put(100, b"0000644\0");
        put(108, b"0000000\0");
        put(116, b"0000000\0");
        put(124, format!("{:011o}\0", data.len()).as_bytes());
        put(136, format!("{NEWEST:011o}\0").as_bytes());
        put(148, b"        ");
        put(156, b"0");
        put(257, b"ustar\x0000");
        let sum: u32 = head.iter().map(|&byte| u32::from(byte)).sum();
        head[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        tar.extend(head);
        tar.extend(*data);
        tar.resize(tar.len().next_multiple_of(512), 0);
    }
    tar.resize(tar.len() + 1024, 0);
    tar
}

fn pdf(pages: usize) -> Vec<u8> {
    let kids: String = (0..pages).map(|page| format!("{} 0 R ", 4 + page * 2)).collect();
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        format!("<< /Type /Pages /Kids [{kids}] /Count {pages} >>"),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
    ];
    for page in 0..pages {
        let lines: String = text(page as u64 + 900, 1800).lines().map(|line| format!("({line}) Tj T*\n")).collect();
        let body = format!("BT /F1 11 Tf 14 TL 60 780 Td (Page {}) Tj T*\n{lines}ET", page + 1);
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>",
            5 + page * 2
        ));
        objects.push(format!("<< /Length {} >>\nstream\n{body}\nendstream", body.len()));
    }
    let mut pdf = b"%PDF-1.4\n".to_vec();
    let mut places = Vec::new();
    for (at, object) in objects.iter().enumerate() {
        places.push(pdf.len());
        pdf.extend(format!("{} 0 obj\n{object}\nendobj\n", at + 1).bytes());
    }
    let table = pdf.len();
    pdf.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).bytes());
    for place in places {
        pdf.extend(format!("{place:010} 00000 n \n").bytes());
    }
    pdf.extend(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{table}\n%%EOF\n", objects.len() + 1).bytes());
    pdf
}

const XML: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;
const PACKAGE: &str = "http://schemas.openxmlformats.org/package/2006";
const OFFICE: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";

fn links(items: &[(&str, &str, &str)]) -> String {
    let items: String = items
        .iter()
        .map(|(id, kind, target)| format!(r#"<Relationship Id="{id}" Type="{OFFICE}/{kind}" Target="{target}"/>"#))
        .collect();
    format!(r#"{XML}<Relationships xmlns="{PACKAGE}/relationships">{items}</Relationships>"#)
}

fn types(parts: &[(&str, &str)]) -> String {
    let parts: String = parts
        .iter()
        .map(|(part, kind)| format!(r#"<Override PartName="{part}" ContentType="application/vnd.openxmlformats-officedocument.{kind}+xml"/>"#))
        .collect();
    format!(r#"{XML}<Types xmlns="{PACKAGE}/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/>{parts}</Types>"#)
}

fn docx() -> Result<Vec<u8>, Failure> {
    let body: String = text(31, 6000).lines().map(|line| format!("<w:p><w:r><w:t>{line}</w:t></w:r></w:p>")).collect();
    zip(&[
        ("[Content_Types].xml", types(&[("/word/document.xml", "wordprocessingml.document.main")]).as_bytes()),
        ("_rels/.rels", links(&[("rId1", "officeDocument", "word/document.xml")]).as_bytes()),
        ("word/document.xml", format!(r#"{XML}<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>{body}</w:body></w:document>"#).as_bytes()),
    ])
}

fn xlsx() -> Result<Vec<u8>, Failure> {
    let main = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
    let rows: String = (1..=400u64)
        .map(|row| format!(r#"<row r="{row}"><c r="A{row}"><v>{}</v></c><c r="B{row}"><v>{}</v></c></row>"#, row, mix(row) % 10_000))
        .collect();
    zip(&[
        ("[Content_Types].xml", types(&[("/xl/workbook.xml", "spreadsheetml.sheet.main"), ("/xl/worksheets/sheet1.xml", "spreadsheetml.worksheet")]).as_bytes()),
        ("_rels/.rels", links(&[("rId1", "officeDocument", "xl/workbook.xml")]).as_bytes()),
        ("xl/workbook.xml", format!(r#"{XML}<workbook xmlns="{main}" xmlns:r="{OFFICE}"><sheets><sheet name="Readings" sheetId="1" r:id="rId1"/></sheets></workbook>"#).as_bytes()),
        ("xl/_rels/workbook.xml.rels", links(&[("rId1", "worksheet", "worksheets/sheet1.xml")]).as_bytes()),
        ("xl/worksheets/sheet1.xml", format!(r#"{XML}<worksheet xmlns="{main}"><sheetData>{rows}</sheetData></worksheet>"#).as_bytes()),
    ])
}

fn pptx() -> Result<Vec<u8>, Failure> {
    let spaces = format!(r#"xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="{OFFICE}""#);
    zip(&[
        ("[Content_Types].xml", types(&[("/ppt/presentation.xml", "presentationml.presentation.main"), ("/ppt/slides/slide1.xml", "presentationml.slide")]).as_bytes()),
        ("_rels/.rels", links(&[("rId1", "officeDocument", "ppt/presentation.xml")]).as_bytes()),
        ("ppt/presentation.xml", format!(r#"{XML}<p:presentation {spaces}><p:sldIdLst><p:sldId id="256" r:id="rId1"/></p:sldIdLst><p:sldSz cx="12192000" cy="6858000"/></p:presentation>"#).as_bytes()),
        ("ppt/_rels/presentation.xml.rels", links(&[("rId1", "slide", "slides/slide1.xml")]).as_bytes()),
        ("ppt/slides/slide1.xml", format!(r#"{XML}<p:sld {spaces}><p:cSld><p:spTree><p:nvGrpSpPr/><p:grpSpPr/><p:sp><p:nvSpPr/><p:spPr><a:xfrm><a:off x="800000" y="700000"/><a:ext cx="9000000" cy="2000000"/></a:xfrm></p:spPr><p:txBody><a:bodyPr/><a:p><a:r><a:rPr sz="4400"/><a:t>River survey</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#).as_bytes()),
    ])
}

fn samples() -> Result<Vec<(String, Vec<u8>)>, Failure> {
    let mut all: Vec<(String, Vec<u8>)> = Vec::new();
    let photo = |width: u32, height: u32, seed: u32| {
        image::RgbImage::from_fn(width, height, |x, y| {
            image::Rgb([(x * 255 / width) as u8, (y * 255 / height) as u8, ((x / 8) ^ (y / 8) ^ seed) as u8])
        })
    };
    for (name, format, width, height) in [
        ("Photo small.png", image::ImageFormat::Png, 640, 480),
        ("Photo.jpg", image::ImageFormat::Jpeg, 1920, 1280),
        ("Photo 24MP.jpg", image::ImageFormat::Jpeg, 6000, 4000),
        ("Scan.bmp", image::ImageFormat::Bmp, 800, 600),
        ("Picture.webp", image::ImageFormat::WebP, 640, 480),
    ] {
        let mut data = Cursor::new(Vec::new());
        photo(width, height, 7).write_to(&mut data, format)?;
        all.push((name.into(), data.into_inner()));
    }
    let table: String = (0..2000u64).map(|row| format!("{row},{},{}\n", WORDS[row as usize % 16], mix(row) % 1000)).collect();
    let code: String = (0..400).map(|line| format!("fn step_{line}(value: u64) -> u64 {{ value * {line} }}\n")).collect();
    for (name, data) in [
        ("Notes.txt", text(1, 8_000)),
        ("Long log.log", text(2, 2_000_000)),
        ("Readme.md", format!("# River survey\n\n- one\n- **two**\n\n{}", text(3, 3_000))),
        ("Stations.csv", format!("id,name,value\n{table}")),
        ("Source.rs", code),
        ("Settings.json", format!("{{\"title\": \"{}\"}}", text(4, 500).replace('\n', " "))),
    ] {
        all.push((name.into(), data.into_bytes()));
    }
    all.push(("One page.pdf".into(), pdf(1)));
    all.push(("Many pages.pdf".into(), pdf(60)));
    all.push(("Letter.docx".into(), docx()?));
    all.push(("Readings.xlsx".into(), xlsx()?));
    all.push(("Slides.pptx".into(), pptx()?));

    let (first, second) = (text(5, 40_000), text(6, 12_000));
    let inside: [(&str, &[u8]); 3] = [("notes/first.txt", first.as_bytes()), ("notes/second.txt", second.as_bytes()), ("empty.txt", b"")];
    all.push(("Bundle.zip".into(), zip(&inside)?));
    all.push(("Bundle.tar".into(), tar(&inside)));
    let mut packed = flate2::GzBuilder::new().mtime(0).write(Vec::new(), flate2::Compression::new(6));
    packed.write_all(&tar(&inside))?;
    all.push(("Bundle.tar.gz".into(), packed.finish()?));
    let mut seven = sevenz_rust2::ArchiveWriter::new(Cursor::new(Vec::new()))?;
    let mut rar = rars::Builder::new(rars::ArchiveVersion::Rar50);
    for (name, data) in inside {
        seven.push_archive_entry(sevenz_rust2::ArchiveEntry::new_file(name), Some(data))?;
        rar.add_bytes(name.into(), data.into(), Some(rars::Timestamp::from_unix_seconds(NEWEST as i64)), None)?;
    }
    all.push(("Bundle.7z".into(), seven.finish()?.into_inner()));
    all.push(("Bundle.rar".into(), rar.to_bytes()?));
    Ok(all)
}

/// Keeps to the exact number of entries. Folders count as well.
struct Maker {
    root: PathBuf,
    left: usize,
}

impl Maker {
    fn folder(&mut self, place: &str) -> io::Result<PathBuf> {
        let path = self.root.join(place);
        fs::create_dir(&path)?;
        self.left -= 1;
        Ok(path)
    }

    fn file(&mut self, place: &str, seed: u64, data: &[u8]) -> io::Result<()> {
        write(&self.root.join(place), seed, data)?;
        self.left -= 1;
        Ok(())
    }
}

fn make(root: &Path, entries: usize) -> Result<(), Failure> {
    fs::create_dir(root)?;
    let mut maker = Maker { root: root.to_owned(), left: entries };
    maker.folder("samples")?;
    for (at, (name, data)) in samples()?.into_iter().enumerate() {
        maker.file(&format!("samples/{name}"), at as u64, &data)?;
    }
    let mut place = String::from("nested");
    maker.folder(&place)?;
    for level in 1..=40u64 {
        place.push_str(&format!("/level {level:02}"));
        maker.folder(&place)?;
        maker.file(&format!("{place}/note {level:02}.txt"), 100 + level, text(level, 200).as_bytes())?;
    }
    let mut place = String::from("long");
    maker.folder(&place)?;
    for letter in ["a", "b", "c", "d", "e"] {
        place.push_str(&format!("/{}", letter.repeat(90)));
        maker.folder(&place)?;
    }
    for at in 0..5u64 {
        maker.file(&format!("{place}/budget with a long path {at}.txt"), 200 + at, b"long path")?;
    }
    maker.folder("unicode")?;
    for (at, name) in [
        "résumé.txt", "re\u{301}sume\u{301}.txt", "预算 2026.xlsx", "報告書.pdf", "보고서.docx", "отчёт.txt", "παράδειγμα.md",
        "तालिका.csv", "تقرير.txt", "דוח.txt", "straße.txt", "İstanbul.txt", "👩\u{200d}💻 notes.txt", "𝔐ath.txt",
    ].into_iter().enumerate() {
        maker.file(&format!("unicode/{name}"), 300 + at as u64, name.as_bytes())?;
    }
    maker.folder("duplicates")?;
    for copy in 1..=30u64 {
        maker.folder(&format!("duplicates/copy {copy:02}"))?;
        maker.file(&format!("duplicates/copy {copy:02}/Invoice.pdf"), 400 + copy, b"the same bytes")?;
        maker.file(&format!("duplicates/copy {copy:02}/Same name.txt"), 500 + copy, text(copy, 300).as_bytes())?;
    }
    maker.folder("large")?;
    let large = (maker.left / 3).min(30_000);
    let bulk = maker.left - large;
    let name = |index: usize| {
        let seed = mix(index as u64);
        format!("{} {} {index:07}.{}", WORDS[seed as usize % 16], WORDS[(seed >> 8) as usize % 16], EXTENSIONS[index % 20])
    };
    let fill = |folder: &Path, indexes: std::ops::Range<usize>| -> io::Result<()> {
        for index in indexes {
            // One in eight has contents. The others stay empty, so a million files fit on the drive.
            let data = if index % 8 == 0 { text(index as u64, 64 + mix(index as u64) as usize % 960) } else { String::new() };
            write(&folder.join(name(index)), index as u64 + 1000, data.as_bytes())?;
        }
        Ok(())
    };
    fill(&root.join("large"), 0..large)?;
    let base = root.join("bulk");
    fs::create_dir(&base)?;
    // The bulk folder and each group folder are entries too.
    let files = bulk - 1;
    let groups = files.div_ceil(GROUP + 1);
    let last = large + files - groups;
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| -> io::Result<()> {
                    loop {
                        let group = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if group >= groups {
                            return Ok(());
                        }
                        let folder = base.join(format!("group {group:05}"));
                        fs::create_dir(&folder)?;
                        let first = large + group * GROUP;
                        fill(&folder, first..(first + GROUP).min(last))?;
                    }
                })
            })
            .collect();
        workers.into_iter().try_for_each(|worker| worker.join().unwrap())
    })?;
    // Writing into a folder changes its date, so folders come last and the deepest first.
    let mut folders = Vec::new();
    walk(root, &mut |path, data| {
        if data.is_dir() {
            folders.push(path.to_owned());
        }
        Ok(())
    })?;
    for folder in folders.iter().rev() {
        let seed = folder.strip_prefix(root)?.to_string_lossy().bytes().fold(7, |seed, byte| mix(seed ^ u64::from(byte)));
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        dated(&OpenOptions::new().write(true).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(folder)?, seed)?;
    }
    Ok(())
}

/// Visits everything below a folder in the order of the names.
fn walk(folder: &Path, visit: &mut impl FnMut(&Path, &fs::Metadata) -> io::Result<()>) -> io::Result<()> {
    let mut items = fs::read_dir(folder)?.collect::<io::Result<Vec<_>>>()?;
    items.sort_by_key(|item| item.file_name());
    for item in items {
        let (path, data) = (item.path(), item.metadata()?);
        visit(&path, &data)?;
        if data.is_dir() {
            walk(&path, visit)?;
        }
    }
    Ok(())
}

/// Covers every name, size and date, and the contents of the samples.
fn digest(root: &Path) -> Result<String, Failure> {
    let mut hash = Sha256::new();
    let (mut files, mut folders, mut bytes) = (0usize, 0usize, 0u64);
    walk(root, &mut |path, data| {
        let place = path.strip_prefix(root).unwrap().to_string_lossy();
        let modified = data.modified()?.duration_since(SystemTime::UNIX_EPOCH).map_err(io::Error::other)?.as_secs();
        if data.is_dir() {
            folders += 1;
        } else {
            files += 1;
            bytes += data.len();
        }
        hash.update(format!("{place}|{}|{modified}\n", if data.is_dir() { 0 } else { data.len() }));
        if data.is_file() && place.starts_with("samples") {
            hash.update(Sha256::digest(fs::read(path)?));
        }
        Ok(())
    })?;
    let digest: String = hash.finalize().iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(format!("fixture entries={} files={files} folders={folders} bytes={bytes} digest={digest}", files + folders))
}

fn main() -> Result<(), Failure> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [first, second] = args.as_slice() else {
        return Err("Usage: fixture <new folder> <entries>, or fixture --check <folder>".into());
    };
    if first == "--check" {
        println!("{}", digest(&fs::canonicalize(second)?)?);
        return Ok(());
    }
    let entries: usize = second.to_str().and_then(|count| count.parse().ok()).ok_or("The number of entries is not a number")?;
    if !(1000..=2_000_000).contains(&entries) {
        return Err("Choose from 1,000 to 2,000,000 entries".into());
    }
    let root = std::path::absolute(first)?;
    make(&root, entries)?;
    println!("{}", digest(&fs::canonicalize(&root)?)?);
    Ok(())
}
