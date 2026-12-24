use std::{
    cell::RefCell,
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};

use slint::{ComponentHandle, ModelRc, VecModel};
use tokio::runtime::Handle;

use crate::{folder_setup, ArchiveRow, ArchiveWindow, PreviewKind, PreviewView};

mod author;
mod member_index;
pub(crate) use author::{append_zip, create as create_archive};

pub(crate) fn valid_filename(name: &str) -> bool {
    !name.contains(['/', '\\']) && zip_reader::safe_name(name)
}
mod engines;
mod system_reader;
pub(crate) mod unpack;
mod zip_reader;
use member_index::{Hit, Index, Projects};
use zip_reader::{Archive, Member};

thread_local! {
    static BROWSER: RefCell<Option<(ArchiveWindow, Controller)>> = const { RefCell::new(None) };
    static UNPACK: RefCell<Option<Unpacker>> = const { RefCell::new(None) };
    static EXTRACTION_RECEIPT: RefCell<Option<ReceiptHandler>> = const { RefCell::new(None) };
}

type Unpacker = std::rc::Rc<dyn Fn(PathBuf, bool)>;

/// Whole archives run in the transfer queue of the main window.
pub(crate) fn unpack_with(start: impl Fn(PathBuf, bool) + 'static) {
    UNPACK.with_borrow_mut(|slot| *slot = Some(Rc::new(start)));
}

type ReceiptHandler = Arc<dyn Fn(crate::file_jobs::Receipt) + Send + Sync>;

pub(crate) fn record_extractions(
    record: impl Fn(crate::file_jobs::Receipt) + Send + Sync + 'static,
) {
    EXTRACTION_RECEIPT.with_borrow_mut(|slot| *slot = Some(Arc::new(record)));
}

pub(crate) fn initialize(runtime: Handle, settings: Option<PathBuf>) -> anyhow::Result<()> {
    let ui = ArchiveWindow::new()?;
    crate::preview::connect_viewer(&ui, |ui| ui.global::<crate::PreviewHost>());
    let (projects, read_problem) = match settings.as_deref().map(Projects::load).transpose() {
        Ok(projects) => (projects.unwrap_or_default(), None),
        Err(error) => (
            Projects::default(),
            Some(format!("Could not load archive projects. {error}")),
        ),
    };
    let controller = Controller {
        runtime,
        settings,
        read_problem,
        projects: Rc::new(RefCell::new(projects)),
        view: Rc::default(),
        index: Arc::default(),
        job: Rc::default(),
    };
    controller.wire(&ui);
    BROWSER.with_borrow_mut(|slot| *slot = Some((ui, controller)));
    Ok(())
}

pub(crate) fn apply_appearance(appearance: crate::desktop_appearance::Appearance) {
    BROWSER.with_borrow(|slot| {
        if let Some((ui, _)) = slot {
            appearance.apply(&ui.global::<crate::Theme>());
        }
    });
}

pub(crate) fn supports(path: &Path) -> bool {
    zip_reader::is_zip(path) || system_reader::supports(path)
}

pub(crate) fn open(path: PathBuf, dark: bool) {
    show(dark, move |controller, ui| {
        controller.open_archive(ui, path, None)
    });
}

pub(crate) fn open_from_workspace(path: PathBuf, dark: bool, destination: Option<PathBuf>) {
    show(dark, move |controller, ui| {
        controller.open_archive(ui, path, None);
        if let Some(destination) = destination {
            let weak = ui.as_weak();
            let location = ui.get_location().to_string();
            controller.runtime.spawn_blocking(move || {
                let Ok(expected) = crate::file_jobs::file_identity(&destination) else {
                    return;
                };
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    if ui.get_location().as_str() != location {
                        return;
                    }
                    BROWSER.with_borrow(|slot| {
                        if let Some((_, controller)) = slot {
                            ui.set_workspace_destination(destination.display().to_string().into());
                            controller.view.borrow_mut().workspace_destination =
                                Some((destination, expected));
                        }
                    });
                });
            });
        }
    });
}

