//! Folder sizes for the Details view. Workers add them up while the list stays usable.
use std::{
    fs, io,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use slint::{ComponentHandle, Model};
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

use super::{
    model::{ReadKey, SortBy, ViewMode},
    paint_pane, Browser,
};
use crate::WorkspaceWindow;

const WORKERS: usize = 2;
const REPORT_EVERY: Duration = Duration::from_millis(400);

type Running = Arc<Mutex<[Option<(ReadKey, Arc<AtomicBool>)>; 2]>>;

#[derive(Clone, Default)]
pub(super) struct Sizes {
    running: Running,
}

impl Sizes {
    pub fn stop(&self, slot: usize) {
        if let Some((_, cancel)) = self.running.lock().unwrap()[slot].take() {
            cancel.store(true, Ordering::Release);
        }
    }
}

/// Adds up a folder without following links. The flag is set when something could not be read.
pub(super) fn measure(root: &Path, cancel: &AtomicBool, mut report: impl FnMut(u64)) -> io::Result<(u64, bool)> {
    if fs::symlink_metadata(root)?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Ok((0, true));
    }
    let (mut pending, mut bytes, mut partial) = (vec![root.to_path_buf()], 0u64, false);
    let mut reported = Instant::now();
    while let Some(folder) = pending.pop() {
        let children = match fs::read_dir(&folder) {
            Ok(children) => children,
            Err(error) if folder == root => return Err(error),
            Err(_) => {
                partial = true;
                continue;
            }
        };
        for child in children {
            if cancel.load(Ordering::Acquire) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            // Windows returns these details with the listing, so no file is opened.
            let Some((child, data)) = child.ok().and_then(|child| Some((child.path(), child.metadata().ok()?))) else {
                partial = true;
                continue;
            };
            if data.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 && data.is_symlink() {
                partial = true;
            } else if data.is_dir() {
                pending.push(child);
            } else {
                bytes = bytes.saturating_add(data.len());
            }
            if reported.elapsed() > REPORT_EVERY {
                report(bytes);
                reported = Instant::now();
            }
        }
    }
    Ok((bytes, partial))
}

impl Browser {
    /// Starts or continues the folder sizes of a pane that shows them.
    pub(super) fn measure_pane(&self, ui: &WorkspaceWindow, slot: usize) {
        let work = {
            let state = self.state.lock().unwrap();
            state.active().filter(|tab| slot == 0 || tab.split).and_then(|tab| {
                let pane = tab.panes.get(slot)?;
                let wanted = pane.layout.folder_sizes
                    && pane.layout.mode == ViewMode::Details
                    && !pane.loading()
                    && pane.view().location.path().is_some();
                let folders: Vec<_> = pane
                    .entries
                    .iter()
                    .enumerate()
                    .filter(|(_, entry)| wanted && entry.row.folder && !entry.shell && entry.size.is_none())
                    .map(|(index, entry)| (index, entry.path.clone()))
                    .collect();
                (!folders.is_empty()).then(|| (pane.key(tab.id), folders))
            })
        };
        let Some((key, folders)) = work else {
            self.sizes.stop(slot);
            return;
        };
        let cancel = {
            let mut running = self.sizes.running.lock().unwrap();
            if running[slot].as_ref().is_some_and(|(old, _)| *old == key) {
                return;
            }
            let cancel = Arc::new(AtomicBool::new(false));
            if let Some((_, old)) = running[slot].replace((key, cancel.clone())) {
                old.store(true, Ordering::Release);
            }
            cancel
        };
        let (next, left) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(WORKERS)));
        let folders = Arc::new(folders);
        for _ in 0..WORKERS {
            let (next, left, folders, cancel) = (next.clone(), left.clone(), folders.clone(), cancel.clone());
            let (weak, state, running) = (ui.as_weak(), self.state.clone(), self.sizes.running.clone());
            self.services.runtime.spawn_blocking(move || {
                let post = |index: usize, path: PathBuf, size: Option<u64>, text: String| {
                    let (state, cancel) = (state.clone(), cancel.clone());
                    let _ = weak.upgrade_in_event_loop(move |ui| {
                        if cancel.load(Ordering::Acquire) {
                            return;
                        }
                        let mut state = state.lock().unwrap();
                        let Some(tab) = state.active_mut().filter(|tab| tab.id == key.tab) else { return };
                        let Some(pane) = tab.panes.get_mut(slot).filter(|pane| pane.key(key.tab) == key) else { return };
                        let Some(entry) = pane.entries.get_mut(index).filter(|entry| entry.path == path) else { return };
                        entry.size = size;
                        entry.row.size = text.as_str().into();
                        let rows = if slot == 0 { ui.get_first() } else { ui.get_second() }.rows;
                        if let Some(mut row) = rows.row_data(index) {
                            row.size = text.into();
                            rows.set_row_data(index, row);
                        }
                    });
                };
                while let Some((index, path)) = folders.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let result = measure(path, &cancel, |bytes| {
                        post(*index, path.clone(), None, format!("{}…", crate::format_bytes(bytes)));
                    });
                    if cancel.load(Ordering::Acquire) {
                        return;
                    }
                    let (size, text) = match result {
                        Ok((bytes, partial)) => {
                            (bytes, format!("{}{}", crate::format_bytes(bytes), if partial { "+" } else { "" }))
                        }
                        Err(_) => (0, "No access".into()),
                    };
                    post(*index, path.clone(), Some(size), text);
                }
                if left.fetch_sub(1, Ordering::AcqRel) > 1 {
                    return;
                }
                let (state, cancel, running) = (state.clone(), cancel.clone(), running.clone());
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    if cancel.load(Ordering::Acquire) {
                        return;
                    }
                    running.lock().unwrap()[slot] = None;
                    // The order can change only now that every size is known.
                    let mut state = state.lock().unwrap();
                    let Some(tab) = state.active_mut().filter(|tab| tab.id == key.tab) else { return };
                    let Some(pane) = tab.panes.get_mut(slot).filter(|pane| pane.key(key.tab) == key) else { return };
                    if pane.layout.sort == SortBy::Size && !ui.get_renaming() {
                        pane.set_scroll(ui.invoke_pane_scroll(slot as i32));
                        let (descending, layout) = (pane.descending, pane.layout.clone());
                        super::model::sort(&mut pane.entries, descending, &layout);
                        paint_pane(&ui, pane, slot, true);
                    }
                });
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_sizes_skip_links_and_stop_when_canceled() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("folder");
        let outside = root.path().join("outside");
        fs::create_dir_all(folder.join("a/b")).unwrap();
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("big.bin"), vec![0; 5000]).unwrap();
        fs::write(folder.join("one.bin"), vec![0; 100]).unwrap();
        fs::write(folder.join("a/b/two.bin"), vec![0; 23]).unwrap();
        let cancel = AtomicBool::new(false);
        assert_eq!(measure(&folder, &cancel, |_| {}).unwrap(), (123, false));
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([folder.join("link"), outside])
            .output()
            .unwrap();
        assert!(made.status.success());
        assert_eq!(measure(&folder, &cancel, |_| {}).unwrap(), (123, true));
        cancel.store(true, Ordering::Release);
        assert!(measure(&folder, &cancel, |_| {}).is_err());
        assert!(measure(&root.path().join("missing"), &AtomicBool::new(false), |_| {}).is_err());
    }
}
