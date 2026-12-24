use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, ModelRc, Timer, TimerMode, VecModel};
use tokio::runtime::Handle;

use crate::{
    file_jobs::{self, Identity},
    DiscoveryRow, DiscoveryWindow, PreviewKind, PreviewView,
};

mod catalog;
mod content;
mod duplicates;
mod ocr;
mod related;


const MAX_SCOPES: usize = 24;
const MAX_CATALOGS: usize = 4;

#[derive(Clone, Copy, Default, Eq, PartialEq)]
enum Mode {
    #[default]
    Content,
    Screenshots,
    Related,
    Duplicates,
    Catalog,
}

impl Mode {
    fn from_tab(tab: i32) -> Self {
        match tab {
            1 => Self::Screenshots,
            2 => Self::Related,
            3 => Self::Duplicates,
            4 => Self::Catalog,
            _ => Self::Content,
        }
    }

    fn tab(self) -> i32 {
        match self {
            Self::Content => 0,
            Self::Screenshots => 1,
            Self::Related => 2,
            Self::Duplicates => 3,
            Self::Catalog => 4,
        }
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    folders: Vec<PathBuf>,
    catalogs: Vec<catalog::Catalog>,
}

#[derive(Clone)]
struct ResultRow {
    display: DiscoveryRow,
    target: Option<(PathBuf, Identity)>,
    /// The name of a file in the archive that is the target.
    member: Option<String>,
    drive: Option<catalog::DriveId>,
}

impl ResultRow {
    fn text(hit: content::Hit, ocr: bool, root: &Path) -> Self {
        let name = display_name(&hit.path);
        let parent = hit
            .path
            .parent()
            .and_then(|path| path.strip_prefix(root).ok())
            .filter(|path| !path.as_os_str().is_empty());
        let prefix = if ocr { "Image text" } else { "Line" };
        let location = parent.map_or_else(String::new, |path| format!(" · {}", path.display()));
        Self {
            display: DiscoveryRow {
                title: name.into(),
                path: hit.path.display().to_string().into(),
                detail: format!("{prefix} {}{location}", hit.line).into(),
                snippet: hit.excerpt.into(),
                openable: true,
            },
            target: Some((hit.path, hit.identity)),
            member: None,
            drive: None,
        }
    }
}

fn display_name(path: &Path) -> String {
    content::visible_text(&path.file_name().unwrap_or_default().to_string_lossy(), 260)
}

struct Cache {
    root: PathBuf,
    identity: Identity,
    language: String,
    index: Arc<content::Index>,
}

impl Cache {
    fn matches(&self, root: &Path, language: &str, identity: Identity) -> bool {
        self.root == root && self.language == language && self.identity.same_object(identity)
    }
}

#[derive(Default)]
struct View {
    mode: Mode,
    scope: Option<usize>,
    hits: Vec<ResultRow>,
    job: Option<Arc<AtomicBool>>,
    text: Option<Arc<Cache>>,
    ocr: Option<Arc<Cache>>,
    generation: u64,
    validating: bool,
}

#[derive(Clone)]
struct Discovery {
    state: Rc<RefCell<View>>,
    settings: Rc<RefCell<Settings>>,
    path: Option<PathBuf>,
    read_error: Option<String>,
    workers: Handle,
    slots: Arc<tokio::sync::Semaphore>,
}

thread_local! {
    static WINDOW: RefCell<Option<(DiscoveryWindow, Discovery, Timer)>> = const { RefCell::new(None) };
}

pub(crate) fn initialize(workers: Handle, path: Option<PathBuf>) -> Result<()> {
    let window = DiscoveryWindow::new()?;
    crate::preview::connect_viewer(&window, |window| window.global::<crate::PreviewHost>());
    let (settings, read_error) = match load(path.as_deref()) {
        Ok(settings) => (settings, None),
        Err(error) => (
            Settings::default(),
            Some(format!("Could not read Find in Files settings · {error:#}")),
        ),
    };
    let initial = (!settings.folders.is_empty()).then_some(0);
    let discovery = Discovery {
        state: Rc::new(RefCell::new(View {
            scope: initial,
            ..View::default()
        })),
        settings: Rc::new(RefCell::new(settings)),
        path,
        read_error,
        workers,
        slots: Arc::new(tokio::sync::Semaphore::new(1)),
    };
    discovery.wire(&window);
    discovery.paint_folders(&window);
    let timer = Timer::default();
    let weak = window.as_weak();
    let checks = discovery.clone();
    timer.start(TimerMode::Repeated, Duration::from_secs(2), move || {
        if let Some(window) = weak.upgrade().filter(|ui| ui.window().is_visible()) {
            checks.check_visible(&window);
        }
    });
    WINDOW.with_borrow_mut(|slot| *slot = Some((window, discovery, timer)));
    Ok(())
}

fn load(path: Option<&Path>) -> Result<Settings> {
    let Some(path) = path else {
        return Ok(Settings::default());
    };
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Settings::default())
        }
        Err(error) => return Err(error.into()),
    };
    let mut settings: Settings = toml::from_str(&text)?;
    settings.folders.retain(|path| path.is_absolute());
    settings.folders.truncate(MAX_SCOPES);
    settings.catalogs.truncate(MAX_CATALOGS);
    Ok(settings)
}

