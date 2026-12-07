use std::{
    fs::{self, OpenOptions},
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};

use slint::{platform::Key, ComponentHandle, LogicalSize, Model, Weak};
use velocity_core::VelocityResult;
use windows_sys::Win32::Storage::FileSystem::{SetFileAttributesW, FILE_ATTRIBUTE_OFFLINE};

use super::{failure, key, on_ui, search, take_opened, ui_wait};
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

pub(crate) fn after_rendering(ui: &SearchBar) {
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
        ui.window().set_size(LogicalSize::new(width, 620.))
    })
    .await?;
    ui_wait(ui, "the preview window size", move |ui| {
        let window = ui.window();
        let actual = window.size().to_logical(window.scale_factor()).width;
        (actual < 780.) == (width < 780.)
    })
    .await
}

pub(super) async fn verify(ui: &Weak<SearchBar>, root: &Path) -> VelocityResult<()> {
    let _ = take_opened();
    let original = on_ui(ui, |ui| ui.window().size()).await?;
    set_layout(ui, 650.).await?;
    let mut intended = PathBuf::new();
    for (folder, marker) in [
        ("preview-alpha", "First copy"),
        ("preview-beta", "Second copy"),
        ("preview-charlie", "Intended copy"),
    ] {
        let location = root.join(folder);
        fs::create_dir(&location)?;
        let file = location.join("preview notes.txt");
        fs::write(&file, marker)?;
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
    body(ui, PreviewKind::Text, "First copy").await?;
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

    set_layout(ui, 984.).await?;
    on_ui(ui, |ui| ui.invoke_toggle_docked_preview()).await?;
    body(ui, PreviewKind::Text, "Intended copy").await?;
    on_ui(ui, |ui| ui.invoke_toggle_docked_preview()).await?;

    let image = root.join("preview-kinds-01.png");
    image::RgbaImage::from_pixel(3400, 2400, image::Rgba([62, 129, 177, 255]))
        .save(&image)
        .map_err(|error| failure(&error.to_string()))?;
    fs::write(root.join("preview-kinds-02.bin"), b"\0\x01")?;
    let locked = root.join("preview-kinds-03.txt");
    fs::write(&locked, "locked content")?;
    let handle = OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(&locked)?;
    let offline = root.join("preview-kinds-04.txt");
    fs::write(&offline, "offline content")?;
    let wide: Vec<u16> = offline.as_os_str().encode_wide().chain(Some(0)).collect();
    if unsafe { SetFileAttributesW(wide.as_ptr(), FILE_ATTRIBUTE_OFFLINE) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let removed = root.join("preview-kinds-05.txt");
    fs::write(&removed, "Temporary copy")?;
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
    body(ui, PreviewKind::Metadata, "unavailable for this file type").await?;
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
    on_ui(ui, |ui| ui.invoke_focus_search()).await?;
    on_ui(ui, move |ui| ui.window().set_size(original)).await?;
    println!("Preview passed large image, rapid navigation, offline, locked, binary, docked, and removed-file checks");
    Ok(())
}
