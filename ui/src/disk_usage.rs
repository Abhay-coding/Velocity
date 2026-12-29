use slint::{ComponentHandle, ModelRc, VecModel};
use std::{
    cell::RefCell,
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tokio::runtime::Handle;

use crate::{file_jobs, format_bytes, DiskUsageWindow, UsageRow};

thread_local! {
    static WINDOW: RefCell<Option<(DiskUsageWindow, Browser)>> = const { RefCell::new(None) };
}

#[derive(Clone)]
struct Browser {
    runtime: Handle,
    state: Rc<RefCell<State>>,
}

#[derive(Default)]
struct State {
    home: PathBuf,
    location: PathBuf,
    children: Vec<PathBuf>,
    token: Option<Arc<AtomicBool>>,
}

pub(crate) fn initialize(runtime: Handle) -> Result<(), slint::PlatformError> {
    let ui = DiskUsageWindow::new()?;
    let browser = Browser {
        runtime,
        state: Rc::default(),
    };
    browser.wire(&ui);
    WINDOW.with_borrow_mut(|slot| *slot = Some((ui, browser)));
    Ok(())
}

pub(crate) fn open(path: PathBuf, dark: bool) {
    WINDOW.with_borrow(|slot| {
        if let Some((ui, browser)) = slot {
            browser.state.borrow_mut().home = path.clone();
            ui.set_dark(dark);
            let _ = ui.show();
            crate::options::dress(ui);
            browser.request(ui, path);
        }
    });
}

impl Browser {
    fn wire(&self, ui: &DiskUsageWindow) {
        for tiles in [true, false] {
            let this = self.clone();
            let weak = ui.as_weak();
            let open = move |index| {
                let Some(ui) = weak.upgrade() else { return };
                let child = this.state.borrow().children.get(index as usize).cloned();
                if let Some(child) = child {
                    this.request(&ui, child);
                }
            };
            if tiles {
                ui.on_open_tile(open);
            } else {
                ui.on_open_child(open);
            }
        }
        let this = self.clone();
        let weak = ui.as_weak();
        ui.on_back(move || {
            let Some(ui) = weak.upgrade() else { return };
            let parent = {
                let state = this.state.borrow();
                state
                    .location
                    .parent()
                    .filter(|parent| parent.starts_with(&state.home))
                    .map(Path::to_owned)
            };
            if let Some(parent) = parent {
                this.request(&ui, parent);
            }
        });
        let this = self.clone();
        let weak = ui.as_weak();
        ui.on_refresh(move || {
            let Some(ui) = weak.upgrade() else { return };
            let location = this.state.borrow().location.clone();
            this.request(&ui, location);
        });
        let state = self.state.clone();
        ui.on_cancel(move || {
            if let Some(token) = state.borrow().token.as_ref() {
                token.store(true, Ordering::Release);
            }
        });
        let state = self.state.clone();
        ui.window().on_close_requested(move || {
            if let Some(token) = state.borrow().token.as_ref() {
                token.store(true, Ordering::Release);
            }
            slint::CloseRequestResponse::HideWindow
        });
    }

    fn request(&self, ui: &DiskUsageWindow, path: PathBuf) {
        let token = Arc::new(AtomicBool::new(false));
        let mut state = self.state.borrow_mut();
        if let Some(prior) = state.token.replace(token.clone()) {
            prior.store(true, Ordering::Release);
        }
        state.location = path.clone();
        state.children.clear();
        ui.set_can_back(path != state.home);
        drop(state);
        ui.set_busy(true);
        ui.set_path(path.display().to_string().into());
        ui.set_summary("Measuring allocated bytes…".into());
        ui.set_rows(ModelRc::default());
        ui.set_tiles(ModelRc::default());
        let weak = ui.as_weak();
        self.runtime.spawn_blocking(move || {
            let result = scan(&path, &token);
            let _ = weak.upgrade_in_event_loop(move |ui| {
                WINDOW.with_borrow(|slot| {
                    if let Some((_, browser)) = slot {
                        let mut state = browser.state.borrow_mut();
                        if !state
                            .token
                            .as_ref()
                            .is_some_and(|active| Arc::ptr_eq(active, &token))
                        {
                            return;
                        }
                        state.token.take();
                        ui.set_busy(false);
                        match result {
                            Ok((entries, partial)) => {
                                state.children =
                                    entries.iter().map(|item| item.path.clone()).collect();
                                let total = entries
                                    .iter()
                                    .map(|item| item.bytes)
                                    .fold(0u64, u64::saturating_add);
                                let mut rows = entries
                                    .iter()
                                    .map(|item| UsageRow {
                                        name: item
                                            .path
                                            .file_name()
                                            .unwrap_or_default()
                                            .to_string_lossy()
                                            .into_owned()
                                            .into(),
                                        detail: format_bytes(item.bytes).into(),
                                        folder: item.folder,
                                        ..UsageRow::default()
                                    })
                                    .collect::<Vec<_>>();
                                ui.set_rows(ModelRc::new(VecModel::from(rows.clone())));
                                rows.truncate(12);
                                let shown = entries
                                    .iter()
                                    .take(rows.len())
                                    .map(|item| item.bytes)
                                    .fold(0u64, u64::saturating_add);
                                let mut x = 0.;
                                for (tile, entry) in rows.iter_mut().zip(&entries) {
                                    tile.x = x;
                                    tile.width = (entry.bytes as f64 / shown.max(1) as f64) as f32;
                                    tile.height = 1.;
                                    x += tile.width;
                                }
                                ui.set_tiles(ModelRc::new(VecModel::from(rows)));
                                ui.set_summary(
                                    format!(
                                        "{} allocated · {} items{}",
                                        format_bytes(total),
                                        entries.len(),
                                        if partial { " · Partial result" } else { "" }
                                    )
                                    .into(),
                                );
                            }
                            Err(error) => ui.set_summary(format!("{error:#}").into()),
                        }
                    }
                });
            });
        });
    }
}

pub(crate) struct Item {
    pub path: PathBuf,
    pub folder: bool,
    pub bytes: u64,
}

pub(crate) fn scan(root: &Path, cancel: &AtomicBool) -> anyhow::Result<(Vec<Item>, bool)> {
    let _directory = file_jobs::pin_folders(root)?;
    let deadline = Instant::now() + Duration::from_secs(6);
    let mut seen = HashSet::new();
    let mut rows = Vec::new();
    let mut unreadable = false;
    let mut top = fs::read_dir(root)?
        .take(4_001)
        .filter_map(|entry| entry.inspect_err(|_| unreadable = true).ok())
        .map(|entry| entry.path())
        .collect::<Vec<_>>();
    top.sort_unstable();
    let mut partial = unreadable || top.len() > 4_000;
    let mut remaining = 30_000usize;
    for path in top.into_iter().take(4_000) {
        let mut pending = vec![path.clone()];
        let mut folder = false;
        let mut bytes = 0u64;
        while let Some(entry) = pending.pop() {
            if remaining == 0 || Instant::now() >= deadline || cancel.load(Ordering::Acquire) {
                partial = true;
                break;
            }
            remaining -= 1;
            let _parents = match entry.parent().map(file_jobs::pin_folders).transpose() {
                Ok(parents) => parents,
                Err(_) => {
                    partial = true;
                    continue;
                }
            };
            match file_jobs::allocation(&entry) {
                Ok((_, true, _)) => {
                    if entry == path {
                        folder = true;
                    }
                    let Ok(_directory) = file_jobs::pin_folders(&entry) else {
                        partial = true;
                        continue;
                    };
                    let additions = fs::read_dir(&entry);
                    match additions {
                        Ok(entries) => {
                            let room = remaining.saturating_sub(pending.len());
                            for (index, next) in entries.take(room + 1).enumerate() {
                                if index == room { partial = true; break; }
                                if let Ok(next) = next {
                                    pending.push(next.path());
                                } else {
                                    partial = true;
                                }
                            }
                        }
                        Err(_) => partial = true,
                    }
                }
                Ok((id, false, allocated)) => {
                    if seen.insert(id) {
                        bytes = bytes.saturating_add(allocated);
                    }
                }
                Err(_) => partial = true,
            }
        }
        rows.push(Item {
            path,
            folder,
            bytes,
        });
        if remaining == 0 || Instant::now() >= deadline || cancel.load(Ordering::Acquire) {
            break;
        }
    }
    rows.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
    Ok((rows, partial))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hard_links_in_different_rows_share_one_allocation() {
        let root = tempfile::tempdir().unwrap();
        let original = root.path().join("a.bin");
        let alias = root.path().join("z.bin");
        fs::write(&original, vec![11; 8192]).unwrap();
        fs::hard_link(&original, &alias).unwrap();
        let expected = file_jobs::allocation(&original).unwrap().2;
        let (items, partial) = scan(root.path(), &AtomicBool::new(false)).unwrap();
        assert!(!partial);
        assert_eq!(items.len(), 2);
        assert_eq!(items.iter().map(|item| item.bytes).sum::<u64>(), expected);
        assert_eq!(items.iter().find(|item| item.path == alias).unwrap().bytes, 0);
    }

    #[test]
    #[ignore = "creates a 2,400-file repository fixture on Windows"]
    fn measures_repository_scan_with_hard_links_and_a_junction() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        let outside = temp.path().join("outside");
        fs::create_dir_all(root.join(".git/objects")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("outside.bin"), vec![1; 128 * 1024]).unwrap();
        let body = vec![23; 8192];
        let mut expected = 0;
        for module in 0..24 {
            let folder = root.join(format!("module-{module:02}"));
            fs::create_dir(&folder).unwrap();
            for index in 0..100 {
                let file = folder.join(format!("unit-{index:03}.bin"));
                fs::write(&file, &body).unwrap();
                expected += file_jobs::allocation(&file).unwrap().2;
                if index == 0 {
                    fs::hard_link(&file, folder.join("alias.bin")).unwrap();
                }
            }
        }
        let link = root.join("outside-link");
        let result = std::process::Command::new("cmd.exe")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(&link)
            .arg(&outside)
            .output()
            .unwrap();
        assert!(result.status.success(), "{:?}", result);
        let cancel = AtomicBool::new(false);
        let started = Instant::now();
        let result = scan(&root, &cancel);
        let elapsed = started.elapsed();
        fs::remove_dir(&link).unwrap();
        let (rows, partial) = result.unwrap();
        assert!(partial, "the skipped junction must mark the total partial");
        assert_eq!(rows.iter().map(|row| row.bytes).sum::<u64>(), expected);
        cancel.store(true, Ordering::Release);
        let (rows, partial) = scan(&root, &cancel).unwrap();
        assert!(partial);
        assert!(rows.iter().all(|row| row.bytes == 0));
        println!(
            "Scanned 2,400 files and 24 hard links in {elapsed:?}, {expected} allocated bytes"
        );
    }

    #[test]
    fn disk_usage_counts_hard_links_once_and_rejects_links() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("data");
        fs::write(&file, vec![8; 64 * 1024]).unwrap();
        fs::hard_link(&file, temp.path().join("data copy")).unwrap();
        let bytes = file_jobs::allocation(&file).unwrap().2;
        let (rows, partial) = scan(temp.path(), &AtomicBool::new(false)).unwrap();
        assert_eq!(rows.iter().map(|row| row.bytes).sum::<u64>(), bytes);
        assert!(!partial);
    }
}
