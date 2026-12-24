use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use slint::{
    platform::{Key, WindowEvent},
    ComponentHandle, Model as _, Weak,
};
use tokio::{
    runtime::Runtime,
    sync::oneshot,
    task::JoinHandle,
    time::{sleep, timeout},
};
use velocity_core::{
    index_provider::SearchQuery, IndexProvider as _, VelocityError, VelocityResult,
};
use velocity_native::FolderProvider;

use crate::SearchBar;

mod controls;
mod jobs;
pub(crate) use jobs::watch_jobs;
pub(crate) use controls::folder_views::{hold_slow_listing, record_workspace_frame};
mod typing_comparison;
pub(crate) use controls::{record_launcher, record_open, start_controls};
pub(crate) use controls::selection_preview::{
    after_rendering as record_preview_frame, hold_test_video_frame, record_preview_timing,
};

const PREFIX: &str = "report";
const SUFFIX: &str = "-needle";
const EXPECTED: &str = "report-needle.txt";

#[derive(Default)]
struct Observation {
    started: Option<Instant>,
    blank_started_at: Option<Duration>,
    first_frame: Option<(Duration, bool, bool)>,
    painted_generation: Option<i32>,
    stale_frames: usize,
    first_count: Option<Duration>,
}

pub(crate) fn start_ntfs(
    ui: &SearchBar,
    runtime: &Runtime,
) -> Option<JoinHandle<VelocityResult<()>>> {
    let root = PathBuf::from(std::env::var_os("VELOCITY_NTFS_DESKTOP_FIXTURE")?);
    let weak = ui.as_weak();
    Some(runtime.spawn(async move {
        let result = verify_ntfs(&weak, &root).await;
        let _ = slint::invoke_from_event_loop(|| {
            let _ = slint::quit_event_loop();
        });
        result
    }))
}

async fn verify_ntfs(ui: &Weak<SearchBar>, root: &Path) -> VelocityResult<()> {
    let before = root.join("before");
    let after = root.join("after");
    let old = before.join("desktop-journal-old.txt");
    timeout(Duration::from_secs(20), async {
        while !on_ui(ui, |ui| ui.get_coverage().contains("NTFS snapshot")).await? {
            sleep(Duration::from_millis(20)).await;
        }
        on_ui(ui, |ui| {
            ui.invoke_focus_search();
            for ch in "desktop-journal-old".chars() {
                key(&ui, ch);
            }
        })
        .await
    })
    .await
    .map_err(|_| failure("The desktop did not publish its NTFS snapshot"))??;
    let revision = wait_for_row(ui, old, None, "").await?;
    fs::rename(before, &after).map_err(|error| failure(&error.to_string()))?;
    let old_name = after.join("desktop-journal-old.txt");
    let revision = wait_for_row(ui, old_name.clone(), Some(revision), "").await?;
    let new_name = after.join("desktop-journal-new.txt");
    fs::rename(old_name, &new_name).map_err(|error| failure(&error.to_string()))?;
    let revision = wait_for_row(ui, new_name.clone(), Some(revision), "Previously named desktop-journal-old.txt").await?;
    on_ui(ui, |ui| controls::enter_query(&ui, "renamed this session")).await?;
    wait_for_row(ui, new_name, Some(revision), "Renamed · ").await?;
    if !on_ui(ui, |ui| ui.get_event_coverage().contains(" observed ")).await? {
        return Err(failure("The event query did not show its observation range"));
    }
    println!("NTFS desktop query followed a directory move and showed the previous filename after a rename");
    println!("NTFS desktop event search showed the rename and its observed time range");
    Ok(())
}

