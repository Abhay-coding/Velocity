use std::{
    cell::Cell,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use slint::{ComponentHandle, Model, ModelRc, VecModel};

use crate::{
    archives::unpack::Shape,
    file_jobs::{self, Conflict, Receipt, TransferControl},
    FileDesk, TransferRow, WorkspaceWindow,
};

use super::{
    clipboard,
    file_commands::arrive,
    for_each_detached,
    queue::{Finished, Job, Kind, Phase, Queue, Request},
    Browser,
};

thread_local! {
    static TICK: slint::Timer = slint::Timer::default();
}

#[derive(Default)]
pub(super) struct State {
    /// Short jobs such as a rename. Copies, moves and deletes use the queue.
    running: Mutex<Option<Arc<AtomicBool>>>,
    history: Mutex<History>,
    pub(super) queue: Arc<Queue>,
}

pub(super) enum Plan {
    Organize(file_jobs::OrganizePlan),
}

impl Plan {
    fn rows(&self) -> Vec<String> {
        match self {
            Self::Organize(plan) => plan.rows(),
        }
    }

    fn run(self, cancel: &AtomicBool) -> (Vec<Receipt>, String) {
        match self {
            Self::Organize(plan) => plan.run(cancel),
        }
    }
}

#[derive(Default)]
struct History {
    undo: Vec<Vec<Receipt>>,
    redo: Vec<Vec<Receipt>>,
}

impl History {
    fn record(&mut self, receipts: Vec<Receipt>) {
        self.redo.clear();
        self.undo.push(receipts);
        if self.undo.len() > 20 {
            self.undo.remove(0);
        }
    }
}

impl State {
    pub(super) fn job_running(&self) -> bool {
        self.running.lock().unwrap().is_some()
    }

    pub(super) fn record(&self, receipts: Vec<Receipt>) {
        self.history.lock().unwrap().record(receipts);
    }

    fn begin(&self, ui: &WorkspaceWindow) -> Option<Arc<AtomicBool>> {
        let mut running = self.running.lock().unwrap();
        if running.is_some() {
            ui.set_action_notice("A file operation is still running".into());
            return None;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        *running = Some(cancel.clone());
        ui.set_transfer_busy(true);
        ui.global::<FileDesk>().set_job_running(true);
        Some(cancel)
    }

    fn paint(&self, ui: &WorkspaceWindow) {
        let job = self.job_running();
        ui.set_transfer_busy(job || self.queue.working() > 0);
        ui.global::<FileDesk>().set_job_running(job);
        // The worker holds the history while it moves receipts. Never wait for disk on the UI thread.
        if let Ok(history) = self.history.try_lock() {
            ui.set_can_undo_transfer(!history.undo.is_empty());
            ui.set_can_redo_transfer(!history.redo.is_empty());
        }
    }

    fn finish(&self, ui: &slint::Weak<WorkspaceWindow>, message: String) {
        self.running.lock().unwrap().take();
        let _ = ui.upgrade_in_event_loop(move |ui| {
            ui.invoke_refresh_transfer_state();
            ui.invoke_transfer_done();
            ui.set_action_notice(message.into());
        });
    }
}

/// Recycles each item and returns the ones that left, with a message for the user.
pub(super) fn recycle_all(paths: Vec<PathBuf>, cancel: &AtomicBool) -> (Vec<PathBuf>, String) {
    let mut sent = Vec::new();
    let mut problems = Vec::new();
    file_jobs::recycle_many(&paths, &TransferControl::new(cancel), |path, result| match result {
        Ok(()) => sent.push(path.to_owned()),
        Err(error) => problems.push(format!("{} · {error:#}", path.display())),
    });
    if cancel.load(Ordering::Acquire) {
        problems.push("Canceled".into());
    }
    let mut result = format!("{} sent to the Windows Recycle Bin", sent.len());
    if !problems.is_empty() {
        result.push_str(&format!(" · {}", problems.join(" / ")));
    }
    (sent, result)
}

fn time_left(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds} s left"),
        60..3600 => format!("{} min left", seconds.div_ceil(60)),
        _ => format!("{} h {} min left", seconds / 3600, seconds % 3600 / 60),
    }
}

