use std::{
    cell::RefCell,
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use slint::{ComponentHandle, ModelRc, VecModel};
use tokio::{runtime::Handle, sync::Semaphore};
use velocity_core::{
    config::SearchPlacement,
    index_provider::{SearchKind, SearchQuery},
    IndexProvider,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    IsIconic, SetForegroundWindow, ShowWindow, SW_RESTORE,
};

use crate::{
    commands::{self, Action, Commands, Context, Target},
    open_path, OpenError, Theme, WorkspaceCrumb, WorkspacePane, WorkspaceTab, WorkspaceWindow,
};

mod dock;
mod model;
mod sessions;
use model::{Location, Pane, ReadRequest, TabSnapshot, Workspace};
use sessions::Sessions;

thread_local! {
    static DETACHED: RefCell<HashMap<u64, WorkspaceWindow>> = RefCell::default();
}
static NEXT_WINDOW: AtomicU64 = AtomicU64::new(1);

pub(crate) fn for_each_detached(mut update: impl FnMut(&WorkspaceWindow)) {
    DETACHED.with_borrow(|windows| windows.values().for_each(&mut update));
}

struct Services {
    runtime: Handle,
    slots: Arc<Semaphore>,
    index: Arc<dyn IndexProvider>,
    index_revision: AtomicU64,
    sessions: Sessions,
    preview: (bool, u64),
}

#[derive(Clone)]
pub(crate) struct Browser {
    state: Arc<Mutex<Workspace>>,
    services: Arc<Services>,
    detached: Option<u64>,
    positioned: Arc<AtomicBool>,
    commands: Commands,
    dock: dock::Dock,
}

impl Browser {
    pub(crate) fn new(
        ui: &WorkspaceWindow,
        runtime: Handle,
        index: Arc<dyn IndexProvider>,
        path: Option<PathBuf>,
        commands: Commands,
        preview: (bool, u64),
    ) -> Self {
        Self::create(
            ui,
            Arc::new(Services {
                runtime,
                index,
                index_revision: AtomicU64::new(0),
                slots: Arc::new(Semaphore::new(4)),
                sessions: Sessions::new(path),
                preview,
            }),
            None,
            commands,
        )
    }

    fn create(
        ui: &WorkspaceWindow,
        services: Arc<Services>,
        detached: Option<u64>,
        commands: Commands,
    ) -> Self {
        ui.set_preview_enabled(services.preview.0);
        let browser = Self {
            state: Arc::default(),
            dock: dock::Dock::new(services.preview.1),
            services,
            detached,
            positioned: Arc::default(),
            commands,
        };
        browser.wire(ui);
        browser.wire_commands(ui);
        let this = browser.clone();
        let weak = ui.as_weak();
        ui.window().on_close_requested(move || {
            let mut state = this.state.lock().unwrap();
            if let Some(ui) = weak.upgrade() {
                save_scroll(&ui, &mut state);
                ui.set_preview_shown(false);
            }
            state.close_all();
            this.dock.cancel();
            this.release_window();
            if this.detached.is_none() {
                let weak = weak.clone();
                slint::Timer::single_shot(Duration::ZERO, move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.invoke_return_to_search();
                    }
                });
            }
            slint::CloseRequestResponse::HideWindow
        });
        browser
    }

    fn release_window(&self) {
        if let Some(id) = self.detached {
            slint::Timer::single_shot(Duration::ZERO, move || {
                DETACHED.with_borrow_mut(|windows| {
                    windows.remove(&id);
                });
            });
        }
    }

    pub(crate) fn open_tab(&self, ui: &WorkspaceWindow, path: PathBuf, dark: bool) -> bool {
        ui.set_dark(dark);
        self.add_tab(ui, TabSnapshot::at(Location::folder(path)));
        self.show_window(ui)
    }

    pub(crate) fn show_sessions(&self, ui: &WorkspaceWindow, dark: bool, query: &str) -> bool {
        ui.set_dark(dark);
        if self.state.lock().unwrap().active().is_none() {
            let query = query.trim();
            let location = if query.is_empty() {
                std::env::var_os("USERPROFILE")
                    .map(PathBuf::from)
                    .filter(|path| path.is_absolute())
                    .map(Location::folder)
                    .unwrap_or(Location::Indexed)
            } else {
                Location::Indexed
            };
            let mut tab = TabSnapshot::at(location);
            tab.panes[0].history[0].query = query.into();
            self.add_tab(ui, tab);
        }
        show_sessions(ui, &self.services.sessions);
        self.show_window(ui)
    }

    fn show_window(&self, ui: &WorkspaceWindow) -> bool {
        let foreground = crate::window_placement::foreground_window();
        if let Err(error) = ui.show() {
            tracing::error!(%error, "Could not show the browsing workspace");
            return false;
        }
        if !self.positioned.swap(true, Ordering::Relaxed) {
            ui.window().set_size(slint::LogicalSize::new(1080., 690.));
            crate::window_placement::position(
                ui.window(),
                foreground,
                SearchPlacement::ActiveMonitor,
            );
            let weak = ui.as_weak();
            slint::Timer::single_shot(Duration::from_millis(75), move || {
                if let Some(ui) = weak.upgrade().filter(|ui| ui.window().is_visible()) {
                    crate::window_placement::position(
                        ui.window(),
                        foreground,
                        SearchPlacement::ActiveMonitor,
                    );
                }
            });
        }
        if let Some(hwnd) = crate::window_placement::window_handle(ui.window()) {
            unsafe {
                if IsIconic(hwnd) != 0 {
                    ShowWindow(hwnd, SW_RESTORE);
                }
                SetForegroundWindow(hwnd);
            }
        }
        true
    }

    pub(crate) fn index_published(&self, ui: &WorkspaceWindow, revision: u64) {
        if self
            .services
            .index_revision
            .swap(revision, Ordering::Relaxed)
            != revision
        {
            ui.invoke_index_published();
            for_each_detached(WorkspaceWindow::invoke_index_published);
        }
    }

    fn add_tab(&self, ui: &WorkspaceWindow, tab: TabSnapshot) {
        self.edit(ui, |state| state.new_tab(tab));
        self.present(ui, None);
        ui.invoke_focus_list();
    }

    fn edit<T>(&self, ui: &WorkspaceWindow, action: impl FnOnce(&mut Workspace) -> T) -> T {
        let mut state = self.state.lock().unwrap();
        save_scroll(ui, &mut state);
        action(&mut state)
    }

    fn present(&self, ui: &WorkspaceWindow, refresh: Option<usize>) {
        let mut requests = Vec::new();
        {
            let mut state = self.state.lock().unwrap();
            let index = state.active;
            let Some(tab) = state.active_mut() else {
                let was_visible = ui.window().is_visible();
                let _ = ui.hide();
                ui.set_preview_shown(false);
                self.dock.cancel();
                self.release_window();
                if was_visible && self.detached.is_none() {
                    ui.invoke_return_to_search();
                }
                return;
            };
            let count = if tab.split { 2 } else { 1 };
            let revision = self.services.index_revision.load(Ordering::Relaxed);
            for (slot, pane) in tab.panes.iter_mut().take(count).enumerate() {
                if pane.needs_read() || refresh == Some(slot) {
                    pane.index_revision = revision;
                    requests.push(pane.read(tab.id));
                } else if pane.view().location == Location::Indexed
                    && !pane.view().query.is_empty()
                    && pane.index_revision != revision
                {
                    requests.push(pane.reload_index(tab.id, revision));
                }
            }
            paint_tab(ui, tab);
            self.visit_active(tab);
            ui.set_tabs(ModelRc::new(VecModel::from(
                state.tabs.iter().map(tab_label).collect::<Vec<_>>(),
            )));
            ui.invoke_reveal_tab(index as i32);
            ui.set_can_reopen(!state.closed.is_empty());
            self.dock.update(ui, &state, &self.services.runtime);
        }
        for request in requests {
            self.load(ui, request);
        }
    }

    fn load(&self, ui: &WorkspaceWindow, request: ReadRequest) {
        let (weak, state, services) = (ui.as_weak(), self.state.clone(), self.services.clone());
        let (dock, runtime) = (self.dock.clone(), self.services.runtime.clone());
        self.services.runtime.spawn(async move {
            let key = request.key;
            let listing = if request.view.location == Location::Indexed {
                if request.view.query.trim().is_empty() {
                    Ok(model::Listing {
                        entries: vec![],
                        partial: false,
                    })
                } else {
                    services
                        .index
                        .search(SearchQuery {
                            scope: None,
                            text: request.view.query,
                            max_results: 1_000,
                            offset: 0,
                            kind: SearchKind::All,
                        })
                        .await
                        .map(|results| model::indexed(results, request.descending))
                        .map_err(io::Error::other)
                }
            } else {
                let Ok(slot) = services.slots.clone().acquire_owned().await else {
                    return;
                };
                if request.cancelled.load(Ordering::Acquire) {
                    return;
                }
                tokio::task::spawn_blocking(move || {
                    let _slot = slot;
                    model::list(&request)
                })
                .await
                .unwrap_or_else(|error| Err(io::Error::other(error)))
            };
            let _ = weak.upgrade_in_event_loop(move |ui| {
                let mut state = state.lock().unwrap();
                if let Some(tab) = state.active_mut().filter(|tab| tab.id == key.tab) {
                    for (slot, pane) in tab
                        .panes
                        .iter_mut()
                        .take(if tab.split { 2 } else { 1 })
                        .enumerate()
                    {
                        if pane.key(tab.id) == key && !pane.entries.is_empty() {
                            pane.set_scroll(ui.invoke_pane_scroll(slot as i32));
                        }
                    }
                }
                if let Some(slot) = state.complete(key, listing) {
                    let tab = state.active().unwrap();
                    paint_pane(&ui, &tab.panes[slot], slot, true);
                    dock.update(&ui, &state, &runtime);
                }
            });
        });
    }

    fn navigate(&self, ui: &WorkspaceWindow, action: impl FnOnce(&mut Pane) -> bool) -> bool {
        let slot = self.edit(ui, |state| {
            let tab = state.active_mut()?;
            action(tab.active_mut()).then_some(tab.active)
        });
        if let Some(slot) = slot {
            self.present(ui, Some(slot));
            ui.invoke_focus_list();
        }
        slot.is_some()
    }

    fn wire(&self, ui: &WorkspaceWindow) {
        macro_rules! handle {
            ($event:ident, |$owner:ident, $window:ident $(, $arg:ident)*| $body:block) => {{
                let ($owner, weak) = (self.clone(), ui.as_weak());
                ui.$event(move |$($arg),*| {
                    let Some($window) = weak.upgrade() else { return };
                    $body
                });
            }};
        }
        handle!(on_new_tab, |this, ui| {
            let location = this
                .state
                .lock()
                .unwrap()
                .active()
                .map(|tab| tab.active().view().location.clone())
                .unwrap_or(Location::Indexed);
            this.add_tab(&ui, TabSnapshot::at(location));
        });
        handle!(on_new_search, |this, ui| {
            this.add_tab(&ui, TabSnapshot::at(Location::Indexed));
        });
        handle!(on_duplicate_tab, |this, ui| {
            let tab = this.edit(&ui, |state| state.active().map(model::Tab::snapshot));
            if let Some(tab) = tab {
                this.add_tab(&ui, tab);
            }
        });
        handle!(on_reopen_tab, |this, ui| {
            let closed = this.state.lock().unwrap().closed.pop();
            if let Some(tab) = closed {
                this.add_tab(&ui, tab);
            }
        });
        handle!(on_detach_tab, |this, ui| {
            this.detach(&ui);
        });
        handle!(on_activate_tab, |this, ui, id| {
            this.edit(&ui, |state| state.activate(id));
            this.present(&ui, None);
            ui.invoke_focus_list();
        });
        handle!(on_cycle_tab, |this, ui, backwards| {
            this.edit(&ui, |state| state.cycle(backwards));
            this.present(&ui, None);
            ui.invoke_focus_list();
        });
        handle!(on_move_tab, |this, ui, left| {
            this.edit(&ui, |state| state.move_tab(left));
            this.present(&ui, None);
            ui.invoke_focus_list();
        });
        handle!(on_close_tab, |this, ui, id| {
            this.edit(&ui, |state| state.close(id));
            this.present(&ui, None);
            ui.invoke_focus_list();
        });
        handle!(on_toggle_split, |this, ui| {
            this.edit(&ui, |state| {
                if !state.split() {
                    if let Some(tab) = state.active_mut() {
                        tab.split = false;
                        tab.active = 0;
                    }
                }
            });
            this.present(&ui, None);
            ui.invoke_focus_list();
        });
        handle!(on_activate_pane, |this, ui, slot| {
            let changed = this.edit(&ui, |state| {
                let Some(tab) = state.active_mut() else {
                    return false;
                };
                let slot = slot as usize;
                if slot == tab.active || slot > usize::from(tab.split) {
                    return false;
                }
                tab.active = slot;
                true
            });
            if changed {
                let state = this.state.lock().unwrap();
                paint_navigation(&ui, state.active().unwrap());
                this.visit_active(state.active().unwrap());
                this.dock.update(&ui, &state, &this.services.runtime);
            }
        });
        handle!(on_show_other, |this, ui| {
            this.show_other(&ui);
        });
        handle!(on_go_back, |this, ui| {
            this.navigate(&ui, Pane::back);
        });
        handle!(on_go_forward, |this, ui| {
            this.navigate(&ui, Pane::forward);
        });
        handle!(on_go_up, |this, ui| {
            this.navigate(&ui, |pane| {
                let Some(parent) = pane
                    .view()
                    .location
                    .path()
                    .and_then(Path::parent)
                    .filter(|path| path.is_absolute())
                else {
                    return false;
                };
                pane.visit(parent.to_path_buf());
                true
            });
        });
        handle!(on_refresh, |this, ui| {
            this.navigate(&ui, |_| true);
        });
        handle!(on_enter_address, |this, ui, address| {
            let path = PathBuf::from(address.trim());
            if path.is_absolute() {
                ui.invoke_close_address();
                this.navigate(&ui, |pane| {
                    pane.visit(path);
                    true
                });
            } else {
                this.problem(&ui, "Enter an absolute folder path".into());
            }
        });
        handle!(on_enter_crumb, |this, ui, index| {
            this.navigate(&ui, |pane| {
                let Some(path) = pane.view().location.path().and_then(|path| {
                    crumbs(path)
                        .get(index as usize)
                        .map(|path| path.to_path_buf())
                }) else {
                    return false;
                };
                pane.visit(path);
                true
            });
        });
        handle!(on_change_sort, |this, ui| {
            this.navigate(&ui, |pane| {
                pane.descending = !pane.descending;
                true
            });
        });
        handle!(on_apply_filter, |this, ui, query, recursive| {
            this.navigate(&ui, |pane| pane.filter(query.trim().to_owned(), recursive));
        });
        handle!(on_clear_filter, |this, ui| {
            this.navigate(&ui, Pane::clear_filter);
        });
        handle!(on_select_row, |this, ui, index| {
            let mut state = this.state.lock().unwrap();
            if let Some(tab) = state.active_mut() {
                let slot = tab.active;
                tab.active_mut().select(index as usize);
                paint_pane(&ui, tab.active(), slot, false);
            }
            this.dock.update(&ui, &state, &this.services.runtime);
        });
        handle!(on_mark_row, |this, ui, index| {
            this.edit(&ui, |state| {
                if let Some(tab) = state.active_mut() {
                    let slot = tab.active;
                    tab.active_mut().toggle_mark(index as usize);
                    paint_pane(&ui, tab.active(), slot, true);
                }
            });
        });
        handle!(on_toggle_preview, |this, ui| {
            if ui.get_preview_enabled() {
                ui.set_preview_shown(!ui.get_preview_shown());
                let state = this.state.lock().unwrap();
                this.dock.update(&ui, &state, &this.services.runtime);
                ui.invoke_focus_list();
            }
        });
        handle!(on_open_row, |this, ui, index| {
            this.open_row(&ui, index as usize);
        });
        handle!(on_refresh_workspaces, |this, ui| {
            show_sessions(&ui, &this.services.sessions);
        });
        handle!(on_index_published, |this, ui| {
            if ui.window().is_visible()
                && [ui.get_first(), ui.get_second()]
                    .iter()
                    .enumerate()
                    .any(|(slot, pane)| {
                        (slot == 0 || ui.get_split()) && pane.indexed && !pane.query.is_empty()
                    })
            {
                this.edit(&ui, |_| ());
                this.present(&ui, None);
            }
        });
        handle!(on_save_workspace, |this, ui, name| {
            this.save(&ui, name.trim().to_owned());
        });
        handle!(on_load_workspace, |this, ui, name| {
            match this.services.sessions.get(name.as_str()) {
                Ok(snapshot) => {
                    this.edit(&ui, |state| state.restore(snapshot));
                    this.present(&ui, None);
                    ui.set_session_message(format!("Opened {name}").into());
                    ui.invoke_focus_list();
                }
                Err(error) => ui.set_session_message(error.into()),
            }
        });
    }

    fn visit_active(&self, tab: &model::Tab) {
        if let Some(path) = tab.active().view().location.path() {
            self.commands.visit(path);
        }
    }

    fn wire_commands(&self, ui: &WorkspaceWindow) {
        let state = self.state.clone();
        let this = self.clone();
        commands::wire(
            ui,
            self.commands.clone(),
            move |ui| {
                let state = state.lock().unwrap();
                let tab = state.active();
                Context {
                    workspace: true,
                    split: tab.is_some_and(|tab| tab.split),
                    files: tab.is_some_and(|tab| {
                        let pane = tab.active();
                        pane.selected().is_some()
                            || pane
                                .entries
                                .iter()
                                .any(|entry| pane.view().marks.contains(&entry.path))
                    }),
                    preview: ui.get_preview_enabled(),
                    tabs: state
                        .tabs
                        .iter()
                        .map(|tab| {
                            let label = tab_label(tab);
                            (label.id, label.name.to_string(), label.address.to_string())
                        })
                        .collect(),
                }
            },
            move |ui, target| match target {
                Target::Tab(id) => ui.invoke_activate_tab(id),
                Target::Folder(path) => {
                    this.navigate(ui, |pane| {
                        pane.visit(path);
                        true
                    });
                }
                Target::Action(action) => match action {
                    Action::SwitchPane => {
                        ui.invoke_activate_pane(1 - ui.get_active_pane());
                        ui.invoke_focus_list();
                    }
                    Action::Preview => ui.invoke_toggle_preview(),
                    Action::Mark => ui.invoke_mark_row(ui.get_selected_row()),
                    Action::Split => ui.invoke_toggle_split(),
                    Action::NewTab => ui.invoke_new_tab(),
                    Action::CloseTab => ui.invoke_close_tab(ui.get_active_tab()),
                    Action::SearchTab => ui.invoke_new_search(),
                    Action::ReopenTab => ui.invoke_reopen_tab(),
                    Action::DuplicateTab => ui.invoke_duplicate_tab(),
                    Action::DetachTab => ui.invoke_detach_tab(),
                    Action::MoveTabLeft => ui.invoke_move_tab(true),
                    Action::MoveTabRight => ui.invoke_move_tab(false),
                    Action::Reveal => ui.invoke_show_other(),
                    Action::CopyPath | Action::CopyName | Action::OpenContaining => {
                        this.file_command(ui, action)
                    }
                    _ => {}
                },
            },
        );
    }

    fn file_command(&self, ui: &WorkspaceWindow, action: Action) {
        let (paths, cursor) = {
            let state = self.state.lock().unwrap();
            let Some(tab) = state.active() else { return };
            let pane = tab.active();
            let cursor = pane
                .selected()
                .map(|index| pane.entries[index].path.as_path());
            let paths = pane.view().marks.paths(
                |path| pane.entries.iter().any(|entry| entry.path == path),
                cursor,
            );
            (paths, cursor.map(Path::to_path_buf))
        };
        if paths.is_empty() {
            return;
        }
        let weak = ui.as_weak();
        self.services.runtime.spawn_blocking(move || {
            if let Some(notice) = commands::file_action(action, paths, cursor) {
                let _ = weak.upgrade_in_event_loop(move |ui| ui.set_action_notice(notice.into()));
            }
        });
    }

    fn detach(&self, ui: &WorkspaceWindow) {
        let new = match WorkspaceWindow::new() {
            Ok(window) => window,
            Err(error) => {
                self.problem(ui, format!("Could not open a window · {error}"));
                return;
            }
        };
        let tab = self.edit(ui, |state| {
            let id = state.active()?.id;
            state.remove(id)
        });
        let Some(tab) = tab else { return };
        let id = NEXT_WINDOW.fetch_add(1, Ordering::Relaxed);
        let browser = Self::create(&new, self.services.clone(), Some(id), self.commands.clone());
        new.set_dark(ui.get_dark());
        let source = ui.global::<Theme>();
        let target = new.global::<Theme>();
        target.set_high_contrast(source.get_high_contrast());
        target.set_reduce_motion(source.get_reduce_motion());
        target.set_text_scale(source.get_text_scale());
        target.set_system_canvas(source.get_system_canvas());
        target.set_system_ink(source.get_system_ink());
        target.set_system_highlight(source.get_system_highlight());
        target.set_system_highlight_ink(source.get_system_highlight_ink());
        browser.add_tab(&new, tab);
        self.present(ui, None);
        browser.show_window(&new);
        new.invoke_focus_list();
        DETACHED.with_borrow_mut(|windows| {
            windows.insert(id, new);
        });
    }

    fn show_other(&self, ui: &WorkspaceWindow) {
        let slot = self.edit(ui, |state| {
            let tab = state.active_mut().filter(|tab| tab.split)?;
            let pane = tab.active();
            let entry = pane.entries.get(pane.selected()?)?;
            let path = entry.path.clone();
            let target = 1 - tab.active;
            let other = &mut tab.panes[target];
            if let Some(parent) = path.parent().filter(|path| path.is_absolute()) {
                other.visit(parent.to_path_buf());
                other.highlight(path);
            } else {
                other.visit(path);
            }
            Some(target)
        });
        if let Some(slot) = slot {
            self.present(ui, Some(slot));
        }
    }

    fn open_row(&self, ui: &WorkspaceWindow, index: usize) {
        let target = self.state.lock().unwrap().active().and_then(|tab| {
            let pane = tab.active();
            let entry = pane.entries.get(index)?;
            Some((pane.key(tab.id), entry.path.clone(), entry.row.folder))
        });
        let Some((key, path, folder)) = target else {
            return;
        };
        if folder {
            self.navigate(ui, |pane| {
                pane.visit(path);
                true
            });
            return;
        }
        let (weak, state) = (ui.as_weak(), self.state.clone());
        self.services.runtime.spawn_blocking(move || {
            let problem = match open_from_worker(&path) {
                Ok(()) => {
                    #[cfg(feature = "desktop-acceptance")]
                    crate::desktop_acceptance::record_open(&path);
                    return;
                }
                Err(OpenError::Missing) => "This item is no longer available".into(),
                Err(OpenError::Other(error)) => error,
            };
            let _ = weak.upgrade_in_event_loop(move |ui| {
                let mut state = state.lock().unwrap();
                if let Some(tab) = state
                    .active_mut()
                    .filter(|tab| tab.active().key(tab.id) == key)
                {
                    let slot = tab.active;
                    tab.active_mut().problem = problem;
                    paint_pane(&ui, tab.active(), slot, false);
                }
            });
        });
    }

    fn problem(&self, ui: &WorkspaceWindow, problem: String) {
        if let Some(tab) = self.state.lock().unwrap().active_mut() {
            let slot = tab.active;
            tab.active_mut().problem = problem;
            paint_pane(ui, tab.active(), slot, false);
        }
    }

    fn save(&self, ui: &WorkspaceWindow, name: String) {
        if name.is_empty() || name.chars().count() > 80 || name.chars().any(char::is_control) {
            ui.set_session_message("Enter a workspace name of 1–80 characters".into());
            return;
        }
        let snapshot = self.edit(ui, |state| state.snapshot());
        if snapshot.tabs.is_empty() {
            return;
        }
        let (weak, sessions) = (ui.as_weak(), self.services.sessions.clone());
        self.services.runtime.spawn_blocking(move || {
            let message = sessions.save(name, snapshot).unwrap_or_else(|error| error);
            let _ = weak.upgrade_in_event_loop(move |ui| {
                show_sessions(&ui, &sessions);
                ui.set_session_message(message.into());
            });
        });
    }
}

