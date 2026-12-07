use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use slint::{ComponentHandle, Image, Model, SharedPixelBuffer, SharedString};
use tokio::{runtime::Handle, sync::Semaphore};

use crate::WorkspaceWindow;

#[derive(Clone)]
pub(super) struct Thumbnails {
    jobs: Arc<Mutex<[Option<Arc<AtomicBool>>; 2]>>,
    slots: Arc<Semaphore>,
    limit: u64,
}

impl Thumbnails {
    pub fn new(limit_mb: u64) -> Self {
        Self {
            jobs: Arc::default(),
            slots: Arc::new(Semaphore::new(2)),
            limit: limit_mb * 1024 * 1024,
        }
    }

    pub fn supersede(&self, slot: usize) -> Arc<AtomicBool> {
        let new = Arc::new(AtomicBool::new(false));
        if let Some(old) = self.jobs.lock().unwrap()[slot].replace(new.clone()) {
            old.store(true, Ordering::Release);
        }
        new
    }

    pub fn load(
        &self,
        ui: &WorkspaceWindow,
        slot: usize,
        revision: SharedString,
        files: Vec<(usize, PathBuf)>,
        token: Arc<AtomicBool>,
        runtime: &Handle,
    ) {
        if files.is_empty() {
            return;
        }
        let (weak, slots, limit) = (ui.as_weak(), self.slots.clone(), self.limit);
        runtime.spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            let Ok(permit) = slots.acquire_owned().await else {
                return;
            };
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                for (index, path) in files {
                    if token.load(Ordering::Acquire) {
                        return;
                    }
                    #[cfg(feature = "desktop-acceptance")]
                    if std::env::var_os("VELOCITY_CONTROLS_ACCEPTANCE").is_some() {
                        REQUESTS.lock().unwrap().push(path.clone());
                    }
                    let Some(image) = crate::preview::load(&path, limit, &token)
                        .and_then(|loaded| loaded.thumbnail())
                    else {
                        continue;
                    };
                    let (revision, token) = (revision.clone(), token.clone());
                    let _ = weak.upgrade_in_event_loop(move |ui| {
                        if token.load(Ordering::Acquire) {
                            return;
                        }
                        let pane = if slot == 0 {
                            ui.get_first()
                        } else {
                            ui.get_second()
                        };
                        if pane.revision != revision || pane.view.mode != 1 {
                            return;
                        }
                        let pixels = SharedPixelBuffer::clone_from_slice(
                            image.as_raw(),
                            image.width(),
                            image.height(),
                        );
                        pane.thumbnails
                            .set_row_data(index, Image::from_rgba8(pixels));
                    });
                }
            });
        });
    }
}

#[cfg(feature = "desktop-acceptance")]
pub(crate) static REQUESTS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