fn row(job: &Job) -> TransferRow {
    let paused = job.is_paused() && !job.phase.finished();
    let mut detail = match job.phase {
        _ if job.huge().is_some() => {
            let size = crate::format_bytes(job.huge().unwrap_or_default());
            format!("This archive unpacks to {size} or more, over 100 times its own size. Some archives are made to fill a drive.")
        }
        Phase::Waiting => "Waiting for its turn".to_owned(),
        Phase::Counting => "Counting files…".to_owned(),
        Phase::Asking => {
            let names = if job.conflicts == 1 { "1 name is" } else { &format!("{} names are", job.conflicts) };
            format!("{names} already in use there. Replace sends the existing files to the Recycle Bin and merges folders.")
        }
        Phase::Running => {
            let mut parts = if job.bytes > 0 {
                vec![format!("{} of {}", crate::format_bytes(job.copied()), crate::format_bytes(job.bytes))]
            } else {
                vec![format!("{} of {}", job.done + job.skipped, job.total)]
            };
            if !paused && job.speed > 1. {
                parts.push(format!("{}/s", crate::format_bytes(job.speed as u64)));
                parts.extend(job.seconds_left().map(time_left));
            }
            let current = job.progress.current.lock().unwrap();
            if !current.is_empty() {
                parts.push(current.clone());
            }
            parts.join(" · ")
        }
        _ => job.message.clone(),
    };
    if paused && job.huge().is_none() {
        detail = format!("Paused · {detail}");
    }
    const SHOWN: usize = 5;
    let mut problems: Vec<_> = job
        .problems
        .iter()
        .take(SHOWN)
        .map(|problem| {
            let name = problem.source.file_name().unwrap_or(problem.source.as_os_str());
            format!("{} · {}", name.to_string_lossy(), problem.reason)
        })
        .collect();
    if job.problems.len() > SHOWN {
        problems.push(format!("and {} more", job.problems.len() - SHOWN));
    }
    TransferRow {
        id: job.id,
        title: job.title.as_str().into(),
        detail: detail.into(),
        state: match job.phase {
            _ if job.huge().is_some() => 8,
            Phase::Asking => 4,
            Phase::Done => 5,
            Phase::Problems => 6,
            Phase::Canceled => 7,
            _ if paused => 3,
            Phase::Waiting => 0,
            Phase::Counting => 1,
            Phase::Running => 2,
        },
        portion: job.portion(),
        problems: problems.join("\n").into(),
        retry: job.can_retry(),
        reveal: job.folder.is_some(),
    }
}

/// Shows the queue in one window. Rows change in place, so a button keeps its press while numbers move.
fn paint_queue(ui: &WorkspaceWindow, state: &State) {
    let desk = ui.global::<FileDesk>();
    let (rows, summary, portion, active, asking) = state.queue.read(|jobs| {
        let rows: Vec<_> = jobs.iter().rev().map(row).collect();
        let busy: Vec<_> = jobs.iter().filter(|job| !job.phase.finished()).collect();
        let asking = busy.iter().filter(|job| job.asks()).count();
        let summary = match busy.as_slice() {
            [job] if asking == 0 => {
                let detail = row(job).detail;
                format!("{} · {detail}", job.title)
            }
            _ if busy.iter().any(|job| job.huge().is_some()) => "An archive needs your answer".into(),
            _ if asking > 0 => "Some names are already in use".into(),
            _ => format!("{} transfers", busy.len()),
        };
        let portion = busy.iter().map(|job| job.portion()).sum::<f32>() / busy.len().max(1) as f32;
        (rows, summary, portion, busy.len(), asking)
    });
    let shown = desk.get_transfers();
    if shown.row_count() == rows.len() && shown.iter().zip(&rows).all(|(old, new)| old.id == new.id) {
        for (index, new) in rows.into_iter().enumerate() {
            if shown.row_data(index).as_ref() != Some(&new) {
                shown.set_row_data(index, new);
            }
        }
    } else {
        desk.set_transfers(ModelRc::new(VecModel::from(rows)));
    }
    desk.set_transfer_summary(summary.into());
    desk.set_transfer_portion(portion);
    desk.set_transfers_active(active as i32);
    if asking as i32 > desk.get_transfers_asking() {
        desk.set_transfers_open(true);
    }
    desk.set_transfers_asking(asking as i32);
    state.paint(ui);
}

