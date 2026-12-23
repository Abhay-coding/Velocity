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

use crate::{PreviewKind, PreviewView, WorkspaceWindow};

use super::model::Workspace;

#[derive(Clone)]
pub(super) struct Dock {
    max_bytes: u64,
    manual: Arc<AtomicBool>,
    slots: Arc<Semaphore>,
    active: Arc<Mutex<Option<(PathBuf, Arc<AtomicBool>)>>>,
}

impl Dock {
    pub fn new(max_mb: u64) -> Self {
        Self {
            manual: Arc::default(),
            max_bytes: max_mb * 1024 * 1024,
            slots: Arc::new(Semaphore::new(2)),
            active: Arc::default(),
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
            (quick || ui.get_preview_shown()).then(|| (entry.path.clone(), entry.row.name.clone()))
        });
        let mut active = self.active.lock().unwrap();
        if active.as_ref().map(|(path, _)| path) == target.as_ref().map(|(path, _)| path) {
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
                .map(|(_, name)| name.clone())
                .unwrap_or_default(),
        );
        let Some((path, _)) = target else {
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
                crate::preview::load(&path, limit, &cancelled)
            })
            .await;
            let Ok(Some(loaded)) = loaded else { return };
            let _ = weak.upgrade_in_event_loop(move |ui| {
                if !token.load(Ordering::Acquire) && (ui.get_preview_shown() || ui.get_quick_files()) {
                    ui.set_preview_data(loaded.view());
                    ui.set_preview_ready(true);
                }
            });
        });
    }
}
