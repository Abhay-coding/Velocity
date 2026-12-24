use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};

use slint::{ComponentHandle, ModelRc, VecModel};
use tokio::runtime::Handle;

use crate::{folder_setup, ArchiveRow, ArchiveWindow};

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
pub(crate) use zipfile::small as small_zip;

pub(crate) fn valid_filename(name: &str) -> bool {
    !name.contains(['/', '\\']) && browse::safe_name(name)
}
mod engines;
mod system_reader;
pub(crate) mod tree;
pub(crate) mod unpack;
/// Files that were taken out of an archive wait in folders with this name.
pub(crate) const HOLD: &str = "velocity-open-";

use member_index::{Hit, Index, Projects};

thread_local! {
    static BROWSER: RefCell<Option<(ArchiveWindow, Controller)>> = const { RefCell::new(None) };
    static OPEN: RefCell<Option<Opener>> = const { RefCell::new(None) };
}

type Opener = Rc<dyn Fn(PathBuf, Option<String>)>;

/// Archives open in a tab of the main window, with one of their files selected when it has a name.
pub(crate) fn open_with(open: impl Fn(PathBuf, Option<String>) + 'static) {
    OPEN.with_borrow_mut(|slot| *slot = Some(Rc::new(open)));
}

pub(crate) fn open(path: PathBuf, member: Option<String>) {
    if let Some(open) = OPEN.with_borrow(Clone::clone) {
        open(path, member);
    }
}

pub(crate) fn initialize(runtime: Handle, settings: Option<PathBuf>) -> anyhow::Result<()> {
    let ui = ArchiveWindow::new()?;
    runtime.spawn_blocking(tree::sweep);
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

#[derive(Default)]
struct View {
    project: Option<PathBuf>,
    query: String,
    hits: Vec<Hit>,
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
            this.search(&ui);
        });
        wire!(on_enter_row, |this, _ui, index| {
            let hit = this.view.borrow().hits.get(index as usize).map(|hit| (hit.archive.path.clone(), hit.member.name.clone()));
            if let Some((path, member)) = hit {
                open(path, Some(member));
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
            this.search(&ui);
        });
        wire!(on_cancel, |this, ui| {
            if let Some(token) = this.job.borrow().as_ref() {
                token.store(true, Ordering::Relaxed);
            }
            ui.set_status("Canceling…".into());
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
        ui.set_busy(false);
        ui.set_projects(ModelRc::default());
        ui.set_rows(ModelRc::default());
        ui.set_selected(-1);
        ui.set_status("".into());
        ui.set_location("".into());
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
                    })
                    .collect::<Vec<_>>();
                this.view.borrow_mut().hits = hits;
                ui.set_rows(ModelRc::new(VecModel::from(rows)));
                ui.set_selected(-1);
                ui.set_status(status.into());
            },
        );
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
                    Err(error) => ui.set_status(format!("{error:#}").into()),
                }
            });
        });
    }
}
