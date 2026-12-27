//! The right-click menu and file keys for search results.
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex},
};

use slint::ComponentHandle;

use crate::{
    commands::{self, Action},
    file_jobs, FileCommand, SearchState, WorkspaceWindow,
};

use super::{
    context_menu::{Choice, Row},
    convert,
    file_commands::{delete_prompt, name_stem, PendingDelete},
    found::{Archives, Way},
    queue::Kind,
    transfers, Browser,
};

#[derive(PartialEq)]
struct SearchContext {
    query: slint::SharedString,
    filters: slint::SharedString,
    scope: slint::SharedString,
    kind: i32,
}

impl SearchContext {
    fn current(ui: &WorkspaceWindow) -> Self {
        Self {
            query: ui.get_query_text(),
            filters: ui.get_visual_filters(),
            scope: ui.get_project_scope(),
            kind: ui.get_result_filter(),
        }
    }
}

struct SearchMenu {
    browser: Browser,
    search: Arc<Mutex<SearchState>>,
    open: RefCell<Option<(Targets, Vec<Row>)>>,
    renaming: RefCell<Option<PathBuf>>,
    deleting: RefCell<Option<(PendingDelete, SearchContext)>>,
}

#[derive(Clone, Default)]
struct Targets {
    cursor: Option<PathBuf>,
    files: Vec<PathBuf>,
    folder: bool,
    /// The chosen files that lie in archives.
    archives: Archives,
}

impl Browser {
    pub(crate) fn wire_search_menu(&self, ui: &WorkspaceWindow, search: Arc<Mutex<SearchState>>) {
        let menu = Rc::new(SearchMenu {
            browser: self.clone(),
            search,
            open: RefCell::default(),
            renaming: RefCell::default(),
            deleting: RefCell::default(),
        });
        let (this, weak) = (menu.clone(), ui.as_weak());
        ui.on_prepare_result_menu(move || {
            if let Some(ui) = weak.upgrade() {
                this.prepare(&ui);
            }
        });
        let (this, weak) = (menu.clone(), ui.as_weak());
        ui.on_run_result_menu(move |index| {
            let Some(ui) = weak.upgrade() else { return };
            let Some((targets, rows)) = this.open.borrow_mut().take() else {
                return;
            };
            if let Some(&(choice, _, _, true, _)) = rows.get(index as usize) {
                this.choose(&ui, choice, targets);
            }
        });
        let (this, weak) = (menu.clone(), ui.as_weak());
        ui.on_result_properties(move || {
            let Some(ui) = weak.upgrade() else { return };
            let cursor = this.targets(&ui).cursor;
            this.browser.properties_of(&ui, cursor.into_iter().collect());
        });
        let (this, weak) = (menu.clone(), ui.as_weak());
        ui.on_result_command(move |command| {
            if let Some(ui) = weak.upgrade() {
                let Targets { files, archives, .. } = this.targets(&ui);
                this.run(&ui, command, files, &archives);
            }
        });
        let (this, weak) = (menu.clone(), ui.as_weak());
        ui.global::<crate::FileDesk>().on_drag_results(move || {
            if let Some(ui) = weak.upgrade() {
                let targets = this.targets(&ui);
                if targets.archives.is_empty() {
                    super::drag::begin(&ui, targets.files);
                } else {
                    this.notify(&ui, "Use Extract or Copy for files in archives");
                }
            }
        });
        let (this, weak) = (menu.clone(), ui.as_weak());
        ui.on_finish_result_rename(move |save| {
            if let Some(ui) = weak.upgrade() {
                this.finish_rename(&ui, save);
            }
        });
        let weak = ui.as_weak();
        let cancel = menu.clone();
        ui.on_cancel_result_delete(move || { cancel.deleting.take(); });
        ui.on_delete_results(move || {
            if let Some(ui) = weak.upgrade() {
                if !ui.get_result_delete_ready() || ui.get_result_delete().is_empty() { return; }
                let Some((plan, context)) = menu.deleting.take() else { return };
                let files = menu.targets(&ui).files;
                let Some(ids) = plan.checked(&files).filter(|_| !ui.get_browsing()
                    && SearchContext::current(&ui) == context) else {
                    menu.notify(&ui, "Selection changed. Review the items again.");
                    return;
                };
                menu.delete(&ui, files, Some(ids));
            }
        });
    }
}