impl Browser {
    pub(crate) fn record_archive_extractions(&self) {
        let jobs = self.services.transfers.clone();
        crate::archives::record_extractions(move |receipt| {
            jobs.history.lock().unwrap().record(vec![receipt]);
        });
        let this = self.clone();
        crate::archives::unpack_with(move |archive, test| {
            let (Some(ui), Some(folder)) = (this.primary.upgrade(), archive.parent().map(PathBuf::from)) else { return };
            crate::show_window(ui.clone_strong());
            if this.active_folder().as_ref() != Some(&folder) || !ui.get_browsing() {
                this.open_tab(&ui, folder, ui.get_dark());
            }
            let kind = if test { Kind::Test } else { Kind::Extract(Shape::Smart) };
            this.unpack(&ui, vec![archive], kind);
            ui.global::<FileDesk>().set_transfers_open(true);
        });
    }

    /// Extracts archives beside themselves, or tests them.
    pub(super) fn unpack(&self, ui: &WorkspaceWindow, archives: Vec<PathBuf>, kind: Kind) {
        // Results of a search can lie in different folders. Then every archive keeps to its own.
        let mut places = archives.iter().map(|path| path.parent());
        let first = places.next().flatten().map(PathBuf::from);
        let folder = first.filter(|first| kind != Kind::Test && places.all(|place| place == Some(first.as_path())));
        self.enqueue(ui, Request { kind, paths: archives, folder, policy: None, verify: false, cut: None, hold: None });
    }

    pub(super) fn unpack_elsewhere(&self, ui: &WorkspaceWindow, archives: Vec<PathBuf>) {
        match crate::folder_setup::choose_titled(ui.window(), windows::core::w!("Choose where to extract")) {
            Ok(Some(folder)) => {
                let kind = Kind::Extract(Shape::Smart);
                let folder = Some(folder);
                self.enqueue(ui, Request { kind, paths: archives, folder, policy: None, verify: false, cut: None, hold: None });
            }
            Ok(None) => {}
            Err(error) => ui.set_action_notice(error.to_string().into()),
        }
    }

    /// Called after the event loop ends.
    pub(crate) fn stop_transfers(&self) {
        // Undone copies wait in hidden folders, which go away with the history.
        if let Ok(mut history) = self.services.transfers.history.try_lock() {
            history.undo.clear();
            history.redo.clear();
        }
        self.services.transfers.queue.shut_down();
    }

    pub(super) fn each_window(&self, mut update: impl FnMut(&WorkspaceWindow)) {
        if let Some(ui) = self.primary.upgrade() {
            update(&ui);
        }
        for_each_detached(update);
    }

    fn paint_transfers(&self) {
        let state = self.services.transfers.clone();
        self.each_window(|ui| paint_queue(ui, &state));
    }

    /// Repaints a few times a second while work is running, and stops by itself.
    fn watch_transfers(&self) {
        self.paint_transfers();
        let this = self.clone();
        TICK.with(|timer| {
            timer.start(slint::TimerMode::Repeated, Duration::from_millis(250), move || {
                let queue = &this.services.transfers.queue;
                queue.sample();
                this.paint_transfers();
                if queue.working() == 0 {
                    TICK.with(slint::Timer::stop);
                }
            });
        });
    }

