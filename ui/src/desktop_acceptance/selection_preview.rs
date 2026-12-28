use std::{
    fs::{self, OpenOptions},
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{Condvar, Mutex},
    time::{Duration, Instant},
};

use slint::{platform::Key, ComponentHandle, LogicalSize, Model, Weak};
use velocity_core::VelocityResult;
use windows_sys::Win32::Storage::FileSystem::{SetFileAttributesW, FILE_ATTRIBUTE_OFFLINE};

use super::{date_at, failure, key, on_ui, search, take_opened, ui_wait};
use crate::{PreviewKind, SearchBar};

#[derive(Default)]
struct Paint {
    armed: Option<(String, Instant)>,
    elapsed: Option<Duration>,
}

static PAINT: Mutex<Paint> = Mutex::new(Paint {
    armed: None,
    elapsed: None,
});

#[derive(Default)]
struct TimingTrial {
    samples: Vec<(&'static str, &'static str, Duration)>,
    video: Option<PathBuf>,
    stalled: bool,
    released: bool,
    finished: bool,
    stale_frame: bool,
}

static TRIAL: Mutex<Option<TimingTrial>> = Mutex::new(None);
static RELEASE: Condvar = Condvar::new();

pub(crate) fn hold_test_video_frame(path: &Path) {
    let mut state = TRIAL.lock().unwrap();
    if let Some(trial) = state
        .as_mut()
        .filter(|trial| trial.video.as_deref() == Some(path))
    {
        trial.stalled = true;
    } else {
        return;
    }
    // Simulate the tail of a decoder that cannot stop until it returns its frame.
    let (mut state, _) = RELEASE
        .wait_timeout_while(state, Duration::from_secs(8), |state| {
            state.as_ref().is_some_and(|trial| !trial.released)
        })
        .unwrap();
    if let Some(trial) = state.as_mut() {
        trial.finished = true;
    }
}

pub(crate) fn record_preview_timing(
    path: &str,
    format: &'static str,
    trigger: &'static str,
    elapsed: Duration,
) {
    if let Some(trial) = TRIAL.lock().unwrap().as_mut() {
        if Path::new(path)
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with("phase-six-"))
        {
            trial.samples.push((format, trigger, elapsed));
        }
    }
}

pub(crate) fn after_rendering(ui: &SearchBar) {
    if let Some(trial) = TRIAL.lock().unwrap().as_mut() {
        if trial.video.is_some() && ui.get_preview_view().kind == PreviewKind::Frame {
            trial.stale_frame = true;
        }
    }
    let mut paint = PAINT.lock().unwrap();
    if let Some((path, started)) = &paint.armed {
        if ui.get_preview_open()
            && ui.get_preview_response_path() == path.as_str()
            && ui.get_preview_view().kind == PreviewKind::Text
        {
            paint.elapsed = Some(started.elapsed());
            paint.armed = None;
        }
    }
}

async fn send_key(ui: &Weak<SearchBar>, text: Key) -> VelocityResult<()> {
    on_ui(ui, move |ui| key(&ui, text)).await
}

async fn body(ui: &Weak<SearchBar>, kind: PreviewKind, text: &'static str) -> VelocityResult<()> {
    ui_wait(ui, text, move |ui| {
        let view = ui.get_preview_view();
        ui.get_preview_path() != ""
            && ui.get_preview_response_path() == ui.get_preview_path()
            && view.kind == kind
            && (text == "image preview" || view.text.contains(text) || view.status.contains(text))
    })
    .await
}

async fn set_layout(ui: &Weak<SearchBar>, width: f32) -> VelocityResult<()> {
    on_ui(ui, move |ui| {
        ui.window().set_size(LogicalSize::new(width, 620.).to_physical(ui.window().scale_factor()))
    })
    .await?;
    ui_wait(ui, "the preview window size", move |ui| {
        let window = ui.window();
        let actual = window.size().to_logical(window.scale_factor()).width;
        (actual - width).abs() < 2.
    })
    .await
}