async fn wait_for_row(
    ui: &Weak<SearchBar>,
    expected: PathBuf,
    previous: Option<i32>,
    match_note: &'static str,
) -> VelocityResult<i32> {
    let expected = Arc::new(expected);
    timeout(Duration::from_secs(20), async {
        loop {
            let expected = expected.clone();
            let generation = on_ui(ui, move |ui| {
                let rows = ui.get_search_results();
                let generation = ui.get_search_generation();
                (!ui.get_searching()
                    && previous != Some(generation)
                    && rows.row_count() == 1
                    && rows
                        .row_data(0)
                        .is_some_and(|row| Path::new(row.path.as_str()) == expected.as_path()
                            && if match_note.is_empty() {
                                row.match_note.is_empty()
                            } else {
                                row.match_note.starts_with(match_note)
                            }))
                .then_some(generation)
            })
            .await?;
            if let Some(generation) = generation {
                return Ok(generation);
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .map_err(|_| {
        failure(&format!(
            "The active query did not show {}",
            expected.display()
        ))
    })?
}

pub(crate) struct Run {
    native: Arc<FolderProvider>,
    trials: usize,
    observation: Mutex<Observation>,
    benchmark_root: Option<PathBuf>,
    compare_debounce: bool,
    compare_count: bool,
    exact_first_page: AtomicBool,
    debounce_ms: AtomicU64,
    last_frame_blank: AtomicBool,
}

impl Run {
    pub(crate) fn from_env(
        native: Option<&Arc<FolderProvider>>,
    ) -> VelocityResult<Option<Arc<Self>>> {
        let Some(trials) = std::env::var_os("VELOCITY_TYPING_ACCEPTANCE") else {
            return Ok(None);
        };
        let trials = trials
            .to_str()
            .and_then(|value| value.parse().ok())
            .filter(|count| (1..=100).contains(count))
            .ok_or_else(|| {
                VelocityError::Config(
                    "Set VELOCITY_TYPING_ACCEPTANCE to a trial count from 1 to 100".into(),
                )
            })?;
        let native = native.cloned().ok_or_else(|| {
            VelocityError::Config("Typing acceptance requires native folder search".into())
        })?;
        Ok(Some(Arc::new(Self {
            native,
            trials,
            observation: Mutex::default(),
            benchmark_root: std::env::var_os("VELOCITY_TYPING_BENCHMARK_ROOT").map(PathBuf::from),
            compare_debounce: std::env::var_os("VELOCITY_TYPING_COMPARE_DEBOUNCE").is_some(),
            compare_count: std::env::var_os("VELOCITY_TYPING_COMPARE_COUNT").is_some(),
            exact_first_page: AtomicBool::new(false),
            debounce_ms: AtomicU64::new(crate::SEARCH_DELAY.as_millis() as u64),
            last_frame_blank: AtomicBool::new(true),
        })))
    }

    pub(crate) fn search_delay(&self) -> Duration {
        Duration::from_millis(self.debounce_ms.load(Ordering::Relaxed))
    }

    pub(crate) fn progressive_search(&self) -> bool {
        !self.exact_first_page.load(Ordering::Relaxed)
    }

    pub(crate) fn after_rendering(&self, ui: &SearchBar) {
        if ui.get_refreshing() {
            return;
        }
        let model = ui.get_search_results();
        let empty = model.row_count() == 0;
        if self.compare_debounce {
            self.last_frame_blank.store(empty, Ordering::Relaxed);
        }
        let mut observed = self.observation.lock().unwrap();
        let Some(started) = observed.started else {
            return;
        };
        if empty {
            if self.compare_debounce && observed.first_frame.is_none() {
                observed.blank_started_at.get_or_insert_with(|| started.elapsed());
            }
            return;
        }
        let row = model.row_data(0).unwrap();
        if self.compare_count {
            if model.row_count() == 100 && row.name.starts_with("budget-report-") {
                observed.first_frame.get_or_insert_with(|| (started.elapsed(), false, true));
                if ui.get_result_summary().as_str().starts_with("100 of ") {
                    observed.first_count.get_or_insert_with(|| started.elapsed());
                }
            } else {
                observed.stale_frames += 1;
            }
            return;
        }
        if model.row_count() != 1 || row.name != EXPECTED {
            observed.stale_frames += 1;
        } else {
            observed.painted_generation = Some(ui.get_search_generation());
            if observed.first_frame.is_none() {
                observed.first_frame = Some((
                    started.elapsed(),
                    self.native.status().scanning,
                    row.size == "Unknown size" && row.modified == "Unknown",
                ));
            }
        }
    }

    pub(crate) fn start(
        self: Arc<Self>,
        ui: &SearchBar,
        runtime: &Runtime,
    ) -> JoinHandle<VelocityResult<()>> {
        let weak = ui.as_weak();
        runtime.spawn(async move {
            let result = self.verify(&weak).await;
            let _ = slint::invoke_from_event_loop(|| {
                let _ = slint::quit_event_loop();
            });
            result
        })
    }

    async fn verify(self: Arc<Self>, ui: &Weak<SearchBar>) -> VelocityResult<()> {
        // Wait for the desktop to observe the initial snapshot as well. Only the
        // subsequent rebuild should account for the automatic refresh we test.
        timeout(Duration::from_secs(20), async {
            while !on_ui(ui, |ui| ui.get_coverage().contains(" · ready (")).await? {
                sleep(Duration::from_millis(15)).await;
            }
            Ok::<_, VelocityError>(())
        })
        .await
        .map_err(|_| failure("The desktop did not report a ready search root"))??;
        let broad = self
            .native
            .search(SearchQuery {
                scope: None,
                text: PREFIX.into(),
                roots: Vec::new(),
                rank: Default::default(),
                only: None,
                close: 0,
                inside: false,
                kind: Default::default(),
                max_results: 0,
                offset: 0,
            })
            .await?;
        if broad.total_count.unwrap_or_default() <= 100 {
            return Err(failure(
                "The fixture must contain more than 100 report files",
            ));
        }
        if self.compare_debounce {
            let root = self.benchmark_root.clone().ok_or_else(|| {
                failure("The debounce comparison requires a prepared M11 benchmark corpus")
            })?;
            return self.compare_typing(ui, &root).await;
        }
        if self.compare_count {
            return self.compare_first_page_count(ui).await;
        }
        if let Some(root) = self.benchmark_root.clone() {
            return self.benchmark_paint(ui, root).await;
        }
        let mut latencies = Vec::with_capacity(self.trials);
        for trial in 1..=self.trials {
            let native = self.native.clone();
            let rebuild = tokio::spawn(async move { native.reindex().await });
            wait_for("the rebuild to start", || self.native.status().scanning).await?;
            on_ui(ui, move |ui| {
                ui.invoke_focus_search();
                if trial > 1 {
                    for _ in 0..PREFIX.len() + SUFFIX.len() {
                        key(&ui, Key::Backspace);
                    }
                }
                for ch in PREFIX.chars() {
                    key(&ui, ch);
                }
            })
            .await?;
            sleep(Duration::from_millis(35)).await;
            if !self.native.status().scanning {
                return Err(failure(
                    "Rebuild finished before the narrow edit. Increase the fixture size",
                ));
            }
            let run = self.clone();
            let generation = on_ui(ui, move |ui| {
                run.observation.lock().unwrap().started = Some(Instant::now());
                for ch in SUFFIX.chars() {
                    key(&ui, ch);
                }
                ui.get_search_generation()
            })
            .await?;
            wait_for("the narrow page to paint", || {
                self.observation.lock().unwrap().first_frame.is_some()
            })
            .await?;
            rebuild.await.map_err(|err| failure(&err.to_string()))??;
            // Keep observing through the automatic query refresh after publication.
            wait_for("the post-rebuild page to paint", || {
                self.observation
                    .lock()
                    .unwrap()
                    .painted_generation
                    .is_some_and(|painted| painted != generation)
            })
            .await?;
            let observed = std::mem::take(&mut *self.observation.lock().unwrap());
            let (elapsed, during_rebuild, unknown_metadata) = observed.first_frame.unwrap();
            // The index holds each date and size, so the first frame already shows them.
            if observed.stale_frames != 0 || unknown_metadata {
                return Err(failure("An obsolete result painted or a row had no date and size"));
            }
            if !during_rebuild {
                return Err(failure(
                    "The rebuild finished before the names painted. Increase the fixture size",
                ));
            }
            latencies.push(elapsed.as_micros());
            println!(
                "trial={trial} first_paint_us={} rebuilding=true stale_frames=0 metadata=indexed",
                elapsed.as_micros()
            );
        }
        latencies.sort_unstable();
        println!(
            "typing_during_rebuild trials={} p50_us={} p95_us={} stale_frames=0",
            self.trials,
            latencies[self.trials.div_ceil(2) - 1],
            latencies[(self.trials * 95).div_ceil(100) - 1]
        );
        Ok(())
    }

    async fn compare_first_page_count(self: &Arc<Self>, ui: &Weak<SearchBar>) -> VelocityResult<()> {
        for trial in 0..=self.trials {
            for slot in 0..2 {
                let exact = (trial + slot) % 2 == 0;
                self.exact_first_page.store(exact, Ordering::Relaxed);
                let run = self.clone();
                on_ui(ui, move |ui| {
                    controls::enter_query(&ui, "budget-report");
                    *run.observation.lock().unwrap() = Observation {
                        started: Some(Instant::now()),
                        ..Observation::default()
                    };
                }).await?;
                wait_for("the broad page and its exact count to paint", || {
                    let observed = self.observation.lock().unwrap();
                    observed.first_frame.is_some() && observed.first_count.is_some()
                }).await?;
                let observed = std::mem::take(&mut *self.observation.lock().unwrap());
                if observed.stale_frames != 0 {
                    return Err(failure("A stale or incomplete broad page painted"));
                }
                if trial != 0 {
                    println!("count-comparison exact={exact} trial={trial} paint_us={} count_us={}",
                        observed.first_frame.unwrap().0.as_micros(),
                        observed.first_count.unwrap().as_micros());
                }
            }
        }
        // Supersede a broad edit with the only matching exact filename.
        self.exact_first_page.store(false, Ordering::Relaxed);
        on_ui(ui, |ui| {
            controls::enter_query(&ui, "budget-report");
        }).await?;
        timeout(Duration::from_secs(5), async {
            loop {
                if on_ui(ui, |ui| {
                    if ui.get_search_results().row_count() != 100 { return false; }
                    controls::enter_query(&ui, EXPECTED);
                    true
                }).await? { return Ok::<_, VelocityError>(()); }
                sleep(Duration::from_millis(2)).await;
            }
        }).await.map_err(|_| failure("The broad first page was not visible"))??;
        timeout(Duration::from_secs(5), async {
            loop {
                if on_ui(ui, |ui| ui.get_result_summary() == "1 result"
                    && ui.get_search_results().row_data(0).is_some_and(|row| row.name == EXPECTED)).await? {
                    sleep(Duration::from_millis(100)).await;
                    return on_ui(ui, |ui| ui.get_result_summary() == "1 result").await;
                }
                sleep(Duration::from_millis(10)).await;
            }
        }).await.map_err(|_| failure("A superseding query did not finish"))??
            .then_some(()).ok_or_else(|| failure("The broad count overwrote the superseding query"))?;
        println!("Superseding the broad page kept the new exact result and count");
        Ok(())
    }

    async fn benchmark_paint(
        self: Arc<Self>,
        ui: &Weak<SearchBar>,
        root: PathBuf,
    ) -> VelocityResult<()> {
        for mode in ["idle", "live"] {
            let mut values = Vec::with_capacity(self.trials);
            for trial in 1..=self.trials {
                on_ui(ui, |ui| {
                    ui.invoke_focus_search();
                    for _ in 0..PREFIX.len() + SUFFIX.len() {
                        key(&ui, Key::Backspace);
                    }
                    for ch in PREFIX.chars() {
                        key(&ui, ch);
                    }
                })
                .await?;
                let revision = self.native.status().revision;
                let workload = (mode == "live").then(|| {
                    let native = self.native.clone();
                    let file = root.join(format!(
                        "velocity-m11-{}-{trial:02}.tmp",
                        std::process::id()
                    ));
                    tokio::spawn(async move {
                        for _ in 0..4 {
                            let before_create = native.status().revision;
                            drop(fs::File::create_new(&file)?);
                            // Keep each fixture change present until the monitor publishes it.
                            let created = wait_for("the live create to publish", || {
                                native.status().revision != before_create
                            })
                            .await;
                            let before_delete = native.status().revision;
                            fs::remove_file(&file)?;
                            created?;
                            wait_for("the live deletion to publish", || {
                                native.status().revision != before_delete
                            })
                            .await?;
                        }
                        Ok::<_, VelocityError>(())
                    })
                });
                sleep(Duration::from_millis(35)).await;
                let run = self.clone();
                let generation = on_ui(ui, move |ui| {
                    let (last, prefix) = SUFFIX.as_bytes().split_last().unwrap();
                    for &ch in prefix {
                        key(&ui, char::from(ch));
                    }
                    run.observation.lock().unwrap().started = Some(Instant::now());
                    key(&ui, char::from(*last));
                    ui.get_search_generation()
                })
                .await?;
                wait_for("the benchmark page to paint", || {
                    self.observation.lock().unwrap().first_frame.is_some()
                })
                .await?;
                if let Some(workload) = workload {
                    if workload.is_finished() {
                        return Err(failure("The change burst ended before first paint"));
                    }
                    workload
                        .await
                        .map_err(|error| failure(&error.to_string()))??;
                    wait_for("the live create/delete results to publish", || {
                        self.native.status().revision != revision && !self.native.status().scanning
                    })
                    .await?;
                    wait_for("the desktop to paint the refreshed query", || {
                        self.observation
                            .lock()
                            .unwrap()
                            .painted_generation
                            .is_some_and(|painted| painted != generation)
                    })
                    .await?;
                } else {
                    sleep(Duration::from_millis(65)).await;
                }
                let observed = std::mem::take(&mut *self.observation.lock().unwrap());
                let (elapsed, _, metadata_unknown) = observed.first_frame.unwrap();
                if observed.stale_frames != 0 || !metadata_unknown {
                    return Err(failure(
                        "An obsolete result painted or metadata was loaded eagerly",
                    ));
                }
                values.push(elapsed.as_micros());
                println!(
                    "desktop mode={mode} trial={trial} first_paint_us={}",
                    elapsed.as_micros()
                );
            }
            let mut ordered = values.clone();
            ordered.sort_unstable();
            println!("desktop mode={mode} samples={} p50_us={} p95_us={} stale_frames=0 values_us={values:?}",
                values.len(), ordered[values.len().div_ceil(2) - 1], ordered[(values.len() * 95).div_ceil(100) - 1]);
        }
        Ok(())
    }
}

fn key(ui: &SearchBar, text: impl Into<slint::SharedString>) {
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.into() });
}

async fn on_ui<T: Send + 'static, C: ComponentHandle + 'static>(
    ui: &Weak<C>,
    action: impl FnOnce(C) -> T + Send + 'static,
) -> VelocityResult<T> {
    let (send, receive) = oneshot::channel();
    ui.upgrade_in_event_loop(move |ui| {
        let _ = send.send(action(ui));
    })
    .map_err(|err| failure(&err.to_string()))?;
    timeout(Duration::from_secs(5), receive)
        .await
        .map_err(|_| failure("The UI thread did not respond"))?
        .map_err(|err| failure(&err.to_string()))
}

async fn wait_for(what: &str, condition: impl Fn() -> bool) -> VelocityResult<()> {
    timeout(Duration::from_secs(20), async {
        while !condition() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .map_err(|_| failure(&format!("Timed out waiting for {what}")))
}

fn failure(message: &str) -> VelocityError {
    VelocityError::IndexProvider(message.into())
}