    fn report(&self, ui: &WorkspaceWindow) -> Arc<dyn Fn(Finished) + Send + Sync> {
        let (weak, primary) = (ui.as_weak(), self.primary.clone());
        let (state, jobs) = (self.state.clone(), self.services.transfers.clone());
        Arc::new(move |end: Finished| {
            if !end.receipts.is_empty() {
                jobs.record(end.receipts);
            } else if !end.arrived.is_empty() {
                jobs.history.lock().unwrap().redo.clear();
            }
            if let Some(folder) = end.arrived.first().and_then(|path| path.parent()) {
                let folder = folder.to_owned();
                arrive(&state, &folder, end.arrived, false);
            }
            let (weak, primary, jobs) = (weak.clone(), primary.clone(), jobs.clone());
            let _ = slint::invoke_from_event_loop(move || {
                jobs.queue.settle(end.id);
                let origin = weak.upgrade();
                let mut show = |ui: &WorkspaceWindow| {
                    // Reloading would close a name that is being typed. That edit reloads when it ends.
                    if end.ended && ui.get_browsing() && !ui.get_renaming() {
                        ui.invoke_transfer_done();
                    }
                    paint_queue(ui, &jobs);
                };
                if let Some(ui) = primary.upgrade() {
                    show(&ui);
                }
                for_each_detached(&mut show);
                if let Some(ui) = origin {
                    ui.set_action_notice(end.message.into());
                    if !end.ended {
                        ui.global::<FileDesk>().set_transfers_open(true);
                    }
                }
            });
        })
    }

    pub(super) fn enqueue(&self, ui: &WorkspaceWindow, request: Request) {
        let report = self.report(ui);
        self.services.transfers.queue.add(request, &self.services.runtime, report);
        ui.set_action_notice("".into());
        self.watch_transfers();
    }

    fn transfer_action(&self, ui: &WorkspaceWindow, id: i32, action: i32) {
        let queue = self.services.transfers.queue.clone();
        match action {
            0 => queue.pause(id),
            1 => queue.cancel(id),
            2 => queue.retry(id),
            3 => queue.decide(id, Conflict::Skip),
            4 => queue.decide(id, Conflict::KeepBoth),
            5 => queue.decide(id, Conflict::Replace),
            6 => queue.clear_finished(),
            8 => queue.accept(id),
            7 => {
                if let Some(folder) = queue.folder(id) {
                    ui.global::<FileDesk>().set_transfers_open(false);
                    self.add_tab(ui, super::TabSnapshot::at(super::Location::folder(folder)));
                }
            }
            _ => {}
        }
        queue.pump(&self.services.runtime, &self.report(ui));
        self.watch_transfers();
    }

    fn wire_queue(&self, ui: &WorkspaceWindow) {
        let desk = ui.global::<FileDesk>();
        let (weak, this) = (ui.as_weak(), self.clone());
        desk.on_transfer_action(move |id, action| {
            if let Some(ui) = weak.upgrade() {
                this.transfer_action(&ui, id, action);
            }
        });
        let (weak, this) = (ui.as_weak(), self.clone());
        let warned: Cell<Option<Instant>> = Cell::default();
        desk.on_may_quit(move || {
            let asked = warned.replace(Some(Instant::now()));
            if this.services.transfers.queue.working() == 0
                || asked.is_some_and(|asked| asked.elapsed() < Duration::from_secs(30))
            {
                return true;
            }
            if let Some(ui) = weak.upgrade() {
                let empty = this.state.lock().unwrap().active().is_none();
                if empty {
                    if let Some(folder) = std::env::var_os("USERPROFILE").map(PathBuf::from) {
                        this.add_tab(&ui, super::TabSnapshot::at(super::Location::folder(folder)));
                    }
                }
                ui.invoke_begin_browsing();
                ui.global::<FileDesk>().set_transfers_open(true);
                ui.set_action_notice("Transfers are still running. Quit again to stop them".into());
            }
            false
        });
        paint_queue(ui, &self.services.transfers);
    }

