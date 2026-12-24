//! Remembers the open tabs, so the next start can continue where this one ended.
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, Weak,
    },
    time::Duration,
};

use serde::{Deserialize, Serialize};
use slint::ComponentHandle;

use super::{
    model::{Snapshot, Workspace},
    sessions::valid,
    tags, Browser, WorkspaceWindow,
};

const MOST_TABS: usize = 100;

#[derive(Deserialize, Serialize)]
struct Last {
    #[serde(default = "yes")]
    reopen: bool,
    /// Files were on screen, not the home page.
    #[serde(default)]
    browsing: bool,
    #[serde(default)]
    tabs: Option<Snapshot>,
}

fn yes() -> bool {
    true
}

pub(super) struct Keeper {
    path: Option<PathBuf>,
    reopen: AtomicBool,
    /// Nothing is written before the last session was read, or it would be lost.
    started: AtomicBool,
    written: Mutex<String>,
    windows: Mutex<Vec<Weak<Mutex<Workspace>>>>,
}

impl Keeper {
    pub fn new(path: Option<PathBuf>) -> Self {
        Self {
            path,
            reopen: AtomicBool::new(true),
            started: AtomicBool::new(false),
            written: Mutex::default(),
            windows: Mutex::default(),
        }
    }

    pub fn follow(&self, window: &Arc<Mutex<Workspace>>) {
        let mut windows = self.windows.lock().unwrap();
        windows.retain(|window| window.strong_count() > 0);
        windows.push(Arc::downgrade(window));
    }

    pub fn archives(&self) -> std::collections::HashSet<PathBuf> {
        let windows: Vec<_> = self.windows.lock().unwrap().iter().filter_map(Weak::upgrade).collect();
        windows.iter().flat_map(|window| window.lock().unwrap().archives().map(Path::to_owned).collect::<Vec<_>>()).collect()
    }

    /// Tabs of the main window first, then those of other windows.
    fn gather(&self) -> Option<Snapshot> {
        let windows = self.windows.lock().unwrap();
        let mut all = Snapshot { tabs: vec![], active: 0 };
        for (index, window) in windows.iter().filter_map(Weak::upgrade).enumerate() {
            let state = window.lock().unwrap();
            if index == 0 {
                all.active = state.active;
            }
            all.tabs.extend(state.tabs.iter().map(|tab| tab.brief()));
        }
        all.tabs.truncate(MOST_TABS);
        all.active = all.active.min(all.tabs.len().saturating_sub(1));
        (!all.tabs.is_empty()).then_some(all)
    }

    fn write(&self, last: &Last) -> Result<(), String> {
        let Some(path) = &self.path else { return Ok(()) };
        let text = toml::to_string(last).map_err(|error| error.to_string())?;
        let mut written = self.written.lock().unwrap();
        if *written == text {
            return Ok(());
        }
        crate::folder_setup::save(path, last).map_err(|error| error.to_string())?;
        *written = text;
        Ok(())
    }
}

fn read(path: &Path) -> Option<Last> {
    let text = fs::read_to_string(path).ok()?;
    let mut last: Last = toml::from_str(&text)
        .inspect_err(|error| tracing::warn!(%error, "Could not read the last session"))
        .ok()?;
    last.tabs = last.tabs.filter(valid);
    Some(last)
}

