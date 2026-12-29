//! The windows for renaming many items and for cleaning up identical files.
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use slint::{ComponentHandle, ModelRc, VecModel};

use super::{
    duplicates::{self, Group},
    rename_batch::{Batch, Case, Change, Rule},
    Browser,
};
use crate::{file_jobs, format_bytes, format_timestamp, BatchDialog, CopyFinder, CopyRow, RenameRow, WorkspaceWindow};

#[derive(Default)]
struct Renaming {
    batch: Option<Arc<Batch>>,
    changes: Vec<Change>,
    /// The preview that belongs to the newest edit.
    turn: u64,
}

#[derive(Default)]
struct Copies {
    root: PathBuf,
    groups: Vec<(Group, Vec<bool>)>,
    /// Row to group and file. Headings have no file.
    rows: Vec<(usize, Option<usize>)>,
    cancel: Arc<AtomicBool>,
}

#[derive(Clone, Default)]
pub(super) struct Dialogs {
    renaming: Arc<Mutex<Renaming>>,
    copies: Arc<Mutex<Copies>>,
    /// What the compress dialog is open for, and where the archive goes.
    pub(super) packing: Arc<Mutex<(Vec<PathBuf>, PathBuf)>>,
}

static TURN: AtomicU64 = AtomicU64::new(1);

fn rule(ui: &WorkspaceWindow) -> Result<Rule, String> {
    let dialog = ui.global::<BatchDialog>();
    let number = |text: slint::SharedString, name: &str| {
        let text = text.trim();
        if text.is_empty() { Ok(1) } else { text.parse::<i64>().map_err(|_| format!("Enter a whole number for the {name}")) }
    };
    Ok(Rule {
        pattern: dialog.get_pattern().into(),
        find: dialog.get_find().into(),
        replace: dialog.get_replace().into(),
        regex: dialog.get_regex(),
        start: number(dialog.get_start(), "start")?,
        step: number(dialog.get_step(), "step")?,
        digits: dialog.get_digits().max(1) as usize,
        case: [Case::Keep, Case::Lower, Case::Upper, Case::Title][dialog.get_case().clamp(0, 3) as usize],
    })
}

fn summary(changes: &[Change]) -> (i32, i32, String) {
    let ready = changes.iter().filter(|change| change.changed && change.problem.is_none()).count();
    let problems = changes.iter().filter(|change| change.problem.is_some()).count();
    let message = match (ready, problems) {
        (0, 0) => "Change the pattern to see the new names".into(),
        (_, 0) => format!("{ready} of {} will change", changes.len()),
        (_, problems) => format!("{problems} cannot get this name and will stay as they are"),
    };
    (ready as i32, problems as i32, message)
}

impl Browser {
    pub(super) fn wire_dialogs(&self, ui: &WorkspaceWindow) {
        macro_rules! on {
            ($global:ident, $event:ident, |$this:ident, $window:ident $(, $arg:ident)*| $body:expr) => {{
                let ($this, weak) = (self.clone(), ui.as_weak());
                ui.global::<$global>().$event(move |$($arg),*| {
                    let Some($window) = weak.upgrade() else { return };
                    $body;
                });
            }};
        }
        on!(BatchDialog, on_edited, |this, ui| this.preview_names(&ui));
        on!(BatchDialog, on_apply, |this, ui| this.apply_names(&ui));
        on!(BatchDialog, on_dismissed, |this, _ui| *this.dialogs.renaming.lock().unwrap() = Renaming::default());
        on!(CopyFinder, on_choose, |this, ui, kind| this.choose_copies(&ui, kind));
        on!(CopyFinder, on_toggle, |this, ui, row| this.toggle_copy(&ui, row as usize));
        on!(CopyFinder, on_reveal, |this, ui, row| this.reveal_copy(&ui, row as usize));
        on!(CopyFinder, on_clean, |this, ui| this.clean_copies(&ui));
        on!(CopyFinder, on_dismissed, |this, _ui| {
            let mut copies = this.dialogs.copies.lock().unwrap();
            copies.cancel.store(true, Ordering::Release);
            *copies = Copies::default();
        });
    }