    pub(super) fn wire_transfers(&self, ui: &WorkspaceWindow) {
        self.wire_queue(ui);
        let weak = ui.as_weak();
        let this = self.clone();
        ui.on_transfer_selection(move |move_files, keep_both| {
            let Some(ui) = weak.upgrade() else { return };
            this.transfer_selection(&ui, move_files, keep_both);
        });
        let weak = ui.as_weak();
        let state = self.services.transfers.clone();
        ui.on_cancel_transfer(move || {
            if let Some(cancel) = state.running.lock().unwrap().as_ref() {
                cancel.store(true, Ordering::Release);
                if let Some(ui) = weak.upgrade() {
                    ui.set_action_notice("Canceling after the current operation…".into());
                }
            }
        });
        let weak = ui.as_weak();
        let state = self.services.transfers.clone();
        ui.on_refresh_transfer_state(move || {
            if let Some(ui) = weak.upgrade() {
                state.paint(&ui);
            }
        });
        let weak = ui.as_weak();
        let this = self.clone();
        ui.on_reverse_transfer(move |redo| {
            if let Some(ui) = weak.upgrade() {
                this.reverse_transfer(&ui, redo);
            }
        });
        let weak = ui.as_weak();
        let this = self.clone();
        ui.on_transfer_done(move || {
            if let Some(ui) = weak.upgrade() {
                this.present(&ui, Some(0));
                if ui.get_split() {
                    this.present(&ui, Some(1));
                }
            }
        });
        let weak = ui.as_weak();
        let this = self.clone();
        ui.on_copy_files(move || {
            if let Some(ui) = weak.upgrade() {
                this.place_on_clipboard(&ui, false);
            }
        });
        let weak = ui.as_weak();
        let this = self.clone();
        ui.on_paste_files(move |keep_both| {
            let Some(ui) = weak.upgrade() else { return };
            this.paste(&ui, Some(policy(keep_both)));
        });
        let weak = ui.as_weak();
        let this = self.clone();
        ui.on_inspect_file(move |kind| {
            if let Some(ui) = weak.upgrade() {
                this.inspect_file(&ui, kind);
            }
        });
        let weak = ui.as_weak();
        let this = self.clone();
        ui.on_show_disk_usage(move || {
            let Some(ui) = weak.upgrade() else { return };
            if let Some(folder) = this.active_folder() {
                crate::disk_usage::open(folder, ui.get_dark());
            }
        });
        let weak = ui.as_weak();
        let this = self.clone();
        ui.on_create_archive(move |format| {
            if let Some(ui) = weak.upgrade() {
                this.create_archive(&ui, format);
            }
        });
        let weak = ui.as_weak();
        let this = self.clone();
        ui.on_append_zip(move |password| {
            let Some(ui) = weak.upgrade() else { return };
            let sources = this.selected_files();
            if sources.is_empty() {
                ui.set_action_notice("Select the files to add first".into());
                return;
            }
            match crate::folder_setup::choose_existing_file(
                ui.window(),
                windows::core::w!("Choose the ZIP archive to update"),
            ) {
                Ok(Some(archive)) => {
                    let password = password.to_string();
                    this.single_job(&ui, "Verifying ZIP changes…", move |cancel| {
                        let backup =
                            crate::archives::append_zip(&archive, &sources, &password, cancel)?;
                        Ok((
                            format!("ZIP updated · Original saved to {}", backup.display()),
                            None,
                        ))
                    });
                }
                Ok(None) => {}
                Err(error) => ui.set_action_notice(error.to_string().into()),
            }
        });
        let weak = ui.as_weak();
        let this = self.clone();
        ui.on_duplicate_selection(move || {
            let Some(ui) = weak.upgrade() else { return };
            if let Some(folder) = this.active_folder() {
                let conflict = Some(Conflict::KeepBoth);
                this.start_transfer(&ui, this.selected_files(), folder, Kind::Copy, conflict, None);
            }
        });
        let weak = ui.as_weak();
        let this = self.clone();
        ui.on_plan_organize(move |kind, value| {
            let Some(ui) = weak.upgrade() else { return };
            let value = value.to_string();
            let selection = {
                let state = this.state.lock().unwrap();
                state.active().and_then(|tab| {
                    let other = tab.split.then(|| tab.panes.get(1 - tab.active))??;
                    let folder = other.view().location.path()?.to_owned();
                    let pane = tab.active();
                    let root = pane.view().location.path()?;
                    let paths = pane
                        .entries
                        .iter()
                        .filter(|entry| {
                            !entry.shell && !entry.row.folder && entry.path.parent() == Some(root)
                        })
                        .map(|entry| entry.path.clone())
                        .collect();
                    Some((paths, folder))
                })
            };
            let Some((paths, folder)) = selection else {
                ui.set_action_notice(
                    "Open folders in both panes to review an organizer rule".into(),
                );
                return;
            };
            this.review(&ui, move || {
                file_jobs::OrganizePlan::prepare(paths, folder, kind, &value).map(Plan::Organize)
            });
        });
        let weak = ui.as_weak();
        let this = self.clone();
        ui.on_apply_rename(move |apply| {
            let Some(ui) = weak.upgrade() else { return };
            let jobs = this.services.transfers.clone();
            if !apply {
                this.review_plan.lock().unwrap().take();
                ui.set_rename_plan(ModelRc::default());
                return;
            }
            let Some(cancel) = jobs.begin(&ui) else {
                return;
            };
            let Some(plan) = this.review_plan.lock().unwrap().take() else {
                jobs.finish(&ui.as_weak(), "The review is no longer available".into());
                return;
            };
            ui.set_rename_plan(ModelRc::default());
            ui.set_action_notice("Applying reviewed changes…".into());
            let weak = ui.as_weak();
            this.services.runtime.spawn_blocking(move || {
                let (receipts, message) = plan.run(&cancel);
                if !receipts.is_empty() {
                    jobs.history.lock().unwrap().record(receipts);
                }
                jobs.finish(&weak, message);
            });
        });
        let weak = ui.as_weak();
        let this = self.clone();
        ui.on_recycle_selection(move || {
            let Some(ui) = weak.upgrade() else { return };
            let paths = this.selected_files();
            if paths.is_empty() {
                return;
            }
            let request = Request { kind: Kind::Recycle, paths, folder: None, policy: None, verify: false, cut: None, hold: None };
            this.enqueue(&ui, request);
        });
        let weak = ui.as_weak();
        let this = self.clone();
        ui.on_paste_text_file(move || {
            let Some(ui) = weak.upgrade() else { return };
            let Some(folder) = this.active_folder() else {
                return;
            };
            this.single_job(&ui, "Pasting text into a new file…", move |cancel| {
                let (path, receipt) = file_jobs::paste_text(&folder, cancel)?;
                Ok((format!("Created {}", path.display()), Some(receipt)))
            });
        });
    }

