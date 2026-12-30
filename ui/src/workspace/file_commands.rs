//! Keys and buttons that people already know from File Explorer.
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

use slint::ComponentHandle;

use crate::{file_jobs, words, FileCommand, WorkspaceWindow};

use super::{clipboard, model::Workspace, paint_marks, paint_pane, Browser};

pub(super) struct PendingDelete {
    files: Vec<PathBuf>,
    reviewed: Arc<OnceLock<Arc<file_jobs::Reviewed>>>,
}

impl PendingDelete {
    pub(super) fn start(browser: &Browser, ui: &WorkspaceWindow, files: Vec<PathBuf>, search: bool) -> Self {
        let reviewed = Arc::new(OnceLock::new());
        let ticket = Arc::downgrade(&reviewed);
        let weak = ui.as_weak();
        let paths = files.clone();
        browser.services.runtime.spawn_blocking(move || {
            let mut identities = file_jobs::Reviewed::with_capacity(paths.len());
            for path in paths {
                if ticket.strong_count() == 0 {
                    return;
                }
                if let Ok(id) = file_jobs::file_identity(&path) {
                    identities.insert(path, id);
                }
            }
            let _ = weak.upgrade_in_event_loop(move |ui| {
                let Some(current) = ticket.upgrade() else { return };
                let _ = current.set(Arc::new(identities));
                if search {
                    ui.set_result_delete_ready(true);
                } else {
                    ui.set_recycle_ready(true);
                }
            });
        });
        Self { files, reviewed }
    }

    pub(super) fn checked(self, current: &[PathBuf]) -> Option<Arc<file_jobs::Reviewed>> {
        if self.files != current {
            return None;
        }
        self.reviewed.get().cloned()
    }
}

const TYPING_PAUSE: Duration = Duration::from_secs(1);

impl Browser {
    pub(super) fn wire_file_commands(&self, ui: &WorkspaceWindow) {
        let (this, weak) = (self.clone(), ui.as_weak());
        let pending = Rc::new(RefCell::new(None::<(super::model::ReadKey, PendingDelete)>));
        let cancel = pending.clone();
        ui.on_cancel_delete(move || { cancel.take(); });
        let (owner, window, prompt) = (self.clone(), ui.as_weak(), pending.clone());
        ui.on_confirm_delete(move || {
            let Some(ui) = window.upgrade() else { return };
            if !ui.get_confirm_recycle() || !ui.get_recycle_ready() { return; }
            let Some((key, plan)) = prompt.take() else { return };
            ui.set_confirm_recycle(false);
            let files = owner.selected_files();
            let context = owner.state.lock().unwrap().active().map(|tab| tab.active().key(tab.id));
            let Some(ids) = plan.checked(&files).filter(|_| ui.get_browsing() && context == Some(key)) else {
                ui.set_action_notice(words::say("Selection changed. Review the items again.", &[]).into());
                return;
            };
            let mut request = super::queue::Request::new(super::queue::Kind::Recycle, files, None);
            request.reviewed = Some(ids);
            // A player would keep its file from leaving.
            ui.global::<crate::PreviewHost>().invoke_media_stop();
            owner.enqueue(&ui, request);
        });
        ui.on_file_command(move |command| {
            if let Some(ui) = weak.upgrade() {
                this.run_file_command(&ui, command, &pending);
            }
        });
        let (this, weak) = (self.clone(), ui.as_weak());
        ui.on_pick_row(move |index, toggle, range| {
            let Some(ui) = weak.upgrade() else { return };
            this.finish_rename(&ui, false);
            this.change_selection(&ui, |pane| {
                pane.pick(usize::try_from(index).unwrap_or(usize::MAX), toggle, range)
            });
        });
        let (this, weak) = (self.clone(), ui.as_weak());
        ui.on_finish_rename(move |save| {
            let Some(ui) = weak.upgrade() else { return };
            if save {
                this.finish_rename(&ui, true);
            } else {
                this.renaming.lock().unwrap().take();
                ui.set_renaming(false);
                // A transfer may have finished while the name was being edited.
                ui.invoke_transfer_done();
            }
        });
        let (this, weak) = (self.clone(), ui.as_weak());
        ui.on_show_arrival(move |slot| {
            if let Some(ui) = weak.upgrade() {
                this.show_arrival(&ui, slot as usize);
                this.measure_pane(&ui, slot as usize);
            }
        });
        let this = self.clone();
        ui.on_find_typed(move |text| {
            let mut typed = this.typed.borrow_mut();
            if typed.1.elapsed() > TYPING_PAUSE {
                typed.0.clear();
            }
            // Slint reports arrows, function keys and similar as private-use characters.
            let printable = !text.is_empty()
                && text
                    .chars()
                    .all(|ch| !ch.is_control() && !('\u{e000}'..='\u{f8ff}').contains(&ch));
            if !printable || (text == " " && typed.0.is_empty()) {
                return -2;
            }
            typed.0.push_str(&text);
            typed.1 = Instant::now();
            let state = this.state.lock().unwrap();
            state
                .active()
                .and_then(|tab| tab.active().jump(&typed.0))
                .map_or(-1, |index| index as i32)
        });
    }

