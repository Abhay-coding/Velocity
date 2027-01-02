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
    archives::{unpack::Shape, Secret},
    file_jobs::{self, Conflict, Receipt, TransferControl},
    words::say,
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
        Self::push(&mut self.undo, receipts);
    }

    fn push(stack: &mut Vec<Vec<Receipt>>, receipts: Vec<Receipt>) {
        if receipts.is_empty() {
            return;
        }
        stack.push(receipts);
        if stack.len() > 20 {
            stack.remove(0);
        }
    }
}

pub(super) fn undo_notice(completed: usize, undoable: usize, recycled: bool) -> Option<String> {
    if undoable >= completed {
        return None;
    }
    let mut note = if undoable == 0 {
        say("Undo unavailable for this operation", &[])
    } else {
        say("{} of {} can be undone", &[&undoable, &completed])
    };
    if recycled {
        note.push_str(&format!(". {}", say("Check the Windows Recycle Bin for the remaining items", &[])));
    }
    Some(note)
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
            let desk = ui.global::<crate::UndoDesk>();
            if desk.get_open() {
                let rows = |stack: &[Vec<Receipt>]| -> ModelRc<crate::UndoStep> {
                    let rows = stack.iter().rev().filter_map(|step| {
                        let (kind, name, detail) = step.first()?.history_step();
                        Some(crate::UndoStep { kind, name: name.into(), detail: detail.into(), more: step.len() as i32 - 1 })
                    }).collect::<Vec<_>>();
                    ModelRc::new(VecModel::from(rows))
                };
                desk.set_undo(rows(&history.undo));
                desk.set_redo(rows(&history.redo));
            }
        }
        ui.global::<crate::UndoDesk>().set_busy(ui.get_transfer_busy());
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
pub(super) fn recycle_all(paths: Vec<PathBuf>, reviewed: Option<&file_jobs::Reviewed>, cancel: &AtomicBool) -> (Vec<PathBuf>, String, Vec<Receipt>) {
    let mut sent = Vec::new();
    let mut problems = Vec::new();
    let receipts = file_jobs::recycle_checked(&paths, reviewed, &TransferControl::new(cancel), |path, result| match result {
        Ok(()) => sent.push(path.to_owned()),
        Err(error) => problems.push(format!("{} · {}", path.display(), file_jobs::recycle_problem(&error).0)),
    });
    if cancel.load(Ordering::Acquire) {
        problems.push(say("Canceled", &[]));
    }
    let mut result = say("{} sent to the Windows Recycle Bin", &[&sent.len()]);
    if let Some(note) = undo_notice(sent.len(), receipts.len(), true) {
        result.push_str(&format!(" · {note}"));
    }
    if !problems.is_empty() {
        result.push_str(&format!(" · {}", problems.join(" / ")));
    }
    (sent, result, receipts)
}

fn time_left(seconds: u64) -> String {
    match seconds {
        0..60 => say("{} s left", &[&seconds]),
        60..3600 => say("{} min left", &[&seconds.div_ceil(60)]),
        _ => say("{} h {} min left", &[&(seconds / 3600), &(seconds % 3600 / 60)]),
    }
}