    fn review(
        &self,
        ui: &WorkspaceWindow,
        work: impl FnOnce() -> anyhow::Result<Plan> + Send + 'static,
    ) {
        let jobs = self.services.transfers.clone();
        let Some(cancel) = jobs.begin(ui) else {
            return;
        };
        let state = self.review_plan.clone();
        state.lock().unwrap().take();
        ui.set_rename_plan(ModelRc::default());
        ui.set_action_notice("Checking proposed changes…".into());
        let weak = ui.as_weak();
        self.services.runtime.spawn_blocking(move || {
            let message = match work() {
                Ok(plan) if !cancel.load(Ordering::Acquire) => {
                    let rows = plan.rows().into_iter().map(Into::into).collect::<Vec<_>>();
                    *state.lock().unwrap() = Some(plan);
                    let _ = weak.upgrade_in_event_loop(move |ui| {
                        ui.set_rename_plan(ModelRc::new(VecModel::from(rows)));
                    });
                    "Review the proposed changes before applying".into()
                }
                Ok(_) => "Canceled".into(),
                Err(error) => format!("{error:#}"),
            };
            jobs.finish(&weak, message);
        });
    }

    pub(crate) fn active_folder(&self) -> Option<PathBuf> {
        self.state.lock().unwrap().active().and_then(|tab| {
            tab.active()
                .view()
                .location
                .path()
                .map(std::path::Path::to_owned)
        })
    }

