//! These start real helper processes, so build the app first, then run with `--ignored`.
use super::*;

fn text(content: &Content) -> String {
    match content {
        Content::Text(text) => format!("text, {} lines, {} styled", text.lines.len(), text.lines.iter().filter(|line| line.kind > 0).count()),
        Content::Tables { tables, .. } => format!("table, {} sheets, {} rows", tables.len(), tables[0].rows.len()),
        Content::Picture { size, pixels } => format!("picture {}x{}, shown {}x{}", size.0, size.1, pixels.width(), pixels.height()),
        Content::Document(book) => format!("document, {} pages", book.sizes.len()),
        Content::Cover(..) => "cover".into(),
        Content::Frame(_) => "frame".into(),
        Content::Listing { total, .. } => format!("listing, {total} items"),
        Content::Media { cover, video, .. } => format!("media, video {video}, picture {}", cover.is_some()),
        Content::Details(message) => format!("details: {message}"),
    }
}

/// Damaged files give a message, never a crash or a long wait.
#[test]
#[ignore = "needs a built app"]
fn damaged_files_fail_safely() {
    let folder = tempfile::tempdir().unwrap();
    let noise: Vec<u8> = (0..20_000u32).map(|n| (n.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
    for extension in ["pdf", "pptx", "docx", "xlsx", "zip", "jpg", "png", "heic", "tif", "gif", "mp4", "mp3", "avi", "md", "xyz"] {
        for (name, start) in [("noise", &b""[..]), ("zip", b"PK\x03\x04"), ("pdf", b"%PDF-1.7\n"), ("empty", b"")] {
            let path = folder.path().join(format!("{name}.{extension}"));
            let body = if name == "empty" { Vec::new() } else { [start, &noise].concat() };
            fs::write(&path, body).unwrap();
            let started = Instant::now();
            let loaded = load(&path, 64 << 20, &AtomicBool::new(false)).unwrap();
            let took = started.elapsed();
            assert!(took < Duration::from_secs(9), "{} took {took:?}", path.display());
            // Unknown sounds and films may still offer a player, which reports its own failure.
            assert!(matches!(loaded.content, Content::Details(_) | Content::Media { .. }), "{}: {}", path.display(), text(&loaded.content));
        }
    }
}

/// Prints timings for a folder of real documents and saves the first pages as pictures.
#[test]
#[ignore = "set VELOCITY_PREVIEW_TRIAL to a folder of documents"]
fn measure_a_folder() {
    let Some(folder) = std::env::var_os("VELOCITY_PREVIEW_TRIAL").map(PathBuf::from) else { return };
    let output = folder.join("out");
    fs::create_dir_all(&output).unwrap();
    let never = AtomicBool::new(false);
    let mut paths: Vec<_> = fs::read_dir(&folder).unwrap().map(|entry| entry.unwrap().path()).filter(|path| path.is_file()).collect();
    paths.sort();
    for path in paths {
        let started = Instant::now();
        let loaded = load(&path, 100 << 20, &never).unwrap();
        let first = started.elapsed();
        let started = Instant::now();
        let again = load(&path, 100 << 20, &never).unwrap();
        let cached = started.elapsed();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        println!("{name:<28} {:>7.1} ms, again {:>6.2} ms  {}  facts {}", first.as_secs_f64() * 1e3, cached.as_secs_f64() * 1e3, text(&loaded.content), loaded.facts.len());
        drop(again);
        let save = |pixels: &Pixels, tag: &str| {
            image::save_buffer(output.join(format!("{name}{tag}.png")), pixels.as_bytes(), pixels.width(), pixels.height(), image::ColorType::Rgba8).unwrap();
        };
        match &loaded.content {
            Content::Document(book) => {
                let mut worker = worker::Pages::open(&path, &never).unwrap();
                worker.wait(Duration::from_secs(8), &never);
                let pages = book.sizes.len() as u32;
                for page in [0, 1, pages / 2, pages - 1] {
                    let started = Instant::now();
                    let Some(pixels) = worker.render(page.min(pages - 1), 1000, &never) else { println!("    page {page} failed"); continue };
                    println!("    page {:>3} at 1000 px {:>6.1} ms", page + 1, started.elapsed().as_secs_f64() * 1e3);
                    save(&pixels, &format!("-{}", page + 1));
                }
            }
            Content::Media { cover: Some(pixels), .. } | Content::Cover(pixels, _) => save(pixels, ""),
            _ => {}
        }
    }
}