impl SearchMenu {
    /// Marked results, or the selected one when nothing is marked.
    fn targets(&self, ui: &WorkspaceWindow) -> Targets {
        let cursor = ui.get_detail().id as usize;
        let state = self.search.lock().unwrap();
        let cursor = state.paths.get(cursor).cloned();
        let files = state.marks.paths(
            |path| state.paths.iter().any(|item| item == path),
            cursor.as_deref(),
        );
        let folder = state
            .page
            .iter()
            .zip(&state.paths)
            .any(|(row, path)| row.is_directory && files.contains(path));
        let archives = files.iter().filter_map(|file| Some((file.clone(), state.archives.get(file)?.clone()))).collect();
        Targets { cursor, files, folder, archives }
    }

    fn prepare(&self, ui: &WorkspaceWindow) {
        {
            // Right-clicking outside a marked group targets only that result, as in folders.
            let mut state = self.search.lock().unwrap();
            let cursor = state.paths.get(ui.get_detail().id as usize).cloned();
            if state.marks.count() > 0 && !cursor.is_some_and(|path| state.marks.contains(&path)) {
                state.marks = commands::Marks::default();
                commands::paint_search_marks(ui, &state);
            }
        }
        let targets = self.targets(ui);
        if !targets.archives.is_empty() {
            let rows = self.browser.found_rows(ui, &targets.files, &targets.archives);
            self.browser.show_menu(ui, &rows, 0, -1, rows.len());
            *self.open.borrow_mut() = Some((targets, rows));
            return;
        }
        let reveal = targets.cursor.as_deref().and_then(Path::parent).is_some();
        let (rows, submenu, main) = self.browser.file_rows(
            ui,
            &targets.files,
            false,
            targets.folder,
            (ui.get_preview_open(), ui.get_preview_enabled()),
            reveal,
        );
        self.browser.show_menu(ui, &rows, 4, submenu, main);
        *self.open.borrow_mut() = Some((targets, rows));
    }

    fn notify(&self, ui: &WorkspaceWindow, message: &str) {
        ui.set_action_notice(message.into());
        ui.set_result_notice(true);
    }