    fn run_file_command(&self, ui: &WorkspaceWindow, command: FileCommand,
        pending: &RefCell<Option<(super::model::ReadKey, PendingDelete)>>) {
        self.finish_rename(ui, false);
        // Pastes and deletes join the queue instead of waiting here.
        let waits = !matches!(
            command,
            FileCommand::Copy | FileCommand::Cut | FileCommand::SelectAll | FileCommand::Paste | FileCommand::Delete
        );
        if waits && self.services.transfers.job_running() {
            ui.set_action_notice("A file operation is still running".into());
            return;
        }
        if self.archive_command(ui, command) || self.phone_command(ui, command) {
            return;
        }
        match command {
            FileCommand::Copy => ui.invoke_copy_files(),
            FileCommand::Cut => self.place_on_clipboard(ui, true),
            FileCommand::Paste => self.paste(ui, None),
            FileCommand::Rename => self.begin_rename(ui),
            FileCommand::Delete if self.in_bin() => self.bin_action(ui, 1),
            FileCommand::Delete => {
                let files = self.selected_files();
                if files.is_empty() {
                    ui.set_action_notice(words::say("Select files or folders first", &[]).into());
                    return;
                }
                if !crate::options::asks_before_deleting() {
                    return ui.invoke_recycle_selection();
                }
                ui.set_delete_prompt(delete_prompt(&files).into());
                let Some(key) = self.state.lock().unwrap().active().map(|tab| tab.active().key(tab.id)) else { return };
                ui.set_recycle_ready(false);
                pending.replace(Some((key, PendingDelete::start(self, ui, files, false))));
                ui.set_confirm_recycle(true);
            }
            FileCommand::Undo | FileCommand::Redo => {
                let redo = matches!(command, FileCommand::Redo);
                ui.invoke_refresh_transfer_state();
                let ready = if redo {
                    ui.get_can_redo_transfer()
                } else {
                    ui.get_can_undo_transfer()
                };
                if ready {
                    ui.invoke_reverse_transfer(redo);
                } else {
                    let name = if redo { "redo" } else { "undo" };
                    ui.set_action_notice(format!("Nothing to {name}").into());
                }
            }
            FileCommand::SelectAll => self.change_selection(ui, |pane| pane.select_all()),
            FileCommand::NewFolder => {
                let Some(folder) = self.active_folder() else {
                    ui.set_action_notice("Open a folder to create a new one inside it".into());
                    return;
                };
                let state = self.state.clone();
                self.single_job(ui, "Creating a folder…", move |_| {
                    let (path, receipt) = file_jobs::new_folder(&folder)?;
                    arrive(&state, &folder, vec![path], true);
                    Ok(("Folder created · Type a name".into(), Some(receipt)))
                });
            }
        }
    }

    pub(super) fn new_text_file(&self, ui: &WorkspaceWindow) {
        let Some(folder) = self.active_folder() else {
            ui.set_action_notice("Open a folder to create a file inside it".into());
            return;
        };
        let state = self.state.clone();
        self.single_job(ui, "Creating a file…", move |_| {
            let (path, receipt) = file_jobs::new_text_file(&folder)?;
            arrive(&state, &folder, vec![path], true);
            Ok(("Text file created · Type a name".into(), Some(receipt)))
        });
    }

    /// The selected items, when they are ordinary files and folders.
    pub(super) fn real_files(&self) -> Vec<PathBuf> {
        if self.in_bin() || self.in_archive() || self.phone_here().is_some() {
            return Vec::new();
        }
        self.selected_files()
    }