pub(crate) fn open_member(path: PathBuf, name: String, dark: bool) {
    show(dark, move |controller, ui| {
        controller.open_archive(ui, path, Some(MemberTarget::Name(name)))
    });
}

pub(crate) fn show_projects(dark: bool) {
    show(dark, |controller, ui| controller.projects(ui));
}

#[cfg(feature = "desktop-acceptance")]
pub(crate) fn acceptance_window() -> slint::Weak<ArchiveWindow> {
    BROWSER.with_borrow(|slot| slot.as_ref().unwrap().0.as_weak())
}

#[cfg(feature = "desktop-acceptance")]
pub(crate) fn acceptance_add_project(folder: PathBuf) -> bool {
    BROWSER.with_borrow(|slot| {
        let (ui, controller) = slot.as_ref().unwrap();
        let mut projects = controller.projects.borrow().clone();
        projects.folders.push(folder);
        let saved = controller.save_projects(ui, projects);
        controller.projects(ui);
        saved
    })
}

fn show(dark: bool, use_window: impl FnOnce(&Controller, &ArchiveWindow)) {
    let pair = BROWSER.with_borrow(|slot| {
        slot.as_ref()
            .map(|(ui, controller)| (ui.clone_strong(), controller.clone()))
    });
    if let Some((ui, controller)) = pair {
        ui.set_dark(dark);
        if ui.show().is_ok() {
            use_window(&controller, &ui);
            if let Some(hwnd) = crate::window_placement::window_handle(ui.window()) {
                use windows_sys::Win32::UI::WindowsAndMessaging::{
                    IsIconic, SetForegroundWindow, ShowWindow, SW_RESTORE,
                };
                unsafe {
                    if IsIconic(hwnd) != 0 {
                        ShowWindow(hwnd, SW_RESTORE);
                    }
                    SetForegroundWindow(hwnd);
                }
            }
        }
    }
}

enum Row {
    Folder(String),
    Member(Member),
    Hit(Hit),
}

enum MemberTarget {
    Exact(Member),
    Name(String),
}

#[derive(Default)]
struct View {
    project: Option<PathBuf>,
    archive: Option<Arc<Archive>>,
    folder: String,
    query: String,
    rows: Vec<Row>,
    workspace_destination: Option<(PathBuf, crate::file_jobs::Identity)>,
}

#[derive(Clone)]
struct Controller {
    runtime: Handle,
    settings: Option<PathBuf>,
    read_problem: Option<String>,
    projects: Rc<RefCell<Projects>>,
    view: Rc<RefCell<View>>,
    index: Arc<Mutex<Index>>,
    job: Rc<RefCell<Option<Arc<AtomicBool>>>>,
}

