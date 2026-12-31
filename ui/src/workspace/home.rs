//! The overview, the page of a new tab: what is pinned, favorites, saved layouts, what was open lately, drives and tags.
//! It has no path, so no file operation can go there.
use std::path::{Path, PathBuf};

use slint::{ComponentHandle, Model, ModelRc, VecModel};

use super::{decorations, display, folder_name, places::Destination, Browser, Location, WorkspaceWindow};
use crate::{options, HomeBlock, HomeDesk, HomeItem};

const BLOCKS: [(&str, &str); 7] = [
    ("pins", "Pinned"),
    ("places", "Folders"),
    ("layouts", "Continue"),
    ("files", "Recent files"),
    ("folders", "Recent folders"),
    ("drives", "Drives"),
    ("tags", "Tags"),
];
const FEW: usize = 8;

struct Item {
    name: String,
    note: String,
    address: String,
    glyph: &'static str,
    folder: bool,
    category: String,
    color: i32,
    used: f32,
    missing: bool,
    picture: Option<image::RgbaImage>,
    decoration: i32,
}

impl Item {
    fn new(name: String, note: String, address: String, glyph: &'static str) -> Self {
        Self { name, note, address, glyph, folder: false, category: String::new(), color: 0, used: -1., missing: false, picture: None, decoration: 0 }
    }

    fn at(path: &Path) -> Self {
        let mut item = Self::new(folder_name(path), path.parent().map(display).unwrap_or_default(), display(path), "");
        item.category = crate::file_icon_category(path).into();
        item
    }

    /// The look that the user gave to this folder, as in the sidebar.
    fn dressed(mut self, path: &Path) -> Self {
        if !remote(path) {
            self.decoration = decorations::color(path);
            if decorations::has_icon(path) {
                self.picture = decorations::picture(path, 24 * 1024 * 1024, 64, &Default::default());
            }
        }
        self
    }

    fn shown(self) -> HomeItem {
        HomeItem {
            name: self.name.into(),
            note: self.note.into(),
            address: self.address.into(),
            glyph: self.glyph.into(),
            folder: self.folder,
            category: self.category.into(),
            color: self.color,
            used: self.used,
            missing: self.missing,
            picture: self.picture.map_or_else(slint::Image::default, |picture| {
                slint::Image::from_rgba8(slint::SharedPixelBuffer::clone_from_slice(picture.as_raw(), picture.width(), picture.height()))
            }),
            decoration: self.decoration,
        }
    }
}

/// Every block once: first those with a chosen place, then the others where they usually are.
fn ordered(order: &[String]) -> Vec<(&'static str, &'static str)> {
    let mut blocks: Vec<_> = order.iter().filter_map(|id| BLOCKS.into_iter().find(|block| block.0 == id)).collect();
    for (at, block) in BLOCKS.into_iter().enumerate() {
        if !blocks.contains(&block) {
            // Behind the block that it usually follows.
            let place = BLOCKS[..at].iter().rev().find_map(|before| blocks.iter().position(|one| one == before)).map_or(0, |place| place + 1);
            blocks.insert(place, block);
        }
    }
    let mut seen = Vec::new();
    blocks.retain(|block| !seen.contains(block) && { seen.push(*block); true });
    blocks
}

/// Swaps a block with the next one that can be seen.
fn moved(order: &[String], shown: &[&str], id: &str, step: i32) -> Vec<String> {
    let mut all: Vec<_> = ordered(order).into_iter().map(|(id, _)| id.to_owned()).collect();
    let next = shown.iter().position(|one| *one == id).and_then(|at| at.checked_add_signed(step as isize)).and_then(|at| shown.get(at));
    let place = |id: &str| all.iter().position(|one| one == id);
    if let (Some(from), Some(to)) = (place(id), next.and_then(|next| place(next))) {
        let block = all.remove(from);
        all.insert(to, block);
    }
    all
}

