//! Opens every kind of preview in the real app, checks it and saves pictures of it.
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use slint::{platform::Key, ComponentHandle, LogicalSize, Model, SharedString, Weak};
use tokio::time::sleep;
use velocity_core::VelocityResult;

use super::{failure, key, on_ui, ui_wait};
use crate::{quick_look, PreviewHost, PreviewKind, QuickLookWindow, SearchBar};

async fn capture(ui: &Weak<SearchBar>, folder: &Path, name: &str, quick: bool) -> VelocityResult<()> {
    sleep(Duration::from_millis(450)).await;
    let path = folder.join(format!("{name}.png"));
    on_ui(ui, move |ui| {
        let picture = if quick {
            quick_look::window().and_then(|window| window.window().take_snapshot().ok())
        } else {
            ui.window().take_snapshot().ok()
        };
        let Some(picture) = picture else { return false };
        image::save_buffer(path, picture.as_bytes(), picture.width(), picture.height(), image::ColorType::Rgba8).is_ok()
    })
    .await?
    .then_some(())
    .ok_or_else(|| failure(&format!("Could not capture {name}")))
}

/// Selects a file by name and returns how long its preview took to be ready.
pub(super) async fn choose(ui: &Weak<SearchBar>, name: &'static str) -> VelocityResult<Duration> {
    let started = Instant::now();
    let found = on_ui(ui, move |ui| {
        let row = ui.get_first().rows.iter().position(|row| row.name == name);
        if let Some(row) = row {
            ui.invoke_pick_row(row as i32, false, false);
        }
        row.is_some()
    })
    .await?;
    if !found {
        return Err(failure(&format!("{name} is not listed")));
    }
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        let ready = on_ui(ui, move |ui| {
            let view = ui.get_preview_data();
            ui.get_preview_name() == name && ui.get_preview_ready() && (view.kind != PreviewKind::Document || view.pages.iter().take(1).any(|page| page.ready))
        })
        .await?;
        if ready {
            return Ok(started.elapsed());
        }
        if Instant::now() > deadline {
            return Err(failure(&format!("No preview for {name}")));
        }
        sleep(Duration::from_millis(2)).await;
    }
}

async fn quick<T: Send + 'static>(ui: &Weak<SearchBar>, action: impl FnOnce(QuickLookWindow) -> T + Send + 'static) -> VelocityResult<T> {
    on_ui(ui, |_| quick_look::window().map(action)).await?.ok_or_else(|| failure("Quick Look is not open"))
}

fn press(window: &QuickLookWindow, text: impl Into<SharedString>) {
    let text = text.into();
    for event in [slint::platform::WindowEvent::KeyPressed { text: text.clone() }, slint::platform::WindowEvent::KeyReleased { text }] {
        window.window().dispatch_event(event);
    }
}

/// Rests on each Office file and measures the longest time the window did not answer.
async fn office(ui: &Weak<SearchBar>) -> VelocityResult<()> {
    for name in ["Pitchbook.pptx", "Trip report.docx", "Flow readings.xlsx", "Trip report.docx"] {
        choose(ui, name).await?;
        let (started, mut longest) = (Instant::now(), Duration::ZERO);
        let mut state = (false, false);
        while started.elapsed() < Duration::from_secs(9) && (state == (false, false) || started.elapsed() < Duration::from_millis(300)) {
            let asked = Instant::now();
            state = quick(ui, |window| {
                let host = window.global::<PreviewHost>();
                (host.get_office_ready(), host.get_office_failed())
            })
            .await?;
            longest = longest.max(asked.elapsed());
            sleep(Duration::from_millis(5)).await;
        }
        println!("Office view of {name}: ready {}, failed {}, after {:?}, longest pause {longest:?}", state.0, state.1, started.elapsed());
        sleep(Duration::from_millis(1500)).await;
    }
    Ok(())
}

