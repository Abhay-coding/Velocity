//! Times everyday actions in the real window, over a folder made by `examples/fixture.rs`.
//! Every sample becomes one line, `baseline <name> ms=<time> wait_ms=<longest wait for the window>`,
//! which `tools/measure-baseline.ps1` collects. Later versions run the same steps in the same order.
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use slint::{ComponentHandle, LogicalSize, Model, Weak};
use tokio::time::sleep;
use velocity_core::VelocityResult;

use super::{failure, on_ui, preview_tour::choose, ui_wait};
use crate::{FileCommand, FileDesk, PreviewHost, PreviewKind, SearchBar};

const PREVIEWS: [&str; 20] = [
    "Photo small.png", "Photo.jpg", "Photo 24MP.jpg", "Scan.bmp", "Picture.webp", "Notes.txt", "Long log.log", "Readme.md",
    "Stations.csv", "Source.rs", "Settings.json", "One page.pdf", "Many pages.pdf", "Letter.docx", "Readings.xlsx",
    "Slides.pptx", "Bundle.zip", "Bundle.tar.gz", "Bundle.7z", "Bundle.rar",
];

fn record(name: &str, time: Duration, wait: Duration) {
    println!("baseline {name} ms={:.3} wait_ms={:.3}", time.as_secs_f64() * 1000., wait.as_secs_f64() * 1000.);
}

fn check(ok: bool, message: &str) -> VelocityResult<()> {
    ok.then_some(()).ok_or_else(|| failure(message))
}

struct Bench<'a> {
    ui: &'a Weak<SearchBar>,
    rounds: usize,
}

