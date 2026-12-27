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
        for (kind, files, size) in [("512MiB-file", 1, 512 * MIB), ("2000-files-of-16KiB", 2000, 16 << 10)] {
            for round in 0..self.rounds.min(3) {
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
                on_ui(self.ui, |ui| ui.invoke_new_tab()).await?;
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