pub(super) async fn verify(ui: &Weak<SearchBar>, files: &Path) -> VelocityResult<()> {
    let output = PathBuf::from(std::env::var_os("VELOCITY_PREVIEW_SHOTS").ok_or_else(|| failure("No picture folder"))?);
    std::fs::create_dir_all(&output)?;
    let place = files.to_string_lossy().into_owned();
    on_ui(ui, move |ui| {
        ui.global::<PreviewHost>().set_office(false);
        ui.window().set_size(LogicalSize::new(1280., 800.));
        ui.set_dark(true);
        // An address replaces the folder in a tab, so one is opened first.
        ui.invoke_open_home_folder("Downloads".into());
    })
    .await?;
    ui_wait(ui, "a folder tab", |ui| ui.get_browsing() && !ui.get_first().loading).await?;
    on_ui(ui, move |ui| ui.invoke_enter_address(place.into())).await?;
    ui_wait(ui, "the test folder", |ui| ui.get_first().rows.row_count() > 20 && !ui.get_first().loading).await?;

    println!("scale {}", on_ui(ui, |ui| ui.window().scale_factor()).await?);
    println!("pdf first {:?}", choose(ui, "River survey 2026.pdf").await?);
    capture(ui, &output, "pane-pdf-dark", false).await?;

    // Arrow keys held down pass over many files. Only the last one may appear.
    let started = Instant::now();
    for step in 0..120 {
        on_ui(ui, move |ui| key(&ui, if step % 40 < 20 { Key::DownArrow } else { Key::UpArrow })).await?;
        sleep(Duration::from_millis(12)).await;
    }
    let slowest = on_ui(ui, |_| ()).await.map(|_| started.elapsed())?;
    println!("120 fast selections {slowest:?}, then last preview {:?}", choose(ui, "Harbour.png").await?);
    sleep(Duration::from_millis(1500)).await;
    let settled = on_ui(ui, |ui| ui.get_preview_name() == "Harbour.png" && ui.get_preview_data().kind == PreviewKind::Picture).await?;
    if !settled {
        return Err(failure("An older preview replaced the newest one"));
    }

    // Space opens the floating window.
    choose(ui, "River survey 2026.pdf").await?;
    on_ui(ui, |ui| key(&ui, " ")).await?;
    ui_wait(ui, "Quick Look opening", |ui| ui.get_quick_open() && quick_look::window().is_some_and(|window| window.window().is_visible())).await?;
    capture(ui, &output, "quick-pdf-first", true).await?;
    // The pane's smaller page is shown until the larger one is drawn.
    sleep(Duration::from_millis(1200)).await;
    capture(ui, &output, "quick-pdf", true).await?;
    quick(ui, |window| (0..4).for_each(|_| press(&window, Key::PageDown))).await?;
    sleep(Duration::from_millis(500)).await;
    let before = quick(ui, |window| window.get_page()).await?;
    quick(ui, |window| window.window().set_size(LogicalSize::new(620., 560.))).await?;
    capture(ui, &output, "quick-pdf-narrow", true).await?;
    let after = quick(ui, |window| window.get_page()).await?;
    quick(ui, |window| window.window().set_size(LogicalSize::new(940., 700.))).await?;
    println!("page before resize {before}, after {after}");
    if before != 4 || after != 4 {
        return Err(failure("Resizing lost the page"));
    }
    quick(ui, |window| ["+", "+"].into_iter().for_each(|text| press(&window, text))).await?;
    capture(ui, &output, "quick-pdf-zoomed", true).await?;
    // Arrow keys reach the list behind.
    quick(ui, |window| press(&window, Key::UpArrow)).await?;
    ui_wait(ui, "the next file through Quick Look", |ui| ui.get_preview_name() != "River survey 2026.pdf").await?;

    if std::env::var_os("VELOCITY_PREVIEW_OFFICE").is_some() {
        return office(ui).await;
    }
    quick(ui, |window| window.global::<PreviewHost>().set_office(false)).await?;
    for (name, shot) in [
        ("Widescreen deck.pptx", "quick-pptx"), ("Pitchbook.pptx", "quick-pptx-table"), ("Valley at dusk.jpg", "quick-photo"),
        ("Panorama 54MP.jpg", ""), ("Trip report.docx", "quick-docx"), ("Essential report.docx", ""), ("Flow readings.xlsx", "quick-xlsx"), ("stations.csv", "quick-csv"),
        ("README.md", "quick-markdown"), ("sample.rs", "quick-code"), ("Photos backup.zip", "quick-zip"), ("Velocity demo.mp4", "quick-video"),
        ("Alarm.wav", "quick-audio"), ("Big manual.pdf", ""), ("long line.json", "quick-long-line"), ("cut short.pdf", "quick-damaged"),
        ("unknown.xyz", "quick-unsupported"), ("bomb.docx", ""), ("Scan.tif", ""), ("loop.gif", ""),
    ] {
        println!("{name}: {:?}", choose(ui, name).await?);
        if !shot.is_empty() {
            if shot == "quick-photo" { quick(ui, |window| window.set_facts(true)).await?; }
            capture(ui, &output, shot, true).await?;
            quick(ui, |window| window.set_facts(false)).await?;
        }
    }
    choose(ui, "Valley at dusk.jpg").await?;
    quick(ui, |window| ["r", "+", "+"].into_iter().for_each(|text| press(&window, text))).await?;
    capture(ui, &output, "quick-photo-turned", true).await?;

    for name in ["Velocity demo.mp4", "Alarm.wav", "noise.mp4"] {
        choose(ui, name).await?;
        quick(ui, |window| {
            window.global::<PreviewHost>().set_media_volume(0.);
            press(&window, "p");
        }).await?;
        sleep(Duration::from_millis(2500)).await;
        let state = quick(ui, |window| {
            let host = window.global::<PreviewHost>();
            (host.get_media_state(), host.get_media_position(), host.get_media_duration())
        }).await?;
        println!("{name} playing: {state:?}");
        capture(ui, &output, if name.ends_with("wav") { "quick-audio-playing" } else { "quick-video-playing" }, true).await?;
    }

    quick(ui, |window| press(&window, Key::Escape)).await?;
    ui_wait(ui, "Quick Look closing", |ui| !ui.get_quick_open() && quick_look::window().is_none_or(|window| !window.window().is_visible())).await?;
    for (name, shot) in [("Valley at dusk.jpg", "pane-photo-light"), ("Widescreen deck.pptx", "pane-pptx-light"), ("River survey 2026.pdf", "pane-pdf-light")] {
        on_ui(ui, |ui| { ui.set_dark(false); ui.global::<PreviewHost>().set_folder_width(520.); }).await?;
        choose(ui, name).await?;
        capture(ui, &output, shot, false).await?;
    }
    Ok(())
}
