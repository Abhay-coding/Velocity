use std::{
    cell::RefCell,
    collections::BTreeMap,
    fs,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, Model, ModelRc, Timer, TimerMode, VecModel};
use tokio::runtime::Handle;
use velocity_core::{VelocityError, VelocityResult};
use velocity_native::FolderProvider;

use crate::{folder_setup, open_path, OpenError, PlaceDesk, QuickItem, SearchBar, SearchState};

const LIMIT: usize = 12;
const PIN_LIMIT: usize = 24;

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct History {
    pub(crate) recent_enabled: bool,
    pub(crate) launcher_enabled: bool,
    pub(crate) launch_usage: Vec<crate::launcher::Usage>,
    pins: Vec<PathBuf>,
    recent: Vec<PathBuf>,
    /// Names the user gave to pins, by path.
    pin_names: BTreeMap<String, String>,
}

/// A pinned folder. The workspace shows the same ones in its sidebar.
#[derive(Clone)]
pub(crate) struct Favorite {
    pub path: PathBuf,
    /// Empty to use the folder's own name.
    pub name: String,
}

impl Favorite {
    pub(crate) fn label(&self) -> String {
        if self.name.is_empty() {
            self.path.file_name().unwrap_or(self.path.as_os_str()).to_string_lossy().into_owned()
        } else {
            self.name.clone()
        }
    }
}

static FAVORITES: Mutex<Vec<Favorite>> = Mutex::new(Vec::new());
thread_local! {
    static OWNER: RefCell<Weak<QuickAccess>> = const { RefCell::new(Weak::new()) };
}

pub(crate) fn favorites() -> Vec<Favorite> {
    FAVORITES.lock().unwrap().clone()
}

/// The search window owns the pins. Every change goes through it, so nothing is overwritten.
pub(crate) fn change_favorites(
    ui: &SearchBar,
    change: impl FnOnce(&mut Vec<Favorite>) -> Result<String, String>,
) -> Result<String, String> {
    let owner = OWNER.with_borrow(Weak::upgrade).ok_or("Favorites need Velocity's own index")?;
    let mut list = favorites();
    let message = change(&mut list)?;
    let mut next = owner.history.borrow().clone();
    next.set_favorites(list);
    if !owner.writable {
        return Err("The saved favorites could not be read, so they were left as they are".into());
    }
    if !owner.persist(ui, next) {
        return Err(ui.get_quick_message().into());
    }
    owner.refresh(ui, true);
    Ok(message)
}

/// The last files opened here, if they are kept at all.
pub(crate) fn recent() -> Vec<PathBuf> {
    let Some(owner) = OWNER.with_borrow(Weak::upgrade) else { return Vec::new() };
    let history = owner.history.borrow();
    if history.recent_enabled { history.recent.clone() } else { Vec::new() }
}

/// Forgets one recent file, or all of them.
pub(crate) fn forget_recent(ui: &SearchBar, path: Option<&Path>) {
    let Some(owner) = OWNER.with_borrow(Weak::upgrade) else { return };
    let mut next = owner.history.borrow().clone();
    next.recent.retain(|recent| path.is_some_and(|path| recent != path));
    if owner.persist(ui, next) {
        owner.refresh(ui, true);
    }
}

impl History {
    fn favorites(&self) -> Vec<Favorite> {
        self.pins
            .iter()
            .map(|path| Favorite {
                path: path.clone(),
                name: path.to_str().and_then(|path| self.pin_names.get(path)).cloned().unwrap_or_default(),
            })
            .collect()
    }

    fn set_favorites(&mut self, list: Vec<Favorite>) {
        self.pin_names = list
            .iter()
            .filter(|item| !item.name.is_empty())
            .filter_map(|item| Some((item.path.to_str()?.to_owned(), item.name.clone())))
            .collect();
        self.pins = list.into_iter().map(|item| item.path).collect();
    }
}

pub(crate) struct QuickAccess {
    pub(crate) history: RefCell<History>,
    path: Option<PathBuf>,
    pub(crate) writable: bool,
    provider: Arc<FolderProvider>,
    runtime: Handle,
    revision: Arc<AtomicU64>,
    _timer: Timer,
}

impl QuickAccess {
    pub(crate) fn preferred_startup_path(path: &Path) -> Option<PathBuf> {
        let history = load(path).ok()?;
        if history.recent_enabled { history.recent.into_iter().next() } else { None }
    }

