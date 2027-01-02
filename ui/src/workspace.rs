use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use slint::{ComponentHandle, Image, Model, ModelRc, VecModel};
use tokio::{runtime::Handle, sync::Semaphore};
use velocity_core::{
    config::SearchPlacement,
    IndexProvider,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    IsIconic, SetForegroundWindow, ShowWindow, SW_RESTORE,
};

use crate::{
    commands::{self, Action, Commands, Context, Target},
    open_path, shell_open, ArchiveView, FileCommand, FolderView, OpenError, PhoneView, Theme, WorkspacePane,
    WorkspacePlace, WorkspaceTab, WorkspaceWindow,
};

mod archive;
mod batch_dialog;
mod cascade;
pub(crate) use thumbnails::card_picture;
pub(crate) mod decorations;
mod box_select;
mod clipboard;
mod compress;
mod context_menu;
mod convert;
mod dock;
mod drag;
mod duplicates;
#[cfg(test)]
mod explorer_habits;
mod favorites;
pub(crate) mod folder_tools;
mod here;
mod home;
mod lines;
mod file_commands;
mod found;
mod handed;
mod model;
mod panes;
mod phones;
mod peek;
mod recycle_shot;
mod paired_devices;
mod photos;
pub(crate) mod devices;
pub(crate) mod hidden;
mod places;
#[cfg(any(test, feature = "desktop-acceptance"))]
pub(crate) mod pretend_bin;
pub(crate) mod quick;
mod queue;
pub(crate) mod recycle_bin;
pub(crate) use recycle_bin::{in_bin_since, undelete, undelete_exact};
mod rename_batch;
mod search_menu;
pub(crate) use drag::{data_object, shell_items};
pub(crate) use places::home_folder;
mod resume;
mod sessions;
mod shelf;
mod sizes;
mod tab_drag;
mod tags;
pub(crate) use tags::moved;
mod toolbar;
mod thumbnails;
mod transfers;
use model::{Location, Pane, ReadRequest, SortBy, TabSnapshot, ViewMode, Workspace};
use sessions::Sessions;

#[cfg(feature = "desktop-acceptance")]
pub(crate) use {drag::rehearse, thumbnails::REQUESTS as THUMBNAIL_REQUESTS};

thread_local! {
    static DETACHED: RefCell<HashMap<u64, WorkspaceWindow>> = RefCell::default();
}
const INDEXED: u8 = 0;
const SCANNING: u8 = 1;
/// Nothing can be found yet.
const FIRST_SCAN: u8 = 2;
static NEXT_WINDOW: AtomicU64 = AtomicU64::new(1);

pub(crate) fn for_each_detached(mut update: impl FnMut(&WorkspaceWindow)) {
    DETACHED.with_borrow(|windows| windows.values().for_each(&mut update));
}

pub(crate) fn downloads_address() -> Option<PathBuf> {
    places::downloads_address()
}

struct Services {
    runtime: Handle,
    slots: Arc<Semaphore>,
    index: Arc<dyn IndexProvider>,
    index_revision: AtomicU64,
    /// How far the index is.
    indexing: AtomicU8,
    sessions: Sessions,
    preview: (bool, u64),
    keeper: Arc<resume::Keeper>,
    transfers: Arc<transfers::State>,
}

#[derive(Default)]
pub(crate) struct Picked {
    pub folder: Option<PathBuf>,
    /// With true for a folder.
    pub items: Vec<(PathBuf, bool)>,
}

#[derive(Clone)]
pub(crate) struct Browser {
    state: Arc<Mutex<Workspace>>,
    services: Arc<Services>,
    detached: Option<u64>,
    primary: slint::Weak<WorkspaceWindow>,
    positioned: Arc<AtomicBool>,
    commands: Commands,
    dock: dock::Dock,
    places: Arc<Mutex<Vec<places::Place>>>,
    thumbnails: thumbnails::Thumbnails,
    peek: Rc<RefCell<Option<peek::Request>>>,
    sizes: sizes::Sizes,
    dialogs: batch_dialog::Dialogs,
    review_plan: Arc<Mutex<Option<transfers::Plan>>>,
    renaming: Arc<Mutex<Option<PathBuf>>>,
    asking: Rc<RefCell<Option<Answer>>>,
    /// Items whose tags are open.
    tagging: Rc<RefCell<Vec<PathBuf>>>,
    keep: Rc<slint::Timer>,
    /// The letters typed to find an item, and when the last one came.
    typed: Rc<RefCell<(String, std::time::Instant)>>,
}

/// True is the button that the question is about, false the other one.
type Answer = Box<dyn FnOnce(&Browser, &WorkspaceWindow, bool)>;

impl Browser {
    pub(crate) fn new(
        ui: &WorkspaceWindow,
        runtime: Handle,
        index: Arc<dyn IndexProvider>,
        path: Option<PathBuf>,
        commands: Commands,
        preview: (bool, u64),
    ) -> Self {
        tags::open(path.as_ref().map(|file| file.with_file_name("tags.toml")));
        Self::create(
            ui,
            Arc::new(Services {
                runtime,
                index,
                index_revision: AtomicU64::new(0),
                indexing: AtomicU8::new(INDEXED),
                slots: Arc::new(Semaphore::new(4)),
                keeper: Arc::new(resume::Keeper::new(path.as_ref().map(|file| file.with_file_name("last-session.toml")))),
                sessions: Sessions::new(path),
                preview,
                transfers: Arc::default(),
            }),
            None,
            commands,
            ui.as_weak(),
        )
    }

    fn create(
        ui: &WorkspaceWindow,
        services: Arc<Services>,
        detached: Option<u64>,
        commands: Commands,
        primary: slint::Weak<WorkspaceWindow>,
    ) -> Self {
        ui.set_preview_enabled(services.preview.0);
        let browser = Self {
            state: Arc::default(),
            dock: dock::Dock::new(services.preview.1),
            thumbnails: thumbnails::Thumbnails::new(services.preview.1),
            peek: Rc::default(),
            sizes: Default::default(),
            dialogs: Default::default(),
            review_plan: Arc::default(),
            renaming: Arc::default(),
            asking: Rc::default(),
            tagging: Rc::default(),
            keep: Rc::default(),
            typed: Rc::new(RefCell::new((String::new(), std::time::Instant::now()))),
            places: Arc::default(),
            services,
            detached,
            primary,
            positioned: Arc::default(),
            commands,
        };
        crate::preview::connect_viewer(ui, |ui| ui.global::<crate::PreviewHost>());
        let weak = ui.as_weak();
        let queued = Rc::new(Cell::new(false));
        ui.on_quick_changed(move || {
            if queued.replace(true) {
                return;
            }
            // Property evaluation can happen while Windows is building the
            // accessibility tree. Showing a window there reenters AccessKit.
            let (weak, queued) = (weak.clone(), queued.clone());
            slint::Timer::single_shot(Duration::ZERO, move || {
                queued.set(false);
                if let Some(ui) = weak.upgrade() {
                    crate::quick_look::sync(&ui);
                }
            });
        });
        browser.services.keeper.follow(&browser.state);
        browser.wire(ui);
        browser.wire_context_menu(ui);
        browser.wire_file_commands(ui);
        browser.wire_folder_tools(ui);
        ui.set_detached(detached.is_some());
        browser.refresh_places(ui);
        browser.wire_transfers(ui);
        browser.wire_dialogs(ui);
        browser.wire_packing(ui);
        crate::explorer_menu::wire(ui);
        crate::options::wire(ui);
        browser.wire_clean_up(ui);
        browser.wire_recycle_shot(ui);
        browser.wire_device_share(ui);
        let weak = ui.as_weak();
        ui.global::<crate::FileDesk>().on_open_bookmarks(move || {
            if let Some(ui) = weak.upgrade() { crate::bookmarks::open(ui.get_dark()); }
        });
        browser.wire_drag(ui);
        browser.wire_peek(ui);
        browser.wire_shelf(ui);
        browser.wire_tab_drag(ui);
        browser.wire_home(ui);
        browser.wire_archives(ui);
        browser.wire_phones(ui);
        browser.wire_questions(ui);
        browser.wire_places(ui);
        browser.wire_box(ui);
        browser.wire_tags(ui);
        browser.wire_toolbar(ui);
        // The primary window routes commands and close requests for both views in main.
        if detached.is_none() {
            // The listener lives as long as the window it repaints.
            let this = browser.clone();
            browser.commands.on_change(move || this.each_window(|ui| this.paint_toolbar(ui)));
            return browser;
        }
        browser.wire_commands(ui);
        let this = browser.clone();
        let weak = ui.as_weak();
        ui.window().on_close_requested(move || {
            let mut state = this.state.lock().unwrap();
            let ui = weak.upgrade();
            if let Some(ui) = ui.as_ref() {
                save_scroll(ui, &mut state);
                ui.set_preview_shown(false);
                ui.set_quick_files(false);
            }
            state.close_all();
            this.dock.cancel(ui.as_ref(), &this.services.runtime);
            this.release_window();
            slint::CloseRequestResponse::HideWindow
        });
        browser
    }

