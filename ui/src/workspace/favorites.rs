//! The sidebar's own menus: favorites can be renamed, moved and removed, and tags edited.
use std::path::{Path, PathBuf};

use slint::ComponentHandle;

use super::{
    places::{Destination, Place},
    Browser, Location, TabSnapshot, WorkspaceWindow,
};
use crate::{
    quick_access::{change_favorites, favorites, Favorite},
    PlaceDesk,
};

const MOST: usize = 24;

impl Place {
    pub fn location(&self) -> Location {
        match &self.destination {
            Destination::Folder(path) => Location::folder(path.clone()),
            Destination::Phone(name) => Location::Phone { path: crate::phones::root(name) },
            Destination::Computer => Location::Computer,
            Destination::Tag(id) => Location::Tag { id: *id, name: self.name.clone() },
            Destination::Shell(target) => Location::Namespace {
                name: self.name.clone(),
                address: target.to_string_lossy().into_owned(),
            },
        }
    }

    fn favorite(&self) -> Option<&Path> {
        match &self.destination {
            Destination::Folder(path) if self.glyph == "pin" => Some(path),
            _ => None,
        }
    }
}

/// Moves one favorite up or down. Returns false at either end.
fn shift(list: &mut [Favorite], path: &Path, down: bool) -> bool {
    let Some(from) = list.iter().position(|item| item.path == path) else { return false };
    let to = if down { from + 1 } else { from.wrapping_sub(1) };
    if to >= list.len() {
        return false;
    }
    list.swap(from, to);
    true
}

impl Browser {
    pub(super) fn wire_places(&self, ui: &WorkspaceWindow) {
        macro_rules! handle {
            ($event:ident, |$owner:ident, $window:ident $(, $arg:ident)*| $body:block) => {{
                let ($owner, weak) = (self.clone(), ui.as_weak());
                ui.global::<PlaceDesk>().$event(move |$($arg),*| {
                    let Some($window) = weak.upgrade() else { return };
                    $body
                });
            }};
        }
        handle!(on_prepare, |this, ui, index| {
            let Some(place) = this.place(index) else { return };
            let desk = ui.global::<PlaceDesk>();
            desk.set_menu_glyph(place.glyph.as_str().into());
            desk.set_menu_folder(matches!(&place.destination, Destination::Folder(path) if path.is_absolute()));
            if let Some(path) = place.favorite() {
                let list = favorites();
                desk.set_menu_first(list.first().is_some_and(|item| item.path == path));
                desk.set_menu_last(list.last().is_some_and(|item| item.path == path));
            }
        });
        handle!(on_act, |this, ui, index, action| {
            let Some(place) = this.place(index) else { return };
            match (action, place.favorite()) {
                (0, _) => this.add_tab(&ui, TabSnapshot::at(place.location())),
                (1 | 2, Some(path)) => {
                    this.edit_favorites(|list| {
                        shift(list, path, action == 2);
                        Ok(String::new())
                    });
                }
                (3, Some(path)) => this.edit_favorites(|list| {
                    list.retain(|item| item.path != path);
                    Ok(format!("{} was removed from favorites. The folder is still there.", place.name))
                }),
                (4, _) => this.edit_tags(&ui, vec![]),
                (5, _) => {
                    if let super::places::Destination::Folder(path) = &place.destination {
                        this.eject(&ui, Some(path));
                    }
                }
                (6, _) => ui.global::<crate::SettingsDesk>().invoke_show_page(1),
                (19 | 20, _) => {
                    if let Destination::Folder(path) = place.destination {
                        this.change_folder_icon(&ui, path, action == 20);
                    }
                }
                (10..=18, _) => {
                    let Destination::Folder(path) = place.destination else { return };
                    let color = action - 10;
                    let (weak, browser) = (ui.as_weak(), this.clone());
                    let task = this.services.runtime.spawn_blocking(move || super::decorations::set(&path, color));
                    let _ = slint::spawn_local(async move {
                        let (Some(ui), Ok(result)) = (weak.upgrade(), task.await) else { return };
                        match result {
                            Ok(()) => {
                                browser.places_changed();
                                browser.each_window(|window| window.invoke_transfer_done());
                            }
                            Err(error) => ui.set_action_notice(error.to_string().into()),
                        }
                    });
                }
                _ => {}
            }
        });
        handle!(on_renamed, |this, ui, index| {
            let name = ui.global::<PlaceDesk>().get_new_name().trim().to_owned();
            let Some(place) = this.place(index) else { return };
            let Some(path) = place.favorite().filter(|_| name != place.name) else { return };
            this.edit_favorites(|list| {
                if name.chars().count() > 80 || name.chars().any(char::is_control) {
                    return Err("Enter a name of up to 80 characters".into());
                }
                if let Some(item) = list.iter_mut().find(|item| item.path == path) {
                    // An empty name brings the folder's own name back.
                    item.name = name.clone();
                }
                Ok(String::new())
            });
        });
        handle!(on_changed, |this, ui| {
            this.refresh_places(&ui);
            this.repaint_tags(&ui);
        });
    }