pub(crate) fn open(dark: bool) {
    WINDOW.with_borrow(|slot| {
        if let Some((ui, controller, _)) = slot {
            ui.set_dark(dark);
            if ui.show().is_ok() {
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
                ui.invoke_focus_query();
                if let Some(error) = &controller.read_error {
                    ui.set_status(error.as_str().into());
                } else if ui.get_status().is_empty() {
                    ui.set_status("Searches stay on this PC".into());
                }
            }
        }
    });
}

#[cfg(feature = "desktop-acceptance")]
pub(crate) fn acceptance_scope(path: PathBuf) -> slint::Weak<DiscoveryWindow> {
    WINDOW.with_borrow(|slot| {
        let (ui, controller, _) = slot.as_ref().unwrap();
        controller.add_folder(ui, path);
        ui.as_weak()
    })
}

impl Discovery {
    fn wire(&self, window: &DiscoveryWindow) {
        macro_rules! wire {
            ($name:ident, |$this:ident, $ui:ident $(, $arg:ident)*| $body:block) => {{
                let $this = self.clone();
                let weak = window.as_weak();
                window.$name(move |$($arg),*| {
                    if let Some($ui) = weak.upgrade() $body
                });
            }};
        }
        wire!(on_change_mode, |this, ui, tab| {
            this.clear(&ui, false);
            this.state.borrow_mut().mode = Mode::from_tab(tab);
            ui.set_mode(tab);
            ui.invoke_reset_query();
            if tab == Mode::Catalog.tab() {
                this.search(&ui, "", false, "");
            } else {
                ui.invoke_focus_query();
            }
        });
        wire!(on_add_scope, |this, ui| {
            match crate::folder_setup::choose_titled(
                ui.window(),
                windows::core::w!("Choose a folder for Find in Files"),
            ) {
                Ok(Some(path)) => this.add_folder(&ui, path),
                Ok(None) => {}
                Err(error) => ui.set_status(error.to_string().into()),
            }
        });
        wire!(on_choose_scope, |this, ui, index| {
            if let Ok(index) = usize::try_from(index) {
                if index < this.settings.borrow().folders.len() {
                    this.state.borrow_mut().scope = Some(index);
                    this.clear(&ui, true);
                    this.paint_folders(&ui);
                    ui.set_show_folders(false);
                    ui.invoke_focus_query();
                }
            }
        });
        wire!(on_remove_scope, |this, ui, index| {
            if let Ok(index) = usize::try_from(index) {
                this.remove_folder(&ui, index);
            }
        });
        wire!(on_search, |this, ui, query, rebuild, language| {
            this.search(&ui, query.as_str(), rebuild, language.as_str());
        });
        wire!(on_open_result, |this, ui, index| {
            this.open_result(&ui, index);
        });
        wire!(on_select_row, |this, ui, index| {
            this.preview_row(&ui, index);
        });
        wire!(on_cancel_search, |this, ui| {
            this.clear(&ui, false);
            ui.set_status("Canceled".into());
        });
        wire!(on_scan_catalog, |this, ui| {
            this.capture_catalog(&ui);
        });
        wire!(on_forget_catalog, |this, ui| {
            let mut next = this.settings.borrow().clone();
            next.catalogs.clear();
            match this.save(next) {
                Ok(()) => {
                    this.clear(&ui, false);
                    ui.set_status("Catalog cleared".into());
                }
                Err(error) => ui.set_status(error.to_string().into()),
            }
        });
        let weak = window.as_weak();
        let this = self.clone();
        window.window().on_close_requested(move || {
            if let Some(ui) = weak.upgrade() {
                this.clear(&ui, true);
            }
            slint::CloseRequestResponse::HideWindow
        });
    }