pub(super) fn row(job: &Job) -> TransferRow {
    let paused = job.is_paused() && !job.phase.finished();
    let mut detail = match job.phase {
        _ if job.huge().is_some() => {
            let size = crate::format_bytes(job.huge().unwrap_or_default());
            say("This archive unpacks to {} or more, over 100 times its own size. Some archives are made to fill a drive.", &[&size])
        }
        _ if job.locked().is_some() => match job.locked().unwrap_or_default() {
            (archive, false) => say("{} needs a password", &[&archive]),
            (archive, true) => say("That password is not right for {}. Try again", &[&archive]),
        },
        Phase::Waiting => say("Waiting for its turn", &[]),
        Phase::Counting => say("Counting files…", &[]),
        Phase::Asking => {
            if job.conflicts == 1 {
                say("1 name is already in use there. Replace sends the existing files to the Recycle Bin and merges folders.", &[])
            } else {
                say("{} names are already in use there. Replace sends the existing files to the Recycle Bin and merges folders.", &[&job.conflicts])
            }
        }
        Phase::Running => {
            let mut parts = if job.bytes > 0 {
                vec![say("{} of {}", &[&crate::format_bytes(job.copied()), &crate::format_bytes(job.bytes)])]
            } else {
                vec![say("{} of {}", &[&(job.done + job.skipped), &job.total])]
            };
            if !paused && job.speed > 1. {
                parts.push(format!("{}/s", crate::format_bytes(job.speed as u64)));
                parts.extend(job.seconds_left().map(time_left));
            }
            if job.kind.packs() && job.bytes > 0 && job.copied() >= job.bytes {
                parts[0] = say("Checking the archive", &[]);
            }
            let current = job.progress.current.lock().unwrap();
            if !current.is_empty() {
                parts.push(current.clone());
            }
            parts.join(" · ")
        }
        _ => job.message.clone(),
    };
    if paused && !job.asks() {
        detail = say("Paused · {}", &[&detail]);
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
        problems.push(say("and {} more", &[&(job.problems.len() - SHOWN)]));
    }
    // One line each: the name, the incoming item, the existing one, and which of the two is newer.
    let review: Vec<_> = if job.phase == Phase::Asking { job.conflict_details.lines().collect() } else { Vec::new() };
    let said = |line: usize| slint::SharedString::from(review.get(line).copied().unwrap_or_default());
    TransferRow {
        id: job.id,
        title: job.title.as_str().into(),
        detail: detail.into(),
        state: match job.phase {
            _ if job.huge().is_some() => 8,
            _ if job.locked().is_some() => 9,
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
        conflict_step: job.conflict_step,
        conflict_kind: job.pending_conflicts.front().map_or(-1, |conflict| conflict.shape),
        conflict_remaining: job.pending_conflicts.len() as i32,
        conflict_name: said(0),
        conflict_incoming: said(1),
        conflict_existing: said(2),
        conflict_newer: match said(3).as_str() { "source" => 1, "existing" => 2, _ => 0 },
                retry: job.can_retry(),
        reveal: job.folder.is_some(),
        originals: job.has_originals(),
        warned: job.locked().is_some_and(|(_, wrong)| wrong),
    }
}

fn paint_queue(ui: &WorkspaceWindow, state: &State) {
    let desk = ui.global::<FileDesk>();
    let asked = desk.get_transfers_asking();
    paint_jobs(&desk, &state.queue, |_| true);
    if desk.get_transfers_asking() > asked {
        desk.set_transfers_open(true);
    }
    state.paint(ui);
}

/// Shows some jobs in one window. Rows change in place, so a button keeps its press while numbers move.
pub(super) fn paint_jobs(desk: &FileDesk<'_>, queue: &Queue, shown: impl Fn(i32) -> bool) {
    let (rows, summary, portion, active, asking) = queue.read(|jobs| {
        let jobs: Vec<_> = jobs.iter().filter(|job| shown(job.id)).collect();
        let rows: Vec<_> = jobs.iter().rev().map(|job| row(job)).collect();
        let busy: Vec<_> = jobs.iter().filter(|job| !job.phase.finished()).collect();
        let asking = busy.iter().filter(|job| job.asks()).count();
        let summary = match busy.as_slice() {
            [job] if asking == 0 => {
                let detail = row(job).detail;
                format!("{} · {detail}", job.title)
            }
            _ if busy.iter().any(|job| job.huge().is_some()) => "An archive needs your answer".into(),
            _ if busy.iter().any(|job| job.locked().is_some()) => "An archive needs its password".into(),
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
    desk.set_transfers_asking(asking as i32);
}

/// The buttons that only concern the queue. False for the others.
pub(super) fn act(queue: &Queue, id: i32, action: i32) -> bool {
    match action {
        0 => queue.pause(id),
        1 => queue.cancel(id),
        2 => queue.retry(id),
        3 => queue.decide(id, Conflict::Skip),
        4 => queue.decide(id, Conflict::KeepBoth),
        5 => queue.decide(id, Conflict::Replace),
        6 => queue.clear_finished(),
        8 => queue.accept(id),
        _ => return false,
    }
    true
}

/// Archives of a search can lie in different folders. Then every archive keeps to its own.
pub(super) fn unpacking(archives: Vec<PathBuf>, kind: Kind, secret: Secret) -> Request {
    let mut places = archives.iter().map(|path| path.parent());
    let first = places.next().flatten().map(PathBuf::from);
    let folder = first.filter(|first| kind != Kind::Test && places.all(|place| place == Some(first.as_path())));
    Request { secret, ..Request::new(kind, archives, folder) }
}

impl Browser {
    pub(super) fn show_undo_history(&self, ui: &WorkspaceWindow) {
        ui.global::<crate::UndoDesk>().set_open(true);
        self.services.transfers.paint(ui);
    }
    /// Extracts archives beside themselves, or tests them.
    pub(super) fn unpack(&self, ui: &WorkspaceWindow, archives: Vec<PathBuf>, kind: Kind, secret: Secret) {
        self.enqueue(ui, unpacking(archives, kind, secret));
    }

    pub(super) fn unpack_elsewhere(&self, ui: &WorkspaceWindow, archives: Vec<PathBuf>) {
        let browser = self.clone();
        crate::folder_setup::pick(ui, "Choose where to extract", true, move |ui, result| match result {
            Ok(Some(folder)) => {
                let kind = Kind::Extract(Shape::Smart);
                browser.enqueue(ui, Request::new(kind, archives, Some(folder)));
            }
            Ok(None) => {}
            Err(error) => ui.set_action_notice(error.into()),
        });
    }

    /// Called after the event loop ends.
    pub(crate) fn stop_transfers(&self) {
        // Undone copies wait in hidden folders, which go away with the history.
        if let Ok(mut history) = self.services.transfers.history.try_lock() {
            history.undo.clear();
            history.redo.clear();
        }
        self.services.transfers.queue.shut_down();
        super::archive::forget_copies();
        super::handed::close();
        crate::phones::close();
        // Previewed files and passwords go too.
        crate::archives::tree::keep_only(&Default::default());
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
    pub(super) fn watch_transfers(&self) {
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

    pub(super) fn report(&self, ui: &WorkspaceWindow) -> Arc<dyn Fn(Finished) + Send + Sync> {
        let (weak, primary) = (ui.as_weak(), self.primary.clone());
        let (state, jobs) = (self.state.clone(), self.services.transfers.clone());
        Arc::new(move |end: Finished| {
            if !end.receipts.is_empty() || !end.arrived.is_empty() || end.recycled > 0 {
                jobs.record(end.receipts);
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
            _ if act(&queue, id, action) => {}
            9 => {
                if let Some(request) = queue.originals(id) {
                    self.enqueue(ui, request);
                }
            }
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
        let (weak, this) = (ui.as_weak(), self.clone());
        ui.global::<crate::UndoDesk>().on_show(move || {
            if let Some(ui) = weak.upgrade() {
                this.show_undo_history(&ui);
            }
        });
        let desk = ui.global::<FileDesk>();
        let (weak, this) = (ui.as_weak(), self.clone());
        desk.on_transfer_action(move |id, action| {
            if let Some(ui) = weak.upgrade() {
                this.transfer_action(&ui, id, action);
            }
        });
        let (weak, this) = (ui.as_weak(), self.clone());
        desk.on_conflict_answer(move |id, step, action, name, all| {
            let Some(ui) = weak.upgrade() else { return "".into() };
            let queue = &this.services.transfers.queue;
            match queue.decide_item(id, step, action, &name, all) {
                Ok(()) => {
                    queue.pump(&this.services.runtime, &this.report(&ui));
                    this.watch_transfers();
                    "".into()
                }
                Err(error) => error.into(),
            }
        });
        let this = self.clone();
        desk.on_transfer_unlock(move |id, password| {
            this.services.transfers.queue.unlock(id, Secret::new(&password));
            this.watch_transfers();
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
                    let other = (tab.visible() == 2).then(|| tab.panes.get(1 - tab.active))??;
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
            let request = Request::new(Kind::Recycle, paths, None);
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

    pub(super) fn selected_files(&self) -> Vec<PathBuf> {
        let state = self.state.lock().unwrap();
        let Some(tab) = state.active() else {
            return Vec::new();
        };
        tab.active().chosen()
    }

    fn inspect_file(&self, ui: &WorkspaceWindow, kind: i32) {
        if kind == 0 {
            return self.show_properties(ui);
        }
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
        if ui.get_pane_count() > 2 {
            let paths = self.selected_files();
            if paths.is_empty() { return; }
            let browser = self.clone();
            crate::folder_setup::pick(ui, "Choose a transfer destination", true, move |ui, result| match result {
                Ok(Some(folder)) => {
                    let kind = if move_files { Kind::Move } else { Kind::Copy };
                    browser.start_transfer(ui, paths, folder, kind, None, None);
                }
                Ok(None) => {}
                Err(error) => ui.set_action_notice(error.into()),
            });
            return;
        }
        let selection = {
            let state = self.state.lock().unwrap();
            state.active().and_then(|tab| {
                let dest = (tab.visible() == 2).then(|| tab.panes.get(1 - tab.active))??;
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
        self.enqueue(ui, Request { policy, verify, cut, ..Request::new(kind, paths, Some(folder)) });
    }

    fn reverse_transfer(&self, ui: &WorkspaceWindow, redo: bool) {
        let jobs = self.services.transfers.clone();
        let Some(cancel) = jobs.begin(ui) else {
            return;
        };
        let (weak, state) = (ui.as_weak(), self.state.clone());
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
            let mut operation = entries.pop().unwrap_or_default();
            let deleted = !operation.is_empty() && operation.iter().all(Receipt::is_deletion);
            let completed;
            if redo && deleted {
                (changed, unchanged, errors, completed) = Receipt::delete_again(operation, &cancel);
            } else {
                while let Some(mut receipt) = operation.pop() {
                    if cancel.load(Ordering::Acquire) {
                        unchanged.push(receipt);
                    } else if let Err(error) = receipt.toggle_with(&mut parking) {
                        errors.push(format!("{error:#}"));
                        // What left the Recycle Bin would only stand in the way of older steps.
                        if !receipt.is_hopeless() {
                            unchanged.push(receipt);
                        }
                    } else {
                        changed.push(receipt);
                    }
                }
                completed = changed.len();
                unchanged.reverse();
            }
            let remaining = unchanged.len();
            History::push(entries, unchanged);
            let done = match (deleted, redo) {
                (true, false) => "restored from the Recycle Bin",
                (true, true) => "sent to the Windows Recycle Bin again",
                (false, false) => "undone",
                (false, true) => "redone",
            };
            let mut message = format!("{completed} {done}");
            if redo && deleted {
                if let Some(note) = undo_notice(completed, changed.len(), true) {
                    message.push_str(&format!(" · {note}"));
                }
            }
            if remaining > 0 && cancel.load(Ordering::Acquire) {
                message.push_str(&format!(" · Canceled · {remaining} remaining"));
            }
            // Everything that is back in the open folder is selected there.
            let back: Vec<_> = changed.iter().filter_map(Receipt::restored).map(PathBuf::from).collect();
            if let Some(folder) = back.first().and_then(|path| path.parent()).map(PathBuf::from) {
                let here = back.into_iter().filter(|path| path.parent() == Some(folder.as_path())).collect();
                arrive(&state, &folder, here, false);
            }
            if !errors.is_empty() {
                errors.dedup();
                let more = errors.len().saturating_sub(3);
                errors.truncate(3);
                message.push_str(&format!(" · {}", errors.join(" / ")));
                if more > 0 {
                    message.push_str(&format!(" and {more} more"));
                }
            }
            History::push(if redo { &mut history.undo } else { &mut history.redo }, changed);
            drop(history);
            jobs.finish(&weak, message);
        });
    }
}

#[test]
fn history_limits_both_stacks_and_invalidates_redo_without_empty_steps() {
    let root = tempfile::tempdir().unwrap();
    let mut history = History::default();
    for _ in 0..25 {
        let (_, receipt) = file_jobs::new_text_file(root.path()).unwrap();
        history.record(vec![receipt]);
    }
    assert_eq!(history.undo.len(), 20);
    for _ in 0..25 {
        let (_, receipt) = file_jobs::new_text_file(root.path()).unwrap();
        History::push(&mut history.redo, vec![receipt]);
    }
    assert_eq!(history.redo.len(), 20);
    history.undo.pop();
    history.record(vec![]);
    assert!(history.redo.is_empty());
    assert_eq!(history.undo.len(), 19);
}

#[test]
fn every_incomplete_delete_explains_recovery() {
    assert!(undo_notice(0, 0, true).is_none());
    assert!(undo_notice(2, 2, true).is_none());
    assert!(undo_notice(3, 0, true).unwrap().contains("Recycle Bin"));
    assert!(undo_notice(3, 2, true).unwrap().contains("2 of 3"));
    assert!(undo_notice(1, 0, false).unwrap().contains("unavailable"));
}

fn policy(keep_both: bool) -> Conflict {
    if keep_both { Conflict::KeepBoth } else { Conflict::Skip }
}
