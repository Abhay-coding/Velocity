use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use slint::{ComponentHandle, Image, Model, SharedPixelBuffer, SharedString};
use tokio::{runtime::Handle, sync::Semaphore};

use crate::{
    preview::shell_picture::{self, has_icon},
    WorkspaceWindow,
};

/// Pictures kept for each pane. Scrolling back loads the ones that left again.
const MOST_BYTES: usize = 48 * 1024 * 1024;

const WORKERS: usize = 2;

#[derive(Default)]
struct Held {
    revision: SharedString,
    /// Row, picture bytes and the edge it was made for. No picture is remembered as zero bytes.
    rows: HashMap<usize, (usize, u32)>,
    bytes: usize,
}

impl Held {
    fn record(&mut self, row: usize, bytes: usize, edge: u32) {
        let previous = self.rows.insert(row, (bytes, edge)).map_or(0, |entry| entry.0);
        self.bytes = self.bytes - previous + bytes;
    }

    /// Takes the rows that are furthest from the visible ones until the rest fits.
    fn trim(&mut self, visible: (usize, usize), most: usize) -> Vec<usize> {
        if self.bytes <= most {
            return vec![];
        }
        let away = |row: usize| if row < visible.0 { visible.0 - row } else { (row + 1).saturating_sub(visible.1) };
        let mut far: Vec<_> = self.rows.iter().filter(|(row, held)| held.0 > 0 && away(**row) > 0).map(|(row, _)| *row).collect();
        far.sort_by_key(|row| std::cmp::Reverse(away(*row)));
        let mut gone = vec![];
        for row in far {
            if self.bytes <= most {
                break;
            }
            self.bytes -= self.rows.remove(&row).map_or(0, |(bytes, _)| bytes);
            gone.push(row);
        }
        gone
    }
}

#[derive(Clone)]
pub(super) struct Thumbnails {
    jobs: Arc<Mutex<[Option<Arc<AtomicBool>>; super::model::MAX_PANES]>>,
    held: Arc<Mutex<[Held; super::model::MAX_PANES]>>,
    slots: Arc<Semaphore>,
    limit: u64,
}

pub(super) struct Wanted {
    pub slot: usize,
    pub revision: SharedString,
    pub files: Vec<(usize, PathBuf)>,
    /// Longest side in screen pixels.
    pub edge: u32,
    pub visible: (usize, usize),
}

/// A few steps, so dragging the size slider does not decode every file again and again.
pub(super) fn edge_for(pixels: f32) -> u32 {
    [160, 256, 400, 640].into_iter().find(|step| *step as f32 >= pixels).unwrap_or(640)
}

impl Thumbnails {
    pub(super) fn preview_budget(&self) -> (Arc<Semaphore>, u64) {
        (self.slots.clone(), self.limit)
    }

    pub fn new(limit_mb: u64) -> Self {
        Self {
            jobs: Arc::default(),
            held: Arc::default(),
            slots: Arc::new(Semaphore::new(3)),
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

    /// Rows that already have a picture of at least this size.
    pub fn ready(&self, slot: usize, revision: &SharedString, edge: u32, wanted: std::ops::Range<usize>) -> HashSet<usize> {
        let mut held = self.held.lock().unwrap();
        let held = &mut held[slot];
        if held.revision != *revision {
            *held = Held { revision: revision.clone(), ..Held::default() };
        }
        wanted.filter(|row| held.rows.get(row).is_some_and(|(_, made)| *made >= edge)).collect()
    }

    pub fn load(&self, ui: &WorkspaceWindow, wanted: Wanted, token: Arc<AtomicBool>, runtime: &Handle) {
        let Wanted { slot, revision, files, edge, visible } = wanted;
        if files.is_empty() {
            return;
        }
        let (files, next) = (Arc::new(files), Arc::new(AtomicUsize::new(0)));
        for _ in 0..WORKERS.min(files.len()) {
            let (weak, slots, limit, held) = (ui.as_weak(), self.slots.clone(), self.limit, self.held.clone());
            let (files, next, revision, token) = (files.clone(), next.clone(), revision.clone(), token.clone());
            runtime.spawn(async move {
                tokio::time::sleep(Duration::from_millis(30)).await;
                let Ok(permit) = slots.acquire_owned().await else {
                    return;
                };
                tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    while let Some((index, path)) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                        if token.load(Ordering::Acquire) {
                            return;
                        }
                        #[cfg(feature = "desktop-acceptance")]
                        if std::env::var_os("VELOCITY_CONTROLS_ACCEPTANCE").is_some() {
                            REQUESTS.lock().unwrap().push(path.clone());
                        }
                        let (index, image) = (*index, if crate::phones::is_phone(path) {
                            crate::phones::thumbnail(path, &token).and_then(|picture| crate::preview::small_picture(&picture, edge))
                        } else {
                            if path.is_dir() {
                                super::decorations::picture(path, limit, edge, &token)
                            } else {
                                picture(path, limit, edge, &token)
                            }
                        });
                        let image = image.map(|image| {
                            SharedPixelBuffer::clone_from_slice(image.as_raw(), image.width(), image.height())
                        });
                        let (revision, token, held) = (revision.clone(), token.clone(), held.clone());
                        let _ = weak.upgrade_in_event_loop(move |ui| {
                            if !token.load(Ordering::Acquire) {
                                show(&ui, slot, &revision, (index, image, edge), visible, &held);
                            }
                        });
                    }
                });
            });
        }
    }
}

fn picture(path: &std::path::Path, limit: u64, edge: u32, token: &AtomicBool) -> Option<image::RgbaImage> {
    if has_icon(path) {
        shell_picture::icon(path, edge)
    } else {
        crate::preview::load_thumbnail(path, limit, edge, token)
    }
}

/// The picture of one file outside of a pane.
pub(crate) fn card_picture(path: &std::path::Path, limit: u64, edge: u32) -> Option<image::RgbaImage> {
    picture(path, limit, edge, &AtomicBool::new(false))
}

fn show(
    ui: &WorkspaceWindow,
    slot: usize,
    revision: &SharedString,
    (index, image, edge): (usize, Option<SharedPixelBuffer<slint::Rgba8Pixel>>, u32),
    visible: (usize, usize),
    held: &Mutex<[Held; super::model::MAX_PANES]>,
) {
    let pane = super::pane_model(ui, slot);
    let held = &mut held.lock().unwrap()[slot];
    if pane.revision != *revision || held.revision != *revision || index >= pane.thumbnails.row_count() {
        return;
    }
    held.record(index, image.as_ref().map_or(0, |image| image.width() as usize * image.height() as usize * 4), edge);
    if let Some(image) = image {
        pane.thumbnails.set_row_data(index, Image::from_rgba8(image));
    }
    for row in held.trim(visible, MOST_BYTES) {
        pane.thumbnails.set_row_data(row, Image::default());
    }
}

#[cfg(feature = "desktop-acceptance")]
pub(crate) static REQUESTS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_far_from_the_visible_rows_leave_first() {
        let mut held = Held::default();
        for row in 0..100 {
            held.record(row, 10, 160);
        }
        let gone = held.trim((40, 60), 300);
        assert_eq!(gone.len(), 70);
        assert!((40..60).all(|row| held.rows.contains_key(&row)));
        assert!(gone.contains(&0) && gone.contains(&99));
        // Visible pictures stay, even when they alone are over the limit.
        assert_eq!(held.trim((40, 60), 50).len(), 10);
        assert_eq!(held.rows.len(), 20);
        assert_eq!([edge_for(100.), edge_for(300.), edge_for(5000.)], [160, 400, 640]);
    }
}
