use std::{
    fs, io,
    os::windows::fs::FileTypeExt,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::UNIX_EPOCH,
};

use crate::{format_bytes, format_timestamp, WorkspaceRow};

const MAX_ITEMS: usize = 10_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ReadKey {
    pub tab: i32,
    pub pane: u64,
    pub generation: u64,
}

pub(super) struct ReadRequest {
    pub key: ReadKey,
    pub location: PathBuf,
    pub descending: bool,
    pub cancelled: Arc<AtomicBool>,
}

pub(super) struct Entry {
    pub path: PathBuf,
    pub row: WorkspaceRow,
}

pub(super) struct Listing {
    pub entries: Vec<Entry>,
    pub partial: bool,
}

struct Visit {
    location: PathBuf,
    selected: Option<PathBuf>,
    scroll: f32,
}

impl Visit {
    fn new(location: PathBuf) -> Self {
        Self {
            location,
            selected: None,
            scroll: 0.,
        }
    }
}

pub(super) struct Pane {
    id: u64,
    generation: u64,
    pending: Option<Arc<AtomicBool>>,
    history: Vec<Visit>,
    current: usize,
    pub descending: bool,
    pub entries: Vec<Entry>,
    pub partial: bool,
    pub problem: String,
}

impl Pane {
    fn new(id: u64, location: PathBuf) -> Self {
        Self {
            id,
            generation: 0,
            pending: None,
            history: vec![Visit::new(location)],
            current: 0,
            descending: false,
            entries: vec![],
            partial: false,
            problem: String::new(),
        }
    }

    pub fn location(&self) -> &Path {
        &self.history[self.current].location
    }
    pub fn scroll(&self) -> f32 {
        self.history[self.current].scroll
    }
    pub fn loading(&self) -> bool {
        self.pending.is_some()
    }
    pub fn can_back(&self) -> bool {
        self.current > 0
    }
    pub fn can_forward(&self) -> bool {
        self.current + 1 < self.history.len()
    }

    pub fn selected(&self) -> Option<usize> {
        let path = self.history[self.current].selected.as_ref()?;
        self.entries.iter().position(|entry| &entry.path == path)
    }

    pub fn set_scroll(&mut self, scroll: f32) {
        self.history[self.current].scroll = scroll.max(0.);
    }

    pub fn select(&mut self, index: usize) {
        self.history[self.current].selected =
            self.entries.get(index).map(|entry| entry.path.clone());
    }

    pub fn visit(&mut self, path: PathBuf) {
        if self.location() != path {
            self.history.truncate(self.current + 1);
            self.history.push(Visit::new(path));
            self.current += 1;
        }
    }

    pub fn back(&mut self) -> bool {
        if !self.can_back() {
            return false;
        }
        self.current -= 1;
        true
    }

    pub fn forward(&mut self) -> bool {
        if !self.can_forward() {
            return false;
        }
        self.current += 1;
        true
    }

    pub fn key(&self, tab: i32) -> ReadKey {
        ReadKey {
            tab,
            pane: self.id,
            generation: self.generation,
        }
    }

    pub fn read(&mut self, tab: i32) -> ReadRequest {
        self.cancel();
        self.generation += 1;
        self.entries.clear();
        self.problem.clear();
        self.partial = false;
        let cancelled = Arc::new(AtomicBool::new(false));
        self.pending = Some(cancelled.clone());
        ReadRequest {
            key: self.key(tab),
            location: self.location().to_path_buf(),
            descending: self.descending,
            cancelled,
        }
    }

    fn cancel(&mut self) {
        if let Some(cancelled) = self.pending.take() {
            cancelled.store(true, Ordering::Release);
        }
    }
}

impl Drop for Pane {
    fn drop(&mut self) {
        self.cancel();
    }
}

pub(super) struct Tab {
    pub id: i32,
    pub pane: Pane,
}

#[derive(Default)]
pub(super) struct Workspace {
    pub tabs: Vec<Tab>,
    active: usize,
    next_id: i32,
}

impl Workspace {
    pub fn close_all(&mut self) {
        self.tabs.clear();
        self.active = 0;
    }

    pub fn active(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }
    pub fn active_mut(&mut self) -> Option<&mut Tab> {
        self.tabs.get_mut(self.active)
    }

    pub fn new_tab(&mut self, location: PathBuf) {
        self.next_id += 1;
        self.tabs.push(Tab {
            id: self.next_id,
            pane: Pane::new(self.next_id as u64, location),
        });
        self.active = self.tabs.len() - 1;
    }

