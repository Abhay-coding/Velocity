use std::{
    fs,
    os::windows::fs::MetadataExt,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

use slint::{ComponentHandle, Image, ModelRc, SharedPixelBuffer, SharedString, VecModel};
use velocity_core::file_kind::FileKind;
use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM};

use super::{hidden, revision, Browser};
use crate::{preview, FileDesk, WorkspaceWindow};

const DWELL: Duration = Duration::from_millis(150);
const SCAN_TIME: Duration = Duration::from_millis(50);
const SCAN_LIMIT: usize = 128;
const DECODE_LIMIT: usize = 6;
const CARDS: usize = 3;

pub(super) struct Request {
    slot: i32,
    row: i32,
    cancel: Arc<AtomicBool>,
}

impl Drop for Request {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

impl Browser {
    pub(super) fn wire_peek(&self, ui: &WorkspaceWindow) {
        let (weak, browser) = (ui.as_weak(), self.clone());
        ui.global::<FileDesk>()
            .on_peek_folder(move |slot, row, version, open| {
                if let Some(ui) = weak.upgrade() {
                    browser.peek_folder(&ui, slot, row, version, open);
                }
            });
    }

    fn peek_folder(
        &self,
        ui: &WorkspaceWindow,
        slot: i32,
        row: i32,
        version: SharedString,
        open: bool,
    ) {
        let desk = ui.global::<FileDesk>();
        if !open {
            let matches = self
                .peek
                .borrow()
                .as_ref()
                .is_some_and(|request| request.slot == slot && (row < 0 || request.row == row));
            if matches {
                self.peek.borrow_mut().take();
                desk.set_peek_row(-1);
            }
            return;
        }

        let path = (|| {
            // A tile can change hover state while the browser is painting a listing.
            let state = self.state.try_lock().ok()?;
            let tab = state.active()?;
            let pane = tab.panes.get(slot as usize)?;
            pane.view().location.path()?;
            let item = pane.entries.get(row as usize)?;
            (revision(pane) == version && !pane.loading() && item.row.folder && !item.shell)
                .then(|| item.path.clone())
        })();
        let Some(path) = path else { return };
        let cancel = Arc::new(AtomicBool::new(false));
        self.peek.replace(Some(Request {
            slot,
            row,
            cancel: cancel.clone(),
        }));
        desk.set_peek_row(-1);
        desk.set_peek_images(ModelRc::new(VecModel::default()));

        let (slots, limit) = self.thumbnails.preview_budget();
        let weak = ui.as_weak();
        let show_hidden = hidden::shown();
        self.services.runtime.spawn(async move {
            tokio::time::sleep(DWELL).await;
            if cancel.load(Ordering::Acquire) {
                return;
            }
            let Ok(permit) = slots.acquire_owned().await else {
                return;
            };
            let scan_cancel = cancel.clone();
            let images = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                sample(&path, show_hidden, limit, &scan_cancel)
            })
            .await
            .unwrap_or_default();
            if cancel.load(Ordering::Acquire) || images.is_empty() {
                return;
            }
            let _ = weak.upgrade_in_event_loop(move |ui| {
                if cancel.load(Ordering::Acquire) {
                    return;
                }
                let pane = super::pane_model(&ui, slot as usize);
                if pane.revision != version || slot >= ui.get_pane_count() {
                    return;
                }
                let desk = ui.global::<FileDesk>();
                if desk.get_dropping() {
                    return;
                }
                let images: Vec<_> = images
                    .into_iter()
                    .map(|image| {
                        let buffer = SharedPixelBuffer::clone_from_slice(
                            image.as_raw(),
                            image.width(),
                            image.height(),
                        );
                        Image::from_rgba8(buffer)
                    })
                    .collect();
                desk.set_peek_images(ModelRc::new(VecModel::from(images)));
                desk.set_peek_revision(version);
                desk.set_peek_slot(slot);
                desk.set_peek_row(row);
            });
        });
    }
}

fn sample(
    path: &Path,
    show_hidden: bool,
    limit: u64,
    cancel: &AtomicBool,
) -> Vec<image::RgbaImage> {
    if cancel.load(Ordering::Acquire)
        || !preview::can_read_local(path)
        || path.ancestors().any(|part| {
            fs::symlink_metadata(part).map_or(true, |data| {
                preview::attributes_block_preview(data.file_attributes())
            })
        })
    {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(path) else {
        return Vec::new();
    };
    let deadline = Instant::now() + SCAN_TIME;
    #[cfg(debug_assertions)]
    let started = Instant::now();
    let mut candidates = Vec::new();
    for entry in entries.take(SCAN_LIMIT) {
        if cancel.load(Ordering::Acquire) || Instant::now() >= deadline {
            break;
        }
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        let Some(extension) = path.extension().and_then(|value| value.to_str()) else {
            continue;
        };
        let extension = extension.to_ascii_lowercase();
        if ![FileKind::Image, FileKind::Video]
            .iter()
            .any(|kind| kind.extensions().contains(&extension.as_str()))
        {
            continue;
        }
        let Ok(data) = entry.metadata() else { continue };
        let attrs = data.file_attributes();
        if data.is_file()
            && !preview::attributes_block_preview(attrs)
            && (show_hidden || attrs & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM) == 0)
        {
            candidates.push(path);
            if candidates.len() == DECODE_LIMIT {
                break;
            }
        }
    }
    let images: Vec<_> = candidates
        .into_iter()
        .take_while(|_| !cancel.load(Ordering::Acquire))
        .filter_map(|path| preview::load_thumbnail(&path, limit, 128, cancel))
        .take(CARDS)
        .collect();
    #[cfg(debug_assertions)]
    tracing::debug!(
        cards = images.len(),
        elapsed_ms = started.elapsed().as_millis(),
        "Folder peek finished"
    );
    images
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_at_most_three_and_does_not_descend() {
        let fixture = tempfile::tempdir().unwrap();
        let folder = fixture.path();
        let nested = folder.join("nested");
        fs::create_dir(&nested).unwrap();
        let image = image::RgbaImage::new(16, 16);
        image.save(nested.join("photo.png")).unwrap();
        let cancel = AtomicBool::new(false);
        assert!(sample(folder, true, 1024 * 1024, &cancel).is_empty());
        for position in 0..5 {
            image
                .save(folder.join(format!("photo-{position}.png")))
                .unwrap();
        }
        assert_eq!(sample(folder, true, 1024 * 1024, &cancel).len(), 3);
        cancel.store(true, Ordering::Release);
        assert!(sample(folder, true, 1024 * 1024, &cancel).is_empty());
    }
}