    pub(super) fn open_batch_rename(&self, ui: &WorkspaceWindow, paths: Vec<PathBuf>) {
        let dialog = ui.global::<BatchDialog>();
        dialog.set_title(format!("Rename {} items", paths.len()).into());
        dialog.set_pattern("{name}".into());
        dialog.set_find("".into());
        dialog.set_replace("".into());
        dialog.set_start("1".into());
        dialog.set_step("1".into());
        dialog.set_digits(paths.len().to_string().len().min(4) as i32);
        dialog.set_case(0);
        dialog.set_only_problems(false);
        dialog.set_rows(ModelRc::default());
        dialog.set_changes(0);
        dialog.set_problems(0);
        dialog.set_message("".into());
        dialog.set_reading(true);
        dialog.set_open(true);
        let turn = TURN.fetch_add(1, Ordering::Relaxed);
        *self.dialogs.renaming.lock().unwrap() = Renaming { turn, ..Renaming::default() };
        let (weak, renaming) = (ui.as_weak(), self.dialogs.renaming.clone());
        self.services.runtime.spawn_blocking(move || {
            let result = Batch::read(paths, &AtomicBool::new(false));
            let _ = weak.upgrade_in_event_loop(move |ui| {
                let mut state = renaming.lock().unwrap();
                if state.turn != turn {
                    return;
                }
                let dialog = ui.global::<BatchDialog>();
                match result {
                    Ok(batch) => {
                        state.batch = Some(Arc::new(batch));
                        drop(state);
                        dialog.set_reading(false);
                        dialog.invoke_edited();
                    }
                    Err(error) => dialog.set_message(format!("{error:#}").into()),
                }
            });
        });
    }

    fn preview_names(&self, ui: &WorkspaceWindow) {
        let dialog = ui.global::<BatchDialog>();
        let rule = rule(ui);
        let mut state = self.dialogs.renaming.lock().unwrap();
        state.turn = TURN.fetch_add(1, Ordering::Relaxed);
        // Nothing can be applied until the preview of this edit is on screen.
        state.changes.clear();
        dialog.set_changes(0);
        let Some(batch) = state.batch.clone() else { return };
        let turn = state.turn;
        drop(state);
        let only_problems = dialog.get_only_problems();
        let (weak, renaming) = (ui.as_weak(), self.dialogs.renaming.clone());
        self.services.runtime.spawn_blocking(move || {
            if renaming.lock().unwrap().turn != turn {
                return;
            }
            let result = rule.and_then(|rule| batch.preview(&rule).map_err(|error| format!("{error:#}")));
            let rows: Vec<_> = result.iter().flatten().zip(batch.names())
                .filter(|(change, _)| !only_problems || change.problem.is_some())
                .map(|(change, before)| RenameRow {
                    before: before.into(),
                    after: change.name.as_str().into(),
                    note: change.problem.map(|problem| problem.text()).unwrap_or_default().into(),
                    state: if change.problem.is_some() { 2 } else { i32::from(change.changed) },
                })
                .collect();
            let _ = weak.upgrade_in_event_loop(move |ui| {
                let mut state = renaming.lock().unwrap();
                if state.turn != turn {
                    return;
                }
                let dialog = ui.global::<BatchDialog>();
                match result {
                    Ok(changes) => {
                        let (ready, problems, message) = summary(&changes);
                        state.changes = changes;
                        dialog.set_rows(ModelRc::new(VecModel::from(rows)));
                        dialog.set_problems(problems);
                        dialog.set_message(message.into());
                        dialog.set_changes(ready);
                    }
                    Err(message) => dialog.set_message(message.into()),
                }
            });
        });
    }

    fn apply_names(&self, ui: &WorkspaceWindow) {
        let state = std::mem::take(&mut *self.dialogs.renaming.lock().unwrap());
        let Some(batch) = state.batch.filter(|_| !state.changes.is_empty()) else { return };
        let (weak, tabs) = (ui.as_weak(), self.state.clone());
        self.job(ui, "Renaming…", move |cancel| {
            let mut shown = std::time::Instant::now();
            let (receipts, arrived, message) = batch.run(&state.changes, cancel, |done, total| {
                if shown.elapsed() > Duration::from_millis(200) {
                    shown = std::time::Instant::now();
                    let _ = weak.upgrade_in_event_loop(move |ui| ui.set_action_notice(format!("Renaming {done} of {total}…").into()));
                }
            });
            if let Some(folder) = arrived.first().and_then(|path| path.parent()).map(std::path::Path::to_owned) {
                super::file_commands::arrive(&tabs, &folder, arrived, false);
            }
            Ok((message, receipts))
        });
    }

    pub(super) fn find_copies(&self, ui: &WorkspaceWindow) {
        let Some(root) = self.active_folder() else {
            ui.set_action_notice("Open a folder to look for identical files".into());
            return;
        };
        self.find_copies_in(ui, root);
    }