impl Controller {
    fn wire(&self, ui: &ArchiveWindow) {
        macro_rules! wire {
            ($callback:ident, |$this:ident, $ui:ident $(, $arg:ident)*| $body:block) => {{
                let $this = self.clone();
                let weak = ui.as_weak();
                ui.$callback(move |$($arg),*| {
                    if let Some($ui) = weak.upgrade() $body
                });
            }};
        }
        wire!(on_filter, |this, ui, text| {
            this.view.borrow_mut().query = text.trim().to_owned();
            if ui.get_browsing() {
                this.render_archive(&ui, None);
            } else {
                this.search(&ui);
            }
        });
        wire!(on_select_row, |this, ui, index| {
            let view = this.view.borrow();
            let member = match view.rows.get(index as usize) {
                Some(Row::Member(member)) => Some(member),
                _ => None,
            };
            ui.set_encrypted(member.is_some_and(|member| member.encrypted));
            ui.set_can_use_member(
                member.is_some()
                    && view
                        .archive
                        .as_ref()
                        .is_some_and(|archive| !archive.duplicates),
            );
        });
        wire!(on_enter_row, |this, ui, index| {
            let view = this.view.borrow();
            match view.rows.get(index as usize) {
                Some(Row::Folder(folder)) => {
                    let folder = folder.clone();
                    drop(view);
                    this.navigate(&ui, folder);
                }
                Some(Row::Hit(hit)) => {
                    let path = hit.archive.path.clone();
                    let member = hit.member.clone();
                    drop(view);
                    this.open_archive(&ui, path, Some(MemberTarget::Exact(member)));
                }
                Some(Row::Member(_)) if !ui.get_encrypted() => {
                    drop(view);
                    this.member_job(&ui, index, String::new(), None);
                }
                _ => {}
            }
        });
        wire!(on_choose_crumb, |this, ui, depth| {
            let folder = this
                .view
                .borrow()
                .folder
                .split('/')
                .take(depth as usize)
                .collect::<Vec<_>>()
                .join("/");
            this.navigate(&ui, folder);
        });
        wire!(on_preview_row, |this, ui, index, password| {
            this.member_job(&ui, index, password.to_string(), None);
        });
        wire!(on_member_to_shelf, |this, ui, index| {
            let view = this.view.borrow();
            if let (Some(archive), Some(Row::Member(member))) =
                (&view.archive, view.rows.get(index as usize))
            {
                if archive
                    .members
                    .iter()
                    .filter(|candidate| candidate.name == member.name && !candidate.folder)
                    .take(2)
                    .count()
                    == 1
                {
                    crate::shelf::add(vec![archive.path.clone()], Some(member.name.clone()));
                    crate::shelf::show(ui.get_dark());
                } else {
                    ui.set_status(
                        "Duplicate member names cannot be saved as a Shelf reference".into(),
                    );
                }
            }
        });
        wire!(on_extract_row, |this, ui, index, password| {
            match folder_setup::choose_titled(
                ui.window(),
                windows::core::w!("Choose where to extract this file"),
            ) {
                Ok(Some(folder)) => {
                    this.member_job(&ui, index, password.to_string(), Some((folder, None)))
                }
                Ok(None) => {}
                Err(error) => ui.set_status(error.to_string().into()),
            }
        });
        wire!(on_extract_to_workspace, |this, ui, index, password| {
            let destination = this.view.borrow().workspace_destination.clone();
            if let Some((destination, expected)) = destination {
                this.member_job(
                    &ui,
                    index,
                    password.to_string(),
                    Some((destination, Some(expected))),
                );
            }
        });
        wire!(on_unpack, |this, ui, test| {
            let start = UNPACK.with_borrow(Clone::clone);
            let path = PathBuf::from(ui.get_location().as_str());
            if let Some(start) = start.filter(|_| path.is_absolute() && this.view.borrow().project.is_none()) {
                ui.set_status(if test { "Testing. The result appears in Transfers" } else { "Extracting. The progress is in Transfers" }.into());
                start(path, test);
            }
        });
        wire!(on_choose_project, |this, ui| {
            match folder_setup::choose_titled(
                ui.window(),
                windows::core::w!("Choose a project to search inside ZIP archives"),
            ) {
                Ok(Some(folder)) => {
                    let mut next = this.projects.borrow().clone();
                    if !next.folders.contains(&folder) {
                        next.folders.push(folder.clone());
                    }
                    if this.save_projects(&ui, next) {
                        this.select_project(&ui, folder);
                    }
                }
                Ok(None) => {}
                Err(error) => ui.set_status(error.to_string().into()),
            }
        });
        wire!(on_remove_project, |this, ui| {
            if let Some(path) = this.view.borrow().project.clone() {
                let mut next = this.projects.borrow().clone();
                next.folders.retain(|folder| *folder != path);
                if !this.save_projects(&ui, next) {
                    return;
                }
            }
            this.projects(&ui);
        });
        wire!(on_open_project, |this, ui, index| {
            let folder = this.projects.borrow().folders.get(index as usize).cloned();
            if let Some(folder) = folder {
                this.select_project(&ui, folder);
            }
        });
        wire!(on_show_projects, |this, ui| {
            this.projects(&ui);
        });
        wire!(on_refresh, |this, ui| {
            let archive = this
                .view
                .borrow()
                .archive
                .as_ref()
                .map(|archive| archive.path.clone());
            if let Some(path) = archive {
                this.open_archive(&ui, path, None);
            } else {
                this.search(&ui);
            }
        });
        wire!(on_cancel, |this, ui| {
            if let Some(token) = this.job.borrow().as_ref() {
                token.store(true, Ordering::Relaxed);
            }
            ui.set_status("Canceling…".into());
        });
        ui.on_dismiss_preview({
            let weak = ui.as_weak();
            move || {
                if let Some(ui) = weak.upgrade() {
                    ui.set_show_preview(false);
                }
            }
        });
        ui.window().on_close_requested({
            let this = self.clone();
            let weak = ui.as_weak();
            move || {
                if let Some(ui) = weak.upgrade() {
                    this.projects(&ui);
                }
                slint::CloseRequestResponse::HideWindow
            }
        });
    }