impl Bench<'_> {
    /// Asks the window every few milliseconds. The slowest answer is what a person feels as a hang.
    async fn until(&self, what: &str, started: Instant, ready: impl Fn(&SearchBar) -> bool + Clone + Send + 'static) -> VelocityResult<(Duration, Duration)> {
        let mut wait = Duration::ZERO;
        loop {
            let (asked, ready) = (Instant::now(), ready.clone());
            let done = on_ui(self.ui, move |ui| ready(&ui)).await?;
            wait = wait.max(asked.elapsed());
            if done {
                return Ok((started.elapsed(), wait));
            }
            check(started.elapsed() < Duration::from_secs(30), &format!("Waited too long for {what}"))?;
            sleep(Duration::from_millis(2)).await;
        }
    }

    /// Gives no time when the list stayed wrong until it was refreshed.
    async fn open(&self, folder: &Path, rows: usize) -> VelocityResult<Option<(Duration, Duration)>> {
        let place = folder.to_string_lossy().into_owned();
        let wanted = place.clone();
        let started = Instant::now();
        on_ui(self.ui, move |ui| ui.invoke_enter_address(place.into())).await?;
        let shown = move |ui: &SearchBar| {
            let pane = ui.get_first();
            pane.location == wanted.as_str() && !pane.loading && pane.rows.row_count() == rows
        };
        let result = self.until("a folder", started, shown.clone()).await;
        if result.is_err() {
            // A list that stays wrong is a finding of its own. It must not hide what comes after it.
            let (loading, listed) = on_ui(self.ui, |ui| (ui.get_first().loading, ui.get_first().rows.row_count())).await?;
            println!("baseline-failed a folder of {rows} items stayed wrong: loading {loading}, {listed} rows, {} on the drive", fs::read_dir(folder)?.count());
            on_ui(self.ui, |ui| ui.invoke_refresh()).await?;
            self.until("a folder after a refresh", Instant::now(), shown).await?;
        }
        Ok(result.ok())
    }

    async fn folders(&self, fixture: &Path) -> VelocityResult<()> {
        let count = |folder: &Path| fs::read_dir(folder).map(|items| items.count());
        let (small, group, large) = (fixture.join("samples"), fixture.join("bulk/group 00000"), fixture.join("large"));
        let group = PathBuf::from(group.to_string_lossy().replace('/', "\\"));
        let sizes = (count(&small)?, count(&group)?, count(&large)?);
        for _ in 0..self.rounds {
            for (folder, rows) in [(&group, sizes.1), (&large, sizes.2)] {
                self.open(&small, sizes.0).await?;
                let Some((time, wait)) = self.open(folder, rows).await? else { continue };
                record(&format!("open-folder-{rows}"), time, wait);
            }
            let started = Instant::now();
            on_ui(self.ui, |ui| ui.invoke_file_command(FileCommand::SelectAll)).await?;
            let rows = sizes.2;
            let (time, wait) = self.until("the selection", started, move |ui| ui.get_first().rows.iter().filter(|row| row.marked).count() == rows).await?;
            record(&format!("select-all-{rows}"), time, wait);
            on_ui(self.ui, |ui| ui.invoke_pick_row(-1, false, false)).await?;
        }
        Ok(())
    }

    async fn previews(&self, fixture: &Path) -> VelocityResult<()> {
        let samples = fixture.join("samples");
        self.open(&samples, fs::read_dir(&samples)?.count()).await?;
        // Only documents open the preview pane by themselves.
        on_ui(self.ui, |ui| if !ui.get_preview_shown() { ui.invoke_toggle_preview() }).await?;
        ui_wait(self.ui, "the preview pane", |ui| ui.get_preview_shown()).await?;
        for round in 0..self.rounds {
            for name in PREVIEWS {
                let state = if round == 0 { "first" } else { "again" };
                match choose(self.ui, name).await {
                    Ok(time) => record(&format!("preview-{state}-{}", name.replace(' ', "-")), time, Duration::ZERO),
                    // One kind that fails must not hide the times of the others.
                    Err(error) => println!("baseline-failed preview {name}: {error}"),
                }
            }
        }
        Ok(())
    }

    /// Copies or moves everything in `from` through the queue that people use.
    async fn transfer(&self, from: &Path, to: &Path, moves: bool) -> VelocityResult<(Duration, Duration)> {
        let names = fs::read_dir(from)?.map(|item| Ok((item.as_ref().map_err(|_| failure("list"))?.file_name(), item.unwrap().metadata()?.len()))).collect::<VelocityResult<Vec<_>>>()?;
        fs::create_dir(to)?;
        on_ui(self.ui, |ui| ui.invoke_activate_pane(1)).await?;
        let place = to.to_string_lossy().into_owned();
        on_ui(self.ui, move |ui| ui.invoke_enter_address(place.into())).await?;
        let wanted = to.to_string_lossy().into_owned();
        ui_wait(self.ui, "the destination", move |ui| ui.get_second().location == wanted.as_str() && !ui.get_second().loading).await?;
        on_ui(self.ui, |ui| ui.invoke_activate_pane(0)).await?;
        self.open(from, names.len()).await?;
        let started = Instant::now();
        on_ui(self.ui, move |ui| {
            ui.invoke_file_command(FileCommand::SelectAll);
            ui.invoke_transfer_selection(moves, false);
        })
        .await?;
        // A short job can end between two looks at its state, so the files themselves decide.
        let mut wait = Duration::ZERO;
        let arrived = || names.iter().rev().all(|(name, size)| fs::metadata(to.join(name)).is_ok_and(|data| data.len() == *size));
        let result = loop {
            let asked = Instant::now();
            let busy = on_ui(self.ui, |ui| ui.global::<FileDesk>().get_job_running()).await?;
            wait = wait.max(asked.elapsed());
            if !busy && arrived() && (!moves || fs::read_dir(from)?.next().is_none()) {
                break (started.elapsed(), wait);
            }
            if started.elapsed() > Duration::from_secs(120) {
                let notice = on_ui(self.ui, |ui| ui.get_action_notice().to_string()).await?;
                let left = fs::read_dir(from)?.count();
                return Err(failure(&format!("The transfer did not end. Arrived: {}, still in the first folder: {left}. {notice}", arrived())));
            }
            sleep(Duration::from_millis(5)).await;
        };
        Ok(result)
    }

    async fn transfers(&self, work: &Path, other: Option<&Path>) -> VelocityResult<()> {
        const MIB: usize = 1 << 20;
        on_ui(self.ui, |ui| ui.invoke_toggle_split()).await?;
        // Data that no drive or file system can shrink.
        let mut state = 1u64;
        let block: Vec<u8> = std::iter::repeat_with(|| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state.to_le_bytes()
        })
        .take(MIB / 8)
        .flatten()
        .collect();
        let mut cases = vec![("512MiB-file", 1, 512 * MIB, self.rounds.min(3)), ("2000-files-of-16KiB", 2000, 16 << 10, self.rounds.min(3))];
        if std::env::var_os("VELOCITY_TRANSFER_EXTENDED").is_some() {
            cases.extend([("3000-files-of-16KiB", 3000, 16 << 10, 1), ("10000-files-of-16KiB", 10000, 16 << 10, 1)]);
        }
        for (kind, files, size, rounds) in cases {
            for round in 0..rounds {
                let place = |name: &str| work.join(format!("{kind}-{round}-{name}"));
                let source = place("source");
                fs::create_dir_all(&source)?;
                for at in 0..files {
                    use std::io::Write;
                    let mut file = fs::File::create_new(source.join(format!("part {at:04}.bin")))?;
                    for _ in 0..size.div_ceil(MIB) {
                        file.write_all(&block[..size.min(MIB)])?;
                    }
                }
                let copy = self.transfer(&source, &place("copy"), false).await?;
                record(&format!("copy-{kind}"), copy.0, copy.1);
                let moved = self.transfer(&place("copy"), &place("moved"), true).await?;
                record(&format!("move-same-drive-{kind}"), moved.0, moved.1);
                // Compare bytes outside the timings with the deterministic fixture.
                let mut checked = vec![0; size.min(MIB)];
                for entry in fs::read_dir(place("moved"))? {
                    use std::io::Read;
                    let mut file = fs::File::open(entry?.path())?;
                    for _ in 0..size.div_ceil(MIB) {
                        file.read_exact(&mut checked)?;
                        check(checked == block[..checked.len()], "The staged copy did not match its source")?;
                    }
                }
                if let Some(other) = other {
                    let away = other.join(format!("{kind}-{round}"));
                    let moved = self.transfer(&source, &away, true).await?;
                    record(&format!("move-other-drive-{kind}"), moved.0, moved.1);
                    // The script deletes what is left here.
                    let _ = fs::remove_dir_all(away);
                }
                self.open(work, fs::read_dir(work)?.count()).await?;
                let place_back = work.to_string_lossy().into_owned();
                on_ui(self.ui, move |ui| {
                    ui.invoke_activate_pane(1);
                    ui.invoke_enter_address(place_back.into());
                    ui.invoke_activate_pane(0);
                })
                .await?;
                sleep(Duration::from_millis(500)).await;
                for name in ["source", "copy", "moved"] {
                    let _ = fs::remove_dir_all(place(name));
                }
            }
        }
        Ok(())
    }

    async fn endurance(&self, fixture: &Path, work: &Path) -> VelocityResult<()> {
        let samples = fixture.join("samples");
        let rows = fs::read_dir(&samples)?.count();
        let memory = |stage: &str, round: usize| {
            if let Some(bytes) = super::folder_views::private_bytes() {
                println!("endurance {stage} round={round} private_bytes={bytes}");
            }
        };
        self.open(&samples, rows).await?;
        on_ui(self.ui, |ui| {
            if !ui.get_preview_shown() { ui.invoke_toggle_preview(); }
        }).await?;
        let source = work.join("endurance-source");
        fs::create_dir(&source)?;
        let expected = b"Velocity endurance fixture";
        fs::write(source.join("test.txt"), expected)?;
        memory("initial", 0);
        for round in 1..=self.rounds {
            self.open(&samples, rows).await?;
            let original = on_ui(self.ui, |ui| ui.get_active_tab()).await?;
            let count = on_ui(self.ui, |ui| ui.get_tabs().row_count()).await?;
            for _ in 0..2 {
                on_ui(self.ui, |ui| ui.invoke_duplicate_tab()).await?;
                let opened = on_ui(self.ui, |ui| ui.get_active_tab()).await?;
                check(opened != original, "Could not create an endurance tab")?;
                self.open(&samples, rows).await?;
                on_ui(self.ui, |ui| {
                    ui.invoke_activate_pane(0);
                    if !ui.get_preview_shown() { ui.invoke_toggle_preview(); }
                }).await?;
                for name in ["Photo small.png", "Notes.txt", "One page.pdf", "Slides.pptx", "Bundle.zip",
                    "Readme.md", "Picture.webp", "Many pages.pdf", "Letter.docx", "Stations.csv"] {
                    let outcome = choose(self.ui, name).await;
                    let (shown, current, ready, kind) = on_ui(self.ui, |ui| {
                        (ui.get_preview_shown(), ui.get_preview_name(), ui.get_preview_ready(), ui.get_preview_data().kind)
                    }).await?;
                    check(outcome.is_ok() && !matches!(kind, PreviewKind::Empty | PreviewKind::Metadata),
                        &format!("Round {round} preview {name}: shown {shown}, selected {current}, ready {ready}, {kind:?}"))?;
                }
                on_ui(self.ui, move |ui| ui.invoke_close_tab(opened)).await?;
                ui_wait(self.ui, "tab closed", move |ui| ui.get_tabs().row_count() == count).await?;
            }
            on_ui(self.ui, |ui| ui.invoke_toggle_split()).await?;
            let copied = work.join(format!("endurance-copy-{round}"));
            let moved = work.join(format!("endurance-move-{round}"));
            self.transfer(&source, &copied, false).await?;
            self.transfer(&copied, &moved, true).await?;
            check(fs::read(moved.join("test.txt"))? == expected, "Transfer changed the contents")?;
            check(fs::read(source.join("test.txt"))? == expected, "Copy changed the source")?;
            on_ui(self.ui, |ui| ui.invoke_toggle_split()).await?;
            if round % 5 == 0 || round == self.rounds {
                memory("cycle", round);
            }
        }
        self.open(&samples, rows).await?;
        on_ui(self.ui, |ui| {
            ui.invoke_pick_row(-1, false, false);
            if ui.get_preview_shown() { ui.invoke_toggle_preview(); }
        }).await?;
        sleep(Duration::from_secs(15)).await;
        memory("settled", self.rounds);
        Ok(())
    }

    async fn preview_stress(&self, fixture: &Path, work: &Path) -> VelocityResult<()> {
        use slint::platform::{Key, WindowEvent};

        let sources = fixture.join("samples");
        let folder = work.join("preview-stress");
        fs::create_dir(&folder)?;
        for name in ["Many pages.pdf", "Photo small.png", "Photo 24MP.jpg", "Slides.pptx", "Letter.docx", "Readings.xlsx", "Notes.txt"] {
            fs::copy(sources.join(name), folder.join(name))?;
        }
        fs::write(folder.join("unsupported.exe"), b"MZ\0\0")?;
        let video = std::env::var_os("VELOCITY_PREVIEW_VIDEO");
        if let Some(video) = &video {
            fs::copy(video, folder.join("Video.mp4"))?;
            // One second of PCM silence to exercise the metadata and player path.
            let mut wave = b"RIFF\xa4\x3e\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x80\x3e\0\0\x02\0\x10\0data\x80\x3e\0\0".to_vec();
            wave.resize(16044, 0);
            fs::write(folder.join("Silence.wav"), wave)?;
        }
        let rows = fs::read_dir(&folder)?.count();
        self.open(&folder, rows).await?;
        on_ui(self.ui, |ui| {
            if !ui.get_preview_shown() { ui.invoke_toggle_preview(); }
            ui.invoke_focus_list();
        }).await?;
        let press = |window: &slint::Window, key: slint::SharedString| {
            window.dispatch_event(WindowEvent::KeyPressed { text: key.clone() });
            window.dispatch_event(WindowEvent::KeyReleased { text: key });
        };
        for _ in 0..10 {
            on_ui(self.ui, move |ui| {
                for i in 0..100 {
                    let arrow = if i % 10 < 5 { Key::DownArrow } else { Key::UpArrow };
                    press(ui.window(), arrow.into());
                }
            }).await?;
            choose(self.ui, "Photo small.png").await?;
            sleep(Duration::from_millis(60)).await;
            check(on_ui(self.ui, |ui| ui.get_preview_name() == "Photo small.png"
                && ui.get_preview_data().kind == PreviewKind::Picture).await?, "An obsolete preview replaced the selected image")?;
        }
        for round in 0..10 {
            choose(self.ui, "Many pages.pdf").await?;
            on_ui(self.ui, |ui| ui.invoke_show_quick_look(true)).await?;
            ui_wait(self.ui, "Quick Look document ready", |ui| ui.get_quick_ready()
                && crate::quick_look::window().is_some_and(|window| window.window().is_visible())).await?;
            let started = Instant::now();
            on_ui(self.ui, move |_| {
                if let Some(window) = crate::quick_look::window() {
                    press(window.window(), Key::PageDown.into());
                }
            }).await?;
            self.until("Quick Look changed page", started, |_| {
                crate::quick_look::window().is_some_and(|window| window.get_page() > 0)
            }).await?;
            record("preview-navigation", started.elapsed(), Duration::ZERO);
            sleep(Duration::from_millis(250)).await;
            let page = on_ui(self.ui, move |_| {
                let window = crate::quick_look::window().unwrap();
                let page = window.get_page();
                window.window().set_size(LogicalSize::new(if round % 2 == 0 { 660. } else { 800. }, 700.));
                page
            }).await?;
            sleep(Duration::from_millis(150)).await;
            check(on_ui(self.ui, move |_| crate::quick_look::window().is_some_and(|window| window.get_page() == page)).await?,
                "Resizing Quick Look changed the active page")?;
            on_ui(self.ui, |ui| ui.invoke_show_quick_look(false)).await?;
            ui_wait(self.ui, "Quick Look closed", |_| crate::quick_look::window().is_none_or(|window| !window.window().is_visible())).await?;
        }
        choose(self.ui, "unsupported.exe").await?;
        check(on_ui(self.ui, |ui| ui.get_preview_data().kind == PreviewKind::Metadata).await?,
            "An unsupported file should show only details")?;
        on_ui(self.ui, |ui| {
            let rows = ui.get_first().rows;
            if let Some(row) = rows.iter().position(|row| row.name == "Photo 24MP.jpg") {
                ui.invoke_pick_row(row as i32, false, false);
            }
            ui.invoke_toggle_preview();
        }).await?;
        fs::remove_file(folder.join("Photo 24MP.jpg"))?;
        self.open(&folder, rows - 1).await?;
        on_ui(self.ui, |ui| {
            if !ui.get_preview_shown() { ui.invoke_toggle_preview(); }
        }).await?;
        choose(self.ui, "Notes.txt").await?;
        check(on_ui(self.ui, |ui| ui.get_preview_data().kind == PreviewKind::Text).await?,
            "Preview stopped working after closing during loading")?;
        if std::env::var_os("VELOCITY_PREVIEW_OFFICE").is_some() {
            on_ui(self.ui, |ui| ui.global::<PreviewHost>().set_office(true)).await?;
            for name in ["Slides.pptx", "Letter.docx", "Readings.xlsx"] {
                choose(self.ui, name).await?;
                let (native, built_in) = on_ui(self.ui, |ui| {
                    let view = ui.get_preview_data();
                    (!view.native_path.is_empty(), view.kind)
                }).await?;
                let status = if native {
                    self.until("Office handler or fallback", Instant::now(), |ui| {
                        let host = ui.global::<PreviewHost>();
                        host.get_office_ready() || host.get_office_failed()
                    }).await?;
                    if on_ui(self.ui, |ui| ui.global::<PreviewHost>().get_office_ready()).await? {
                        "ready"
                    } else {
                        "fallback"
                    }
                } else {
                    "unavailable"
                };
                check(!matches!(built_in, PreviewKind::Empty | PreviewKind::Metadata),
                    &format!("No built-in fallback for {name}"))?;
                println!("preview Office {name}: {status}, built-in {built_in:?}");
            }
            on_ui(self.ui, |ui| ui.global::<PreviewHost>().set_office(false)).await?;
        }
        if video.is_some() {
            for name in ["Silence.wav", "Video.mp4"] {
                let elapsed = choose(self.ui, name).await?;
                check(on_ui(self.ui, |ui| {
                    let view = ui.get_preview_data();
                    view.kind == PreviewKind::Media && !view.media_path.is_empty()
                }).await?, &format!("No media preview for {name}"))?;
                record(&format!("preview-media-{}", name), elapsed, Duration::ZERO);
            }
        }
        on_ui(self.ui, |ui| {
            while ui.get_tabs().row_count() > 0 {
                let count = ui.get_tabs().row_count();
                ui.invoke_close_tab(ui.get_active_tab());
                if ui.get_tabs().row_count() >= count { break; }
            }
        }).await?;
        ui_wait(self.ui, "the last tab released its preview", |ui| ui.get_tabs().row_count() == 0
            && ui.get_preview_data().kind == PreviewKind::Empty && ui.get_preview_name().is_empty()).await?;
        // Let the external sampler observe the app after the helper jobs close.
        sleep(Duration::from_secs(5)).await;
        println!("preview stress finished");
        Ok(())
    }

    async fn responsiveness(&self, work: &Path) -> VelocityResult<()> {
        if std::env::var_os("VELOCITY_VERIFY_APPEARANCE_RESTART").is_some() {
            let theme = on_ui(self.ui, |ui| ui.global::<crate::SettingsDesk>().get_theme()).await?;
            return check(theme == 2, "The last appearance selection was lost on restart");
        }
        let folder = work.join("large-ui");
        fs::create_dir(&folder)?;
        for index in 0..10_000 {
            fs::write(folder.join(format!("file-{index:05}.txt")), b"")?;
        }
        if let Some((time, wait)) = self.open(&folder, 10_000).await? {
            record("responsive-open-10000", time, wait);
        }
        for at in 0..120 {
            let elapsed = on_ui(self.ui, move |ui| {
                let started = Instant::now();
                ui.invoke_pick_row((at * 83) % 10_000, false, false);
                started.elapsed()
            }).await?;
            record("responsive-single-selection", elapsed, Duration::ZERO);
        }
        for at in 0..30 {
            let elapsed = on_ui(self.ui, move |ui| {
                let started = Instant::now();
                ui.global::<crate::SettingsDesk>().invoke_choose_theme(at % 3);
                started.elapsed()
            }).await?;
            record("responsive-change-theme", elapsed, Duration::ZERO);
        }
        Ok(())
    }

    /// How long the window takes to answer while nothing happens.
    async fn answers(&self) -> VelocityResult<()> {
        for _ in 0..200 {
            let asked = Instant::now();
            on_ui(self.ui, |_| ()).await?;
            record("window-answer-idle", asked.elapsed(), Duration::ZERO);
            sleep(Duration::from_millis(10)).await;
        }
        Ok(())
    }
}