/// A drive that is not connected or a network folder can keep a question waiting for long.
fn remote(path: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    let Some(root) = path.ancestors().last() else { return true };
    let wide: Vec<u16> = root.as_os_str().encode_wide().chain([0]).collect();
    root.as_os_str().to_string_lossy().starts_with(r"\\") || unsafe { windows_sys::Win32::Storage::FileSystem::GetDriveTypeW(wide.as_ptr()) } == 4
}

/// None for what cannot be asked quickly.
fn there(path: &Path) -> Option<bool> {
    (!remote(path)).then(|| path.symlink_metadata().is_ok())
}

pub(super) fn pin_label(files: &[PathBuf]) -> &'static str {
    let pins = options::home().pins;
    if !files.is_empty() && files.iter().all(|file| pins.contains(file)) { "Unpin from Overview" } else { "Pin to Overview" }
}

impl Browser {
    pub(super) fn wire_home(&self, ui: &WorkspaceWindow) {
        let desk = ui.global::<HomeDesk>();
        macro_rules! handle {
            ($event:ident, |$owner:ident, $window:ident $(, $arg:ident)*| $body:expr) => {{
                let ($owner, weak) = (self.clone(), ui.as_weak());
                desk.$event(move |$($arg),*| {
                    let Some($window) = weak.upgrade() else { return };
                    $body
                });
            }};
        }
        handle!(on_refresh, |this, ui| if this.home_shown() { this.refresh_home(&ui) });
        handle!(on_open, |this, ui, slot, block, address, new_tab| this.open_home_item(&ui, slot, &block, &address, new_tab));
        handle!(on_search, |this, ui, slot, text| {
            ui.invoke_activate_pane(slot);
            let text = text.trim().to_owned();
            if super::places::address_path(&text).is_some() || text.starts_with("shell:") {
                return ui.invoke_enter_address(text.into());
            }
            this.navigate(&ui, |pane| {
                pane.visit_location(Location::Indexed);
                pane.filter(text, false)
            });
        });
        handle!(on_forget, |this, _ui, block, address| {
            let path = Path::new(address.as_str());
            if block == "pins" {
                options::change_home(|home| home.pins.retain(|pin| pin != path));
            } else if let Some(primary) = this.primary.upgrade() {
                crate::quick_access::forget_recent(&primary, Some(path));
            }
            this.home_changed();
        });
        handle!(on_clear_recent, |this, _ui| {
            if let Some(primary) = this.primary.upgrade() {
                crate::quick_access::forget_recent(&primary, None);
            }
            this.home_changed();
        });
        handle!(on_arrange, |this, ui, block, change| {
            let shown: Vec<_> = ui.global::<HomeDesk>().get_blocks().iter().map(|block| block.id.to_string()).collect();
            let shown: Vec<&str> = shown.iter().map(String::as_str).collect();
            options::change_home(|home| match change {
                0 => home.hidden.push(block.to_string()),
                2 => home.hidden.retain(|hidden| *hidden != block.as_str()),
                step => home.order = moved(&home.order, &shown, &block, step),
            });
            this.home_changed();
        });
        let (this, weak) = (self.clone(), ui.as_weak());
        ui.on_go_home_page(move || {
            let Some(ui) = weak.upgrade() else { return };
            this.navigate(&ui, |pane| {
                pane.visit_location(Location::Home);
                true
            });
        });
    }

    fn home_shown(&self) -> bool {
        self.state.lock().unwrap().active().is_some_and(|tab| tab.panes.iter().take(tab.visible()).any(|pane| pane.view().location == Location::Home))
    }

    fn home_changed(&self) {
        self.each_window(|ui| ui.global::<HomeDesk>().invoke_refresh());
    }

    pub(super) fn pin_home(&self, ui: &WorkspaceWindow, files: Vec<PathBuf>) {
        if files.is_empty() {
            return;
        }
        let off = pin_label(&files).starts_with("Un");
        options::change_home(|home| {
            home.pins.retain(|pin| !files.contains(pin));
            if !off {
                home.pins.extend(files);
                home.pins.truncate(48);
            }
        });
        ui.set_action_notice(if off { "Taken off the overview." } else { "Pinned to the overview. A new tab shows it." }.into());
        self.home_changed();
    }