    fn choose(&self, ui: &WorkspaceWindow, choice: Choice, targets: Targets) {
        let Targets { cursor, files, archives, .. } = targets;
        match choice {
            Choice::File(command) => self.run(ui, command, files, &archives),
            Choice::Inside(to) => self.browser.extract_found(ui, files, &archives, if to == 1 { Way::Elsewhere } else { Way::Beside }),
            Choice::Command(action) if action != Action::Preview && self.browser.found_command(ui, action, &files, cursor.as_deref(), &archives) => {}
            Choice::Open | Choice::Command(Action::Preview) => {
                // A refresh can move the row under an open menu.
                let id = {
                    let state = self.search.lock().unwrap();
                    state
                        .paths
                        .iter()
                        .position(|path| cursor.as_ref() == Some(path))
                };
                match id {
                    Some(id) if matches!(choice, Choice::Open) => {
                        ui.invoke_result_opened(id as i32);
                    }
                    Some(id) if id as i32 == ui.get_detail().id => {
                        ui.invoke_toggle_command_preview();
                    }
                    _ => self.notify(ui, "Selection changed. Open the menu again."),
                }
            }
            Choice::Convert(format) => {
                self.notify(ui, "");
                self.browser
                    .single_job(ui, "Creating a copy…", move |cancel| {
                        Ok((convert::run(&files, format, cancel)?, None))
                    });
            }
            Choice::Extract(shape) => {
                self.notify(ui, "");
                self.browser.unpack(ui, files, Kind::Extract(shape), Default::default());
            }
            Choice::ExtractTo => {
                self.notify(ui, "");
                self.browser.unpack_elsewhere(ui, files);
            }
            Choice::TestArchive => {
                self.notify(ui, "");
                self.browser.unpack(ui, files, Kind::Test, Default::default());
            }
            Choice::Compress => {
                self.notify(ui, "");
                self.browser.compress(ui, files);
            }
            Choice::CompressWith => {
                self.notify(ui, "");
                self.browser.open_packing(ui, files);
            }
            Choice::Properties => {
                self.notify(ui, "");
                self.browser.properties_of(ui, files);
            }
            Choice::Command(Action::AddToShelf) => {
                crate::shelf::add(files, None);
                crate::shelf::show(ui.get_dark());
            }
            Choice::Command(action @ (Action::OpenWith | Action::RunAsAdmin | Action::CreateShortcut | Action::WindowsMenu)) => {
                self.browser.windows_command(ui, action, &files);
            }
            Choice::Command(Action::Tags) => self.browser.edit_tags(ui, files),
            Choice::Command(Action::Favorite) => {
                if let Some(path) = files.into_iter().next() {
                    self.browser.toggle_favorite(path);
                    ui.set_result_notice(true);
                }
            }
            Choice::Command(action) => {
                self.notify(ui, "");
                let weak = ui.as_weak();
                self.browser.services.runtime.spawn_blocking(move || {
                    if let Some(notice) = commands::file_action(action, files, cursor) {
                        let _ = weak
                            .upgrade_in_event_loop(move |ui| ui.set_action_notice(notice.into()));
                    }
                });
            }
            Choice::Bin(_) | Choice::Phone(_) | Choice::ForgetMissing | Choice::Options | Choice::Refresh => {}
        }
    }

    fn run(&self, ui: &WorkspaceWindow, command: FileCommand, files: Vec<PathBuf>, archives: &Archives) {
        let copying = matches!(command, FileCommand::Copy | FileCommand::Cut);
        if !copying && ui.get_transfer_busy() {
            self.notify(ui, "A file operation is still running");
            return;
        }
        self.notify(ui, "");
        match command {
            FileCommand::Undo => ui.invoke_file_command(FileCommand::Undo),
            _ if files.is_empty() => {}
            FileCommand::Copy if !archives.is_empty() && archives.len() == files.len() => {
                self.browser.extract_found(ui, files, archives, Way::Copy);
            }
            _ if !archives.is_empty() => self.notify(ui, if archives.len() < files.len() {
                "Choose files in archives and other files separately"
            } else {
                "Show the file in its archive first to change it"
            }),
            FileCommand::Copy | FileCommand::Cut => {
                self.browser
                    .put_on_clipboard(ui, files, matches!(command, FileCommand::Cut));
            }
            FileCommand::Rename => {
                let [path] = files.as_slice() else {
                    self.notify(ui, "Select one item to rename");
                    return;
                };
                let Some(name) = path.file_name().map(|name| name.to_string_lossy()) else {
                    return;
                };
                let folder = self.targets(ui).folder;
                ui.set_result_rename_text(name.as_ref().into());
                ui.set_result_rename_stem(name_stem(&name, folder));
                ui.set_result_rename_path(path.to_string_lossy().as_ref().into());
                *self.renaming.borrow_mut() = Some(path.clone());
            }
            FileCommand::Delete => {
                let prompt = delete_prompt(&files);
                if !crate::options::asks_before_deleting() {
                    return self.delete(ui, files, None);
                }
                ui.set_result_delete_ready(false);
                self.deleting.replace(Some((PendingDelete::start(&self.browser, ui, files, true),
                    SearchContext::current(ui))));
                ui.set_result_delete(prompt.into());
            }
            _ => {}
        }
    }