pub(super) async fn verify(ui: &Weak<SearchBar>, fixture: &Path) -> VelocityResult<()> {
    let work = PathBuf::from(std::env::var_os("VELOCITY_BASELINE_WORK").ok_or_else(|| failure("No folder for copies"))?);
    let other = std::env::var_os("VELOCITY_BASELINE_OTHER_DRIVE").map(PathBuf::from);
    let rounds = std::env::var("VELOCITY_BASELINE_ROUNDS").ok().and_then(|rounds| rounds.parse().ok()).unwrap_or(5);
    let only = std::env::var("VELOCITY_BASELINE_ONLY").unwrap_or_default();
    let wanted = |part: &str| only.is_empty() || only.split(',').any(|name| name == part);
    let bench = Bench { ui, rounds };
    on_ui(ui, |ui| {
        // Office draws its own previews where it is installed, so its speed would be measured instead.
        ui.global::<PreviewHost>().set_office(false);
        ui.window().set_size(LogicalSize::new(1280., 800.));
    })
    .await?;
    // The script starts Velocity with --browse, so no personal folder is ever opened.
    ui_wait(ui, "a folder tab", |ui| ui.get_browsing() && !ui.get_first().loading).await?;
    ui_wait(ui, "a finished index", |ui| ui.get_coverage().contains("ready")).await?;
    sleep(Duration::from_secs(1)).await;
    if only.split(',').any(|name| name == "endurance") {
        bench.endurance(fixture, &work).await?;
    }
    if only.split(',').any(|name| name == "preview-stress") {
        bench.preview_stress(fixture, &work).await?;
    }
    if only.split(',').any(|name| name == "responsiveness") {
        bench.responsiveness(&work).await?;
    }
    if wanted("answers") {
        bench.answers().await?;
    }
    if wanted("folders") {
        bench.folders(fixture).await?;
    }
    if wanted("previews") {
        bench.previews(fixture).await?;
    }
    if wanted("transfers") {
        bench.transfers(&work, other.as_deref()).await?;
    }
    println!("baseline finished");
    Ok(())
}