    fn save(&self, next: Settings) -> Result<()> {
        if let Some(error) = &self.read_error {
            anyhow::bail!("{error}");
        }
        if let Some(path) = &self.path {
            crate::folder_setup::save(path, &next)?;
        }
        *self.settings.borrow_mut() = next;
        Ok(())
    }

    fn add_folder(&self, ui: &DiscoveryWindow, path: PathBuf) {
        let mut next = self.settings.borrow().clone();
        let index = match next.folders.iter().position(|known| *known == path) {
            Some(index) => index,
            None => {
                if next.folders.len() == MAX_SCOPES {
                    ui.set_status("Remove a folder before adding another".into());
                    return;
                }
                next.folders.push(path);
                next.folders.len() - 1
            }
        };
        match self.save(next) {
            Ok(()) => {
                self.clear(ui, true);
                self.state.borrow_mut().scope = Some(index);
                self.paint_folders(ui);
                ui.set_show_folders(false);
                ui.set_status("Folder added · Start a search when ready".into());
                ui.invoke_focus_query();
            }
            Err(error) => ui.set_status(error.to_string().into()),
        }
    }

    fn remove_folder(&self, ui: &DiscoveryWindow, index: usize) {
        let mut next = self.settings.borrow().clone();
        if index >= next.folders.len() {
            return;
        }
        next.folders.remove(index);
        if let Err(error) = self.save(next) {
            ui.set_status(error.to_string().into());
            return;
        }
        let active = self.state.borrow().scope;
        self.state.borrow_mut().scope = match active {
            Some(active) if active > index => Some(active - 1),
            Some(active) if active == index => {
                (!self.settings.borrow().folders.is_empty()).then_some(0)
            }
            _ => active,
        };
        self.clear(ui, true);
        self.paint_folders(ui);
        ui.set_status("Folder removed · Cached snippets cleared".into());
    }

    fn root(&self) -> Option<PathBuf> {
        let index = self.state.borrow().scope?;
        self.settings.borrow().folders.get(index).cloned()
    }

    fn paint_folders(&self, ui: &DiscoveryWindow) {
        let settings = self.settings.borrow();
        let paths = settings
            .folders
            .iter()
            .map(|path| path.display().to_string().into())
            .collect::<Vec<_>>();
        ui.set_folders(ModelRc::new(VecModel::from(paths)));
        drop(settings);
        ui.set_scope(self.state.borrow().scope.map_or(-1, |index| index as i32));
        ui.set_scope_path(
            self.root()
                .map_or_else(String::new, |path| path.display().to_string())
                .into(),
        );
    }

