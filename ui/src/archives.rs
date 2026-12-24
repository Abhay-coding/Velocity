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

use crate::{folder_setup, workspace::Drag, ArchiveRow, ArchiveWindow, PreviewKind, PreviewView};

mod browse;
mod disc;
pub(crate) mod edit;
mod formats;
mod member_index;
mod names;
pub(crate) mod pack;
mod secret;
mod zipfile;
pub(crate) use formats::{opens, recognises};
pub(crate) use secret::Secret;

pub(crate) fn valid_filename(name: &str) -> bool {
    !name.contains(['/', '\\']) && browse::safe_name(name)
}
mod engines;
mod system_reader;
pub(crate) mod tree;
pub(crate) mod unpack;
/// Files that were taken out of an archive wait in folders with this name.
const HOLD: &str = "velocity-open-";

use member_index::{Hit, Index, Projects};
use browse::{Archive, Member};
use edit::Change;
use unpack::Switches;

thread_local! {
    static BROWSER: RefCell<Option<(ArchiveWindow, Controller)>> = const { RefCell::new(None) };
    static CHANGE: RefCell<Option<Changer>> = const { RefCell::new(None) };
    static UNPACK: RefCell<Option<Unpacker>> = const { RefCell::new(None) };
    static EXTRACTION_RECEIPT: RefCell<Option<ReceiptHandler>> = const { RefCell::new(None) };
}

type Changer = Rc<dyn Fn(PathBuf, Change, Secret, Option<tempfile::TempDir>)>;

/// Changes of a ZIP run in the transfer queue too.
pub(crate) fn change_with(start: impl Fn(PathBuf, Change, Secret, Option<tempfile::TempDir>) + 'static) {
    CHANGE.with_borrow_mut(|slot| *slot = Some(Rc::new(start)));
}

/// Called when such a change ended, well or not.
pub(crate) fn changed(archive: &Path, message: &str) {
    let pair = BROWSER.with_borrow(|slot| slot.as_ref().map(|(ui, controller)| (ui.clone_strong(), controller.clone())));
    if let Some((ui, controller)) = pair {
        controller.reload(&ui, archive, message.to_owned());
    }
}

type Unpacker = std::rc::Rc<dyn Fn(PathBuf, bool, Secret)>;

/// Whole archives run in the transfer queue of the main window.
pub(crate) fn unpack_with(start: impl Fn(PathBuf, bool, Secret) + 'static) {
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
    formats::by_name(path).is_some()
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
            // The window itself exists a moment after it is shown.
            let weak = ui.as_weak();
            slint::Timer::single_shot(std::time::Duration::from_millis(60), move || {
                if let Some(ui) = weak.upgrade() {
                    controller.accept_files(&ui);
                }
            });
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
    /// Kept while the archive is open.
    secret: Secret,
    /// What goes on as soon as the password is right.
    wanted: Option<Wanted>,
    /// A change that waits for a new name, a yes or a choice.
    question: Option<Asked>,
}

enum Asked {
    Rename(String),
    Delete(String),
    Add(Vec<PathBuf>, Option<tempfile::TempDir>),
}

enum Wanted {
    Open(PathBuf, Option<MemberTarget>),
    Member(PathBuf, i32, Destination),
}