    /// Properties of the selected items, or of the open folder.
    pub(super) fn show_properties(&self, ui: &WorkspaceWindow) {
        let mut files = self.real_files();
        if files.is_empty() && self.selected_files().is_empty() {
            files.extend(self.active_folder());
        }
        if files.is_empty() {
            ui.set_action_notice("Properties are not available here".into());
            return;
        }
        self.properties_of(ui, files);
    }

    /// Runs a command that belongs to Windows. False when it is not one.
    pub(crate) fn windows_command(&self, ui: &WorkspaceWindow, action: super::Action, files: &[PathBuf]) -> bool {
        match action {
            super::Action::Properties => self.properties_of(ui, files.to_vec()),
            super::Action::OpenWith => {
                ui.set_result_notice(true);
                self.open_with(ui, files.to_vec());
            }
            super::Action::RunAsAdmin => {
                ui.set_result_notice(true);
                self.run_as_admin(ui, files.to_vec());
            }
            super::Action::CreateShortcut => {
                ui.set_result_notice(true);
                self.create_shortcuts(ui, files.to_vec());
            }
            super::Action::WindowsMenu => {
                ui.set_result_notice(true);
                self.windows_menu(ui, files.to_vec());
            }
            _ => return false,
        }
        true
    }

    pub(super) fn run_as_admin(&self, ui: &WorkspaceWindow, files: Vec<PathBuf>) {
        match files.as_slice() {
            [file] if crate::shell_windows::can_run_as_admin(file) => crate::shell_windows::run_as_admin(file.clone(), tell(ui)),
            _ => ui.set_action_notice("Select one program to run it as administrator".into()),
        }
    }

    pub(super) fn create_shortcuts(&self, ui: &WorkspaceWindow, files: Vec<PathBuf>) {
        if files.is_empty() {
            ui.set_action_notice("Select files or folders first".into());
            return;
        }
        let state = self.state.clone();
        self.job(ui, "Creating shortcuts…", move |cancel| {
            let (mut receipts, mut made, mut problems) = (vec![], vec![], vec![]);
            for file in files {
                if cancel.load(std::sync::atomic::Ordering::Acquire) {
                    problems.push("Canceled".to_owned());
                    break;
                }
                match file_jobs::create_shortcut(&file) {
                    Ok((path, receipt)) => {
                        made.push(path);
                        receipts.push(receipt);
                    }
                    Err(error) => problems.push(format!("{} · {error:#}", super::folder_name(&file))),
                }
            }
            let mut message = match made.as_slice() {
                [one] => format!("Created {}", super::folder_name(one)),
                _ => format!("{} shortcuts created", made.len()),
            };
            if !problems.is_empty() {
                message.push_str(&format!(" · {} failed · {}", problems.len(), problems[0]));
            }
            if let Some(folder) = made.first().and_then(|path| path.parent()).map(Path::to_owned) {
                arrive(&state, &folder, made, false);
            }
            Ok((message, receipts))
        });
    }

    /// The menu of File Explorer, with everything that other programs add to it.
    pub(super) fn windows_menu(&self, ui: &WorkspaceWindow, files: Vec<PathBuf>) {
        use crate::windows_menu::News;
        if files.is_empty() {
            ui.set_action_notice("Select files or folders first".into());
            return;
        }
        ui.set_action_notice("Opening the Windows menu…".into());
        let place = crate::window_placement::on_screen(ui.window(), ui.get_menu_x(), ui.get_menu_y());
        let (weak, browser) = (ui.as_weak(), self.clone());
        // The browser belongs to this thread, so the news come back here.
        let (send, receive) = std::sync::mpsc::channel();
        crate::windows_menu::show(files.clone(), place, ui.get_dark(), move |news| {
            let _ = send.send(news);
        });
        let timer = std::rc::Rc::new(slint::Timer::default());
        let held = timer.clone();
        timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(30), move || {
            let Some(ui) = weak.upgrade() else { return held.stop() };
            loop {
                let message = match receive.try_recv() {
                    Ok(News::Shown) => "".to_owned(),
                    Ok(News::Own(verb)) => {
                        browser.own_command(&ui, &verb, &files);
                        continue;
                    }
                    Ok(News::Problem(text)) => text,
                    Ok(News::Ended) => {
                        // Something in the menu may have changed the folder.
                        if ui.get_browsing() && !ui.get_renaming() {
                            ui.invoke_transfer_done();
                        }
                        return held.stop();
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => return,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => return held.stop(),
                };
                ui.set_action_notice(message.into());
            }
        });
    }