    fn open_home_item(&self, ui: &WorkspaceWindow, slot: i32, block: &str, address: &str, new_tab: bool) {
        ui.invoke_activate_pane(slot);
        if block == "layouts" {
            return ui.invoke_load_workspace(address.into());
        }
        let place = address.strip_prefix("place:").and_then(|index| index.parse::<usize>().ok());
        let location = match place {
            Some(index) => match self.places.lock().unwrap().get(index).map(super::places::Place::location) {
                Some(location) => location,
                None => return,
            },
            None => {
                // The page knows already which pins are folders. Asking a drive again could hold the window up.
                let blocks = ui.global::<HomeDesk>().get_blocks();
                let shown = blocks.iter().find(|one| one.id == block);
                let item = shown.and_then(|one| one.items.iter().find(|item| item.address == address));
                if !item.is_some_and(|item| item.folder) {
                    return self.open_home_file(ui, address.into());
                }
                Location::folder(address.into())
            }
        };
        if new_tab {
            self.add_tab(ui, super::TabSnapshot::at(location));
        } else {
            self.navigate(ui, |pane| {
                pane.visit_location(location);
                true
            });
        }
        ui.invoke_focus_list();
    }

    /// A file opens as it does in a folder.
    fn open_home_file(&self, ui: &WorkspaceWindow, path: PathBuf) {
        let (weak, primary) = (ui.as_weak(), self.primary.clone());
        self.services.runtime.spawn_blocking(move || {
            if super::open_from_worker(&path).is_ok() {
                super::remember(&primary, &path);
                return;
            }
            let _ = weak.upgrade_in_event_loop(move |ui| {
                ui.global::<HomeDesk>().set_message(format!("Could not open {}. It may have been moved or deleted.", folder_name(&path)).into());
            });
        });
    }