    pub fn activate(&mut self, id: i32) {
        if let Some(index) = self.tabs.iter().position(|tab| tab.id == id) {
            self.active = index;
        }
    }

    pub fn cycle(&mut self, backwards: bool) {
        let count = self.tabs.len();
        if count != 0 {
            self.active = (self.active + if backwards { count - 1 } else { 1 }) % count;
        }
    }

    pub fn close(&mut self, id: i32) {
        if let Some(index) = self.tabs.iter().position(|tab| tab.id == id) {
            self.tabs.remove(index);
            if index < self.active || self.active == self.tabs.len() {
                self.active = self.active.saturating_sub(1);
            }
        }
    }

    pub fn complete(&mut self, key: ReadKey, listing: io::Result<Listing>) -> bool {
        let Some(tab) = self
            .tabs
            .iter_mut()
            .find(|tab| tab.pane.key(tab.id) == key && tab.pane.loading())
        else {
            return false;
        };
        tab.pane.pending = None;
        match listing {
            Ok(listing) => {
                tab.pane.entries = listing.entries;
                tab.pane.partial = listing.partial;
                if tab.pane.selected().is_none() {
                    tab.pane.history[tab.pane.current].selected = None;
                }
            }
            Err(error) => {
                tab.pane.problem = match error.kind() {
                    io::ErrorKind::NotFound => "Folder is unavailable".into(),
                    io::ErrorKind::PermissionDenied => "Access to this folder was denied".into(),
                    _ => format!("Could not read this folder · {error}"),
                }
            }
        }
        self.active().is_some_and(|active| active.id == key.tab)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty() -> io::Result<Listing> {
        Ok(Listing {
            entries: Vec::new(),
            partial: false,
        })
    }

    fn read_active(workspace: &mut Workspace) -> ReadRequest {
        let tab = workspace.active_mut().unwrap();
        tab.pane.read(tab.id)
    }

    #[test]
    fn late_reads_cannot_target_a_closed_tab_or_a_new_generation() {
        let mut workspace = Workspace::default();
        workspace.new_tab(PathBuf::from(r"C:\First"));
        let original = read_active(&mut workspace);
        let refresh = read_active(&mut workspace);
        assert!(original.cancelled.load(Ordering::Acquire));
        assert!(!workspace.complete(original.key, empty()));
        assert!(workspace.active().unwrap().pane.loading());
        let mut wrong_pane = refresh.key;
        wrong_pane.pane += 1;
        assert!(!workspace.complete(wrong_pane, empty()));
        workspace.new_tab(PathBuf::from(r"C:\Second"));
        let second = read_active(&mut workspace);
        workspace.close(refresh.key.tab);
        assert!(refresh.cancelled.load(Ordering::Acquire));
        assert!(!workspace.complete(refresh.key, empty()));
        assert!(workspace.complete(second.key, empty()));
        assert_eq!(
            workspace.active().unwrap().pane.location(),
            Path::new(r"C:\Second")
        );
    }
}

pub(super) fn list(request: &ReadRequest) -> io::Result<Listing> {
    let mut entries = Vec::new();
    let mut partial = false;
    for item in fs::read_dir(&request.location)? {
        if request.cancelled.load(Ordering::Acquire) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if entries.len() == MAX_ITEMS {
            partial = true;
            break;
        }
        let Ok(item) = item else {
            partial = true;
            continue;
        };
        let Ok(kind) = item.file_type() else {
            partial = true;
            continue;
        };
        let folder = kind.is_dir() || kind.is_symlink_dir();
        let metadata = item.metadata().ok();
        let row = WorkspaceRow {
            name: item.file_name().to_string_lossy().into_owned().into(),
            folder,
            size: metadata
                .as_ref()
                .filter(|_| !folder)
                .map(|meta| format_bytes(meta.len()))
                .unwrap_or_default()
                .into(),
            modified: metadata
                .and_then(|meta| meta.modified().ok())
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map(|time| format_timestamp(time.as_secs()))
                .unwrap_or_default()
                .into(),
        };
        entries.push(Entry {
            path: item.path(),
            row,
        });
    }
    // Compute the case-insensitive key once per item, keeping folders first in both directions.
    entries.sort_by_cached_key(|entry| {
        let name = entry.row.name.to_lowercase();
        (!entry.row.folder, name)
    });
    if request.descending {
        let files = entries.partition_point(|entry| entry.row.folder);
        entries[..files].reverse();
        entries[files..].reverse();
    }
    Ok(Listing { entries, partial })
}