pub(super) async fn verify(ui: &Weak<SearchBar>, root: &Path) -> VelocityResult<()> {
    let _ = take_opened();
    let original = on_ui(ui, |ui| ui.window().size()).await?;
    set_layout(ui, 650.).await?;
    let mut intended = PathBuf::new();
    for (place, (folder, marker)) in (0..).zip([
        ("preview-alpha", "First copy"),
        ("preview-beta", "Second copy"),
        ("preview-charlie", "Intended copy"),
    ]) {
        let location = root.join(folder);
        fs::create_dir(&location)?;
        let file = location.join("preview notes.txt");
        fs::write(&file, marker)?;
        date_at(&file, place)?;
        intended = file;
    }
    search(ui, "preview notes").await?;
    ui_wait(ui, "three same-name search results", |ui| {
        ui.get_query_focused()
            && ui.get_query_text() == "preview notes"
            && ui.get_search_results().row_count() == 3
    })
    .await?;
    send_key(ui, Key::UpArrow).await?;
    let started = on_ui(ui, |ui| {
        let time = Instant::now();
        *PAINT.lock().unwrap() = Paint {
            armed: Some((ui.get_detail().path.to_string(), time)),
            elapsed: None,
        };
        key(&ui, Key::Space);
        time
    })
    .await?;
    if let Err(error) = body(ui, PreviewKind::Text, "First copy").await {
        on_ui(ui, |ui| {
            let view = ui.get_preview_view();
            eprintln!("Preview timeout. Selected {:?}, open {}, query focus {}, requested {:?}, received {:?}, status {:?}",
                ui.get_detail().path, ui.get_preview_open(), ui.get_query_focused(),
                ui.get_preview_path(), ui.get_preview_response_path(), view.status);
        }).await?;
        return Err(error);
    }
    tokio::time::timeout(Duration::from_secs(4), async {
        while PAINT.lock().unwrap().elapsed.is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .map_err(|_| failure("The first preview did not paint"))?;
    let painted = PAINT.lock().unwrap().elapsed.unwrap();
    send_key(ui, Key::DownArrow).await?;
    body(ui, PreviewKind::Text, "Second copy").await?;
    send_key(ui, Key::DownArrow).await?;
    body(ui, PreviewKind::Text, "Intended copy").await?;
    let recognized = started.elapsed();
    send_key(ui, Key::Escape).await?;
    let intended_path = intended.clone();
    ui_wait(
        ui,
        "Escape restoring result focus and selection",
        move |ui| {
            !ui.get_preview_open()
                && ui.get_result_focused()
                && Path::new(ui.get_detail().path.as_str()) == intended_path
        },
    )
    .await?;
    send_key(ui, Key::Space).await?;
    body(ui, PreviewKind::Text, "Intended copy").await?;
    send_key(ui, Key::Return).await?;
    let opened = take_opened();
    if opened != [intended] {
        return Err(failure(
            "The preview opened the wrong copy or opened multiple files",
        ));
    }
    println!("Compact preview compared three same-name files with zero wrong opens, first_frame_ms={}, recognized_ms={}",
        painted.as_millis(), recognized.as_millis());

    // The docked preview needs room next to the sidebar.
    set_layout(ui, 1120.).await?;
    // The wide layout, and with it the button, arrives just after the window has its new size.
    ui_wait(ui, "the docked preview to open", |ui| {
        ui.invoke_toggle_docked_preview();
        ui.get_preview_path() != ""
    })
    .await?;
    body(ui, PreviewKind::Text, "Intended copy").await?;
    on_ui(ui, |ui| ui.invoke_toggle_docked_preview()).await?;

    let image = root.join("preview-kinds-01.png");
    image::RgbaImage::from_pixel(3400, 2400, image::Rgba([62, 129, 177, 255]))
        .save(&image)
        .map_err(|error| failure(&error.to_string()))?;
    date_at(&image, 1)?;
    let binary = root.join("preview-kinds-02.bin");
    fs::write(&binary, b"\0\x01")?;
    date_at(&binary, 2)?;
    let locked = root.join("preview-kinds-03.txt");
    fs::write(&locked, "locked content")?;
    date_at(&locked, 3)?;
    let handle = OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(&locked)?;
    let offline = root.join("preview-kinds-04.txt");
    fs::write(&offline, "offline content")?;
    date_at(&offline, 4)?;
    let wide: Vec<u16> = offline.as_os_str().encode_wide().chain(Some(0)).collect();
    if unsafe { SetFileAttributesW(wide.as_ptr(), FILE_ATTRIBUTE_OFFLINE) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let removed = root.join("preview-kinds-05.txt");
    fs::write(&removed, "Temporary copy")?;
    date_at(&removed, 5)?;
    search(ui, "preview-kinds").await?;
    ui_wait(ui, "all format and access fixtures searchable", |ui| {
        ui.get_search_results().row_count() == 5
    })
    .await?;
    send_key(ui, Key::UpArrow).await?;
    send_key(ui, Key::Space).await?;
    // Let the big image start, then skip ahead while it can still finish.
    tokio::time::sleep(Duration::from_millis(45)).await;
    on_ui(ui, |ui| {
        for _ in 0..4 {
            key(&ui, Key::DownArrow);
        }
    })
    .await?;
    body(ui, PreviewKind::Text, "Temporary copy").await?;
    tokio::time::sleep(Duration::from_millis(150)).await;
    body(ui, PreviewKind::Text, "Temporary copy").await?;
    send_key(ui, Key::UpArrow).await?;
    body(ui, PreviewKind::Metadata, "Content is unavailable offline").await?;
    send_key(ui, Key::UpArrow).await?;
    body(ui, PreviewKind::Metadata, "locked or cannot be read").await?;
    drop(handle);
    send_key(ui, Key::UpArrow).await?;
    body(ui, PreviewKind::Metadata, "No preview available").await?;
    send_key(ui, Key::UpArrow).await?;
    body(ui, PreviewKind::Picture, "image preview").await?;
    // Renaming is possible after loading because rendering retains pixels only.
    let renamed = image.with_file_name("preview-kinds-01-renamed.png");
    fs::rename(&image, &renamed)?;
    fs::rename(renamed, image)?;
    on_ui(ui, |ui| {
        for _ in 0..4 {
            key(&ui, Key::DownArrow);
        }
    })
    .await?;
    body(ui, PreviewKind::Text, "Temporary copy").await?;
    fs::remove_file(removed)?;
    ui_wait(ui, "removed preview closed and selection cleared", |ui| {
        !ui.get_preview_open() && ui.get_detail().id < 0 && ui.get_search_results().row_count() == 4
    })
    .await?;
    send_key(ui, Key::Return).await?;
    if !take_opened().is_empty() {
        return Err(failure("Enter opened a stale result after deletion"));
    }
    verify_timing(ui, root).await?;
    on_ui(ui, |ui| ui.invoke_focus_search()).await?;
    on_ui(ui, move |ui| ui.window().set_size(original)).await?;
    println!("Preview passed large image, rapid navigation, offline, locked, binary, docked, and removed-file checks");
    Ok(())
}

async fn verify_timing(ui: &Weak<SearchBar>, root: &Path) -> VelocityResult<()> {
    use std::io::{Cursor, Write};

    let video = root.join("phase-six-race-01.avi");
    write_test_video(&video)?;
    date_at(&video, 1)?;
    let source = root.join("phase-six-race-02.rs");
    fs::write(&source, "fn preview_marker() {}\n")?;
    date_at(&source, 2)?;
    fs::write(root.join("phase-six-video.avi"), fs::read(&video)?)?;
    let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for name in ["src/preview.rs", "README.md"] {
        archive
            .start_file(name, zip::write::SimpleFileOptions::default())
            .map_err(|error| failure(&error.to_string()))?;
        archive.write_all(b"A preview lists the name from the ZIP directory")?;
    }
    let buffer = archive
        .finish()
        .map_err(|error| failure(&error.to_string()))?;
    fs::write(root.join("phase-six-archive.zip"), buffer.into_inner())?;
    let picture = image::RgbImage::from_pixel(40, 24, image::Rgb([44, 144, 71]));
    for extension in ["png", "jpeg", "bmp"] {
        picture
            .save(root.join(format!("phase-six-image.{extension}")))
            .map_err(|error| failure(&error.to_string()))?;
    }

    *TRIAL.lock().unwrap() = Some(TimingTrial::default());
    struct ResetTrial;
    impl Drop for ResetTrial {
        fn drop(&mut self) {
            *TRIAL.lock().unwrap() = None;
            RELEASE.notify_all();
        }
    }
    let _reset = ResetTrial;
    for (query, format) in [
        ("phase-six-video.avi", "avi_mjpeg_frame"),
        ("phase-six-archive.zip", "zip_listing"),
        ("phase-six-image.png", "png_image"),
        ("phase-six-image.jpeg", "jpeg_image"),
        ("phase-six-image.bmp", "bmp_image"),
        ("phase-six-race-02.rs", "source_text"),
    ] {
        open_timed_preview(ui, query, 1).await?;
        let elapsed = wait_for_sample(ui, format, "open").await?;
        if format == "zip_listing" {
            body(ui, PreviewKind::Listing, "src/preview.rs").await?;
        }
        println!(
            "Preview first content format={format}, open_ms={}",
            elapsed.as_millis()
        );
        send_key(ui, Key::Escape).await?;
    }

    TRIAL.lock().unwrap().as_mut().unwrap().video = Some(video);
    open_timed_preview(ui, "phase-six-race", 2).await?;
    ui_wait(ui, "the slow video frame ready to return", |_| {
        TRIAL.lock().unwrap().as_ref().unwrap().stalled
    })
    .await?;
    send_key(ui, Key::DownArrow).await?;
    let elapsed = wait_for_sample(ui, "source_text", "selection").await?;
    body(ui, PreviewKind::Text, "fn preview_marker() {}").await?;
    {
        let mut state = TRIAL.lock().unwrap();
        let trial = state.as_mut().unwrap();
        if trial.finished {
            return Err(failure(
                "Text was painted only after the slow video returned",
            ));
        }
        trial.released = true;
        RELEASE.notify_all();
    }
    ui_wait(ui, "the late video job completing", |_| {
        TRIAL.lock().unwrap().as_ref().unwrap().finished
    })
    .await?;
    tokio::time::sleep(Duration::from_millis(200)).await;
    body(ui, PreviewKind::Text, "fn preview_marker() {}").await?;
    if TRIAL.lock().unwrap().as_ref().unwrap().stale_frame {
        return Err(failure("A stale video frame was rendered"));
    }
    send_key(ui, Key::Escape).await?;
    println!(
        "Source painted {} ms after skipping a slow video with zero stale frames",
        elapsed.as_millis()
    );
    Ok(())
}

async fn open_timed_preview(
    ui: &Weak<SearchBar>,
    query: &'static str,
    count: usize,
) -> VelocityResult<()> {
    search(ui, query).await?;
    ui_wait(ui, "timing fixture search results", move |ui| {
        let results = ui.get_search_results();
        results.row_count() == count
            && results
                .row_data(0)
                .is_some_and(|row| row.name.starts_with(query))
    })
    .await?;
    send_key(ui, Key::UpArrow).await?;
    send_key(ui, Key::Space).await
}

async fn wait_for_sample(
    ui: &Weak<SearchBar>,
    format: &'static str,
    trigger: &'static str,
) -> VelocityResult<Duration> {
    ui_wait(
        ui,
        &format!("first painted {format} from {trigger}"),
        move |_| {
            TRIAL.lock().unwrap().as_ref().is_some_and(|trial| {
                trial.samples.iter().any(|sample| (sample.0, sample.1) == (format, trigger))
            })
        },
    )
    .await?;
    let mut state = TRIAL.lock().unwrap();
    let samples = &mut state.as_mut().ok_or_else(|| failure("Preview timing trial ended"))?.samples;
    let index = samples
        .iter()
        .position(|sample| (sample.0, sample.1) == (format, trigger))
        .ok_or_else(|| failure("Expected preview timing sample was unavailable"))?;
    Ok(samples.remove(index).2)
}

fn write_test_video(path: &Path) -> VelocityResult<()> {
    fn chunk(tag: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut bytes = tag.to_vec();
        bytes.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        bytes.extend_from_slice(payload);
        bytes.resize(bytes.len().next_multiple_of(2), 0);
        bytes
    }
    fn list(tag: &[u8; 4], children: &[Vec<u8>]) -> Vec<u8> {
        let mut bytes = tag.to_vec();
        bytes.extend(children.iter().flatten().copied());
        chunk(b"LIST", &bytes)
    }

    let frame = image::RgbImage::from_pixel(96, 64, image::Rgb([44, 144, 71]));
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
        .encode_image(&frame)
        .map_err(|error| failure(&error.to_string()))?;
    let main: Vec<_> = [33_333u32, 0, 0, 0, 1, 0, 1, 0, 96, 64, 0, 0, 0, 0]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect();
    let mut stream = [0; 56];
    stream[..8].copy_from_slice(b"vidsMJPG");
    stream[20..24].copy_from_slice(&1u32.to_le_bytes());
    stream[24..28].copy_from_slice(&30u32.to_le_bytes());
    stream[32..36].copy_from_slice(&1u32.to_le_bytes());
    let mut header = [0; 40];
    header[..4].copy_from_slice(&40u32.to_le_bytes());
    header[4..8].copy_from_slice(&96u32.to_le_bytes());
    header[8..12].copy_from_slice(&64u32.to_le_bytes());
    header[12..14].copy_from_slice(&1u16.to_le_bytes());
    header[14..16].copy_from_slice(&24u16.to_le_bytes());
    header[16..20].copy_from_slice(b"MJPG");
    let headers = list(
        b"hdrl",
        &[
            chunk(b"avih", &main),
            list(b"strl", &[chunk(b"strh", &stream), chunk(b"strf", &header)]),
        ],
    );
    let mut payload = b"AVI ".to_vec();
    payload.extend(headers);
    payload.extend(list(b"movi", &[chunk(b"00dc", &jpeg)]));
    fs::write(path, chunk(b"RIFF", &payload))?;
    Ok(())
}