    /// Collects the page away from the window, so a slow drive holds nothing up.
    pub(super) fn refresh_home(&self, ui: &WorkspaceWindow) {
        let settings = options::home();
        let places = self.places.lock().unwrap().clone();
        let layouts = self.services.sessions.names().unwrap_or_default();
        let (files, folders) = (crate::quick_access::recent(), self.commands.folders());
        let weak = ui.as_weak();
        self.services.runtime.spawn_blocking(move || {
            let (mut shown, mut hidden) = (Vec::new(), Vec::new());
            for (id, title) in ordered(&settings.order) {
                if settings.hidden.iter().any(|hidden| hidden == id) {
                    hidden.push((id, title, Vec::new()));
                    continue;
                }
                let items: Vec<Item> = match id {
                    "pins" => settings.pins.iter().map(|path| {
                        let mut item = Item::at(path);
                        item.missing = there(path) == Some(false);
                        item.folder = !remote(path) && path.is_dir();
                        if item.folder { item.dressed(path) } else { item }
                    }).collect(),
                    "layouts" => layouts.iter().take(FEW).map(|name| Item::new(name.clone(), "Saved layout".into(), name.clone(), "library")).collect(),
                    "files" => files.iter().filter(|path| there(path) != Some(false)).take(FEW).map(|path| Item::at(path)).collect(),
                    "folders" => folders.iter().filter(|path| there(path) != Some(false)).take(FEW).map(|path| {
                        let mut item = Item::at(path);
                        item.folder = true;
                        item.dressed(path)
                    }).collect(),
                    _ => places.iter().enumerate().filter_map(|(at, place)| {
                        let glyph = ["home", "desktop", "download", "document", "picture", "music", "video", "pin", "cloud", "drive", "usb", "phone", "tag"].into_iter().find(|glyph| *glyph == place.glyph)?;
                        let block = match glyph {
                            "drive" | "usb" | "phone" => "drives",
                            "tag" => "tags",
                            _ => "places",
                        };
                        if block != id {
                            return None;
                        }
                        let mut item = Item::new(if glyph == "home" { "User folder".into() } else { place.name.clone() }, String::new(), format!("place:{at}"), if glyph == "home" { "user" } else { glyph });
                        item.color = place.color;
                        if let (Destination::Folder(path), "drives") = (&place.destination, block) {
                            if let Some((free, total)) = (!remote(path)).then(|| crate::file_jobs::room(path)).flatten().filter(|room| room.1 > 0) {
                                item.used = 1. - free as f32 / total as f32;
                                item.note = format!("{} free of {}", crate::format_bytes(free), crate::format_bytes(total));
                            }
                        }
                        Some(match &place.destination {
                            Destination::Folder(path) if block == "places" => item.dressed(path),
                            _ => item,
                        })
                    }).collect(),
                };
                if !items.is_empty() {
                    shown.push((id, title, items));
                }
            }
            let _ = weak.upgrade_in_event_loop(move |ui| {
                let desk = ui.global::<HomeDesk>();
                let blocks = |list: Vec<(&str, &str, Vec<Item>)>| {
                    let blocks: Vec<_> = list.into_iter().map(|(id, title, items)| {
                        let items: Vec<_> = items.into_iter().map(Item::shown).collect();
                        HomeBlock { id: id.into(), title: title.into(), items: ModelRc::new(VecModel::from(items)) }
                    }).collect();
                    ModelRc::new(VecModel::from(blocks))
                };
                desk.set_blocks(blocks(shown));
                desk.set_hidden(blocks(hidden));
                desk.set_message("".into());
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_looks_on_home_as_it_does_in_the_sidebar() {
        // Other tests move the saved folder colors to folders of their own.
        if crate::workspace::explorer_habits::in_own_process("workspace::home::tests::a_folder_looks_on_home_as_it_does_in_the_sidebar") {
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let (folder, icon) = (root.path().join("Trips"), root.path().join("sample.png"));
        std::fs::create_dir(&folder).unwrap();
        image::RgbaImage::from_pixel(8, 8, image::Rgba([200, 30, 90, 255])).save(&icon).unwrap();
        let plain = Item::at(&folder).dressed(&folder);
        assert!(plain.picture.is_none() && plain.decoration == 0);
        decorations::set(&folder, 4).unwrap();
        decorations::set_icon(&folder, Some(icon)).unwrap();
        let item = Item::at(&folder).dressed(&folder);
        assert_eq!(item.decoration, 4);
        assert_eq!(item.picture.as_ref().map(|picture| picture.get_pixel(4, 4).0), Some([200, 30, 90, 255]));
        assert!(item.shown().picture.size().width > 0);
    }

    #[test]
    fn blocks_keep_their_order_and_each_comes_once() {
        let ids = |order: &[&str]| {
            let order: Vec<_> = order.iter().map(|id| id.to_string()).collect();
            ordered(&order).into_iter().map(|(id, _)| id).collect::<Vec<_>>()
        };
        let usual: Vec<_> = BLOCKS.iter().map(|block| block.0).collect();
        assert_eq!(ids(&[]), usual);
        assert_eq!(ids(&["pins", "pins", "unknown"]), usual, "Damaged settings do no harm");
        let mine = ids(&["drives", "pins", "places", "layouts", "files", "folders"]);
        assert_eq!(mine[0], "drives");
        assert_eq!(mine.len(), BLOCKS.len());
    }

    #[test]
    fn a_block_moves_past_the_next_one_that_is_seen() {
        let order: Vec<String> = BLOCKS.iter().map(|block| block.0.to_owned()).collect();
        let shown = ["places", "folders", "drives"];
        let up = moved(&order, &shown, "drives", -1);
        let place = |list: &[String], id: &str| list.iter().position(|one| one == id).unwrap();
        assert!(place(&up, "drives") < place(&up, "folders") && place(&up, "drives") > place(&up, "files"));
        let down = moved(&up, &["places", "drives", "folders"], "drives", 1);
        assert!(place(&down, "drives") > place(&down, "folders"));
        assert_eq!(moved(&order, &shown, "places", -1), order, "The first stays where it is");
    }
}