    pub(super) fn change_folder_icon(&self, ui: &WorkspaceWindow, path: PathBuf, reset: bool) {
        if reset {
            self.save_folder_icon(ui, path, None);
        } else {
            let browser = self.clone();
            crate::folder_setup::pick(ui, "Choose a folder icon image", false, move |ui, result| match result {
                Ok(Some(icon)) => browser.save_folder_icon(ui, path, Some(icon)),
                Ok(None) => {}
                Err(error) => ui.set_action_notice(error.into()),
            });
        }
    }

    fn save_folder_icon(&self, ui: &WorkspaceWindow, path: PathBuf, icon: Option<PathBuf>) {
        let (weak, browser) = (ui.as_weak(), self.clone());
        let task = self.services.runtime.spawn_blocking(move || super::decorations::set_icon(&path, icon));
        let _ = slint::spawn_local(async move {
            let (Some(ui), Ok(result)) = (weak.upgrade(), task.await) else { return };
            match result {
                Ok(()) => {
                    browser.places_changed();
                    browser.each_window(|window| window.invoke_transfer_done());
                }
                Err(error) => ui.set_action_notice(error.to_string().into()),
            }
        });
    }

    fn place(&self, index: i32) -> Option<Place> {
        self.places.lock().unwrap().get(index as usize).cloned()
    }

    pub(super) fn places_changed(&self) {
        self.each_window(|ui| ui.global::<PlaceDesk>().invoke_changed());
    }

    fn edit_favorites(&self, change: impl FnOnce(&mut Vec<Favorite>) -> Result<String, String>) {
        let Some(primary) = self.primary.upgrade() else { return };
        let message = change_favorites(&primary, change).unwrap_or_else(|error| error);
        self.each_window(|ui| ui.set_action_notice(message.as_str().into()));
        self.places_changed();
    }

    /// The selected folder, or the open one.
    pub(super) fn favorite_target(&self) -> Option<PathBuf> {
        let state = self.state.lock().unwrap();
        let pane = state.active()?.active();
        match pane.selected().map(|index| &pane.entries[index]) {
            Some(entry) if entry.shell => None,
            Some(entry) if entry.row.folder => Some(entry.path.clone()),
            _ => pane.view().location.path().map(Path::to_owned),
        }
    }

    pub(super) fn toggle_favorite(&self, path: PathBuf) {
        let name = super::folder_name(&path);
        self.edit_favorites(|list| {
            if list.iter().any(|item| item.path == path) {
                list.retain(|item| item.path != path);
                return Ok(format!("{name} was removed from favorites"));
            }
            if path.to_str().is_none() {
                return Err("This folder name uses characters that cannot be saved".into());
            }
            if list.len() >= MOST {
                return Err(format!("There is room for {MOST} favorites. Remove one first."));
            }
            list.push(Favorite { path, name: String::new() });
            Ok(format!("{name} was added to favorites"))
        });
    }

    fn repaint_tags(&self, ui: &WorkspaceWindow) {
        let tagged = {
            let state = self.state.lock().unwrap();
            let Some(tab) = state.active() else { return };
            let shown = &tab.panes[..tab.visible()];
            for (slot, pane) in shown.iter().enumerate() {
                super::paint_tags(ui, pane, slot);
            }
            shown.iter().map(|pane| pane.view().location.is_tag()).collect::<Vec<_>>()
        };
        for (slot, _) in tagged.iter().enumerate().filter(|(_, tagged)| **tagged) {
            self.present(ui, Some(slot));
        }
    }
}

#[test]
fn favorites_move_one_step_and_stop_at_the_ends() {
    let mut list: Vec<_> =
        ["A", "B", "C"].iter().map(|name| Favorite { path: PathBuf::from(name), name: String::new() }).collect();
    let order = |list: &[Favorite]| list.iter().map(|item| item.path.to_string_lossy().into_owned()).collect::<String>();
    assert!(shift(&mut list, Path::new("C"), false));
    assert_eq!(order(&list), "ACB");
    assert!(!shift(&mut list, Path::new("A"), false) && !shift(&mut list, Path::new("B"), true));
    assert!(!shift(&mut list, Path::new("missing"), true));
    assert_eq!(order(&list), "ACB");
}