    /// A line of the Windows menu that Velocity does itself.
    fn own_command(&self, ui: &WorkspaceWindow, verb: &str, files: &[PathBuf]) {
        let command = match verb {
            "rename" => FileCommand::Rename,
            "delete" => FileCommand::Delete,
            "cut" => FileCommand::Cut,
            "copy" => FileCommand::Copy,
            "link" => return self.create_shortcuts(ui, files.to_vec()),
            _ if ui.get_browsing() => return ui.invoke_open_row(ui.get_selected_row()),
            _ => return ui.invoke_result_opened(ui.get_detail().id),
        };
        if !ui.get_browsing() {
            ui.invoke_result_command(command);
        } else if self.selected_files() == files {
            ui.invoke_file_command(command);
        } else {
            ui.set_action_notice("Selection changed. Open the menu again.".into());
        }
    }

    pub(super) fn properties_of(&self, ui: &WorkspaceWindow, files: Vec<PathBuf>) {
        let (browser, weak) = (self.clone(), ui.as_weak());
        crate::properties::open(files, ui.get_dark(), move |path| {
            if let Some(ui) = weak.upgrade() {
                browser.show_window(&ui);
                browser.reveal(&ui, path);
            }
        });
    }

    pub(super) fn wire_clean_up(&self, ui: &WorkspaceWindow) {
        let (browser, weak) = (self.clone(), ui.as_weak());
        ui.global::<crate::SettingsDesk>().on_clean_up(move || {
            let Some(ui) = weak.upgrade() else { return };
            let (reveal, finder, left, right) = (browser.clone(), browser.clone(), weak.clone(), weak.clone());
            crate::cleanup::open(ui.get_dark(), browser.active_folder(), move |path| {
                if let Some(ui) = left.upgrade() {
                    reveal.show_window(&ui);
                    reveal.reveal(&ui, path);
                }
            }, move |folder| {
                if let Some(ui) = right.upgrade() {
                    finder.browse(&ui, Some(folder.clone()));
                    finder.find_copies_in(&ui, folder);
                }
            });
        });
    }

    pub(super) fn open_with(&self, ui: &WorkspaceWindow, files: Vec<PathBuf>) {
        match files.as_slice() {
            [file] => crate::shell_windows::open_with(file.clone(), tell(ui)),
            _ => ui.set_action_notice("Select one file to choose an app for it".into()),
        }
    }

    pub(super) fn change_selection(
        &self,
        ui: &WorkspaceWindow,
        change: impl FnOnce(&mut super::Pane),
    ) {
        ui.set_confirm_recycle(false);
        let mut state = self.state.lock().unwrap();
        if let Some(tab) = state.active_mut() {
            let slot = tab.active;
            let had_marks = tab.active().view().marks.count() != 0;
            change(tab.active_mut());
            paint_pane(ui, tab.active(), slot, false);
            if had_marks || tab.active().view().marks.count() != 0 {
                paint_marks(ui, tab.active(), slot);
            }
        }
        self.dock.update(ui, &state, &self.services.runtime);
    }

    pub(super) fn place_on_clipboard(&self, ui: &WorkspaceWindow, cut: bool) {
        let paths = self.selected_files();
        if paths.is_empty() {
            ui.set_action_notice("Select files or folders first".into());
            return;
        }
        self.put_on_clipboard(ui, paths, cut);
    }

    pub(super) fn put_on_clipboard(&self, ui: &WorkspaceWindow, paths: Vec<PathBuf>, cut: bool) {
        let weak = ui.as_weak();
        self.services.runtime.spawn_blocking(move || {
            let message = clipboard::put(&paths, cut).map_or_else(
                |error| format!("Could not use the clipboard · {error}"),
                |()| {
                    let action = if cut {
                        "ready to move. Paste where you want them"
                    } else {
                        "copied"
                    };
                    format!("{} {action}", count(paths.len()))
                },
            );
            let _ = weak.upgrade_in_event_loop(move |ui| ui.set_action_notice(message.into()));
        });
    }