    fn clear(&self, ui: &DiscoveryWindow, purge: bool) {
        let mut state = self.state.borrow_mut();
        if let Some(token) = state.job.take() {
            token.store(true, Ordering::Release);
        }
        state.hits.clear();
        state.generation = state.generation.wrapping_add(1);
        state.validating = false;
        if purge {
            state.text.take();
            state.ocr.take();
        }
        drop(state);
        ui.set_selected(-1);
        ui.set_rows(ModelRc::default());
        ui.set_busy(false);
        ui.set_ready(false);
        ui.set_preview(PreviewView::default());
        ui.set_preview_ready(false);
    }

    fn paint(&self, ui: &DiscoveryWindow, hits: Vec<ResultRow>, status: String) {
        let rows = hits
            .iter()
            .map(|hit| hit.display.clone())
            .collect::<Vec<_>>();
        let mut state = self.state.borrow_mut();
        state.hits = hits;
        state.generation = state.generation.wrapping_add(1);
        state.validating = false;
        drop(state);
        ui.set_selected(-1);
        ui.set_rows(ModelRc::new(VecModel::from(rows)));
        ui.set_ready(true);
        ui.set_status(status.into());
    }

    fn search(&self, ui: &DiscoveryWindow, query: &str, rebuild: bool, language: &str) {
        let mode = self.state.borrow().mode;
        let query: String = query.trim().chars().take(512).collect();
        if mode == Mode::Catalog {
            self.search_catalog(ui, query);
            return;
        }
        let Some(root) = self.root() else {
            ui.set_status("Add a folder to search".into());
            return;
        };
        if matches!(mode, Mode::Content | Mode::Related | Mode::Screenshots)
            && query.is_empty()
            && !rebuild
        {
            ui.set_status("Enter a phrase or choose Refresh index".into());
            return;
        }
        if mode == Mode::Duplicates {
            self.run(
                ui,
                "Checking same-size files…",
                move |cancel| {
                    let report = duplicates::review(&root, &query, cancel)?;
                    let status = format!(
                        "{} groups{} · {} read · {} skipped{}",
                        report.groups.len(),
                        if report.archives > 0 { format!(" · {} checked", crate::plural(report.archives, "archive")) } else { String::new() },
                        crate::format_bytes(report.read),
                        report.skipped,
                        if report.partial {
                            " · Partial scope"
                        } else {
                            ""
                        }
                    );
                    let mut hits = Vec::new();
                    for (group_id, group) in report.groups.into_iter().enumerate() {
                        for item in group.files {
                            let name = display_name(&item.path);
                            let kind = if item.alias {
                                "Hard link to the same file"
                            } else if group.copies > 1 {
                                "Verified copy"
                            } else {
                                "Shared file"
                            };
                            hits.push(ResultRow {
                                display: DiscoveryRow {
                                    title: name.into(),
                                    path: item.path.display().to_string().into(),
                                    detail: format!(
                                        "Group {} · {kind} · {}",
                                        group_id + 1,
                                        crate::format_bytes(group.size)
                                    )
                                    .into(),
                                    snippet: "".into(),
                                    openable: true,
                                },
                                target: Some((item.path, item.identity)),
                                member: None,
                                drive: None,
                            });
                        }
                        for item in group.archived {
                            let path = crate::archives::shown(&item.archive, &item.name);
                            hits.push(ResultRow {
                                display: DiscoveryRow {
                                    title: format!("{} › {}", display_name(&item.archive), display_name(&path)).into(),
                                    path: path.display().to_string().into(),
                                    detail: format!(
                                        "Group {} · In an archive, same size and checksum · {}",
                                        group_id + 1,
                                        crate::format_bytes(group.size)
                                    )
                                    .into(),
                                    snippet: "".into(),
                                    openable: true,
                                },
                                target: Some((item.archive, item.identity)),
                                member: Some(item.name),
                                drive: None,
                            });
                        }
                        if hits.len() >= 300 {
                            break;
                        }
                    }
                    hits.truncate(300);
                    Ok((hits, status))
                },
                |this, ui, (hits, status)| this.paint(ui, hits, status),
            );
            return;
        }
        let image = mode == Mode::Screenshots;
        let language = match ocr::language_key(if image { language } else { "" }) {
            Ok(value) => value,
            Err(error) => {
                ui.set_status(error.to_string().into());
                return;
            }
        };
        let prior = {
            let state = self.state.borrow();
            if rebuild {
                None
            } else if image {
                state.ocr.clone()
            } else {
                state.text.clone()
            }
        };
        self.run(
            ui,
            if image {
                "Recognizing images locally…"
            } else {
                "Searching selected folder…"
            },
            move |cancel| {
                let _folder = file_jobs::pin_folders(&root)?;
                let identity = file_jobs::file_identity(&root)?;
                let cache = if let Some(cache) =
                    prior.filter(|cache| cache.matches(&root, &language, identity))
                {
                    cache
                } else {
                    let index = if image {
                        ocr::scan(&root, &language, cancel)?
                    } else {
                        content::Index::build(&root, cancel)?
                    };
                    Arc::new(Cache {
                        root: root.clone(),
                        identity,
                        language,
                        index: Arc::new(index),
                    })
                };
                let started = std::time::Instant::now();
                let hits = if mode == Mode::Related {
                    related::search(&cache.index, &query, cancel)
                } else {
                    cache.index.exact(&query, cancel)
                };
                let status = format!(
                    "{} matches in {} ms · {}{}",
                    hits.len(),
                    started.elapsed().as_millis(),
                    cache.index.status(),
                    if mode == Mode::Related {
                        " · Related search pilot"
                    } else {
                        ""
                    }
                );
                let hits = hits
                    .into_iter()
                    .map(|hit| ResultRow::text(hit, image, &root))
                    .collect();
                Ok((cache, hits, status))
            },
            move |this, ui, (cache, hits, status)| {
                let mut state = this.state.borrow_mut();
                if image {
                    state.ocr = Some(cache);
                } else {
                    state.text = Some(cache);
                }
                drop(state);
                this.paint(ui, hits, status);
            },
        );
    }