    fn save_projects(&self, ui: &ArchiveWindow, next: Projects) -> bool {
        if let Some(message) = &self.read_problem {
            ui.set_status(message.as_str().into());
            return false;
        }
        if let Some(path) = &self.settings {
            if let Err(error) = folder_setup::save(path, &next) {
                ui.set_status(format!("Could not save project. {error}").into());
                return false;
            }
        }
        *self.projects.borrow_mut() = next;
        true
    }

    fn reset(&self, ui: &ArchiveWindow) {
        if let Some(token) = self.job.borrow_mut().take() {
            token.store(true, Ordering::Relaxed);
        }
        *self.view.borrow_mut() = View::default();
        ui.set_browsing(false);
        ui.set_busy(false);
        ui.set_crumbs(ModelRc::default());
        ui.set_projects(ModelRc::default());
        ui.set_rows(ModelRc::default());
        ui.set_selected(-1);
        ui.set_status("".into());
        ui.set_location("".into());
        ui.set_workspace_destination("".into());
        ui.set_show_preview(false);
        ui.invoke_reset_input();
    }

    fn projects(&self, ui: &ArchiveWindow) {
        self.reset(ui);
        let index = self.index.clone();
        self.runtime
            .spawn_blocking(move || index.lock().unwrap().clear());
        ui.set_projects(ModelRc::new(VecModel::from(
            self.projects
                .borrow()
                .folders
                .iter()
                .map(|path| path.display().to_string().into())
                .collect::<Vec<_>>(),
        )));
        if let Some(message) = &self.read_problem {
            ui.set_status(message.as_str().into());
        }
    }

    fn select_project(&self, ui: &ArchiveWindow, root: PathBuf) {
        self.reset(ui);
        ui.set_location(root.display().to_string().into());
        self.view.borrow_mut().project = Some(root);
        ui.invoke_focus_query();
        self.search(ui);
    }

    fn search(&self, ui: &ArchiveWindow) {
        let view = self.view.borrow();
        let Some(root) = view.project.clone() else {
            return;
        };
        let query = view.query.clone();
        drop(view);
        let index = self.index.clone();
        let project = root.clone();
        self.run(
            ui,
            "Scanning ZIP member names…",
            move |cancel| index.lock().unwrap().search(&root, &query, cancel),
            move |this, ui, (hits, status)| {
                let rows = hits
                    .iter()
                    .map(|hit| ArchiveRow {
                        name: format!(
                            "{} › {}",
                            hit.archive
                                .path
                                .file_name()
                                .unwrap_or_default()
                                .to_string_lossy(),
                            hit.member.name
                        )
                        .into(),
                        note: hit
                            .archive
                            .path
                            .parent()
                            .and_then(|path| path.strip_prefix(&project).ok())
                            .filter(|path| !path.as_os_str().is_empty())
                            .map_or_else(
                                || "ZIP member".to_owned(),
                                |path| format!("ZIP member · {}", path.display()),
                            )
                            .into(),
                        folder: false,
                    })
                    .collect::<Vec<_>>();
                this.view.borrow_mut().rows = hits.into_iter().map(Row::Hit).collect();
                ui.set_rows(ModelRc::new(VecModel::from(rows)));
                ui.set_selected(-1);
                ui.set_status(status.into());
            },
        );
    }