impl Browser {
    /// Reopens the tabs of the last run. Folders are read in the background, so a drive that is away only shows a message.
    pub(crate) fn resume(&self, ui: &WorkspaceWindow, show: bool) {
        let keeper = self.services.keeper.clone();
        if let Some(last) = keeper.path.as_deref().and_then(read) {
            keeper.reopen.store(last.reopen, Ordering::Relaxed);
            if let Some(tabs) = last.tabs.filter(|_| last.reopen) {
                self.edit(ui, |state| state.restore(tabs));
                if last.browsing && show {
                    ui.invoke_begin_browsing();
                }
                self.present(ui, None);
            }
        }
        ui.set_reopen_tabs(keeper.reopen.load(Ordering::Relaxed));
        keeper.started.store(true, Ordering::Relaxed);
        let (this, weak) = (self.clone(), ui.as_weak());
        ui.on_reopen_tabs_changed(move |on| {
            this.services.keeper.reopen.store(on, Ordering::Relaxed);
            this.each_window(|ui| ui.set_reopen_tabs(on));
        });
        let this = self.clone();
        let busy = Arc::new(AtomicBool::new(false));
        self.keep.start(slint::TimerMode::Repeated, Duration::from_secs(2), move || {
            let Some(ui) = weak.upgrade() else { return };
            if busy.swap(true, Ordering::AcqRel) {
                return;
            }
            let (last, keeper, busy) = (this.last(&ui), this.services.keeper.clone(), busy.clone());
            let weak = weak.clone();
            this.services.runtime.spawn_blocking(move || {
                if let Err(error) = keeper.write(&last) {
                    tracing::warn!(%error, "Could not save the open tabs");
                }
                if let Err(error) = tags::flush() {
                    let _ = weak.upgrade_in_event_loop(move |ui| ui.set_action_notice(error.into()));
                }
                busy.store(false, Ordering::Release);
            });
        });
    }

    fn last(&self, ui: &WorkspaceWindow) -> Last {
        let reopen = self.services.keeper.reopen.load(Ordering::Relaxed);
        Last { reopen, browsing: ui.get_browsing(), tabs: reopen.then(|| self.services.keeper.gather()).flatten() }
    }

    /// The last write, after the event loop has ended.
    pub(crate) fn finish(&self, ui: &WorkspaceWindow) {
        self.keep.stop();
        self.stop_transfers();
        if self.services.keeper.started.load(Ordering::Relaxed) {
            if let Err(error) = self.services.keeper.write(&self.last(ui)) {
                tracing::warn!(%error, "Could not save the open tabs");
            }
        }
        if let Err(error) = tags::flush() {
            tracing::warn!(%error, "Could not save tags");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::{Location, TabSnapshot};

    #[test]
    fn open_tabs_of_every_window_come_back() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("last-session.toml");
        assert!(read(&file).is_none());
        let keeper = Keeper::new(Some(file.clone()));
        let windows: Vec<_> = (0..2).map(|_| Arc::new(Mutex::new(Workspace::default()))).collect();
        windows.iter().for_each(|window| keeper.follow(window));
        assert!(keeper.gather().is_none());
        for name in ["One", "Two"] {
            windows[0].lock().unwrap().new_tab(TabSnapshot::at(Location::folder(Path::new(r"C:\").join(name))));
        }
        windows[0].lock().unwrap().active = 0;
        // Fifty steps of history are shortened, and the current folder stays the current one.
        let mut other = windows[1].lock().unwrap();
        other.new_tab(TabSnapshot::at(Location::Tag { id: 2, name: "Client".into() }));
        for step in 0..50 {
            other.active_mut().unwrap().active_mut().visit(PathBuf::from(format!(r"D:\Step {step}")));
        }
        drop(other);
        keeper.write(&Last { reopen: true, browsing: true, tabs: keeper.gather() }).unwrap();

        let last = read(&file).unwrap();
        let tabs = last.tabs.unwrap();
        assert!(last.browsing && tabs.active == 0 && tabs.tabs.len() == 3);
        let mut again = Workspace::default();
        again.restore(tabs);
        assert_eq!(again.active().unwrap().active().view().location, Location::folder(r"C:\One".into()));
        let pane = again.tabs[2].active();
        assert_eq!(pane.view().location, Location::folder(r"D:\Step 49".into()));
        assert!(pane.can_back() && pane.snapshot().history.len() <= 20);

        fs::write(&file, "reopen = false").unwrap();
        assert!(read(&file).is_some_and(|last| !last.reopen && last.tabs.is_none()));
        fs::write(&file, "tabs = 3").unwrap();
        assert!(read(&file).is_none());
    }
}
