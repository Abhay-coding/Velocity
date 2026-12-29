use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

use slint::{ComponentHandle, Image, ModelRc, SharedPixelBuffer, VecModel};

use super::Desk;
use crate::{disk_usage, file_jobs, format_bytes, CleanupWindow, HeavyRow};

#[derive(Default)]
pub(super) struct Storage {
    home: PathBuf,
    scope: PathBuf,
    rows: Vec<disk_usage::Item>,
    visible: Vec<usize>,
    token: Option<Arc<AtomicBool>>,
    preview: Option<Arc<AtomicBool>>,
}

impl Storage {
    pub fn stop(&self) {
        if let Some(token) = &self.token {
            token.store(true, Ordering::Release);
        }
        if let Some(token) = &self.preview {
            token.store(true, Ordering::Release);
        }
    }

    fn item(&self, row: i32) -> Option<&disk_usage::Item> {
        self.rows.get(*self.visible.get(row as usize)?)
    }
}

pub(super) fn set_scope(ui: &CleanupWindow, state: &mut Storage, scope: Option<PathBuf>) {
    let Some(scope) = scope
        .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
        .filter(|path| path.is_absolute())
    else {
        return;
    };
    state.stop();
    state.home = scope.clone();
    state.scope = scope;
    set_scope_label(ui, state);
}

fn set_scope_label(ui: &CleanupWindow, state: &Storage) {
    ui.set_storage_scope(state.scope.to_string_lossy().as_ref().into());
    ui.set_storage_back(state.scope != state.home);
}

fn visible_item(item: &disk_usage::Item, threshold: i32, kind: i32) -> bool {
    let threshold_mb = [0, 10, 100, 1024]
        .get(threshold as usize)
        .copied()
        .unwrap_or_default();
    item.bytes >= threshold_mb * 1024 * 1024
        && match kind {
            1 => !item.folder,
            2 => item.folder,
            _ => true,
        }
}

fn paint(ui: &CleanupWindow, state: &mut Storage) {
    state.visible = state
        .rows
        .iter()
        .enumerate()
        .filter(|(_, item)| visible_item(item, ui.get_storage_threshold(), ui.get_storage_kind()))
        .map(|(index, _)| index)
        .collect();
    let rows: Vec<_> = state
        .visible
        .iter()
        .map(|&index| {
            let item = &state.rows[index];
            HeavyRow {
                name: item
                    .path
                    .file_name()
                    .unwrap_or(item.path.as_os_str())
                    .to_string_lossy()
                    .as_ref()
                    .into(),
                location: item.path.to_string_lossy().as_ref().into(),
                size: format_bytes(item.bytes).into(),
                folder: item.folder,
            }
        })
        .collect();
    ui.set_heavy_rows(ModelRc::new(VecModel::from(rows)));
}

pub(super) fn scan(ui: &CleanupWindow, desk: &Rc<RefCell<Desk>>) {
    let token = Arc::new(AtomicBool::new(false));
    let scope = {
        let mut desk = desk.borrow_mut();
        let state = &mut desk.storage;
        if state.scope.as_os_str().is_empty() {
            return;
        }
        state.stop();
        state.rows.clear();
        state.visible.clear();
        state.token = Some(token.clone());
        set_scope_label(ui, state);
        state.scope.clone()
    };
    ui.set_heavy_rows(ModelRc::default());
    ui.set_heavy_preview(Image::default());
    ui.set_heavy_preview_note("".into());
    ui.set_storage_busy(true);
    ui.set_storage_note("Measuring disk allocation…".into());
    ui.set_storage_free("".into());
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let free = file_jobs::free_space(&scope);
        let result = disk_usage::scan(&scope, &token);
        let _ = weak.upgrade_in_event_loop(move |ui| {
            super::WINDOW.with_borrow(|slot| {
                let Some((_, desk)) = slot else { return };
                let mut desk = desk.borrow_mut();
                let state = &mut desk.storage;
                if state
                    .token
                    .as_ref()
                    .is_none_or(|live| !Arc::ptr_eq(live, &token))
                {
                    return;
                }
                state.token = None;
                ui.set_storage_busy(false);
                ui.set_storage_free(
                    free.map_or_else(String::new, |bytes| format!("{} free", format_bytes(bytes)))
                        .into(),
                );
                match result {
                    Ok((rows, partial)) => {
                        let total = rows
                            .iter()
                            .map(|item| item.bytes)
                            .fold(0u64, u64::saturating_add);
                        let note = if token.load(Ordering::Acquire) {
                            " · Scan stopped"
                        } else if partial {
                            " · Partial scan"
                        } else {
                            ""
                        };
                        ui.set_storage_note(
                            format!(
                                "{} allocated across {} items{note}",
                                format_bytes(total),
                                rows.len()
                            )
                            .into(),
                        );
                        state.rows = rows;
                        paint(&ui, state);
                    }
                    Err(error) => ui.set_storage_note(format!("{error:#}").into()),
                }
            });
        });
    });
}

