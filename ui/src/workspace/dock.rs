use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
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
    active: Arc<Mutex<Option<(PathBuf, Arc<AtomicBool>)>>>,
    /// The unpacked file on screen. A video or a long document reads it while it is shown.
    held: Arc<Mutex<Option<Arc<Held>>>>,
}

enum Shown {
    Loaded(crate::preview::Loaded),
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

    pub fn cancel(&self) {
        if let Some((_, token)) = self.active.lock().unwrap().take() {
            token.store(true, Ordering::Release);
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
        if active.as_ref().map(|(path, _)| path) == target.as_ref().map(|(path, ..)| path) {
            return;
        }
        if let Some((_, token)) = active.take() {
            token.store(true, Ordering::Release);
        }
        ui.set_preview_data(PreviewView::default());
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
        *active = Some((path.clone(), token.clone()));
        let (weak, slots, limit) = (ui.as_weak(), self.slots.clone(), self.max_bytes);
        let (kept, quick) = (self.held.clone(), ui.get_quick_files());
        runtime.spawn(async move {
            tokio::time::sleep(Duration::from_millis(35)).await;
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
                            *kept.lock().unwrap() = Some(held);
                            Some(Shown::Loaded(loaded))
                        }
                        Err(error) => Some(Shown::Note(super::phones::trouble(&error))),
                    };
                }
                let Some(outer) = outer else { return crate::preview::load(&path, limit, &cancelled).map(Shown::Loaded) };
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
                        *kept.lock().unwrap() = Some(held);
                        Some(Shown::Loaded(loaded))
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
                        Shown::Loaded(loaded) => loaded.view(),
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
        });
    }
}