    pub(super) fn find_copies_in(&self, ui: &WorkspaceWindow, root: PathBuf) {
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let mut copies = self.dialogs.copies.lock().unwrap();
            copies.cancel.store(true, Ordering::Release);
            *copies = Copies { root: root.clone(), cancel: cancel.clone(), ..Copies::default() };
        }
        let finder = ui.global::<CopyFinder>();
        finder.set_title(format!("Identical files in {}", super::folder_name(&root)).into());
        finder.set_rows(ModelRc::default());
        finder.set_chosen(0);
        finder.set_portion(0.);
        finder.set_message("Looking through folders…".into());
        finder.set_working(true);
        finder.set_open(true);
        let progress = Arc::new(duplicates::Progress::default());
        let (weak, counted, watch) = (ui.as_weak(), progress.clone(), cancel.clone());
        let done = Arc::new(AtomicBool::new(false));
        let finished = done.clone();
        self.services.runtime.spawn(async move {
            while !finished.load(Ordering::Acquire) && !watch.load(Ordering::Acquire) {
                tokio::time::sleep(Duration::from_millis(250)).await;
                let (found, read, total) = (
                    counted.found.load(Ordering::Relaxed),
                    counted.read.load(Ordering::Relaxed),
                    counted.total.load(Ordering::Relaxed),
                );
                let (finished, watch) = (finished.clone(), watch.clone());
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    if finished.load(Ordering::Acquire) || watch.load(Ordering::Acquire) {
                        return;
                    }
                    let finder = ui.global::<CopyFinder>();
                    if total > 0 {
                        finder.set_portion(read as f32 / total as f32);
                        finder.set_message(format!("{found} files found · {} compared", format_bytes(read)).into());
                    } else {
                        finder.set_message(format!("{found} files found…").into());
                    }
                });
            }
        });
        let (weak, copies) = (ui.as_weak(), self.dialogs.copies.clone());
        self.services.runtime.spawn_blocking(move || {
            let result = duplicates::search(&root, &progress, &cancel);
            done.store(true, Ordering::Release);
            let _ = weak.upgrade_in_event_loop(move |ui| {
                if cancel.load(Ordering::Acquire) {
                    return;
                }
                let finder = ui.global::<CopyFinder>();
                finder.set_working(false);
                match result {
                    Ok(report) => {
                        let mut copies = copies.lock().unwrap();
                        let extra: usize = report.groups.iter().map(|group| group.files.len() - 1).sum();
                        let waste: u64 = report.groups.iter().map(|group| group.size * (group.files.len() as u64 - 1)).sum();
                        copies.groups = report.groups.into_iter().map(|group| { let count = group.files.len(); (group, vec![false; count]) }).collect();
                        paint_copies(&ui, &mut copies);
                        let mut message = if extra == 0 { String::new() } else { format!("{extra} extra copies use {}", format_bytes(waste)) };
                        if report.skipped > 0 {
                            message.push_str(&format!("{}{} items could not be compared", if message.is_empty() { "" } else { " · " }, report.skipped));
                        }
                        if report.partial {
                            message.push_str(" · This folder holds more files than were compared");
                        }
                        finder.set_message(message.into());
                    }
                    Err(error) => finder.set_message(format!("{error:#}").into()),
                }
            });
        });
    }

    fn choose_copies(&self, ui: &WorkspaceWindow, kind: i32) {
        let mut copies = self.dialogs.copies.lock().unwrap();
        for (group, chosen) in &mut copies.groups {
            let files = group.files.iter().enumerate();
            let keep = match kind {
                0 => files.max_by_key(|(_, file)| file.modified),
                1 => files.min_by_key(|(_, file)| file.modified),
                _ => None,
            }
            .map(|(index, _)| index);
            for (index, chosen) in chosen.iter_mut().enumerate() {
                *chosen = keep.is_some_and(|keep| keep != index);
            }
        }
        paint_copies(ui, &mut copies);
    }

    fn toggle_copy(&self, ui: &WorkspaceWindow, row: usize) {
        let mut copies = self.dialogs.copies.lock().unwrap();
        let Some(&(group, Some(file))) = copies.rows.get(row) else { return };
        let chosen = &mut copies.groups[group].1;
        if !chosen[file] && chosen.iter().filter(|chosen| !**chosen).count() == 1 {
            ui.global::<CopyFinder>().set_message("One copy of each file always stays".into());
            return;
        }
        chosen[file] = !chosen[file];
        paint_copies(ui, &mut copies);
    }

    fn reveal_copy(&self, ui: &WorkspaceWindow, row: usize) {
        let path = {
            let copies = self.dialogs.copies.lock().unwrap();
            let Some(&(group, Some(file))) = copies.rows.get(row) else { return };
            copies.groups[group].0.files[file].path.clone()
        };
        ui.global::<CopyFinder>().set_open(false);
        // The list stays, so the search does not start again when the window is opened from the same folder.
        self.reveal(ui, path);
    }

    fn clean_copies(&self, ui: &WorkspaceWindow) {
        let (count, bytes) = self.dialogs.copies.lock().unwrap().totals();
        if count == 0 {
            return;
        }
        let text = format!(
            "Move {count} identical {} to the Recycle Bin? Each one is compared again first, and one copy of every file stays. This frees {} once the Recycle Bin is emptied.",
            if count == 1 { "copy" } else { "copies" },
            format_bytes(bytes)
        );
        self.ask(ui, &text, "Move to Recycle Bin", move |this, ui| {
            let state = std::mem::take(&mut *this.dialogs.copies.lock().unwrap());
            ui.global::<CopyFinder>().set_open(false);
            let weak = ui.as_weak();
            let jobs = this.services.transfers.clone();
            this.job(ui, "Comparing copies again…", move |cancel| {
                let receipts = std::cell::RefCell::new(vec![]);
                let (gone, freed, problems) = duplicates::clean(
                    &state.groups,
                    cancel,
                    |done| {
                        let _ = weak.upgrade_in_event_loop(move |ui| ui.set_action_notice(format!("{done} of {count} copies moved to the Recycle Bin…").into()));
                    },
                    |paths, control, done| receipts.borrow_mut().extend(file_jobs::recycle_many(paths, control, done)),
                );
                let mut message = format!("{} identical copies sent to the Recycle Bin · {}", gone.len(), format_bytes(freed));
                if !problems.is_empty() {
                    message.push_str(&format!(" · {} kept · {}", problems.len(), problems[0]));
                }
                let receipts = receipts.into_inner();
                if let Some(note) = super::transfers::undo_notice(gone.len(), receipts.len(), true) {
                    message.push_str(&format!(" · {note}"));
                    if receipts.is_empty() {
                        jobs.record(vec![]);
                    }
                }
                Ok((message, receipts))
            });
        });
    }
}