    fn open_archive(&self, ui: &ArchiveWindow, path: PathBuf, requested: Option<MemberTarget>) {
        self.reset(ui);
        ui.set_browsing(true);
        ui.set_location(path.display().to_string().into());
        ui.invoke_focus_query();
        self.run(
            ui,
            "Reading archive directory…",
            move |cancel| {
                if zip_reader::is_zip(&path) {
                    zip_reader::list(path, cancel)
                } else {
                    system_reader::list(path, cancel)
                }
            },
            move |this, ui, archive| {
                let member = match &requested {
                    Some(MemberTarget::Exact(member)) => Some(member.clone()),
                    Some(MemberTarget::Name(name)) => {
                        let mut matches = archive
                            .members
                            .iter()
                            .filter(|member| !member.folder && member.name == *name);
                        matches.next().filter(|_| matches.next().is_none()).cloned()
                    }
                    None => None,
                };
                let mut view = this.view.borrow_mut();
                if let Some(name) = &member {
                    view.folder = name
                        .name
                        .rsplit_once('/')
                        .map_or("", |(folder, _)| folder)
                        .to_owned();
                }
                view.archive = Some(Arc::new(archive));
                drop(view);
                this.render_archive(ui, member.as_ref());
                if requested.is_some() && ui.get_selected() < 0 {
                    ui.set_status("The saved archive member is unavailable".into());
                }
            },
        );
    }

    fn navigate(&self, ui: &ArchiveWindow, folder: String) {
        let mut view = self.view.borrow_mut();
        view.folder = folder;
        view.query.clear();
        drop(view);
        ui.invoke_reset_input();
        ui.set_show_preview(false);
        self.render_archive(ui, None);
    }

    fn render_archive(&self, ui: &ArchiveWindow, selected: Option<&Member>) {
        let mut view = self.view.borrow_mut();
        let Some(archive) = view.archive.clone() else {
            return;
        };
        let prefix = if view.folder.is_empty() {
            String::new()
        } else {
            format!("{}/", view.folder)
        };
        let terms = view.query.to_lowercase();
        let mut folders = BTreeSet::new();
        let mut files = Vec::new();
        let mut names = HashMap::new();
        for member in &archive.members {
            let Some(child) = member
                .name
                .strip_prefix(&prefix)
                .filter(|child| !child.is_empty())
            else {
                continue;
            };
            let first = child.split('/').next().unwrap_or_default();
            if !first.to_lowercase().contains(&terms) {
                continue;
            }
            if member.folder || child.contains('/') {
                folders.insert(first);
            } else {
                files.push((first, member));
                *names.entry(first).or_insert(0) += 1;
            }
        }
        files.sort_by_cached_key(|(name, member)| (name.to_lowercase(), member.index));
        let mut rows = Vec::new();
        let mut targets = Vec::new();
        for folder in folders {
            rows.push(ArchiveRow {
                name: folder.into(),
                note: "Folder".into(),
                folder: true,
            });
            targets.push(Row::Folder(format!("{prefix}{folder}")));
        }
        let mut selection = -1;
        for (name, member) in files {
            if selected == Some(member) {
                selection = rows.len() as i32;
            }
            let size = crate::format_bytes(member.size);
            let mut note = if member.encrypted {
                format!("Encrypted · {size}")
            } else {
                size
            };
            if names.get(name).is_some_and(|count| *count > 1) {
                note = format!("Entry {} · {note}", member.index + 1);
            }
            rows.push(ArchiveRow {
                name: name.into(),
                note: note.into(),
                folder: false,
            });
            targets.push(Row::Member(member.clone()));
        }
        let mut crumbs = vec!["Root".into()];
        crumbs.extend(
            view.folder
                .split('/')
                .filter(|name| !name.is_empty())
                .map(Into::into),
        );
        let status = if archive.duplicates {
            "Duplicate names in ZIP · Preview and extraction unavailable".into()
        } else if archive.skipped != 0 {
            format!(
                "{} items · {} unsafe or unsupported entries skipped",
                rows.len(),
                archive.skipped
            )
        } else {
            format!("{} items", rows.len())
        };
        view.rows = targets;
        drop(view);
        ui.set_crumbs(ModelRc::new(VecModel::from(crumbs)));
        ui.set_rows(ModelRc::new(VecModel::from(rows)));
        ui.set_selected(selection);
        if selection >= 0 {
            ui.invoke_reveal_selection();
        }
        ui.invoke_select_row(selection);
        ui.set_status(status.into());
    }