    /// Scrolls to newly arrived items after the folder has been painted.
    fn show_arrival(&self, ui: &WorkspaceWindow, slot: usize) {
        let arrival = {
            let mut state = self.state.lock().unwrap();
            let Some(tab) = state.active_mut() else {
                return;
            };
            let active = tab.active == slot;
            let pane = &mut tab.panes[slot];
            let rename = pane.arrival.take();
            pane.selected()
                .zip(rename)
                .map(|(index, rename)| (index, rename && active))
        };
        if let Some((index, rename)) = arrival {
            ui.invoke_reveal_row(slot as i32, index as i32);
            if rename && ui.get_browsing() {
                self.begin_rename(ui);
            }
        }
    }

    fn begin_rename(&self, ui: &WorkspaceWindow) {
        let paths = self.archive_here().map_or_else(|| self.selected_files(), |here| here.chosen);
        let (cursor, folder) = {
            let state = self.state.lock().unwrap();
            let pane = state.active().map(|tab| tab.active());
            pane.map_or((None, false), |pane| {
                let folder = pane
                    .entries
                    .iter()
                    .any(|entry| entry.row.folder && paths.first() == Some(&entry.path));
                (pane.selected(), folder)
            })
        };
        match paths.as_slice() {
            [] => ui.set_action_notice("Select an item to rename".into()),
            [path] => {
                let Some(name) = path.file_name().map(|name| name.to_string_lossy()) else {
                    return;
                };
                ui.set_rename_text(name.as_ref().into());
                ui.set_rename_stem(name_stem(&name, folder));
                *self.renaming.lock().unwrap() = Some(path.clone());
                if let Some(cursor) = cursor {
                    ui.invoke_reveal_row(ui.get_active_pane(), cursor as i32);
                }
                ui.set_renaming(true);
            }
            _ => self.open_batch_rename(ui, paths),
        }
    }

    pub(super) fn finish_rename(&self, ui: &WorkspaceWindow, follow: bool) {
        let Some(path) = self.renaming.lock().unwrap().take() else {
            return;
        };
        ui.set_renaming(false);
        let name = ui.get_rename_text().trim().to_owned();
        if name.is_empty() || path.file_name().is_some_and(|old| old == name.as_str()) {
            return;
        }
        if self.archive_here().is_some_and(|here| path.starts_with(&here.path)) {
            return self.rename_inside(ui, &path, &name);
        }
        let state = self.state.clone();
        self.single_job(ui, "Renaming item…", move |cancel| {
            let (target, receipt) = file_jobs::rename_one(&path, &name, cancel)?;
            if follow {
                if let Some(folder) = target.parent() {
                    arrive(&state, folder, vec![target.clone()], false);
                }
            }
            Ok((format!("Renamed to {name}"), receipt))
        });
    }
}

/// Selects items that a finished job left in the open folder, once the folder reloads.
pub(super) fn arrive(state: &Mutex<Workspace>, folder: &Path, paths: Vec<PathBuf>, rename: bool) {
    let mut state = state.lock().unwrap();
    let Some(pane) = state.active_mut().map(|tab| tab.active_mut()) else {
        return;
    };
    if pane.view().location.path() == Some(folder) {
        pane.expect(paths, rename);
    }
}

/// Explorer leaves the extension out of the initial selection.
pub(super) fn name_stem(name: &str, folder: bool) -> i32 {
    let stem = Path::new(name).file_stem().filter(|_| !folder);
    stem.map_or(name.len(), |stem| stem.to_string_lossy().len()) as i32
}

fn count(items: usize) -> String {
    words::count(items as u64, "item")
}

pub(super) fn delete_prompt(files: &[PathBuf]) -> String {
    match files {
        [file] => words::say("Move “{}” to the Recycle Bin?", &[&file.file_name().unwrap_or(file.as_os_str()).to_string_lossy()]),
        _ => words::say("Move {} to the Recycle Bin?", &[&count(files.len())]),
    }
}

/// Shows a message from another thread.
fn tell(ui: &WorkspaceWindow) -> impl FnOnce(String) + Send + 'static {
    let weak = ui.as_weak();
    move |message| {
        let _ = weak.upgrade_in_event_loop(move |ui| {
            ui.set_action_notice(message.into());
            ui.set_result_notice(true);
        });
    }
}