impl Copies {
    fn totals(&self) -> (usize, u64) {
        self.groups.iter().fold((0, 0), |(count, bytes), (group, chosen)| {
            let here = chosen.iter().filter(|chosen| **chosen).count();
            (count + here, bytes + here as u64 * group.size)
        })
    }
}

fn paint_copies(ui: &WorkspaceWindow, copies: &mut Copies) {
    let finder = ui.global::<CopyFinder>();
    let (mut rows, mut places) = (Vec::new(), Vec::new());
    for (at, (group, chosen)) in copies.groups.iter().enumerate() {
        rows.push(CopyRow {
            heading: true,
            name: group.files[0].path.file_name().unwrap_or_default().to_string_lossy().as_ref().into(),
            detail: format!("{} copies · {} each", group.files.len(), format_bytes(group.size)).into(),
            chosen: false,
        });
        places.push((at, None));
        for (index, (file, chosen)) in group.files.iter().zip(chosen).enumerate() {
            let shown = file.path.strip_prefix(&copies.root).unwrap_or(&file.path);
            rows.push(CopyRow {
                heading: false,
                name: shown.to_string_lossy().as_ref().into(),
                // Windows counts from 1601 in steps of 100 nanoseconds.
                detail: format!("Modified {}", format_timestamp((file.modified / 10_000_000).saturating_sub(11_644_473_600))).into(),
                chosen: *chosen,
            });
            places.push((at, Some(index)));
        }
    }
    copies.rows = places;
    let (count, bytes) = copies.totals();
    finder.set_chosen(count as i32);
    finder.set_chosen_size(format_bytes(bytes).into());
    // Replacing every row would scroll the list back to its start.
    use slint::Model;
    let shown = finder.get_rows();
    if shown.row_count() == rows.len() {
        for (index, row) in rows.into_iter().enumerate() {
            if shown.row_data(index).is_none_or(|old| old != row) {
                shown.set_row_data(index, row);
            }
        }
    } else {
        finder.set_rows(ModelRc::new(VecModel::from(rows)));
    }
}
