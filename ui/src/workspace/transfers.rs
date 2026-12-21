use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};

use slint::{ComponentHandle, ModelRc, VecModel};

use crate::{
    file_jobs::{self, Conflict, Receipt, Transfer, TransferControl},
    WorkspaceWindow,
};

use super::Browser;

#[derive(Default)]
pub(super) struct State {
    running: Mutex<Option<Arc<AtomicBool>>>,
    paused: AtomicBool,
    history: Mutex<History>,
}

pub(super) enum Plan {
    Rename(file_jobs::RenamePlan),
    Organize(file_jobs::OrganizePlan),
}

impl Plan {
    fn rows(&self) -> Vec<String> {
        match self {
            Self::Rename(plan) => plan.rows(),
            Self::Organize(plan) => plan.rows(),
        }
    }

    fn run(self, cancel: &AtomicBool) -> (Vec<Receipt>, String) {
        match self {
            Self::Rename(plan) => plan.run(cancel),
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
    pub(super) fn unpause(&self) {
        self.paused.store(false, Ordering::Release);
    }

    fn begin(&self, ui: &WorkspaceWindow) -> Option<Arc<AtomicBool>> {
        let mut running = self.running.lock().unwrap();
        if running.is_some() {
            ui.set_action_notice("A file operation is still running".into());
            return None;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.paused.store(false, Ordering::Release);
        ui.set_transfer_paused(false);
        *running = Some(cancel.clone());
        ui.set_transfer_busy(true);
        ui.set_transfer_panel(true);
        Some(cancel)
    }

    fn paint(&self, ui: &WorkspaceWindow) {
        ui.set_transfer_busy(self.running.lock().unwrap().is_some());
        ui.set_transfer_paused(self.paused.load(Ordering::Acquire));
        // The worker holds the history while it moves receipts. Never wait for disk on the UI thread.
        if let Ok(history) = self.history.try_lock() {
            ui.set_can_undo_transfer(!history.undo.is_empty());
            ui.set_can_redo_transfer(!history.redo.is_empty());
        }
    }

    fn finish(&self, ui: &slint::Weak<WorkspaceWindow>, message: String) {
        self.paused.store(false, Ordering::Release);
        self.running.lock().unwrap().take();
        let _ = ui.upgrade_in_event_loop(move |ui| {
            ui.set_can_pause_transfer(false);
            ui.invoke_refresh_transfer_state();
            ui.invoke_transfer_done();
            ui.set_action_notice(message.into());
        });
    }
}

impl Browser {
    pub(crate) fn record_archive_extractions(&self) {
        let jobs = self.services.transfers.clone();
        crate::archives::record_extractions(move |receipt| {
            jobs.history.lock().unwrap().record(vec![receipt]);
        });
    }

    pub(super) fn wire_transfers(&self, ui: &WorkspaceWindow) {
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
        ui.on_pause_transfer(move || {
            if let Some(ui) = weak.upgrade() {
                let paused = !state.paused.fetch_xor(true, Ordering::AcqRel);
                ui.set_transfer_paused(paused);
                if paused {
                    ui.set_action_notice("Transfer paused".into());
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
                let paths = this.selected_files();
                if paths.is_empty() {
                    ui.set_action_notice("Select files first".into());
                    return;
                }
                let weak = ui.as_weak();
                this.services.runtime.spawn_blocking(move || {
                    let message = arboard::Clipboard::new()
                        .and_then(|mut clipboard| clipboard.set().file_list(&paths))
                        .map_or_else(
                            |error| error.to_string(),
                            |_| format!("{} items copied to the clipboard", paths.len()),
                        );
                    let _ =
                        weak.upgrade_in_event_loop(move |ui| ui.set_action_notice(message.into()));
                });
            }
        });
        let weak = ui.as_weak();
        let this = self.clone();
        ui.on_paste_files(move |keep_both| {
            let Some(ui) = weak.upgrade() else { return };
            let folder = this.state.lock().unwrap().active().and_then(|tab| {
                tab.active()
                    .view()
                    .location
                    .path()
                    .map(std::path::Path::to_owned)
            });
            let Some(folder) = folder else {
                ui.set_action_notice("Open a folder to paste files".into());
                return;
            };
            match arboard::Clipboard::new().and_then(|mut clipboard| clipboard.get().file_list()) {
                Ok(paths) => this.start_transfer(
                    &ui,
                    paths,
                    folder,
                    Transfer::Copy,
                    if keep_both {
                        Conflict::KeepBoth
                    } else {
                        Conflict::Skip
                    },
                ),
                Err(_) => ui.set_action_notice("The clipboard contains no files".into()),
            }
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
                this.start_transfer(
                    &ui,
                    this.selected_files(),
                    folder,
                    Transfer::Copy,
                    Conflict::KeepBoth,
                );
            }
        });
        let weak = ui.as_weak();
        let this = self.clone();
        ui.on_rename_selection(move |name| {
            let Some(ui) = weak.upgrade() else { return };
            let paths = this.selected_files();
            let [path] = paths.as_slice() else {
                ui.set_action_notice("Select one item to rename".into());
                return;
            };
            let (name, path) = (name.to_string(), path.clone());
            this.single_job(&ui, "Renaming item…", move |cancel| {
                let (target, receipt) = file_jobs::rename_one(&path, &name, cancel)?;
                Ok((format!("Renamed to {}", target.display()), receipt))
            });
        });
        let weak = ui.as_weak();
        let this = self.clone();
        ui.on_plan_rename(move |template| {
            let Some(ui) = weak.upgrade() else { return };
            let paths = this.selected_files();
            let template = template.to_string();
            this.review(&ui, move || {
                file_jobs::RenamePlan::prepare(paths, &template).map(Plan::Rename)
            });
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
            this.single_job(&ui, "Sending files to the Recycle Bin…", move |cancel| {
                let mut sent = 0;
                let mut problems = Vec::new();
                for path in paths {
                    if cancel.load(Ordering::Acquire) {
                        problems.push("Canceled".into());
                        break;
                    }
                    match file_jobs::recycle(&path, cancel) {
                        Ok(()) => sent += 1,
                        Err(error) => problems.push(format!("{} · {error:#}", path.display())),
                    }
                }
                let mut result = format!("{sent} sent to the Windows Recycle Bin");
                if !problems.is_empty() {
                    result.push_str(&format!(" · {}", problems.join(" / ")));
                }
                Ok((result, None))
            });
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

    fn active_folder(&self) -> Option<PathBuf> {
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
        let jobs = self.services.transfers.clone();
        let Some(cancel) = jobs.begin(ui) else { return };
        ui.set_action_notice(message.into());
        let weak = ui.as_weak();
        self.services.runtime.spawn_blocking(move || {
            let message = match work(&cancel) {
                Ok((message, receipt)) => {
                    if let Some(receipt) = receipt {
                        let mut history = jobs.history.lock().unwrap();
                        history.redo.clear();
                        history.undo.push(vec![receipt]);
                        if history.undo.len() > 20 {
                            history.undo.remove(0);
                        }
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
        let pane = tab.active();
        pane.view().marks.paths(
            |path| {
                pane.entries
                    .iter()
                    .any(|row| !row.shell && row.path == path)
            },
            pane.selected()
                .and_then(|index| pane.entries.get(index))
                .filter(|row| !row.shell)
                .map(|row| row.path.as_path()),
        )
    }

    fn inspect_file(&self, ui: &WorkspaceWindow, kind: i32) {
        let Some(path) = self.selected_files().into_iter().next() else {
            ui.set_action_notice("Select an item first".into());
            return;
        };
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
                let pane = tab.active();
                let files = pane.view().marks.paths(
                    |path| {
                        pane.entries
                            .iter()
                            .any(|row| !row.shell && row.path == path)
                    },
                    pane.selected()
                        .and_then(|index| pane.entries.get(index))
                        .filter(|row| !row.shell)
                        .map(|row| row.path.as_path()),
                );
                Some((files, folder))
            })
        };
        let Some((paths, folder)) = selection else {
            ui.set_action_notice("Open a destination folder in the other pane".into());
            return;
        };
        let action = if move_files {
            Transfer::Move
        } else {
            Transfer::Copy
        };
        let conflict = if keep_both {
            Conflict::KeepBoth
        } else {
            Conflict::Skip
        };
        self.start_transfer(ui, paths, folder, action, conflict);
    }

    fn start_transfer(
        &self,
        ui: &WorkspaceWindow,
        paths: Vec<PathBuf>,
        folder: PathBuf,
        action: Transfer,
        conflict: Conflict,
    ) {
        if paths.is_empty() {
            ui.set_action_notice("Select files or folders to transfer".into());
            return;
        }
        let jobs = self.services.transfers.clone();
        let Some(cancel) = jobs.begin(ui) else { return };
        let weak = ui.as_weak();
        let verify = ui.get_verify_copy();
        ui.set_can_pause_transfer(true);
        self.services.runtime.spawn_blocking(move || {
            let control = TransferControl {
                cancel: &cancel,
                pause: Some(&jobs.paused),
                verify,
                expected: None,
            };
            let mut receipts = Vec::new();
            let mut complete = 0;
            let mut skipped = 0;
            let mut failures = Vec::new();
            let total = paths.len();
            for (index, path) in paths.into_iter().enumerate() {
                if cancel.load(Ordering::Acquire) {
                    break;
                }
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                let progress = format!(
                    "{} {}/{} · {}",
                    if action == Transfer::Copy {
                        "Copying"
                    } else {
                        "Moving"
                    },
                    index + 1,
                    total,
                    name
                );
                let _ = weak.upgrade_in_event_loop(move |ui| ui.set_action_notice(progress.into()));
                match file_jobs::transfer_with_options(&path, &folder, action, conflict, &control) {
                    Ok(Some((_, receipt))) => {
                        complete += 1;
                        receipts.extend(receipt);
                    }
                    Ok(None) => skipped += 1,
                    Err(error) => failures.push(format!("{name} · {error:#}")),
                }
            }
            let undoable = receipts.len();
            if complete > 0 {
                let mut history = jobs.history.lock().unwrap();
                history.redo.clear();
                if !receipts.is_empty() {
                    history.undo.push(receipts);
                    if history.undo.len() > 20 {
                        history.undo.remove(0);
                    }
                }
            }
            let mut message = format!(
                "{complete} completed · {skipped} skipped · {} failed",
                failures.len()
            );
            let remaining = total - complete - skipped - failures.len();
            if remaining > 0 {
                message.push_str(&format!(" · {remaining} not started"));
            }
            if undoable < complete {
                message.push_str(&format!(" · {undoable} can be undone"));
            }
            if !failures.is_empty() {
                message.push_str(&format!(" · {}", failures.join(" / ")));
            }
            jobs.finish(&weak, message);
        });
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
            if let Some(mut operation) = entries.pop() {
                while let Some(mut receipt) = operation.pop() {
                    if cancel.load(Ordering::Acquire) {
                        unchanged.push(receipt);
                    } else if let Err(error) = receipt.toggle() {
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
