use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};

use slint::ComponentHandle;

use crate::{
    file_jobs::{self, Conflict, Receipt, Transfer},
    WorkspaceWindow,
};

use super::Browser;

#[derive(Default)]
pub(super) struct State {
    running: Mutex<Option<Arc<AtomicBool>>>,
    history: Mutex<History>,
}

#[derive(Default)]
struct History {
    undo: Vec<Vec<Receipt>>,
    redo: Vec<Vec<Receipt>>,
}

impl State {
    fn begin(&self, ui: &WorkspaceWindow) -> Option<Arc<AtomicBool>> {
        let mut running = self.running.lock().unwrap();
        if running.is_some() {
            ui.set_action_notice("A file operation is still running".into());
            return None;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        *running = Some(cancel.clone());
        ui.set_transfer_busy(true);
        ui.set_transfer_panel(true);
        Some(cancel)
    }

    fn paint(&self, ui: &WorkspaceWindow) {
        ui.set_transfer_busy(self.running.lock().unwrap().is_some());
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

impl Browser {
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
        ui.on_create_archive(move |format| {
            if let Some(ui) = weak.upgrade() {
                this.create_archive(&ui, format);
            }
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

    fn selected_files(&self) -> Vec<PathBuf> {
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
        self.services.runtime.spawn_blocking(move || {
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
                match file_jobs::transfer_one(&path, &folder, action, conflict, &cancel) {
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