    pub(super) fn single_job(
        &self,
        ui: &WorkspaceWindow,
        message: &str,
        work: impl FnOnce(&AtomicBool) -> anyhow::Result<(String, Option<Receipt>)> + Send + 'static,
    ) {
        self.job(ui, message, |cancel| work(cancel).map(|(message, receipt)| (message, receipt.into_iter().collect())));
    }

    /// Runs one short job at a time. What it returns can be undone together.
    pub(super) fn job(
        &self,
        ui: &WorkspaceWindow,
        message: &str,
        work: impl FnOnce(&AtomicBool) -> anyhow::Result<(String, Vec<Receipt>)> + Send + 'static,
    ) {
        let jobs = self.services.transfers.clone();
        let Some(cancel) = jobs.begin(ui) else { return };
        ui.set_action_notice(message.into());
        let weak = ui.as_weak();
        self.services.runtime.spawn_blocking(move || {
            let message = match work(&cancel) {
                Ok((message, receipts)) => {
                    if !receipts.is_empty() {
                        jobs.record(receipts);
                    }
                    message
                }
                Err(error) => format!("{error:#}"),
            };
            jobs.finish(&weak, message);
        });
    }

    fn create_archive(&self, ui: &WorkspaceWindow, format: i32) {
        let paths = self.selected_files();
        if paths.is_empty() {
            ui.set_action_notice("Select files to archive".into());
            return;
        }
        let folder = self.state.lock().unwrap().active().and_then(|tab| {
            tab.active()
                .view()
                .location
                .path()
                .map(std::path::Path::to_owned)
        });
        let Some(folder) = folder else {
            ui.set_action_notice("Open a folder to create an archive".into());
            return;
        };
        let jobs = self.services.transfers.clone();
        let Some(cancel) = jobs.begin(ui) else { return };
        ui.set_action_notice("Creating and verifying the archive…".into());
        let weak = ui.as_weak();
        self.services.runtime.spawn_blocking(move || {
            let message = crate::archives::create_archive(&paths, &folder, format, &cancel)
                .map_or_else(
                    |error| format!("Archive creation failed · {error:#}"),
                    |path| format!("Created {}", path.display()),
                );
            jobs.finish(&weak, message);
        });
    }

    pub(super) fn selected_files(&self) -> Vec<PathBuf> {
        let state = self.state.lock().unwrap();
        let Some(tab) = state.active() else {
            return Vec::new();
        };
        tab.active().chosen()
    }

    fn inspect_file(&self, ui: &WorkspaceWindow, kind: i32) {
        match self.selected_files().into_iter().next() {
            Some(path) => self.inspect_path(ui, path, kind),
            None => ui.set_action_notice("Select an item first".into()),
        }
    }

    pub(super) fn inspect_path(&self, ui: &WorkspaceWindow, path: PathBuf, kind: i32) {
        let jobs = self.services.transfers.clone();
        let Some(cancel) = jobs.begin(ui) else { return };
        ui.set_action_notice("Reading file information…".into());
        let weak = ui.as_weak();
        self.services.runtime.spawn_blocking(move || {
            let result = file_jobs::inspect(&path, kind, &cancel);
            let message = result.unwrap_or_else(|error| format!("{error:#}"));
            jobs.finish(&weak, message);
        });
    }

