use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};

use slint::ComponentHandle;
use tokio::{runtime::Handle, sync::Semaphore};

use crate::{archives::{tree::Held, unpack::Switches}, format_bytes, plural, FileDesk, PreviewKind, PreviewView, WorkspaceWindow};

use super::{archive, model::Workspace};

/// A file is unpacked for the full preview up to this size. The panel at the side stays quick.
const MAX_QUICK: u64 = 2 * 1024 * 1024 * 1024;

#[derive(Clone)]
pub(super) struct Dock {
    max_bytes: u64,
    manual: Arc<AtomicBool>,
    slots: Arc<Semaphore>,
    active: Arc<Mutex<Option<Active>>>,
    /// The unpacked file on screen. A video or a long document reads it while it is shown.
    held: Arc<Mutex<Option<Arc<Held>>>>,
}

struct Active {
    path: PathBuf,
    quick: bool,
    cancelled: Arc<AtomicBool>,
    task: tokio::task::AbortHandle,
}

impl Drop for Active {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        self.task.abort();
    }
}

enum Shown {
    Loaded(crate::preview::Loaded, Option<Arc<Held>>),
    Note(String),
    Locked(String),
}

impl Dock {
    pub fn new(max_mb: u64) -> Self {
        Self {
            manual: Arc::default(),
            max_bytes: max_mb * 1024 * 1024,
            slots: Arc::new(Semaphore::new(2)),
            active: Arc::default(),
            held: Arc::default(),
        }
    }

    pub fn cancel(&self, ui: Option<&WorkspaceWindow>, runtime: &Handle) {
        self.active.lock().unwrap().take();
        if let Some(ui) = ui {
            ui.set_preview_data(PreviewView::default());
            ui.set_preview_name("".into());
            ui.set_preview_ready(false);
        }
        self.drop_held(runtime);
    }

    fn drop_held(&self, runtime: &Handle) {
        if let Some(held) = self.held.lock().unwrap().take() {
            runtime.spawn_blocking(move || drop(held));
        }
    }

    pub fn manual_toggle(&self) {
        self.manual.store(true, Ordering::Release);
    }

    pub fn update(&self, ui: &WorkspaceWindow, state: &Workspace, runtime: &Handle) {
        let target = state.active().and_then(|tab| {
            if !ui.get_preview_enabled() {
                return None;
            }
            let pane = tab.active();
            let entry = pane.entries.get(pane.selected()?)?;
            let quick = ui.get_quick_files();
            if !quick && !self.manual.load(Ordering::Acquire) && !entry.row.folder && crate::preview::auto_document(&entry.path) {
                ui.set_preview_shown(true);
            }
            let outer = pane.view().location.archive().map(|(path, _)| path.to_owned());
            (quick || ui.get_preview_shown()).then(|| (entry.path.clone(), entry.row.name.clone(), outer, entry.row.folder))
        });
        let mut active = self.active.lock().unwrap();
        // A local file uses the same decoded content in the panel and in Quick Look.
        // Only an archive or phone transfer has a different limit in Quick Look.
        let quick = ui.get_quick_files();
        let quick_source = target.as_ref().is_some_and(|(path, _, outer, _)| {
            quick && (outer.is_some() || crate::phones::is_phone(path))
        });
        if active.as_ref().map(|request| (&request.path, request.quick))
            == target.as_ref().map(|(path, ..)| (path, quick_source))
        {
            return;
        }
        active.take();
        ui.set_preview_data(PreviewView::default());
        self.drop_held(runtime);
        ui.set_preview_ready(false);
        ui.set_preview_name(
            target
                .as_ref()
                .map(|(_, name, ..)| name.clone())
                .unwrap_or_default(),
        );
        let Some((path, _, outer, folder)) = target else {
            if ui.get_quick_files() {
                ui.set_preview_data(PreviewView {
                    kind: PreviewKind::Metadata,
                    status: "Select a file to preview".into(),
                    ..PreviewView::default()
                });
                ui.set_preview_ready(true);
            }
            return;
        };
        let token = Arc::new(AtomicBool::new(false));
        let (weak, slots, limit) = (ui.as_weak(), self.slots.clone(), self.max_bytes);
        let (kept, selected, cancelled) = (self.held.clone(), path.clone(), token.clone());
        let task = runtime.spawn(async move {
            let token = cancelled;
            let Ok(slot) = slots.acquire_owned().await else {
                return;
            };
            if token.load(Ordering::Acquire) {
                return;
            }
            let cancelled = token.clone();
            let loaded = tokio::task::spawn_blocking(move || {
                let _slot = slot;
                let most = if quick { MAX_QUICK } else { limit };
                if crate::phones::is_phone(&path) {
                    if folder {
                        return Some(Shown::Note("On the phone. Open it to see what is inside".into()));
                    }
                    let switches = Switches { cancel: cancelled.clone(), ..Switches::default() };
                    return match crate::phones::hold(&path, &switches, most) {
                        Ok(held) => {
                            let loaded = crate::preview::load(&held.path, limit, &cancelled)?;
                            Some(Shown::Loaded(loaded, Some(held)))
                        }
                        Err(error) => Some(Shown::Note(super::phones::trouble(&error))),
                    };
                }
                let Some(outer) = outer else { return crate::preview::load(&path, limit, &cancelled).map(|loaded| Shown::Loaded(loaded, None)) };
                let switches = Switches { cancel: cancelled.clone(), ..Switches::default() };
                match archive::visit(&outer, &path, &switches) {
                    Ok((spot, node)) if spot.opened.nodes[node].folder => {
                        let node = &spot.opened.nodes[node];
                        let size = node.size.map(|size| format!(" · {}", format_bytes(size))).unwrap_or_default();
                        return Some(Shown::Note(format!("{}{size}", plural(node.files, "file"))));
                    }
                    _ => {}
                }
                match archive::fetch(&outer, &path, &switches, most) {
                    Ok((_, _, held)) => {
                        let loaded = crate::preview::load(&held.path, limit, &cancelled)?;
                        Some(Shown::Loaded(loaded, Some(held)))
                    }
                    Err(error) => Some(archive::locked(&error).map_or_else(|| Shown::Note(error.to_string()), Shown::Locked)),
                }
            })
            .await;
            let Ok(Some(loaded)) = loaded else { return };
            let _ = weak.upgrade_in_event_loop(move |ui| {
                if !token.load(Ordering::Acquire) && (ui.get_preview_shown() || ui.get_quick_files()) {
                    let note = |status: String| PreviewView { kind: PreviewKind::Metadata, status: status.into(), ..PreviewView::default() };
                    ui.set_preview_data(match loaded {
                        Shown::Loaded(loaded, held) => {
                            *kept.lock().unwrap() = held;
                            loaded.view()
                        }
                        Shown::Note(status) => note(status),
                        Shown::Locked(lead) => {
                            if quick {
                                return ui.global::<FileDesk>().invoke_archive_locked(lead.into());
                            }
                            note("This file is locked. Press Space to enter the password".into())
                        }
                    });
                    ui.set_preview_ready(true);
                }
            });
        }).abort_handle();
        *active = Some(Active { path: selected, quick: quick_source, cancelled: token, task });
    }
}