    pub(crate) fn wire(
        ui: &SearchBar,
        provider: Arc<FolderProvider>,
        search: Arc<Mutex<SearchState>>,
        runtime: Handle,
        path: Option<PathBuf>,
    ) -> Rc<Self> {
        let (history, writable) = match path.as_deref().map(load).transpose() {
            Ok(history) => (history.unwrap_or_default(), true),
            Err(error) => {
                ui.set_quick_message(format!("Could not read local history. {error}").into());
                (History::default(), false)
            }
        };
        ui.set_history_writable(writable);
        ui.set_recent_enabled(history.recent_enabled);
        let access = Rc::new(Self {
            history: RefCell::new(history),
            path,
            writable,
            provider,
            runtime,
            revision: Arc::default(),
            _timer: Timer::default(),
        });
        *FAVORITES.lock().unwrap() = access.history.borrow().favorites();
        OWNER.set(Rc::downgrade(&access));
        ui.global::<PlaceDesk>().invoke_changed();
        let weak_ui = ui.as_weak();
        let refresh = access.clone();
        ui.on_refresh_quick(move || {
            if let Some(ui) = weak_ui.upgrade() {
                refresh.refresh(&ui, true);
            }
        });
        let weak_ui = ui.as_weak();
        let pin = access.clone();
        ui.on_pin_selected(move |id| {
            let Some(ui) = weak_ui.upgrade() else { return };
            let folder = search.lock().unwrap().folder(id);
            if let Some(folder) = folder.filter(|path| path.to_str().is_some()) {
                let mut next = pin.history.borrow().clone();
                if next.pins.contains(&folder) {
                    ui.set_quick_message("This folder is already pinned".into());
                } else if next.pins.len() >= PIN_LIMIT {
                    ui.set_quick_message("Remove a pin before adding another".into());
                } else {
                    next.pins.push(folder);
                    if pin.persist(&ui, next) {
                        ui.set_quick_message("Folder pinned".into());
                    }
                }
            }
        });
        let weak_ui = ui.as_weak();
        let controls = access.clone();
        ui.on_recent_action(move |toggle| {
            let Some(ui) = weak_ui.upgrade() else { return };
            let mut next = controls.history.borrow().clone();
            if toggle {
                next.recent_enabled = !next.recent_enabled;
            }
            if !toggle || !next.recent_enabled {
                next.recent.clear();
            }
            if !next.recent_enabled {
                next.launch_usage.clear();
            }
            if controls.persist(&ui, next) {
                controls.refresh(&ui, true);
            }
        });
        let weak_ui = ui.as_weak();
        let recents = access.clone();
        ui.on_recent_opened(move |path| {
            if let Some(ui) = weak_ui.upgrade() {
                recents.record(&ui, Path::new(path.as_str()));
            }
        });
        let weak_ui = ui.as_weak();
        let actions = access.clone();
        ui.on_quick_action(move |index, remove| {
            let Some(ui) = weak_ui.upgrade() else { return };
            let Some(item) = ui.get_quick_items().row_data(index as usize) else {
                return;
            };
            let path = PathBuf::from(item.path.as_str());
            if remove && item.pinned {
                let mut next = actions.history.borrow().clone();
                next.pins.retain(|pin| *pin != path);
                if actions.persist(&ui, next) {
                    actions.refresh(&ui, true);
                }
                return;
            }
            let provider = actions.provider.clone();
            let weak_ui = ui.as_weak();
            actions.runtime.spawn_blocking(move || {
                let ready =
                    provider.allows_quick_path(&path, item.pinned) && available(&path, item.pinned);
                let _ = weak_ui.upgrade_in_event_loop(move |ui| {
                    if !ui.get_quick_view() || !ui.window().is_visible() {
                        return;
                    }
                    if !ready {
                        ui.invoke_refresh_quick();
                        ui.set_quick_message("This item is no longer available".into());
                        return;
                    }
                    match open_path(&path) {
                        Ok(()) => {
                            if !item.pinned {
                                if let Some(text) = path.to_str() {
                                    ui.invoke_recent_opened(text.into());
                                }
                            }
                            #[cfg(feature = "desktop-acceptance")]
                            crate::desktop_acceptance::record_open(&path);
                        }
                        Err(OpenError::Missing) => ui.invoke_refresh_quick(),
                        Err(OpenError::Other(error)) => ui.set_quick_message(error.into()),
                    }
                });
            });
        });
        let weak_ui = ui.as_weak();
        let weak_access = Rc::downgrade(&access);
        access
            ._timer
            .start(TimerMode::Repeated, Duration::from_secs(2), move || {
                if let (Some(ui), Some(access)) = (weak_ui.upgrade(), weak_access.upgrade()) {
                    if ui.window().is_visible() && ui.get_quick_view() {
                        access.refresh(&ui, false);
                    }
                }
            });
        access.refresh(ui, true);
        access
    }