    fn wire_questions(&self, ui: &WorkspaceWindow) {
        let desk = ui.global::<crate::FileDesk>();
        let (weak, this) = (ui.as_weak(), self.clone());
        desk.on_answer(move |yes| {
            let action = this.asking.borrow_mut().take();
            let Some(ui) = weak.upgrade() else { return };
            ui.global::<crate::FileDesk>().set_question("".into());
            if let Some(action) = action.filter(|_| yes) {
                action(&this, &ui, true);
            }
        });
        let (weak, this) = (ui.as_weak(), self.clone());
        desk.on_answer_other(move || {
            let action = this.asking.borrow_mut().take();
            let Some(ui) = weak.upgrade() else { return };
            ui.global::<crate::FileDesk>().set_question("".into());
            if let Some(action) = action {
                action(&this, &ui, false);
            }
        });
        let (weak, this) = (ui.as_weak(), self.clone());
        desk.on_find_copies(move || {
            if let Some(ui) = weak.upgrade() {
                this.find_copies(&ui);
            }
        });
        let (weak, this) = (ui.as_weak(), self.clone());
        desk.on_bin_action(move |action| {
            if let Some(ui) = weak.upgrade() {
                this.bin_action(&ui, action);
            }
        });
    }

    /// Asks before something that cannot be undone. Cancel has the focus.
    fn ask(&self, ui: &WorkspaceWindow, text: &str, button: &str, action: impl FnOnce(&Browser, &WorkspaceWindow) + 'static) {
        self.put_question(ui, text, button, "", false, Box::new(|this, ui, _| action(this, ui)));
    }

    /// Asks about something that can be done safely. The button that does it has the focus.
    fn offer(&self, ui: &WorkspaceWindow, text: &str, button: &str, action: impl FnOnce(&Browser, &WorkspaceWindow) + 'static) {
        self.put_question(ui, text, button, "", true, Box::new(|this, ui, _| action(this, ui)));
    }

    /// Offers two ways to go on. The action gets true for the first one.
    fn ask_either(&self, ui: &WorkspaceWindow, text: &str, button: &str, other: &str, action: impl FnOnce(&Browser, &WorkspaceWindow, bool) + 'static) {
        self.put_question(ui, text, button, other, true, Box::new(action));
    }

