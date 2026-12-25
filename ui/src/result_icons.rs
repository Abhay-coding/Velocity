//! Search results show the real icon of an app or shortcut once its row is on screen.

use std::{cell::RefCell, collections::HashMap, path::PathBuf, rc::Rc, sync::Arc, time::Duration};

use slint::{ComponentHandle, Image, Model, ModelRc, SharedPixelBuffer, VecModel};
use tokio::{runtime::Handle, sync::Semaphore};

use crate::{preview::shell_picture, ResultIcon, SearchBar};

/// Icons are about 2 KB each, so this stays well under a megabyte.
const REMEMBERED: usize = 300;

thread_local! {
    static KNOWN: RefCell<HashMap<PathBuf, Option<Image>>> = RefCell::default();
}

pub(crate) fn wire(ui: &SearchBar, runtime: Handle, path_of: impl Fn(usize) -> Option<PathBuf> + 'static) {
    ui.set_result_icons(ModelRc::new(VecModel::<ResultIcon>::default()));
    let (weak, slots, path_of) = (ui.as_weak(), Arc::new(Semaphore::new(2)), Rc::new(path_of));
    ui.on_result_icon_wanted(move |id| {
        let (weak, slots, path_of, runtime) = (weak.clone(), slots.clone(), path_of.clone(), runtime.clone());
        // Rows ask while they are being laid out, when the list may not change.
        slint::Timer::single_shot(Duration::ZERO, move || {
            let (Some(ui), Ok(id)) = (weak.upgrade(), usize::try_from(id)) else { return };
            let Some(path) = path_of(id).filter(|path| shell_picture::has_icon(path)) else { return };
            if let Some(known) = KNOWN.with_borrow(|known| known.get(&path).cloned()) {
                return show(&ui, id, &path, known);
            }
            let edge = (18. * ui.window().scale_factor()).round() as u32;
            let weak = ui.as_weak();
            runtime.spawn(async move {
                let Ok(_permit) = slots.acquire_owned().await else { return };
                let Ok((path, picture)) = tokio::task::spawn_blocking(move || {
                    let picture = shell_picture::icon(&path, edge);
                    (path, picture)
                })
                .await
                else {
                    return;
                };
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    let picture = picture.map(|picture| {
                        Image::from_rgba8(SharedPixelBuffer::clone_from_slice(picture.as_raw(), picture.width(), picture.height()))
                    });
                    KNOWN.with_borrow_mut(|known| {
                        if known.len() >= REMEMBERED {
                            known.clear();
                        }
                        known.insert(path.clone(), picture.clone());
                    });
                    show(&ui, id, &path, picture);
                });
            });
        });
    });
}

/// The row compares the path, so an icon that arrives after the results changed never shows on another file.
fn show(ui: &SearchBar, id: usize, path: &std::path::Path, picture: Option<Image>) {
    let icons = ui.get_result_icons();
    let Some(icons) = icons.as_any().downcast_ref::<VecModel<ResultIcon>>() else { return };
    let Some(picture) = picture else { return };
    while icons.row_count() <= id {
        icons.push(ResultIcon::default());
    }
    icons.set_row_data(id, ResultIcon { path: path.to_string_lossy().as_ref().into(), picture });
}