    fn finish_rename(&self, ui: &WorkspaceWindow, save: bool) {
        let Some(path) = self.renaming.borrow_mut().take() else {
            return;
        };
        ui.set_result_rename_path("".into());
        let name = ui.get_result_rename_text().trim().to_owned();
        if !save || name.is_empty() || path.file_name().is_some_and(|old| old == name.as_str()) {
            // Refreshes wait while a name is being edited.
            ui.invoke_refresh_live_results();
            return;
        }
        self.notify(ui, "");
        let (weak, search) = (ui.as_weak(), self.search.clone());
        self.browser
            .single_job(ui, "Renaming item…", move |cancel| {
                let (target, receipt) = file_jobs::rename_one(&path, &name, cancel)?;
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    settle(&ui, &search, &[(path, Some(target))]);
                });
                Ok((format!("Renamed to {name}"), receipt))
            });
    }

    fn delete(&self, ui: &WorkspaceWindow, files: Vec<PathBuf>, reviewed: Option<Arc<file_jobs::Reviewed>>) {
        if files.is_empty() {
            return;
        }
        self.notify(ui, "");
        let (weak, search) = (ui.as_weak(), self.search.clone());
        let jobs = self.browser.services.transfers.clone();
        self.browser
            .job(ui, "Sending files to the Recycle Bin…", move |cancel| {
                let (sent, message, receipts) = transfers::recycle_all(files, reviewed.as_deref(), cancel);
                if !sent.is_empty() && receipts.is_empty() {
                    jobs.record(vec![]);
                }
                let gone: Vec<_> = sent.into_iter().map(|path| (path, None)).collect();
                let _ = weak.upgrade_in_event_loop(move |ui| settle(&ui, &search, &gone));
                Ok((message, receipts))
            });
    }
}

/// Shows renamed and deleted results at once. The index catches up a moment later.
pub(super) fn settle(
    ui: &WorkspaceWindow,
    search: &Mutex<SearchState>,
    changes: &[(PathBuf, Option<PathBuf>)],
) {
    {
        let mut state = search.lock().unwrap();
        let mut selected = usize::try_from(ui.get_detail().id).ok();
        let mut changed = false;
        for (old, new) in changes {
            let Some(index) = state.paths.iter().position(|path| path == old) else {
                continue;
            };
            changed = true;
            if index < state.highlights.len() {
                // Suggested names carry highlights for the old name.
                state.highlights.remove(index);
                if let Some(new) = new {
                    let text = new.file_name().unwrap_or_default().to_string_lossy();
                    state.highlights.insert(
                        index,
                        vec![velocity_core::index_provider::NameSpan {
                            text: text.into_owned(),
                            matched: false,
                        }],
                    );
                }
            }
            if let Some(new) = new {
                let row = &mut state.page[index];
                row.name = new
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .as_ref()
                    .into();
                row.path = new.to_string_lossy().as_ref().into();
                row.category = crate::file_icon_category(new).into();
                state.paths[index] = new.clone();
            } else {
                state.page.remove(index);
                state.paths.remove(index);
                state.total = state.total.map(|total| total.saturating_sub(1));
                selected = selected.map(|at| if index < at { at - 1 } else { at });
            }
        }
        if !changed {
            return;
        }
        for (id, row) in state.page.iter_mut().enumerate() {
            row.id = id as i32;
        }
        let SearchState { marks, paths, .. } = &mut *state;
        marks.retain(|path| paths.iter().any(|item| item == path));
        let selected = selected
            .filter(|_| !state.paths.is_empty())
            .map(|at| at.min(state.paths.len() - 1));
        crate::show_page(ui, &state, selected);
    }
    if ui.get_latest_pdf() {
        ui.invoke_refresh_live_results();
    }
}