    fn transfer_selection(&self, ui: &WorkspaceWindow, move_files: bool, keep_both: bool) {
        let selection = {
            let state = self.state.lock().unwrap();
            state.active().and_then(|tab| {
                let dest = tab.split.then(|| tab.panes.get(1 - tab.active))??;
                let folder = dest.view().location.path()?.to_owned();
                Some((tab.active().chosen(), folder))
            })
        };
        let Some((paths, folder)) = selection else {
            ui.set_action_notice("Open a destination folder in the other pane".into());
            return;
        };
        let kind = if move_files { Kind::Move } else { Kind::Copy };
        self.start_transfer(ui, paths, folder, kind, Some(policy(keep_both)), None);
    }

    /// `policy` is what to do about taken names. None asks once, before anything changes.
    pub(super) fn paste(&self, ui: &WorkspaceWindow, policy: Option<Conflict>) {
        let Some(folder) = self.active_folder() else {
            ui.set_action_notice("Open a folder to paste files".into());
            return;
        };
        match clipboard::get() {
            Ok(Some((paths, cut))) => {
                let kind = if cut.is_some() { Kind::Move } else { Kind::Copy };
                self.start_transfer(ui, paths, folder, kind, policy, cut);
            }
            Ok(None) => ui.set_action_notice("The clipboard contains no files".into()),
            Err(_) => ui.set_action_notice("Another app is using the clipboard. Try to paste again".into()),
        }
    }

    pub(super) fn start_transfer(
        &self,
        ui: &WorkspaceWindow,
        paths: Vec<PathBuf>,
        folder: PathBuf,
        kind: Kind,
        policy: Option<Conflict>,
        cut: Option<u32>,
    ) {
        if paths.is_empty() {
            ui.set_action_notice("Select files or folders to transfer".into());
            return;
        }
        let verify = ui.get_verify_copy();
        self.enqueue(ui, Request { kind, paths, folder: Some(folder), policy, verify, cut, hold: None });
    }

    fn reverse_transfer(&self, ui: &WorkspaceWindow, redo: bool) {
        let jobs = self.services.transfers.clone();
        let Some(cancel) = jobs.begin(ui) else {
            return;
        };
        let weak = ui.as_weak();
        self.services.runtime.spawn_blocking(move || {
            let mut history = jobs.history.lock().unwrap();
            let entries = if redo {
                &mut history.redo
            } else {
                &mut history.undo
            };
            let mut changed = Vec::new();
            let mut unchanged = Vec::new();
            let mut errors = Vec::new();
            let mut parking = Default::default();
            if let Some(mut operation) = entries.pop() {
                while let Some(mut receipt) = operation.pop() {
                    if cancel.load(Ordering::Acquire) {
                        unchanged.push(receipt);
                    } else if let Err(error) = receipt.toggle_with(&mut parking) {
                        errors.push(format!("{error:#}"));
                        unchanged.push(receipt);
                    } else {
                        changed.push(receipt);
                    }
                }
            }
            if !unchanged.is_empty() {
                unchanged.reverse();
                entries.push(unchanged);
            }
            let mut message = format!(
                "{} {}",
                changed.len(),
                if redo { "redone" } else { "undone" }
            );
            if !errors.is_empty() {
                message.push_str(&format!(" · {}", errors.join(" / ")));
            }
            if !changed.is_empty() {
                if redo {
                    history.undo.push(changed);
                } else {
                    history.redo.push(changed);
                }
            }
            drop(history);
            jobs.finish(&weak, message);
        });
    }
}

fn policy(keep_both: bool) -> Conflict {
    if keep_both { Conflict::KeepBoth } else { Conflict::Skip }
}