/// Where a file goes, and which folder that was. None shows a preview.
type Destination = Option<(PathBuf, Option<crate::file_jobs::Identity>)>;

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
            ui.set_can_use_member(member.is_some());
        });
        wire!(on_add_files, |this, ui, paste| {
            if paste {
                match crate::workspace::copied_files() {
                    Ok(Some((paths, _))) => this.add_files(&ui, paths, None),
                    Ok(None) => ui.set_status("The clipboard contains no files".into()),
                    Err(_) => ui.set_status("Another app is using the clipboard. Try to paste again".into()),
                }
                return;
            }
            match folder_setup::choose_existing_file(ui.window(), windows::core::w!("Choose a file to add")) {
                Ok(Some(path)) => this.add_files(&ui, vec![path], None),
                Ok(None) => {}
                Err(error) => ui.set_status(error.to_string().into()),
            }
        });
        wire!(on_change_row, |this, ui, index, delete| {
            this.ask_change(&ui, index, delete);
        });
        wire!(on_answer, |this, ui, text| {
            this.answer(&ui, text.trim());
        });
        wire!(on_drop_question, |this, ui| {
            this.view.borrow_mut().question = None;
            ui.set_question(0);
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
                Some(Row::Member(_)) => {
                    drop(view);
                    this.member_job(&ui, index, None);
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
        wire!(on_preview_row, |this, ui, index| {
            this.member_job(&ui, index, None);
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
        wire!(on_extract_row, |this, ui, index| {
            match folder_setup::choose_titled(
                ui.window(),
                windows::core::w!("Choose where to extract this file"),
            ) {
                Ok(Some(folder)) => {
                    this.member_job(&ui, index, Some((folder, None)))
                }
                Ok(None) => {}
                Err(error) => ui.set_status(error.to_string().into()),
            }
        });
        wire!(on_extract_to_workspace, |this, ui, index| {
            let destination = this.view.borrow().workspace_destination.clone();
            if let Some((destination, expected)) = destination {
                this.member_job(&ui, index, Some((destination, Some(expected))));
            }
        });
        wire!(on_unlock, |this, ui, password| {
            this.unlock(&ui, Secret::new(&password));
        });
        wire!(on_leave_locked, |this, ui| {
            ui.set_prompt(false);
            this.view.borrow_mut().wanted = None;
            if let Some(token) = this.job.borrow().as_ref() {
                token.store(true, Ordering::Relaxed);
            }
            ui.set_status("The archive stays locked".into());
        });
        wire!(on_unpack, |this, ui, test| {
            let start = UNPACK.with_borrow(Clone::clone);
            let path = PathBuf::from(ui.get_location().as_str());
            if let Some(start) = start.filter(|_| path.is_absolute() && this.view.borrow().project.is_none()) {
                ui.set_status(if test { "Testing. The result appears in Transfers" } else { "Extracting. The progress is in Transfers" }.into());
                let secret = this.view.borrow().secret.clone();
                start(path, test, secret);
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
        ui.set_prompt(false);
        ui.set_question(0);
        ui.set_can_change(false);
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
        self.read_archive(ui, path, requested);
    }

    fn ask_password(&self, ui: &ArchiveWindow, wanted: Wanted, wrong: bool) {
        let text = match wanted {
            Wanted::Open(..) => "Its file names are hidden too. Enter the password to see what is inside.",
            Wanted::Member(..) => "Enter the password to open this file. It is kept only while this archive is open.",
        };
        self.view.borrow_mut().wanted = Some(wanted);
        ui.set_prompt_text(text.into());
        ui.set_prompt_wrong(wrong);
        ui.set_prompt(true);
        ui.set_status("Waiting for the password".into());
    }

    fn unlock(&self, ui: &ArchiveWindow, secret: Secret) {
        let path = match &self.view.borrow().wanted {
            Some(Wanted::Open(path, _) | Wanted::Member(path, ..)) => path.clone(),
            None => return ui.set_prompt(false),
        };
        ui.set_prompt_wrong(false);
        self.run(
            ui,
            "Checking the password…",
            move |cancel| {
                let switches = Switches { cancel: cancel.clone(), secret: secret.clone(), ..Switches::default() };
                Ok((unpack::fits(&path, &switches)?, secret))
            },
            |this, ui, (fits, secret)| {
                if !fits {
                    ui.set_prompt_wrong(true);
                    ui.set_status("That password is not right".into());
                    return;
                }
                let mut view = this.view.borrow_mut();
                view.secret = secret;
                let wanted = view.wanted.take();
                drop(view);
                ui.set_prompt(false);
                match wanted {
                    Some(Wanted::Open(path, requested)) => this.read_archive(ui, path, requested),
                    Some(Wanted::Member(_, id, destination)) => this.member_job(ui, id, destination),
                    None => {}
                }
            },
        );
    }

    fn read_archive(&self, ui: &ArchiveWindow, path: PathBuf, requested: Option<MemberTarget>) {
        let secret = self.view.borrow().secret.clone();
        let place = path.clone();
        self.run(
            ui,
            "Reading the archive…",
            move |cancel| {
                let switches = Switches { cancel: cancel.clone(), secret, ..Switches::default() };
                match browse::list(path.clone(), &switches) {
                    Ok(archive) => Ok(Some((archive, edit::editable(&path)))),
                    // Hidden names look like damage until the password is known.
                    Err(_) if matches!(unpack::fits(&path, &switches), Ok(false)) => Ok(None),
                    Err(error) => Err(error),
                }
            },
            move |this, ui, archive| {
                let Some((archive, editable)) = archive else {
                    return this.ask_password(ui, Wanted::Open(place, requested), false);
                };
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
                ui.set_can_change(editable);
                this.render_archive(ui, member.as_ref());
                if requested.is_some() && ui.get_selected() < 0 {
                    ui.set_status("The saved archive member is unavailable".into());
                }
            },
        );
    }

    /// Shows what the archive holds now, in the same folder.
    fn reload(&self, ui: &ArchiveWindow, path: &Path, message: String) {
        let view = self.view.borrow();
        if view.archive.as_ref().is_none_or(|archive| archive.path != path) {
            return;
        }
        let secret = view.secret.clone();
        drop(view);
        let path = path.to_owned();
        self.run(
            ui,
            "Reading the archive…",
            move |cancel| {
                let switches = Switches { cancel: cancel.clone(), secret, ..Switches::default() };
                Ok((browse::list(path.clone(), &switches)?, edit::editable(&path)))
            },
            move |this, ui, (archive, editable)| {
                let mut view = this.view.borrow_mut();
                while !view.folder.is_empty() {
                    let inside = format!("{}/", view.folder);
                    if archive.members.iter().any(|member| member.name == view.folder || member.name.starts_with(&inside)) {
                        break;
                    }
                    view.folder = view.folder.rsplit_once('/').map(|(folder, _)| folder.to_owned()).unwrap_or_default();
                }
                view.archive = Some(Arc::new(archive));
                drop(view);
                ui.set_can_change(editable);
                ui.set_show_preview(false);
                this.render_archive(ui, None);
                ui.set_status(message.into());
            },
        );
    }

    fn accept_files(&self, ui: &ArchiveWindow) {
        let (this, weak) = (self.clone(), ui.as_weak());
        crate::workspace::accept_files(ui.window(), move |drag| {
            let Some(ui) = weak.upgrade() else { return false };
            let ready = ui.get_can_change() && !ui.get_busy() && !ui.get_prompt() && ui.get_question() == 0;
            match drag {
                Drag::Over => {
                    let folder = this.view.borrow().folder.clone();
                    let place = folder.rsplit('/').next().filter(|name| !name.is_empty()).unwrap_or("this archive").to_owned();
                    ui.set_drop_hint(if ready { format!("Add to {place}") } else { String::new() }.into());
                }
                Drag::Left => ui.set_drop_hint("".into()),
                Drag::Dropped(Ok((hold, paths))) => this.add_files(&ui, paths, hold),
                Drag::Dropped(Err(error)) => ui.set_status(format!("Could not take these temporary files · {error}").into()),
            }
            ready
        });
    }

    fn add_files(&self, ui: &ArchiveWindow, mut paths: Vec<PathBuf>, hold: Option<tempfile::TempDir>) {
        if !ui.get_can_change() || ui.get_busy() {
            return;
        }
        let view = self.view.borrow();
        let Some(archive) = view.archive.clone() else { return };
        let clashes = edit::clashes(archive.members.iter().map(|member| member.name.as_str()), &paths, &view.folder);
        drop(view);
        paths.retain(|path| *path != archive.path);
        if paths.is_empty() {
            return ui.set_status("An archive cannot go into itself".into());
        }
        let text = match (clashes, paths.as_slice()) {
            (0, _) => return self.change(ui, |inside| Change::Add { paths, inside, replace: false }, hold),
            (1, [path]) => format!("{} is already in this folder of the archive.", path.file_name().unwrap_or_default().to_string_lossy()),
            (1, _) => "One of these names is already in this folder of the archive.".into(),
            _ => format!("{clashes} of these names are already in this folder of the archive."),
        };
        self.view.borrow_mut().question = Some(Asked::Add(paths, hold));
        ui.set_question_text(text.into());
        ui.set_question(3);
    }

    fn ask_change(&self, ui: &ArchiveWindow, index: i32, delete: bool) {
        if !ui.get_can_change() || ui.get_busy() {
            return;
        }
        let mut view = self.view.borrow_mut();
        let (name, folder) = match view.rows.get(index as usize) {
            Some(Row::Folder(name)) => (name.clone(), true),
            Some(Row::Member(member)) => (member.name.clone(), false),
            _ => return,
        };
        let last = name.rsplit('/').next().unwrap_or_default().to_owned();
        if delete {
            let what = if folder { format!("the folder {last} and everything in it") } else { last };
            ui.set_question_text(format!("This removes {what} from the archive. Velocity keeps a backup of the original archive beside it.").into());
            view.question = Some(Asked::Delete(name));
        } else {
            ui.set_question_text(last.into());
            view.question = Some(Asked::Rename(name));
        }
        drop(view);
        ui.set_question(if delete { 2 } else { 1 });
    }

    fn answer(&self, ui: &ArchiveWindow, text: &str) {
        if let Some(Asked::Rename(_)) = &self.view.borrow().question {
            if !valid_filename(text) {
                return ui.set_question_problem("Windows cannot use this name".into());
            }
        }
        ui.set_question(0);
        let Some(asked) = self.view.borrow_mut().question.take() else { return };
        match asked {
            Asked::Rename(from) => {
                let to = from.rsplit_once('/').map_or_else(|| text.to_owned(), |(folder, _)| format!("{folder}/{text}"));
                if to != from {
                    self.change(ui, |_| Change::Rename { from, to }, None);
                }
            }
            Asked::Delete(name) => self.change(ui, |_| Change::Delete(vec![name]), None),
            Asked::Add(paths, hold) => self.change(ui, |inside| Change::Add { paths, inside, replace: text == "replace" }, hold),
        }
    }

    fn change(&self, ui: &ArchiveWindow, change: impl FnOnce(String) -> Change, hold: Option<tempfile::TempDir>) {
        let view = self.view.borrow();
        let (Some(archive), Some(start)) = (view.archive.clone(), CHANGE.with_borrow(Clone::clone)) else { return };
        let (change, secret) = (change(view.folder.clone()), view.secret.clone());
        drop(view);
        ui.set_status("Changing the archive. The progress is in Transfers".into());
        start(archive.path.clone(), change, secret, hold);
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
            let size = member.size.map_or_else(|| "Size known after unpacking".to_owned(), crate::format_bytes);
            let mut note = if member.encrypted {
                format!("Locked · {size}")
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
        let items = if rows.len() == 1 { "1 item".to_owned() } else { format!("{} items", rows.len()) };
        let status = match archive.skipped {
            0 => items,
            count => format!("{items} · {count} left out as links or unsafe names"),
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
        destination: Destination,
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
        let secret = view.secret.clone();
        drop(view);
        if member.encrypted && secret.is_empty() {
            return self.ask_password(ui, Wanted::Member(archive.path.clone(), id, destination), false);
        }
        let switches = move |cancel: &Arc<AtomicBool>| Switches { cancel: cancel.clone(), secret, ..Switches::default() };
        if let Some((destination, expected)) = destination {
            let record = EXTRACTION_RECEIPT.with_borrow(Clone::clone);
            self.run(
                ui,
                "Extracting selected file…",
                move |cancel| {
                    let (output, receipt) = browse::extract_with_receipt(
                        &archive,
                        &member,
                        &switches(cancel),
                        &destination,
                        expected,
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
                "Reading the file…",
                move |cancel| browse::preview(&archive, &member, &switches(cancel)),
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
        work: impl FnOnce(&Arc<AtomicBool>) -> anyhow::Result<T> + Send + 'static,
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