    fn put_question(&self, ui: &WorkspaceWindow, text: &str, button: &str, other: &str, mild: bool, action: Answer) {
        *self.asking.borrow_mut() = Some(action);
        let desk = ui.global::<crate::FileDesk>();
        desk.set_question_button(button.into());
        desk.set_question_other(other.into());
        desk.set_question_mild(mild);
        desk.set_question(text.into());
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

    /// Shows a folder that Windows asked for, or This PC. A tab that has it already comes to the front.
    pub(crate) fn browse(&self, ui: &WorkspaceWindow, folder: Option<PathBuf>) {
        crate::tour::close(ui);
        let location = folder.map_or(Location::Computer, Location::folder);
        let open = self.state.lock().unwrap().tabs.iter().find(|tab| !tab.split && tab.active().view().location == location).map(|tab| tab.id);
        match open {
            Some(id) => ui.invoke_activate_tab(id),
            None => self.add_tab(ui, TabSnapshot::at(location)),
        }
        self.show_window(ui);
    }

    pub(crate) fn handoff(&self, ui: &WorkspaceWindow, target: crate::integration::Handoff) {
        use crate::integration::Handoff;
        match target {
            Handoff::Browse(None) => self.home(ui),
            Handoff::Browse(folder) => self.browse(ui, folder),
            Handoff::Reveal(item) => {
                crate::tour::close(ui);
                self.reveal(ui, item);
                self.show_window(ui);
            }
        }
    }

    /// What Windows+E shows: Home, ready for a search, or the last tab for somebody who asked for that. Somebody who
    /// chooses a file for another app stays there.
    pub(crate) fn home(&self, ui: &WorkspaceWindow) {
        crate::tour::close(ui);
        if crate::options::key_continues() {
            let (open, closed) = {
                let mut state = self.state.lock().unwrap();
                let open = state.active().is_some();
                (open, if open { None } else { state.closed.pop() })
            };
            let found = open || closed.is_some();
            if let Some(tab) = closed {
                self.add_tab(ui, tab);
            }
            if found {
                self.show_window(ui);
                return;
            }
        }
        if ui.global::<crate::PickDesk>().get_active() {
            self.browse(ui, None);
        } else {
            ui.invoke_show_home();
        }
    }

    /// Opens the folder of an item in a new tab and selects the item.
    fn reveal(&self, ui: &WorkspaceWindow, path: PathBuf) {
        let Some(folder) = path.parent().map(Path::to_owned) else { return };
        self.add_tab(ui, TabSnapshot::at(Location::folder(folder.clone())));
        file_commands::arrive(&self.state, &folder, vec![path], false);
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
        self.typed.borrow_mut().0.clear();
        ui.invoke_begin_browsing();
        if self.detached.is_none() {
            self.refresh_places(ui);
            self.look_for_devices();
            return true;
        }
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
        ui.global::<crate::FileDesk>().invoke_window_shown();
        crate::glass::dress(ui);
        crate::frame::install(ui);
        if let Some(hwnd) = crate::window_placement::window_handle(ui.window()) {
            unsafe {
                if IsIconic(hwnd) != 0 {
                    ShowWindow(hwnd, SW_RESTORE);
                }
                SetForegroundWindow(hwnd);
            }
        }
        self.refresh_places(ui);
        self.look_for_devices();
        true
    }

    /// Called several times a second.
    pub(crate) fn index_published(&self, ui: &WorkspaceWindow, revision: u64, scanning: bool, searchable: bool) {
        let stage = if !scanning { INDEXED } else if searchable { SCANNING } else { FIRST_SCAN };
        self.services.indexing.store(stage, Ordering::Relaxed);
        for_each_detached(|window| window.set_index_scanning(scanning));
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
        ui.invoke_begin_browsing();
        self.edit(ui, |state| state.new_tab(tab));
        self.present(ui, None);
        ui.invoke_focus_list();
    }

    fn edit<T>(&self, ui: &WorkspaceWindow, action: impl FnOnce(&mut Workspace) -> T) -> T {
        let mut state = self.state.lock().unwrap();
        save_scroll(ui, &mut state);
        let before = state.place();
        let done = action(&mut state);
        if state.place() != before {
            // Letters typed in one folder must not count in the next.
            self.typed.borrow_mut().0.clear();
        }
        done
    }

    fn show_hidden(&self, ui: &WorkspaceWindow, shown: bool) {
        if let Err(error) = self.commands.show_hidden(shown) {
            return ui.set_action_notice(error.into());
        }
        // Every window has its own tabs.
        self.each_window(|ui| ui.invoke_read_folders_again());
        ui.set_action_notice(if shown { "Hidden items are shown" } else { "Hidden items are out of sight" }.into());
    }

    fn present(&self, ui: &WorkspaceWindow, refresh: Option<usize>) {
        ui.set_action_notice("".into());
        let mut requests = Vec::new();
        {
            let mut state = self.state.lock().unwrap();
            let index = state.active;
            let Some(tab) = state.active_mut() else {
                ui.set_tabs(ModelRc::default());
                ui.set_active_tab(-1);
                if self.detached.is_some() {
                    let _ = ui.hide();
                }
                ui.set_preview_shown(false);
                ui.set_quick_files(false);
                self.dock.cancel(Some(ui), &self.services.runtime);
                self.release_window();
                if self.detached.is_none() && ui.get_browsing() {
                    ui.invoke_return_to_search();
                }
                return;
            };
            let count = tab.visible();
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
            if tab.panes.iter().take(count).any(|pane| pane.view().location == Location::Home) {
                self.refresh_home(ui);
            }
            // Tabs that stay are kept, or one that is dragged right now would lose the pointer.
            let labels = state.tabs.iter().map(tab_label).collect();
            ui.set_tabs(crate::models::with_rows(ui.get_tabs(), |model| crate::models::sync(model, labels, |old: &WorkspaceTab, new| old.id == new.id)));
            ui.invoke_reveal_tab(index as i32);
            ui.set_can_reopen(!state.closed.is_empty());
            self.dock.update(ui, &state, &self.services.runtime);
        }
        for request in requests {
            self.load(ui, request);
        }
        (0..model::MAX_PANES).for_each(|slot| self.measure_pane(ui, slot));
        self.tidy_archives();
        self.follow_phones();
    }

    fn load(&self, ui: &WorkspaceWindow, request: ReadRequest) {
        let (weak, state, services) = (ui.as_weak(), self.state.clone(), self.services.clone());
        let (dock, runtime) = (self.dock.clone(), self.services.runtime.clone());
        let early = (ui.as_weak(), self.state.clone());
        self.services.runtime.spawn(async move {
            let key = request.key;
            let listing = if request.view.location == Location::Indexed {
                if request.view.query.trim().is_empty() || services.indexing.load(Ordering::Relaxed) == FIRST_SCAN {
                    // The results come as soon as the first drive is ready.
                    Ok(model::Listing::default())
                } else {
                    services
                        .index
                        .search(here::query(request.view.query, None))
                        .await
                        .map(|results| model::indexed(results, request.descending, &request.layout))
                        .map_err(|error| match error {
                            velocity_core::VelocityError::InvalidQuery(advice) => io::Error::new(io::ErrorKind::InvalidInput, advice),
                            error => io::Error::other(error),
                        })
                }
            } else {
                let known = here::known(&*services.index, &request).await
                    .map(|results| model::indexed(results, request.descending, &request.layout));
                let Ok(slot) = services.slots.clone().acquire_owned().await else {
                    return;
                };
                if request.cancelled.load(Ordering::Acquire) {
                    return;
                }
                tokio::task::spawn_blocking(move || {
                    let _slot = slot;
                    let publish = |entries| {
                            let state = early.1.clone();
                            let _ = early.0.upgrade_in_event_loop(move |ui| {
                                let mut state = state.lock().unwrap();
                                if let Some(pane) = state.active_mut().filter(|tab| tab.id == key.tab).and_then(|tab| {
                                    tab.panes.iter_mut().enumerate().find(|(_, pane)| pane.key(key.tab) == key && !pane.entries.is_empty())
                                }) {
                                    pane.1.set_scroll(ui.invoke_pane_scroll(pane.0 as i32));
                                }
                                if let Some(slot) = state.early(key, entries) {
                                    paint_pane(&ui, &state.active().unwrap().panes[slot], slot, true);
                                }
                            });
                    };
                    if let Some(path) = request.view.location.phone() {
                        return phones::list(&request, path, &publish);
                    }
                    here::list(&request, known, publish)
                })
                .await
                .unwrap_or_else(|error| Err(io::Error::other(error)))
            };
            let _ = weak.upgrade_in_event_loop(move |ui| {
                let mut state = state.lock().unwrap();
                if let Some(tab) = state.active_mut().filter(|tab| tab.id == key.tab) {
                    let count = tab.visible();
                    for (slot, pane) in tab
                        .panes
                        .iter_mut()
                        .take(count)
                        .enumerate()
                    {
                        if pane.key(tab.id) == key && !pane.entries.is_empty() {
                            pane.set_scroll(ui.invoke_pane_scroll(slot as i32));
                        }
                    }
                }
                let shown = state.complete(key, listing);
                if let Some(slot) = shown {
                    let tab = state.active().unwrap();
                    paint_pane(&ui, &tab.panes[slot], slot, true);
                    dock.update(&ui, &state, &runtime);
                }
                drop(state);
                if let Some(slot) = shown {
                    ui.invoke_show_arrival(slot as i32);
                }
            });
        });
    }

    fn navigate(&self, ui: &WorkspaceWindow, action: impl FnOnce(&mut Pane) -> bool) -> bool {
        let slot = self.edit(ui, |state| {
            let tab = state.active_mut()?;
            let pane = tab.active_mut();
            let previous = pane.view().location.clone();
            if !action(pane) { return None; }
            if previous != pane.view().location { pane.apply_folder_view(); }
            Some(tab.active)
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
                .filter(|_| !crate::options::home().in_new_tabs)
                .unwrap_or(Location::Home);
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
            ui.invoke_begin_browsing();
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
                    state.unsplit();
                }
            });
            this.present(&ui, None);
            ui.invoke_focus_list();
        });
        handle!(on_swap_panes, |this, ui| {
            this.edit(&ui, Workspace::swap_panes);
            this.present(&ui, None);
            ui.invoke_focus_list();
        });
        handle!(on_select_arrangement, |this, ui, choice| {
            this.edit(&ui, |state| state.arrange(choice));
            this.present(&ui, None);
            ui.invoke_focus_list();
        });
        handle!(on_split_beside, |this, ui, below| {
            this.split_beside(&ui, below);
        });
        handle!(on_join_tab, |this, ui, id| {
            this.edit(&ui, |state| state.join(id));
            this.present(&ui, None);
            ui.invoke_focus_list();
        });
        handle!(on_activate_pane, |this, ui, slot| {
            let changed = this.edit(&ui, |state| {
                let Some(tab) = state.active_mut() else {
                    return false;
                };
                let slot = slot as usize;
                if slot == tab.active || slot >= tab.visible() {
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
            if this.in_archive() {
                this.navigate(&ui, archive::up);
                return;
            }
            if this.phone_here().is_some() {
                this.navigate(&ui, phones::up);
                return;
            }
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
            let address = address.trim();
            if let Some(place) = address.strip_prefix("shell:") {
                let index = this.places.lock().unwrap().iter().position(|item| {
                    item.name.eq_ignore_ascii_case(place) || matches!(&item.destination,
                        places::Destination::Shell(target) if target.eq_ignore_ascii_case(address))
                });
                if let Some(index) = index {
                    ui.invoke_close_address();
                    this.open_place(&ui, index);
                } else {
                    this.problem(&ui, "Choose a name from Places, such as shell:Downloads".into());
                }
            } else if address.eq_ignore_ascii_case("This PC") {
                ui.invoke_close_address();
                this.navigate(&ui, |pane| {
                    pane.visit_location(Location::Computer);
                    true
                });
            } else if let Some(path) = crate::phones::typed(address) {
                ui.invoke_close_address();
                this.navigate(&ui, |pane| {
                    pane.visit_location(Location::Phone { path });
                    true
                });
            } else if let Some(path) = places::address_path(address) {
                ui.invoke_close_address();
                if !archive::may_lead_inside(&path) {
                    this.navigate(&ui, |pane| {
                        pane.visit(path);
                        true
                    });
                    return;
                }
                let found = this.services.runtime.spawn_blocking(move || archive::find(&path).unwrap_or(Location::Folder { path }));
                let (weak, this) = (ui.as_weak(), this.clone());
                let _ = slint::spawn_local(async move {
                    let (Ok(location), Some(ui)) = (found.await, weak.upgrade()) else { return };
                    this.navigate(&ui, |pane| {
                        pane.visit_location(location);
                        true
                    });
                });
            } else {
                this.problem(&ui, "Enter an absolute folder path".into());
            }
        });
        handle!(on_enter_crumb, |this, ui, index| {
            this.navigate(&ui, |pane| {
                let trail = archive::trail(&pane.view().location);
                let Some((_, location)) = trail.into_iter().nth(index as usize) else {
                    return false;
                };
                pane.visit_location(location);
                true
            });
        });
        handle!(on_change_sort, |this, ui| {
            this.navigate(&ui, |pane| {
                if pane.layout.sort == SortBy::Name {
                    pane.descending = !pane.descending;
                } else {
                    pane.layout.sort = SortBy::Name;
                    pane.descending = false;
                }
                pane.remember_view();
                true
            });
        });
        handle!(on_open_place, |this, ui, index| {
            this.open_place(&ui, index as usize);
        });
        handle!(on_read_folders_again, |this, ui| {
            this.state.lock().unwrap().forget_folders();
            this.present(&ui, None);
        });
        handle!(on_change_view, |this, ui, setting, value| {
            // A new thumbnail size only changes the layout. The files stay as they are.
            if setting == 6 {
                let mut state = this.state.lock().unwrap();
                if let Some(tab) = state.active_mut() {
                    let slot = tab.active;
                    let size = value.clamp(*model::TILE_RANGE.start() as i32, *model::TILE_RANGE.end() as i32);
                    tab.active_mut().layout.tile = size as u32;
                    tab.active().remember_view();
                    paint_pane(&ui, tab.active(), slot, false);
                }
                return;
            }
            this.navigate(&ui, |pane| {
                match setting {
                    0 => {
                        pane.layout.mode = ViewMode::from_number(value);
                        pane.set_scroll(0.);
                    }
                    1 => {
                        let sort = SortBy::from_number(value);
                        if pane.layout.sort == sort {
                            pane.descending = !pane.descending;
                        } else {
                            pane.layout.sort = sort;
                            pane.descending = sort.is_date() || sort == SortBy::Saved;
                        }
                    }
                    2 => pane.layout.grouped = value != 0,
                    3 => pane.layout.date = value != 0,
                    4 => pane.layout.size = value != 0,
                    5 => pane.layout.kind = value != 0,
                    7 => pane.layout.folder_sizes = value != 0,
                    8 => pane.layout.created = value != 0,
                    9 if pane.view().location.path().is_some() => {
                        pane.layout.category = model::Category::from_number(value);
                        pane.set_scroll(0.);
                    }
                    _ => return false,
                }
                // Showing only pictures for a moment says nothing about the view of the folder.
                if setting != 9 {
                    pane.remember_view();
                }
                true
            });
        });
        handle!(on_open_sibling, |this, ui, slot, index| {
            ui.invoke_activate_pane(slot);
            this.navigate(&ui, |pane| {
                let Some(entry) = pane.siblings.get(index as usize) else {
                    return false;
                };
                let location = archive::place_of(pane, &entry.path).unwrap_or_else(|| Location::folder(entry.path.clone()));
                pane.visit_location(location);
                true
            });
        });
        handle!(on_request_thumbnails, |this, ui, slot, first, end| {
            let slot = slot as usize;
            if slot >= model::MAX_PANES || first < 0 || end < 0 { return; }
            let token = this.thumbnails.supersede(slot);
            let weak = ui.as_weak();
            let browser = this.clone();
            // Layout can emit these callbacks while publishing a pane model.
            slint::Timer::single_shot(Duration::ZERO, move || {
                if let Some(ui) = weak.upgrade() {
                    browser.request_thumbnails(&ui, slot, first as usize, end as usize, token);
                }
            });
        });
        handle!(on_apply_filter, |this, ui, query, recursive| {
            this.navigate(&ui, |pane| pane.filter(query.trim().to_owned(), recursive));
        });
        handle!(on_search_here, |this, ui, text, everywhere| {
            this.search_here(&ui, text.into(), everywhere);
        });
        handle!(on_clear_filter, |this, ui| {
            this.navigate(&ui, |pane| {
                let category = std::mem::take(&mut pane.layout.category);
                pane.clear_filter() || category != model::Category::All
            });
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
            ui.set_confirm_recycle(false);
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
                this.dock.manual_toggle();
                ui.set_preview_shown(!ui.get_preview_shown());
                let state = this.state.lock().unwrap();
                this.dock.update(&ui, &state, &this.services.runtime);
                ui.invoke_focus_list();
            }
        });
        handle!(on_show_quick_look, |this, ui, show| {
            ui.set_quick_files(show && ui.get_preview_enabled());
            let state = this.state.lock().unwrap();
            this.dock.update(&ui, &state, &this.services.runtime);
        });
        handle!(on_open_row, |this, ui, index| {
            this.open_row(&ui, index as usize);
        });
        handle!(on_refresh_workspaces, |this, ui| {
            show_sessions(&ui, &this.services.sessions);
        });
        handle!(on_index_published, |this, ui| {
            if ui.window().is_visible()
                && (0..ui.get_pane_count() as usize).any(|slot| {
                    let pane = pane_model(&ui, slot);
                    pane.indexed && !pane.query.is_empty()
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

    fn refresh_places(&self, ui: &WorkspaceWindow) {
        let (weak, state) = (ui.as_weak(), self.places.clone());
        self.services.runtime.spawn_blocking(move || {
            let mut entries: Vec<_> = places::list().into_iter().map(|place| {
                let picture = match &place.destination {
                    places::Destination::Folder(path) if decorations::has_icon(path) =>
                        decorations::picture(path, 24 * 1024 * 1024, 40, &Default::default()),
                    _ => None,
                };
                let decoration = match &place.destination {
                    places::Destination::Folder(path) => decorations::color(path),
                    _ => 0,
                };
                (place, picture, decoration)
            }).collect();
            let _ = weak.upgrade_in_event_loop(move |ui| {
                let order = crate::options::sidebar_sections();
                entries.sort_by_key(|(place, _, _)| {
                    order.iter().position(|&section| section == places::section(&place.glyph)).unwrap_or(order.len())
                });
                let reordered = order != [0, 1, 2, 3, 4];
                let rows = entries
                    .iter()
                    .map(|(place, picture, decoration)| WorkspacePlace {
                        section: places::section(&place.glyph),
                        reordered,
                        picture: picture.as_ref().map_or_else(slint::Image::default, |picture| {
                            slint::Image::from_rgba8(slint::SharedPixelBuffer::clone_from_slice(
                                picture.as_raw(), picture.width(), picture.height(),
                            ))
                        }),
                        name: place.name.as_str().into(),
                        glyph: place.glyph.as_str().into(),
                        color: place.color,
                        decoration: *decoration,
                        address: match &place.destination {
                            places::Destination::Folder(path) => display(path).into(),
                            places::Destination::Phone(name) => crate::phones::display(&crate::phones::root(name)).into(),
                            _ => Default::default(),
                        },
                    })
                    .collect::<Vec<_>>();
                let places: Vec<_> = entries.into_iter().map(|(place, _, _)| place).collect();
                ui.set_device_places(places.iter().filter(|place| matches!(place.glyph.as_str(), "phone" | "drive" | "usb")).count() as i32);
                *state.lock().unwrap() = places;
                ui.set_places(ModelRc::new(VecModel::from(rows)));
                ui.global::<crate::HomeDesk>().invoke_refresh();
            });
        });
    }

    fn open_place(&self, ui: &WorkspaceWindow, index: usize) {
        let place = self.places.lock().unwrap().get(index).cloned();
        let Some(place) = place else { return };
        if let places::Destination::Shell(target) = &place.destination {
            if place.glyph == "settings" {
                return self.open_shell_item(ui, PathBuf::from(target));
            }
        }
        let location = place.location();
        if ui.get_browsing() {
            self.navigate(ui, |pane| {
                pane.visit_location(location);
                true
            });
        } else {
            self.add_tab(ui, TabSnapshot::at(location));
        }
    }

    fn request_thumbnails(
        &self,
        ui: &WorkspaceWindow,
        slot: usize,
        first: usize,
        end: usize,
        token: Arc<AtomicBool>,
    ) {
        if token.load(Ordering::Acquire) {
            return;
        }
        if first >= end {
            return self.thumbnails.stop(slot);
        }
        let pane_ui = pane_model(ui, slot);
        let state = self.state.lock().unwrap();
        let Some(tab) = state.active() else { return };
        let Some(pane) = tab
            .panes
            .get(slot)
            .filter(|_| slot < tab.visible())
        else {
            return;
        };
        if pane_ui.revision != revision(pane) || (pane.loading() && pane.view().location.phone().is_some()) {
            return;
        }
        let tiled = pane.layout.mode.tiled();
        let scale = ui.window().scale_factor();
        let edge = if tiled {
            let width = if matches!(pane.layout.mode, ViewMode::Thumbnails | ViewMode::Photos) { pane.layout.tile } else { 128 };
            thumbnails::edge_for(width as f32 * scale * ui.global::<Theme>().get_text_scale())
        } else {
            // Lists only show the icons of apps and shortcuts.
            (18. * scale).round() as u32
        };
        // The next screen follows the visible one, and then half of the one before, so scrolling finds its pictures ready.
        let (end, screen) = (end.min(pane.entries.len()), end - first);
        let limit = end.saturating_add(screen).min(pane.entries.len());
        let before = first.saturating_sub(screen / 2);
        let ready = self.thumbnails.ready(slot, &pane_ui.revision, edge, before..limit);
        let files = (first..limit).chain((before..first.min(limit)).rev())
            .map(|index| (index, &pane.entries[index]))
            .filter(|(index, entry)| {
                !ready.contains(index) && if entry.row.folder {
                    !entry.shell && decorations::has_icon(&entry.path)
                } else {
                    (!entry.shell || crate::phones::is_phone(&entry.path))
                        && (crate::preview::shell_picture::has_icon(&entry.path) || tiled && crate::preview::has_thumbnail(&entry.path))
                }
            })
            .map(|(index, entry)| (index, entry.path.clone()))
            .collect();
        let wanted = thumbnails::Wanted { slot, revision: pane_ui.revision, files, edge, visible: (first, end) };
        self.thumbnails.load(ui, wanted, &self.services.runtime);
    }

    fn wire_commands(&self, ui: &WorkspaceWindow) {
        let context = self.clone();
        let browser = self.clone();
        commands::wire(
            ui,
            self.commands.clone(),
            move |ui| context.command_context(ui),
            move |ui, target| browser.run_command(ui, target),
        );
    }

    pub(crate) fn command_context(&self, ui: &WorkspaceWindow) -> Context {
        let state = self.state.lock().unwrap();
        let tab = state.active();
        Context {
            workspace: true,
            local_folder: tab.is_some_and(|tab| tab.active().view().location.path().is_some()),
            editable_file: tab.is_some_and(|tab| {
                let pane = tab.active();
                pane.selected().is_some_and(|i| !pane.entries[i].shell && !pane.entries[i].row.folder)
            }),
            split: tab.is_some_and(|tab| tab.visible() > 1),
            files: tab.is_some_and(|tab| {
                let pane = tab.active();
                pane.selected()
                    .is_some_and(|index| !pane.entries[index].shell || pane.archive.is_some() || pane.view().location.phone().is_some())
                    || pane
                        .entries
                        .iter()
                        .any(|entry| pane.view().marks.contains(&entry.path))
            }),
            preview: ui.get_preview_enabled(),
            folder: tab.is_some_and(|tab| {
                let pane = tab.active();
                pane.selected().is_some_and(|index| {
                    pane.entries[index].row.folder && !pane.entries[index].shell
                })
            }),
            tabs: state
                .tabs
                .iter()
                .map(|tab| {
                    let label = tab_label(tab);
                    (label.id, label.name.to_string(), label.address.to_string())
                })
                .collect(),
        }
    }

    pub(crate) fn run_command(&self, ui: &WorkspaceWindow, target: Target) {
        match target {
            Target::Tab(id) => ui.invoke_activate_tab(id),
            Target::Folder(path) => {
                self.navigate(ui, |pane| {
                    pane.visit(path);
                    true
                });
            }
            Target::Action(action) if !ui.get_browsing() && action.on_results(ui) => {}
            Target::Action(action) => match action {
                Action::Terminal | Action::PowerShell | Action::Notepad => {
                    let target = {
                        let state = self.state.lock().unwrap();
                        let Some(tab) = state.active() else { return };
                        let pane = tab.active();
                        if action == Action::Notepad {
                            pane.selected().map(|i| &pane.entries[i])
                                .filter(|entry| !entry.shell && !entry.row.folder)
                                .map(|entry| entry.path.clone())
                        } else {
                            pane.view().location.path().map(Path::to_owned)
                        }
                    };
                    if let Some(path) = target {
                        if let Err(error) = places::launch(action, &path) {
                            self.problem(ui, format!("Could not start the Windows app. {error}"));
                        }
                    }
                }
                Action::SwitchPane => {
                    ui.invoke_activate_pane((ui.get_active_pane() + 1) % ui.get_pane_count().max(1));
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
                Action::NewWindow => {
                    let id = self.state.lock().unwrap().active().map(|tab| tab.id);
                    if let Some(id) = id {
                        self.send_to_new_window(ui, model::Grip::Tab(id), true);
                    }
                }
                Action::ClosePane => ui.global::<crate::TabDesk>().invoke_pane_action(ui.get_active_pane(), 0, 3),
                Action::MoveTabLeft => ui.invoke_move_tab(true),
                Action::MoveTabRight => ui.invoke_move_tab(false),
                Action::Reveal => ui.invoke_show_other(),
                Action::FolderSize => self.measure_folder(ui),
                Action::FindCopies => self.find_copies(ui),
                Action::HiddenItems => self.show_hidden(ui, !hidden::shown()),
                Action::Cut => ui.invoke_file_command(FileCommand::Cut),
                Action::Copy => ui.invoke_file_command(FileCommand::Copy),
                Action::Paste => ui.invoke_file_command(FileCommand::Paste),
                Action::Rename => ui.invoke_file_command(FileCommand::Rename),
                Action::Delete => ui.invoke_file_command(FileCommand::Delete),
                Action::NewFolder => ui.invoke_file_command(FileCommand::NewFolder),
                Action::Undo => ui.invoke_file_command(FileCommand::Undo),
                Action::UndoHistory => self.show_undo_history(ui),
                Action::Redo => ui.invoke_file_command(FileCommand::Redo),
                Action::SelectAll => ui.invoke_file_command(FileCommand::SelectAll),
                Action::Refresh => ui.invoke_refresh(),
                Action::Back => ui.invoke_go_back(),
                Action::Forward => ui.invoke_go_forward(),
                Action::Up => ui.invoke_go_up(),
                Action::Places => ui.invoke_toggle_places(),
                Action::Toolbar => ui.global::<crate::BarDesk>().invoke_customize(),
                Action::ExplorerMenu => ui.global::<crate::ExplorerMenu>().invoke_show(),
                Action::Settings => ui.global::<crate::SettingsDesk>().invoke_show(),
                Action::CleanUp => ui.global::<crate::SettingsDesk>().invoke_clean_up(),
                Action::Tour => ui.global::<crate::SettingsDesk>().invoke_tour(),
                Action::NewTextFile => self.new_text_file(ui),
                Action::Properties => self.show_properties(ui),
                Action::OpenWith => self.open_with(ui, self.real_files()),
                Action::RunAsAdmin => self.run_as_admin(ui, self.real_files()),
                Action::CreateShortcut => self.create_shortcuts(ui, self.real_files()),
                Action::WindowsMenu => self.windows_menu(ui, self.real_files()),
                Action::InvertSelection => {
                    self.finish_rename(ui, false);
                    self.change_selection(ui, Pane::invert_selection);
                }
                Action::Eject => {
                    let here = self.real_files().into_iter().next().or_else(|| self.active_folder());
                    self.eject(ui, here.as_deref().and_then(|path| path.ancestors().last()));
                }
                // The closing command list gives the focus back to the files first.
                Action::Address | Action::Filter | Action::SearchBox => {
                    let weak = ui.as_weak();
                    slint::Timer::single_shot(Duration::ZERO, move || match weak.upgrade() {
                        Some(ui) if action == Action::Address => ui.invoke_edit_address(),
                        Some(ui) if action == Action::SearchBox => ui.invoke_focus_finder(),
                        Some(ui) => ui.invoke_focus_filter(),
                        None => {}
                    });
                }
                Action::AddToShelf | Action::Tags if self.in_archive() => self.keep_member(ui, action),
                Action::Tags => self.edit_tags(ui, self.selected_files()),
                Action::PinHome => self.pin_home(ui, self.selected_files()),
                Action::Favorite => {
                    if let Some(path) = self.favorite_target() {
                        self.toggle_favorite(path);
                    }
                }
                Action::AddToShelf => {
                    let desk = ui.global::<crate::FileDesk>();
                    let files = self.selected_files();
                    desk.set_shelf_open(true);
                    if files.is_empty() {
                        // Nothing to add, so the keyboard goes to the first card.
                        desk.set_shelf_focus_at(0);
                        desk.set_shelf_focus(desk.get_shelf_focus() + 1);
                    } else {
                        crate::shelf::add(files, None);
                    }
                }
                Action::Shelf => crate::shelf::show(ui.get_dark()),
                Action::Bookmarks => crate::bookmarks::open(ui.get_dark()),
                Action::RecycleShot => ui.global::<crate::RecycleShotDesk>().invoke_start(),
                Action::SendToDevice => self.open_paired_devices(ui, false),
                Action::PairedDevices => self.open_paired_devices(ui, true),
                Action::TemporarySearch => crate::config_recovery::open_temporary_search(ui),
                Action::Downloads => crate::downloads::show(ui.get_dark()),
                Action::Discovery => crate::discovery::open(ui.get_dark()),
                Action::CopyPath | Action::CopyPickerPaths | Action::CopyName | Action::OpenContaining => {
                    self.file_command(ui, action)
                }
                _ => {}
            },
        }
    }

    fn file_command(&self, ui: &WorkspaceWindow, action: Action) {
        let (paths, cursor) = {
            let state = self.state.lock().unwrap();
            let Some(tab) = state.active() else { return };
            let pane = tab.active();
            let cursor = pane
                .selected()
                .filter(|&index| !pane.entries[index].shell)
                .map(|index| pane.entries[index].path.clone());
            match pane.view().location.archive() {
                Some(_) if action == Action::OpenContaining => return,
                None if pane.view().location.phone().is_some() => {
                    if action == Action::OpenContaining {
                        return;
                    }
                    let paths = pane.chosen_items();
                    (paths.iter().map(|path| PathBuf::from(crate::phones::display(path))).collect(), None)
                }
                Some(_) => (pane.chosen_items(), pane.selected().map(|index| pane.entries[index].path.clone())),
                None => (pane.chosen(), cursor),
            }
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

    fn measure_folder(&self, ui: &WorkspaceWindow) {
        let target = self.state.lock().unwrap().active().and_then(|tab| {
            let pane = tab.active();
            let item = pane.entries.get(pane.selected()?)?;
            (item.row.folder && !item.shell)
                .then(|| (pane.key(tab.id), item.path.clone(), item.row.name.clone()))
        });
        let Some((key, path, name)) = target else {
            return;
        };
        ui.set_action_notice(format!("Measuring {name}…").into());
        let (weak, state, slots) = (
            ui.as_weak(),
            self.state.clone(),
            self.services.slots.clone(),
        );
        self.services.runtime.spawn(async move {
            let Ok(slot) = slots.acquire_owned().await else {
                return;
            };
            let result = tokio::task::spawn_blocking(move || {
                let _slot = slot;
                model::folder_size(&path)
            })
            .await
            .unwrap_or_else(|error| Err(io::Error::other(error)));
            let message = match result {
                Ok((bytes, partial)) => format!(
                    "{name} · {}{}",
                    crate::format_bytes(bytes),
                    if partial { " · Partial total" } else { "" }
                ),
                Err(error) => format!("Could not measure {name} · {error}"),
            };
            let _ = weak.upgrade_in_event_loop(move |ui| {
                if state
                    .lock()
                    .unwrap()
                    .active()
                    .is_some_and(|tab| tab.active().key(tab.id) == key)
                {
                    ui.set_action_notice(message.into());
                }
            });
        });
    }

    fn detach(&self, ui: &WorkspaceWindow) {
        let id = self.state.lock().unwrap().active().map(|tab| tab.id);
        if let Some(id) = id {
            self.send_to_new_window(ui, model::Grip::Tab(id), false);
        }
    }

    /// Opens a window with one tab, taken from here or copied.
    fn send_to_new_window(&self, ui: &WorkspaceWindow, grip: model::Grip, copy: bool) -> Option<WorkspaceWindow> {
        let new = match WorkspaceWindow::new() {
            Ok(window) => window,
            Err(error) => {
                self.problem(ui, format!("Could not open a window · {error}"));
                return None;
            }
        };
        let tab = self.edit(ui, |state| state.release(grip, copy))?;
        let id = NEXT_WINDOW.fetch_add(1, Ordering::Relaxed);
        let primary = self.primary.clone();
        let browser = Self::create(
            &new,
            self.services.clone(),
            Some(id),
            self.commands.clone(),
            primary.clone(),
        );
        new.on_return_to_search(move || {
            if let Some(primary) = primary.upgrade() {
                primary.invoke_return_to_search();
            }
        });
        new.set_dark(ui.get_dark());
        crate::options::mirror(&ui.global::<Theme>(), &new.global::<Theme>());
        browser.add_tab(&new, tab);
        self.present(ui, None);
        browser.show_window(&new);
        new.invoke_focus_list();
        let shown = new.clone_strong();
        DETACHED.with_borrow_mut(|windows| {
            windows.insert(id, new);
        });
        Some(shown)
    }

    fn show_other(&self, ui: &WorkspaceWindow) {
        if ui.get_pane_count() > 2 {
            ui.set_action_notice("Focus a destination pane with Alt+1 through Alt+4, then open or paste there.".into());
            return;
        }
        let slot = self.edit(ui, |state| {
            let tab = state.active_mut().filter(|tab| tab.visible() == 2)?;
            let pane = tab.active();
            let entry = pane.entries.get(pane.selected()?)?;
            if entry.shell {
                return None;
            }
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

    pub(crate) fn chosen_count(&self) -> usize {
        let state = self.state.lock().unwrap();
        state.active().map_or(0, |tab| {
            let pane = tab.active();
            pane.view().marks.count().max(usize::from(pane.selected().is_some()))
        })
    }

    /// The folder on screen and the selected files and folders in it that lie on a drive.
    pub(crate) fn picked(&self) -> Picked {
        let state = self.state.lock().unwrap();
        let Some(tab) = state.active() else { return Picked::default() };
        let pane = tab.active();
        let chosen: std::collections::HashSet<_> = pane.chosen().into_iter().filter(|path| path.is_absolute() && pane.archive.is_none()).collect();
        Picked {
            folder: pane.view().location.path().map(Path::to_owned),
            items: pane.entries.iter().filter(|entry| !entry.shell && chosen.contains(&entry.path)).map(|entry| (entry.path.clone(), entry.row.folder)).collect(),
        }
    }

    fn open_row(&self, ui: &WorkspaceWindow, index: usize) {
        let target = self.state.lock().unwrap().active().and_then(|tab| {
            let pane = tab.active();
            let entry = pane.entries.get(index)?;
            Some((
                pane.key(tab.id),
                entry.path.clone(),
                entry.row.folder,
                entry.shell,
                pane.view().location.path().is_some() && !pane.view().recursive,
            ))
        });
        let Some((key, path, folder, shell, folder_context)) = target else {
            return;
        };
        if !folder && (self.in_archive() || crate::phones::is_phone(&path)) && crate::file_requests::refuses() {
            return;
        }
        if self.in_archive() {
            return self.open_inside(ui, path, folder);
        }
        if crate::phones::is_phone(&path) {
            return self.open_on_phone(ui, path, folder);
        }
        if shell {
            if self.in_bin() {
                ui.set_action_notice("Restore this item to open it".into());
            } else if self.state.lock().unwrap().active().is_some_and(|tab| tab.active().view().location.is_tag()) {
                ui.set_action_notice("This item was moved or deleted outside Velocity, or its drive is not connected".into());
            } else if folder {
                self.navigate(ui, |pane| {
                    let name = pane.entries[index].row.name.to_string();
                    pane.visit_location(Location::Namespace { name, address: display(&path) });
                    true
                });
            } else {
                ui.set_action_notice("This Windows item is read-only.".into());
            }
            return;
        }
        if folder {
            self.navigate(ui, |pane| {
                pane.visit(path);
                true
            });
            return;
        }
        if crate::file_requests::choose(&path) { return; }
        #[cfg(feature = "desktop-acceptance")]
        if crate::workspace_picker::choose(ui, &path) { return; }
        if crate::archives::opens(&path) {
            self.navigate(ui, |pane| {
                pane.visit_location(Location::Archive { path, inside: String::new() });
                true
            });
            return;
        }
        if folder_context && crate::file_icon_category(&path) == "image" {
            let runtime = self.services.runtime.clone();
            let _ = slint::spawn_local(async move {
                if !photos::open_with_neighbors(&path).await.unwrap_or(false) {
                    runtime.spawn_blocking(move || {
                        if let Err(error) = open_from_worker(&path) {
                            tracing::warn!(?error, "Could not open image");
                        }
                    });
                }
            });
            return;
        }
        let (weak, state, primary) = (ui.as_weak(), self.state.clone(), self.primary.clone());
        self.services.runtime.spawn_blocking(move || {
            let problem = match open_from_worker(&path) {
                Ok(()) => {
                    remember(&primary, &path);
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

    fn open_shell_item(&self, ui: &WorkspaceWindow, target: PathBuf) {
        let weak = ui.as_weak();
        self.services.runtime.spawn_blocking(move || {
            if let Err(error) = with_apartment(|| shell_open(target.as_os_str())) {
                let message = match error {
                    OpenError::Missing => "This Windows location is unavailable".into(),
                    OpenError::Other(message) => message,
                };
                let _ = weak.upgrade_in_event_loop(move |ui| ui.set_action_notice(message.into()));
            }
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

/// Tells the list of recent files, which only keeps it if the user turned that on.
fn remember(primary: &slint::Weak<WorkspaceWindow>, path: &Path) {
    let path = display(path);
    let _ = primary.upgrade_in_event_loop(move |ui| {
        ui.invoke_recent_opened(path.into());
        ui.global::<crate::HomeDesk>().invoke_refresh();
    });
}

pub(crate) fn open_from_worker(path: &Path) -> Result<(), OpenError> {
    with_apartment(|| open_path(path))
}

fn with_apartment(action: impl FnOnce() -> Result<(), OpenError>) -> Result<(), OpenError> {
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok() }
        .map_err(|error| OpenError::Other(error.to_string()))?;
    let result = action();
    unsafe {
        CoUninitialize();
    }
    result
}

fn save_scroll(ui: &WorkspaceWindow, state: &mut Workspace) {
    if let Some(tab) = state.active_mut() {
        let count = tab.visible();
        for (slot, pane) in tab.panes.iter_mut().take(count).enumerate() {
            if (!pane.loading() || !pane.entries.is_empty()) && pane.problem.is_empty() {
                pane.set_scroll(ui.invoke_pane_scroll(slot as i32));
            }
        }
    }
}

fn tab_label(tab: &model::Tab) -> WorkspaceTab {
    let (name, address) = pane_label(tab.active());
    let pair = if tab.split {
        tab.panes.iter().take(tab.visible()).map(|pane| pane_label(pane).0).collect::<Vec<_>>().join("  |  ")
    } else { String::new() };
    WorkspaceTab { id: tab.id, name: name.into(), address: address.into(), pair: pair.into() }
}

fn pane_label(pane: &model::Pane) -> (String, String) {
    let visit = pane.view();
    match &visit.location {
        Location::Folder { path } => (
            folder_name(path),
            display(path),
        ),
        Location::Namespace { name, address } => (name.clone(), address.clone()),
        Location::Tag { id, name } => {
            let name = tags::name(*id).unwrap_or_else(|| name.clone());
            (name.clone(), format!("Tag · {name}"))
        }
        Location::Archive { path, inside } => (
            inside.rsplit('/').next().filter(|name| !name.is_empty()).map_or_else(|| folder_name(path), str::to_owned),
            archive::display(path, inside),
        ),
        Location::Phone { path } => (folder_name(path), crate::phones::display(path)),
        Location::Computer => ("This PC".into(), "This PC".into()),
        Location::Home => ("Overview".into(), "Overview".into()),
        Location::Indexed if visit.query.is_empty() => ("Search".into(), "Search this PC".into()),
        Location::Indexed => (
            visit.query.clone(),
            format!("Everywhere · {}", visit.query),
        ),
    }
}

fn display(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn folder_name(path: &Path) -> String {
    path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned()
}

/// What the search box calls the place it looks through.
fn place_name(place: &Location) -> String {
    match place {
        Location::Folder { path } | Location::Phone { path } => folder_name(path),
        Location::Archive { path, inside } => {
            inside.rsplit('/').next().filter(|name| !name.is_empty()).map_or_else(|| folder_name(path), str::to_owned)
        }
        _ => String::new(),
    }
}

fn crumbs(path: &Path) -> Vec<&Path> {
    let mut paths: Vec<_> = path.ancestors().filter(|part| part.is_absolute()).collect();
    paths.reverse();
    paths
}

fn paint_tab(ui: &WorkspaceWindow, tab: &model::Tab) {
    paint_navigation(ui, tab);
    tab_drag::paint_areas(ui, tab);
    for (slot, pane) in tab.panes.iter().take(tab.visible()).enumerate() {
        paint_pane(ui, pane, slot, true);
    }
}

fn paint_navigation(ui: &WorkspaceWindow, tab: &model::Tab) {
    let pane = tab.active();
    let path = pane.view().location.path();
    ui.set_active_tab(tab.id);
    ui.set_active_pane(tab.active as i32);
    ui.set_split(tab.split);
    ui.set_pane_count(tab.visible() as i32);
    ui.set_arrangement(tab.arrangement as i32);
    ui.set_can_back(pane.can_back());
    ui.set_can_forward(pane.can_forward());
    let archive = pane.view().location.archive();
    ui.set_can_up(archive.is_some() || pane.view().location.phone().is_some() || path.and_then(Path::parent).is_some_and(Path::is_absolute));
    ui.set_crumbs(archive::crumbs(&pane.view().location));
    let address = match &pane.view().location {
        Location::Namespace { name, .. } => name.clone(),
        Location::Tag { id, name } => tags::name(*id).unwrap_or_else(|| name.clone()),
        Location::Archive { path, inside } => archive::display(path, inside),
        Location::Phone { path } => crate::phones::display(path),
        _ => path.map(display).unwrap_or_default(),
    };
    ui.invoke_show_address(address.into());
}

fn scope_name(visit: &model::Visit) -> &'static str {
    match &visit.location {
        Location::Indexed => "Everywhere",
        Location::Computer => "Drives and devices",
        Location::Home => "Overview",
        location if location.is_bin() => "Recycle Bin",
        Location::Namespace { .. } => "Windows collection",
        Location::Tag { .. } => "Tagged items",
        Location::Archive { .. } if visit.recursive => "Archive folder and subfolders",
        Location::Archive { .. } => "In the archive",
        Location::Phone { .. } if visit.recursive => "Phone folder and subfolders",
        Location::Phone { .. } => "On the phone",
        Location::Folder { .. } if visit.recursive => "Folder and subfolders",
        Location::Folder { .. } => "Current folder",
    }
}

/// The line below the files. `marked` and `bytes` tell what is selected.
fn status_text(pane: &Pane, (marked, bytes): (usize, u64)) -> String {
    let visit = pane.view();
    let scope = scope_name(visit);
    if visit.location == Location::Home {
        return String::new();
    }
    if pane.loading() {
        let action = if pane.entries.is_empty() {
            "Loading…"
        } else {
            "Updating…"
        };
        format!("{scope} · {action}")
    } else if pane.lock.is_some() && pane.entries.is_empty() {
        "Locked archive".into()
    } else if visit.location == Location::Indexed && visit.query.is_empty() {
        "Type a name to search this PC".into()
    } else {
        let count = pane.entries.len();
        let selection = if marked > 0 {
            // Folders are left out until their size is known.
            let size = if bytes > 0 { format!(" · {}", crate::format_bytes(bytes)) } else { String::new() };
            format!(" · {marked} selected{size}")
        } else {
            pane.selected().map_or_else(String::new, |index| {
                let entry = &pane.entries[index];
                let size = entry.size.map_or_else(String::new, |bytes| format!(" · {}", crate::format_bytes(bytes)));
                format!(" · Selected {}{size}", entry.row.name)
            })
        };
        let partial = if pane.partial {
            " · Partial listing"
        } else {
            ""
        };
        // A plain folder needs no name for what is counted.
        let scope = if matches!(visit.location, Location::Folder { .. }) && !visit.recursive { String::new() } else { format!("{scope} · ") };
        let hidden = if pane.hidden > 0 { format!(" · {} hidden", pane.hidden) } else { String::new() };
        format!(
            "{scope}{}{hidden}{partial}{selection}",
            crate::plural(count, if visit.query.trim().is_empty() { "item" } else { "result" })
        )
    }
}

fn pane_model(ui: &WorkspaceWindow, slot: usize) -> WorkspacePane {
    match slot {
        0 => ui.get_first(),
        1 => ui.get_second(),
        2 => ui.get_third(),
        3 => ui.get_fourth(),
        _ => unreachable!("Invalid workspace pane"),
    }
}

fn set_pane_model(ui: &WorkspaceWindow, slot: usize, model: WorkspacePane) {
    match slot {
        0 => ui.set_first(model),
        1 => ui.set_second(model),
        2 => ui.set_third(model),
        3 => ui.set_fourth(model),
        _ => unreachable!("Invalid workspace pane"),
    }
}

fn paint_pane(ui: &WorkspaceWindow, pane: &Pane, slot: usize, rows_changed: bool) {
    let previous = pane_model(ui, slot);
    let visit = pane.view();
    let scope = scope_name(visit);
    let selected = pane.selected();
    let marked = if visit.marks.count() == 0 {
        (0, 0)
    } else {
        pane.entries.iter().filter(|entry| visit.marks.contains(&entry.path))
            .fold((0, 0), |(count, bytes), entry| (count + 1, bytes + entry.size.unwrap_or(0)))
    };
    let status = status_text(pane, marked);
    let revision = revision(pane);
    let images = if previous.revision == revision && previous.thumbnails.row_count() == pane.entries.len()
    {
        previous.thumbnails
    } else {
        ModelRc::new(VecModel::from(vec![Image::default(); pane.entries.len()]))
    };
    let model = WorkspacePane {
        location: match &visit.location {
            Location::Namespace { name, .. } => name.as_str().into(),
            Location::Archive { path, inside } => archive::display(path, inside).into(),
            Location::Phone { path } => crate::phones::display(path).into(),
            _ => visit.location.path().map(display).unwrap_or_default().into(),
        },
        title: match &visit.location {
            Location::Tag { id, name } => tags::name(*id).unwrap_or_else(|| name.clone()).into(),
            _ => Default::default(),
        },
        scope: scope.into(),
        query: visit.query.as_str().into(),
        status: status.into(),
        hidden: pane.hidden as i32,
        problem: pane.problem.as_str().into(),
        indexed: visit.location == Location::Indexed,
        searching: visit.searching || visit.location == Location::Indexed,
        place: pane.searchable_place().map(place_name).unwrap_or_default().into(),
        computer: matches!(visit.location, Location::Computer | Location::Namespace { .. }),
        home: visit.location == Location::Home,
        bin: visit.location.is_bin(),
        phone: visit.location.phone().map_or_else(Default::default, |path| PhoneView {
            shown: true,
            summary: phones::summary(path, pane.room).into(),
            chosen: visit.marks.count().max(usize::from(selected.is_some())) as i32,
        }),
        archive: ArchiveView {
            shown: visit.location.archive().is_some(),
            ready: pane.archive.is_some(),
            // The text only changes with the listing.
            summary: match &pane.archive {
                Some(_) if !rows_changed => previous.archive.summary,
                Some(summary) => summary.text().into(),
                None => "".into(),
            },
            extracted: pane.archive.as_ref().is_some_and(|summary| summary.extracted.is_some()),
            editable: pane.archive.as_ref().is_some_and(|summary| summary.opened.editable),
            chosen: pane.archive.as_ref().map_or(0, |_| visit.marks.count().max(usize::from(selected.is_some()))) as i32,
            lock: pane.lock.as_ref().map_or(0, |lock| lock.stage as i32),
            lock_text: pane.lock.as_ref().map_or("", |lock| lock.text()).into(),
        },
        recursive: visit.recursive,
        advanced_filter: visit.limits != Default::default(),
        loading: pane.loading(),
        descending: pane.descending,
        selected: selected.map_or(-1, |index| index as i32),
        revision,
        thumbnails: images,
        tabs: tab_drag::pane_tabs(previous.tabs, pane),
        tab: pane.place.min(pane.behind.len()) as i32,
        view: FolderView {
            mode: pane.layout.mode.number(),
            tile: pane.layout.tile as i32,
            folder_sizes: pane.layout.folder_sizes,
            sort: pane.layout.sort.number(),
            grouped: pane.layout.grouped,
            date: pane.layout.date,
            created: pane.layout.created,
            size: pane.layout.size,
            kind: pane.layout.kind,
            category: pane.layout.category as i32,
        },
        photo_months: if rows_changed {
            ModelRc::new(VecModel::from(pane.entries.iter().filter_map(|entry| {
                (!entry.row.date_group.is_empty() && pane.layout.mode == ViewMode::Photos).then(|| entry.row.date_group.clone())
            }).collect::<Vec<_>>()))
        } else { previous.photo_months },
        starts: if rows_changed {
            ModelRc::new(VecModel::from(pane.starts().map(|row| row as i32).collect::<Vec<_>>()))
        } else { previous.starts },
        siblings: if rows_changed {
            ModelRc::new(VecModel::from(
                pane.siblings
                    .iter()
                    .map(|entry| {
                        let mut row = entry.row.clone();
                        row.parent = display(&entry.path).into();
                        row
                    })
                    .collect::<Vec<_>>(),
            ))
        } else {
            previous.siblings
        },
        rows: if rows_changed {
            ModelRc::new(VecModel::from(
                pane.entries
                    .iter()
                    .zip(tags::look_up(pane.entries.iter().map(|entry| entry.path.as_path())))
                    .map(|(entry, (dots, names))| {
                        let mut row = entry.row.clone();
                        row.marked = visit.marks.contains(&entry.path);
                        (row.tags, row.tag_names) = (dots, names.into());
                        row
                    })
                    .collect::<Vec<_>>(),
            ))
        } else {
            previous.rows
        },
    };
    set_pane_model(ui, slot, model);
    if rows_changed {
        let offset = if pane.loading() && pane.entries.is_empty() {
            0.
        } else {
            pane.scroll()
        };
        ui.invoke_restore_pane_scroll(slot as i32, offset);
    }
}

/// Updates selection marks in place, so a long list keeps its rows and scroll position.
fn paint_marks(ui: &WorkspaceWindow, pane: &Pane, slot: usize) {
    let rows = pane_model(ui, slot).rows;
    for (index, entry) in pane.entries.iter().enumerate() {
        let marked = pane.view().marks.contains(&entry.path);
        if let Some(mut row) = rows.row_data(index).filter(|row| row.marked != marked) {
            row.marked = marked;
            rows.set_row_data(index, row);
        }
    }
}

fn paint_tags(ui: &WorkspaceWindow, pane: &Pane, slot: usize) {
    let rows = pane_model(ui, slot).rows;
    let looks = tags::look_up(pane.entries.iter().map(|entry| entry.path.as_path()));
    for (index, (dots, names)) in looks.into_iter().enumerate() {
        if let Some(mut row) = rows.row_data(index).filter(|row| row.tags != dots || row.tag_names != names.as_str()) {
            (row.tags, row.tag_names) = (dots, names.into());
            rows.set_row_data(index, row);
        }
    }
}

fn revision(pane: &Pane) -> slint::SharedString {
    let key = pane.key(0);
    if pane.view().location.phone().is_some() || pane.view().recursive {
        // Rows move while a phone is still read, so no picture may stay from before.
        return format!("{}:{}:{}:{}", key.pane, key.generation, pane.entries.len(), pane.loading()).into();
    }
    format!("{}:{}", key.pane, key.generation).into()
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