    fn member_job(
        &self,
        ui: &ArchiveWindow,
        id: i32,
        password: String,
        destination: Option<(PathBuf, Option<crate::file_jobs::Identity>)>,
    ) {
        if ui.get_busy() {
            return;
        }
        let view = self.view.borrow();
        let (Some(Row::Member(member)), Some(archive)) =
            (view.rows.get(id as usize), view.archive.clone())
        else {
            return;
        };
        let member = member.clone();
        if archive.duplicates {
            return;
        }
        drop(view);
        ui.invoke_clear_password();
        if let Some((destination, expected)) = destination {
            let record = EXTRACTION_RECEIPT.with_borrow(Clone::clone);
            self.run(
                ui,
                "Extracting selected file…",
                move |cancel| {
                    let (output, receipt) = zip_reader::extract_with_receipt(
                        &archive,
                        &member,
                        &password,
                        &destination,
                        expected,
                        cancel,
                    )?;
                    let undoable = receipt.is_some() && record.is_some();
                    if let (Some(record), Some(receipt)) = (record, receipt) {
                        record(receipt);
                    }
                    Ok((output, undoable))
                },
                |_, ui, (output, undoable)| {
                    let suffix = if undoable {
                        ""
                    } else {
                        " · Undo unavailable for this destination"
                    };
                    ui.set_status(
                        format!("Extracted one file to {}{suffix}", output.display()).into(),
                    )
                },
            );
        } else {
            ui.set_show_preview(true);
            ui.set_preview_ready(false);
            ui.set_preview_name(member.name.as_str().into());
            self.run(
                ui,
                "Reading selected member…",
                move |cancel| zip_reader::preview(&archive, &member, &password, cancel),
                |_, ui, loaded| {
                    ui.set_preview_data(loaded.view());
                    ui.set_preview_ready(true);
                    ui.set_status("Preview ready".into());
                },
            );
        }
    }

    fn run<T: Send + 'static>(
        &self,
        ui: &ArchiveWindow,
        status: &str,
        work: impl FnOnce(&AtomicBool) -> anyhow::Result<T> + Send + 'static,
        finish: impl FnOnce(&Self, &ArchiveWindow, T) + Send + 'static,
    ) {
        if let Some(token) = self.job.borrow_mut().take() {
            token.store(true, Ordering::Relaxed);
        }
        let token = Arc::new(AtomicBool::new(false));
        self.job.replace(Some(token.clone()));
        ui.set_busy(true);
        ui.set_status(status.into());
        let weak = ui.as_weak();
        self.runtime.spawn_blocking(move || {
            let result = work(&token);
            let _ = weak.upgrade_in_event_loop(move |ui| {
                let controller = BROWSER
                    .with_borrow(|slot| slot.as_ref().map(|(_, controller)| controller.clone()));
                let Some(controller) = controller else { return };
                let current = controller
                    .job
                    .borrow()
                    .as_ref()
                    .is_some_and(|active| Arc::ptr_eq(active, &token));
                if !current {
                    return;
                }
                controller.job.borrow_mut().take();
                ui.set_busy(false);
                match result {
                    Ok(value) => finish(&controller, &ui, value),
                    Err(error) => {
                        let message = format!("{error:#}");
                        ui.set_status(message.as_str().into());
                        if ui.get_show_preview() && !ui.get_preview_ready() {
                            ui.set_preview_data(PreviewView {
                                kind: PreviewKind::Metadata,
                                status: message.into(),
                                ..PreviewView::default()
                            });
                            ui.set_preview_ready(true);
                        }
                    }
                }
            });
        });
    }
}