    fn capture_catalog(&self, ui: &DiscoveryWindow) {
        let Some(root) = self.root() else { return };
        self.run(
            ui,
            "Reading filenames for the offline catalog…",
            move |cancel| catalog::collect(&root, cancel),
            |this, ui, (record, partial)| {
                let mut next = this.settings.borrow().clone();
                next.catalogs.retain(|prior| !prior.matches(&record));
                if next.catalogs.len() >= MAX_CATALOGS {
                    ui.set_status("Clear the catalog before adding another drive folder".into());
                    return;
                }
                next.catalogs.push(record);
                if let Err(error) = this.save(next) {
                    ui.set_status(error.to_string().into());
                    return;
                }
                this.search_catalog_with_status(
                    ui,
                    String::new(),
                    if partial { " · Partial capture" } else { "" },
                );
            },
        );
    }

    fn search_catalog(&self, ui: &DiscoveryWindow, query: String) {
        self.search_catalog_with_status(ui, query, "");
    }

    fn search_catalog_with_status(
        &self,
        ui: &DiscoveryWindow,
        query: String,
        suffix: &'static str,
    ) {
        let mut catalogs = self.settings.borrow().catalogs.clone();
        self.run(
            ui,
            "Checking cataloged drives…",
            move |cancel| {
                let matches = catalog::search(&mut catalogs, &query, cancel);
                let count = matches.len();
                let offline = matches.iter().filter(|hit| hit.online.is_none()).count();
                let hits = matches
                    .into_iter()
                    .map(|hit| {
                        let last = crate::format_timestamp(hit.last_seen);
                        let status = if hit.online.is_some() {
                            "Available"
                        } else {
                            "Offline or unavailable"
                        };
                        ResultRow {
                            display: DiscoveryRow {
                                title: display_name(&hit.display_path).into(),
                                path: hit.display_path.display().to_string().into(),
                                detail: format!("{status} · {} · Last seen {last}", hit.label)
                                    .into(),
                                snippet: "".into(),
                                openable: hit.online.is_some(),
                            },
                            target: hit.online,
                            member: None,
                            drive: Some(hit.drive),
                        }
                    })
                    .collect();
                Ok((catalogs, hits, count, offline))
            },
            move |this, ui, (catalogs, hits, count, offline)| {
                let update = {
                    let settings = this.settings.borrow();
                    settings
                        .catalogs
                        .iter()
                        .zip(&catalogs)
                        .any(|(before, after)| {
                            before.last_seen / 86_400 != after.last_seen / 86_400
                        })
                };
                if update {
                    let mut next = this.settings.borrow().clone();
                    next.catalogs = catalogs;
                    let _ = this.save(next);
                }
                this.paint(
                    ui,
                    hits,
                    format!("{count} catalog matches · {offline} offline or unavailable{suffix}"),
                );
            },
        );
    }

