//! Remembers pane sizes and viewer choices between runs.
use std::{cell::RefCell, path::PathBuf, time::Duration};

use serde::{Deserialize, Serialize};
use slint::ComponentHandle;

use crate::PreviewHost;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Layout {
    pub search_width: f32,
    pub folder_width: f32,
    pub folder_height: f32,
    pub quick_width: f32,
    pub quick_height: f32,
    pub office: bool,
    pub volume: f32,
}

impl Default for Layout {
    fn default() -> Self {
        // Zero means the size has never been changed.
        Self { search_width: 0., folder_width: 0., folder_height: 0., quick_width: 0., quick_height: 0., office: true, volume: 0.8 }
    }
}

impl Layout {
    fn read(text: &str) -> Self {
        let mut layout: Self = toml::from_str(text).unwrap_or_default();
        for side in [&mut layout.search_width, &mut layout.folder_width, &mut layout.folder_height, &mut layout.quick_width, &mut layout.quick_height] {
            if !(100. ..=10_000.).contains(side) {
                *side = 0.;
            }
        }
        layout.volume = if layout.volume.is_finite() { layout.volume.clamp(0., 1.) } else { 0.8 };
        layout
    }
}

#[derive(Default)]
struct Store {
    path: Option<PathBuf>,
    layout: Layout,
    timer: slint::Timer,
}

thread_local! {
    static STORE: RefCell<Store> = RefCell::default();
}

/// Without a path, choices last until the app closes.
pub(crate) fn open(path: Option<PathBuf>) {
    let text = path.as_ref().and_then(|path| std::fs::read_to_string(path).ok()).unwrap_or_default();
    STORE.with_borrow_mut(|store| {
        store.layout = Layout::read(&text);
        store.path = path;
    });
}

pub(crate) fn get() -> Layout {
    STORE.with_borrow(|store| store.layout)
}

pub(crate) fn change(edit: impl FnOnce(&mut Layout)) {
    STORE.with_borrow_mut(|store| {
        let old = store.layout;
        edit(&mut store.layout);
        if store.layout == old || store.path.is_none() {
            return;
        }
        store.timer.start(slint::TimerMode::SingleShot, Duration::from_millis(400), || {
            let (path, layout) = STORE.with_borrow(|store| (store.path.clone(), store.layout));
            std::thread::spawn(move || {
                if let Some(Err(error)) = path.map(|path| crate::folder_setup::save(&path, &layout)) {
                    tracing::warn!(%error, "Could not save the preview layout");
                }
            });
        });
    });
}

pub(super) fn connect<T: ComponentHandle + 'static>(ui: &T, host: fn(&T) -> PreviewHost<'_>) {
    let (view, layout) = (host(ui), get());
    view.set_search_width(layout.search_width);
    view.set_folder_width(layout.folder_width);
    view.set_folder_height(layout.folder_height);
    view.set_office(layout.office);
    view.set_media_volume(layout.volume);
    let weak = ui.as_weak();
    view.on_layout_changed(move || {
        let Some(ui) = weak.upgrade() else { return };
        let view = host(&ui);
        change(|layout| {
            layout.search_width = view.get_search_width();
            layout.folder_width = view.get_folder_width();
            layout.folder_height = view.get_folder_height();
            layout.office = view.get_office();
            layout.volume = view.get_media_volume();
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_sizes_survive_and_bad_ones_are_dropped() {
        let layout = Layout { folder_width: 512., office: false, ..Layout::default() };
        assert_eq!(Layout::read(&toml::to_string(&layout).unwrap()), layout);
        assert_eq!(Layout::read("folder_width = 99999999.0\nvolume = nan"), Layout::default());
        assert_eq!(Layout::read("not a layout"), Layout::default());
    }
}