fn preview(ui: &CleanupWindow, state: &mut Storage, path: PathBuf) {
    let token = Arc::new(AtomicBool::new(false));
    if let Some(prior) = state.preview.replace(token.clone()) {
        prior.store(true, Ordering::Release);
    }
    ui.set_heavy_preview(Image::default());
    ui.set_heavy_preview_note("Loading preview…".into());
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let picture = crate::preview::can_read_local(&path)
            .then(|| {
                path.parent()
                    .and_then(|parent| file_jobs::pin_folders(parent).ok())
            })
            .flatten()
            .and_then(|_parents| {
                crate::preview::load_thumbnail(&path, 32 * 1024 * 1024, 192, &token)
            });
        let _ = weak.upgrade_in_event_loop(move |ui| {
            if token.load(Ordering::Acquire) {
                return;
            }
            if let Some(picture) = picture {
                let image = Image::from_rgba8(SharedPixelBuffer::clone_from_slice(
                    picture.as_raw(),
                    picture.width(),
                    picture.height(),
                ));
                ui.set_heavy_preview(image);
                ui.set_heavy_preview_note(
                    path.file_name()
                        .unwrap_or(path.as_os_str())
                        .to_string_lossy()
                        .as_ref()
                        .into(),
                );
            } else {
                ui.set_heavy_preview_note("Preview unavailable".into());
            }
        });
    });
}

pub(super) fn wire(ui: &CleanupWindow, desk: &Rc<RefCell<Desk>>) {
    let (weak, state) = (ui.as_weak(), desk.clone());
    ui.on_storage_action(move |action, row| {
        let Some(ui) = weak.upgrade() else { return };
        match action {
            0 => {
                if ui.get_stage() == 2 || !(0..=2).contains(&row) {
                    return;
                }
                ui.set_asking(false);
                ui.set_tab(row);
                if row == 1 {
                    scan(&ui, &state);
                } else {
                    state.borrow().storage.stop();
                }
            }
            1 => {
                match crate::folder_setup::choose_titled(
                    ui.window(),
                    windows::core::w!("Choose a storage folder"),
                ) {
                    Ok(Some(scope)) => {
                        set_scope(&ui, &mut state.borrow_mut().storage, Some(scope));
                        if ui.get_tab() == 1 {
                            scan(&ui, &state);
                        }
                    }
                    Ok(None) => {}
                    Err(error) => ui.set_storage_note(error.to_string().into()),
                }
            }
            2 => scan(&ui, &state),
            3 => state.borrow().storage.stop(),
            4 => paint(&ui, &mut state.borrow_mut().storage),
            5 => {
                let mut desk = state.borrow_mut();
                if let Some(path) = desk
                    .storage
                    .item(row)
                    .filter(|item| item.folder)
                    .map(|item| item.path.clone())
                {
                    desk.storage.scope = path;
                    drop(desk);
                    scan(&ui, &state);
                }
            }
            6 => {
                let desk = state.borrow();
                let shown = desk
                    .show
                    .clone()
                    .zip(desk.storage.item(row).map(|item| item.path.clone()));
                drop(desk);
                if let Some((show, path)) = shown {
                    show(path);
                }
            }
            7 => {
                let mut desk = state.borrow_mut();
                if let Some(path) = desk
                    .storage
                    .item(row)
                    .filter(|item| !item.folder)
                    .map(|item| item.path.clone())
                {
                    preview(&ui, &mut desk.storage, path);
                }
            }
            8 => {
                let desk = state.borrow();
                let callback = desk.duplicates.clone();
                let scope = desk.storage.scope.clone();
                drop(desk);
                if let Some(find) = callback.filter(|_| !scope.as_os_str().is_empty()) {
                    ui.invoke_dismiss();
                    find(scope);
                }
            }
            9 => crate::downloads::show(ui.get_dark()),
            10 => {
                let mut desk = state.borrow_mut();
                let storage = &mut desk.storage;
                if let Some(parent) = storage
                    .scope
                    .parent()
                    .filter(|path| path.starts_with(&storage.home))
                    .map(Path::to_owned)
                {
                    storage.scope = parent;
                    drop(desk);
                    scan(&ui, &state);
                }
            }
            _ => {}
        }
    });
}

#[test]
fn heavy_filters_use_measured_bytes_and_the_kind_of_item() {
    let item = disk_usage::Item {
        path: "example".into(),
        folder: true,
        bytes: 100 * 1024 * 1024,
    };
    assert!(visible_item(&item, 2, 2));
    assert!(!visible_item(&item, 2, 1));
    assert!(!visible_item(&item, 3, 0));
}