pub(crate) fn open_from_worker(path: &Path) -> Result<(), OpenError> {
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok() }
        .map_err(|error| OpenError::Other(error.to_string()))?;
    let result = open_path(path);
    unsafe {
        CoUninitialize();
    }
    result
}

fn save_scroll(ui: &WorkspaceWindow, state: &mut Workspace) {
    if let Some(tab) = state.active_mut() {
        let count = if tab.split { 2 } else { 1 };
        for (slot, pane) in tab.panes.iter_mut().take(count).enumerate() {
            if (!pane.loading() || !pane.entries.is_empty()) && pane.problem.is_empty() {
                pane.set_scroll(ui.invoke_pane_scroll(slot as i32));
            }
        }
    }
}

fn tab_label(tab: &model::Tab) -> WorkspaceTab {
    let visit = tab.active().view();
    let (name, address) = match visit.location.path() {
        Some(path) => (
            path.file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy()
                .into_owned(),
            display(path),
        ),
        None if visit.query.is_empty() => ("Search".into(), "Indexed search".into()),
        None => (
            visit.query.clone(),
            format!("Indexed search · {}", visit.query),
        ),
    };
    WorkspaceTab {
        id: tab.id,
        name: name.into(),
        address: address.into(),
    }
}

fn display(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn crumbs(path: &Path) -> Vec<&Path> {
    let mut paths: Vec<_> = path.ancestors().filter(|part| part.is_absolute()).collect();
    paths.reverse();
    paths
}

fn paint_tab(ui: &WorkspaceWindow, tab: &model::Tab) {
    paint_navigation(ui, tab);
    paint_pane(ui, &tab.panes[0], 0, true);
    if tab.split {
        paint_pane(ui, &tab.panes[1], 1, true);
    }
}

fn paint_navigation(ui: &WorkspaceWindow, tab: &model::Tab) {
    let pane = tab.active();
    let path = pane.view().location.path();
    ui.set_active_tab(tab.id);
    ui.set_active_pane(tab.active as i32);
    ui.set_split(tab.split);
    ui.set_can_back(pane.can_back());
    ui.set_can_forward(pane.can_forward());
    ui.set_can_up(path.and_then(Path::parent).is_some_and(Path::is_absolute));
    ui.set_crumbs(ModelRc::new(VecModel::from(
        path.map(crumbs)
            .unwrap_or_default()
            .into_iter()
            .map(|path| WorkspaceCrumb {
                name: path
                    .file_name()
                    .unwrap_or(path.as_os_str())
                    .to_string_lossy()
                    .into_owned()
                    .into(),
                address: display(path).into(),
            })
            .collect::<Vec<_>>(),
    )));
    ui.invoke_show_address(path.map(display).unwrap_or_default().into());
}

fn paint_pane(ui: &WorkspaceWindow, pane: &Pane, slot: usize, rows_changed: bool) {
    let previous = if slot == 0 {
        ui.get_first()
    } else {
        ui.get_second()
    };
    let visit = pane.view();
    let scope = match &visit.location {
        Location::Indexed => "Indexed search",
        Location::Folder { .. } if visit.recursive => "Folder and subfolders",
        Location::Folder { .. } => "Current folder",
    };
    let selected = pane.selected();
    let status = if pane.loading() {
        let action = if pane.entries.is_empty() {
            "Loading…"
        } else {
            "Updating…"
        };
        format!("{scope} · {action}")
    } else if visit.location == Location::Indexed && visit.query.is_empty() {
        "Enter a query to search indexed files".into()
    } else {
        let count = pane.entries.len();
        let marked = pane
            .entries
            .iter()
            .filter(|entry| visit.marks.contains(&entry.path))
            .count();
        let selection = if marked > 0 {
            format!(" · {marked} marked")
        } else {
            selected.map_or_else(String::new, |index| {
                format!(" · Selected {}", pane.entries[index].row.name)
            })
        };
        let partial = if pane.partial {
            " · Partial listing"
        } else {
            ""
        };
        format!(
            "{scope} · {count} {}{partial}{selection}",
            if count == 1 { "item" } else { "items" }
        )
    };
    let model = WorkspacePane {
        location: visit
            .location
            .path()
            .map(display)
            .unwrap_or_default()
            .into(),
        scope: scope.into(),
        query: visit.query.as_str().into(),
        status: status.into(),
        problem: pane.problem.as_str().into(),
        indexed: visit.location == Location::Indexed,
        recursive: visit.recursive,
        loading: pane.loading(),
        descending: pane.descending,
        selected: selected.map_or(-1, |index| index as i32),
        rows: if rows_changed {
            ModelRc::new(VecModel::from(
                pane.entries
                    .iter()
                    .map(|entry| {
                        let mut row = entry.row.clone();
                        row.marked = visit.marks.contains(&entry.path);
                        row
                    })
                    .collect::<Vec<_>>(),
            ))
        } else {
            previous.rows
        },
    };
    if slot == 0 {
        ui.set_first(model);
    } else {
        ui.set_second(model);
    }
    if rows_changed {
        let offset = if pane.loading() && pane.entries.is_empty() {
            0.
        } else {
            pane.scroll()
        };
        ui.invoke_restore_pane_scroll(slot as i32, offset);
    }
}

fn show_sessions(ui: &WorkspaceWindow, sessions: &Sessions) {
    match sessions.names() {
        Ok(names) => ui.set_saved(ModelRc::new(VecModel::from(
            names
                .into_iter()
                .map(slint::SharedString::from)
                .collect::<Vec<_>>(),
        ))),
        Err(error) => ui.set_session_message(error.into()),
    }
}