    fn run<T: Send + 'static>(
        &self,
        ui: &DiscoveryWindow,
        message: &str,
        work: impl FnOnce(&Arc<AtomicBool>) -> Result<T> + Send + 'static,
        finish: impl FnOnce(&Discovery, &DiscoveryWindow, T) + Send + 'static,
    ) {
        self.clear(ui, false);
        let token = Arc::new(AtomicBool::new(false));
        self.state.borrow_mut().job = Some(token.clone());
        ui.set_busy(true);
        ui.set_status(message.into());
        let weak = ui.as_weak();
        let slots = self.slots.clone();
        self.workers.spawn(async move {
            let Ok(slot) = slots.acquire_owned().await else {
                return;
            };
            if token.load(Ordering::Acquire) {
                return;
            }
            let current = token.clone();
            let result = tokio::task::spawn_blocking(move || {
                let _slot = slot;
                work(&current)
            })
            .await
            .unwrap_or_else(|error| Err(error.into()));
            let _ = weak.upgrade_in_event_loop(move |ui| {
                WINDOW.with_borrow(|slot| {
                    let Some((_, this, _)) = slot else { return };
                    let current = this
                        .state
                        .borrow()
                        .job
                        .as_ref()
                        .is_some_and(|active| Arc::ptr_eq(active, &token));
                    if !current {
                        return;
                    }
                    this.state.borrow_mut().job.take();
                    ui.set_busy(false);
                    match result {
                        Ok(value) => finish(this, &ui, value),
                        Err(error) => {
                            let mut state = this.state.borrow_mut();
                            state.text.take();
                            state.ocr.take();
                            ui.set_status(format!("{error:#}").into());
                        }
                    }
                });
            });
        });
    }

    fn open_result(&self, ui: &DiscoveryWindow, index: i32) {
        let row = self.state.borrow().hits.get(index as usize).cloned();
        let Some(ResultRow {
            target: Some((path, expected)),
            drive,
            member,
            ..
        }) = row
        else {
            return;
        };
        if member.is_some() {
            crate::archives::open(path, member);
            return;
        }
        let weak = ui.as_weak();
        self.workers.spawn_blocking(move || {
            let result = (|| {
                let _ancestors =
                    file_jobs::pin_folders(path.parent().context("File has no parent")?)?;
                ensure!(
                    drive
                        .as_ref()
                        .is_none_or(|drive| drive.is_mounted_at(&path)),
                    "The cataloged drive is unavailable"
                );
                let pinned = file_jobs::source_file(&path)?;
                ensure!(
                    Identity::read(&pinned)? == expected,
                    "File changed or access is unavailable"
                );
                crate::workspace::open_from_worker(&path)
                    .map_err(|error| anyhow::anyhow!("{error:?}"))?;
                #[cfg(feature = "desktop-acceptance")]
                crate::desktop_acceptance::record_open(&path);
                Ok::<_, anyhow::Error>(())
            })();
            if let Err(error) = result {
                let _ = weak
                    .upgrade_in_event_loop(move |ui| ui.set_status(format!("{error:#}").into()));
            }
        });
    }

    fn preview_row(&self, ui: &DiscoveryWindow, index: i32) {
        let state = self.state.borrow();
        if state.mode != Mode::Screenshots {
            return;
        }
        let Some((path, expected)) = state
            .hits
            .get(index as usize)
            .and_then(|hit| hit.target.clone())
        else {
            return;
        };
        let generation = state.generation;
        drop(state);
        ui.set_preview_ready(false);
        let weak = ui.as_weak();
        self.workers.spawn_blocking(move || {
            let loaded = (|| {
                let _parents = file_jobs::pin_folders(path.parent()?).ok()?;
                let pinned = file_jobs::source_file(&path).ok()?;
                if Identity::read(&pinned).ok()? != expected {
                    return None;
                }
                crate::preview::load(&path, 24 * 1024 * 1024, &AtomicBool::new(false))
            })();
            let _ = weak.upgrade_in_event_loop(move |ui| {
                WINDOW.with_borrow(|slot| {
                    if let Some((_, this, _)) = slot {
                        if this.state.borrow().generation == generation
                            && ui.get_selected() == index
                        {
                            ui.set_preview(loaded.map_or_else(
                                || PreviewView {
                                    kind: PreviewKind::Metadata,
                                    status: "Image preview unavailable".into(),
                                    ..PreviewView::default()
                                },
                                |loaded| loaded.view(),
                            ));
                            ui.set_preview_ready(true);
                        }
                    }
                })
            });
        });
    }

    fn check_visible(&self, ui: &DiscoveryWindow) {
        let mut state = self.state.borrow_mut();
        if state.validating || state.job.is_some() || state.hits.is_empty() {
            return;
        }
        let checked = state
            .hits
            .iter()
            .filter_map(|row| row.target.clone().map(|target| (target, row.drive.clone())))
            .collect::<Vec<_>>();
        if checked.is_empty() {
            return;
        }
        let generation = state.generation;
        state.validating = true;
        drop(state);
        let weak = ui.as_weak();
        self.workers.spawn_blocking(move || {
            let changed = checked
                .into_iter()
                .filter(|((path, id), drive)| {
                    drive
                        .as_ref()
                        .is_some_and(|drive| !drive.is_mounted_at(path))
                        || content::verified_identity(path).ok() != Some(*id)
                })
                .map(|((path, _), _)| path)
                .collect::<std::collections::HashSet<_>>();
            let _ = weak.upgrade_in_event_loop(move |ui| {
                WINDOW.with_borrow(|slot| {
                    let Some((_, this, _)) = slot else { return };
                    let mut state = this.state.borrow_mut();
                    if state.generation != generation {
                        return;
                    }
                    state.validating = false;
                    if changed.is_empty() {
                        return;
                    }
                    state.text.take();
                    state.ocr.take();
                    let mode = state.mode;
                    let mut hits = std::mem::take(&mut state.hits);
                    drop(state);
                    if mode == Mode::Catalog {
                        for row in &mut hits {
                            if row
                                .target
                                .as_ref()
                                .is_some_and(|(path, _)| changed.contains(path))
                            {
                                row.target = None;
                                row.display.openable = false;
                                row.display.detail =
                                    format!("Unavailable · {}", row.display.detail).into();
                            }
                        }
                    } else {
                        hits.retain(|row| {
                            row.target
                                .as_ref()
                                .is_none_or(|(path, _)| !changed.contains(path))
                        });
                    }
                    this.paint(
                        &ui,
                        hits,
                        "Some results changed or became unavailable · Refresh to check again"
                            .into(),
                    );
                    ui.set_preview(PreviewView::default());
                    ui.set_preview_ready(false);
                })
            });
        });
    }
}