    pub(crate) fn persist(&self, ui: &SearchBar, next: History) -> bool {
        if !self.writable {
            return false;
        }
        if let Some(error) = self
            .path
            .as_deref()
            .and_then(|path| folder_setup::save(path, &next).err())
        {
            ui.set_quick_message(format!("Could not save local history. {error}").into());
            return false;
        }
        ui.set_recent_enabled(next.recent_enabled);
        let pins = next.favorites();
        let moved = {
            let mut shown = FAVORITES.lock().unwrap();
            let same = |a: &Favorite, b: &Favorite| a.path == b.path && a.name == b.name;
            let moved = shown.len() != pins.len() || !shown.iter().zip(&pins).all(|(a, b)| same(a, b));
            *shown = pins;
            moved
        };
        *self.history.borrow_mut() = next;
        if moved {
            ui.global::<PlaceDesk>().invoke_changed();
        }
        ui.set_quick_message("".into());
        true
    }

    pub(crate) fn record(&self, ui: &SearchBar, path: &Path) {
        if !self.history.borrow().recent_enabled || path.to_str().is_none() {
            return;
        }
        let mut next = self.history.borrow().clone();
        next.recent.retain(|recent| recent != path);
        next.recent.insert(0, path.to_owned());
        next.recent.truncate(LIMIT);
        self.persist(ui, next);
    }

    fn refresh(&self, ui: &SearchBar, clear: bool) {
        if !ui.get_quick_view() {
            return;
        }
        if clear {
            ui.set_quick_items(ModelRc::default());
        }
        let revision = self.revision.fetch_add(1, Ordering::Relaxed) + 1;
        let history = self.history.borrow().clone();
        if history.pins.is_empty() && history.recent.is_empty() {
            return;
        }
        let latest = self.revision.clone();
        let provider = self.provider.clone();
        let weak = ui.as_weak();
        self.runtime.spawn_blocking(move || {
            let mut items = Vec::new();
            for (paths, pinned) in [(history.pins, true), (history.recent, false)] {
                for path in paths {
                    if latest.load(Ordering::Relaxed) != revision {
                        return;
                    }
                    if !provider.allows_quick_path(&path, pinned) || !available(&path, pinned) {
                        continue;
                    }
                    let Some(path_text) = path.to_str() else {
                        continue;
                    };
                    let label = path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or(path_text);
                    items.push(QuickItem {
                        label: label.into(),
                        path: path_text.into(),
                        pinned,
                    });
                }
            }
            let _ = weak.upgrade_in_event_loop(move |ui| {
                if latest.load(Ordering::Relaxed) == revision
                    && ui.get_quick_view()
                    && !ui
                        .get_quick_items()
                        .iter()
                        .map(|item| (item.path, item.pinned))
                        .eq(items.iter().map(|item| (item.path.clone(), item.pinned)))
                {
                    ui.set_quick_items(ModelRc::new(VecModel::from(items)));
                }
            });
        });
    }
}

fn load(path: &Path) -> VelocityResult<History> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(History::default()),
        Err(error) => return Err(error.into()),
    };
    let mut history: History =
        toml::from_str(&text).map_err(|error| VelocityError::Config(error.to_string()))?;
    if !history.recent_enabled {
        history.recent.clear();
        history.launch_usage.clear();
    }
    if !history.launcher_enabled {
        history.launch_usage.clear();
    }
    crate::launcher::prune(&mut history.launch_usage);
    for (paths, limit) in [(&mut history.pins, PIN_LIMIT), (&mut history.recent, LIMIT)] {
        paths.retain(|path| path.is_absolute());
        paths.truncate(limit);
    }
    Ok(history)
}

fn available(path: &Path, directory: bool) -> bool {
    path.ancestors().all(|ancestor| {
        fs::symlink_metadata(ancestor).is_ok_and(|metadata| metadata.file_attributes() & 0x400 == 0)
    }) && if directory {
        fs::read_dir(path).is_ok()
    } else {
        fs::File::open(path).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_paths_persist_with_recents_disabled() {
        let path =
            std::env::temp_dir().join(format!("velocity-history-{}.toml", std::process::id()));
        let mut history = History {
            pins: vec![PathBuf::from(r"C:\Work")],
            recent: vec![PathBuf::from(r"C:\Work\Notes.txt")],
            ..History::default()
        };
        let mut list = history.favorites();
        list.insert(0, Favorite { path: PathBuf::from(r"D:\Clients"), name: "Customers".into() });
        history.set_favorites(list);
        folder_setup::save(&path, &history).unwrap();
        let restored = load(&path).unwrap();
        fs::remove_file(path).unwrap();
        assert_eq!(restored.pins, history.pins);
        assert!(restored.recent.is_empty());
        let labels: Vec<_> = restored.favorites().iter().map(Favorite::label).collect();
        assert_eq!(labels, ["Customers", "Work"]);
    }
}
