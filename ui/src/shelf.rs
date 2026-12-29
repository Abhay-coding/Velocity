use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, Image, Model, SharedPixelBuffer, VecModel};
use std::{
    cell::RefCell,
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tokio::runtime::Handle;

use crate::{
    file_jobs::{self, Identity},
    FileDesk, ShelfRow, ShelfWindow, WorkspaceWindow,
};

#[derive(Clone, Default, Serialize, Deserialize)]
struct Items {
    entries: Vec<Reference>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Reference {
    pub(crate) path: PathBuf,
    member: Option<String>,
    identity: Option<Identity>,
    tag: i32,
}

impl Reference {
    fn online(&self) -> bool {
        file_jobs::file_identity(&self.path).is_ok_and(|id| {
            self.identity.is_none_or(|expected| {
                expected.same_object(id) && (self.member.is_none() || expected == id)
            })
        })
    }

    /// A real file or folder, and not a part of an archive.
    pub(crate) fn file(self) -> Option<PathBuf> {
        self.member.is_none().then_some(self.path)
    }

    fn title(&self) -> String {
        let name = self.path.file_name().unwrap_or_default().to_string_lossy();
        match &self.member {
            Some(member) => format!("{name} › {member}"),
            None => name.into_owned(),
        }
    }
}

struct Store {
    path: Option<PathBuf>,
    items: Items,
    read_error: Option<String>,
    revision: u64,
}

impl Store {
    fn change(&mut self, mutate: impl FnOnce(&mut Items)) -> anyhow::Result<()> {
        if let Some(error) = &self.read_error {
            anyhow::bail!("{error}");
        }
        let mut next = self.items.clone();
        mutate(&mut next);
        if let Some(path) = &self.path {
            crate::folder_setup::save(path, &next)?;
        }
        self.items = next;
        self.revision = self.revision.wrapping_add(1);
        Ok(())
    }
}

#[derive(Clone)]
struct Shelf {
    store: Arc<Mutex<Store>>,
    /// Files whose picture was looked for already.
    pictured: Arc<Mutex<HashSet<PathBuf>>>,
    runtime: Handle,
}
thread_local! {
    static SHELF: RefCell<Option<(ShelfWindow, Shelf)>> = const { RefCell::new(None) };
    static WORKSPACES: RefCell<Vec<slint::Weak<WorkspaceWindow>>> = const { RefCell::new(Vec::new()) };
}

pub(crate) fn attach(ui: &WorkspaceWindow) {
    ui.global::<FileDesk>()
        .set_shelf_available(SHELF.with_borrow(Option::is_some));
    WORKSPACES.with_borrow_mut(|windows| {
        windows.retain(|window| window.upgrade().is_some());
        windows.push(ui.as_weak());
    });
    refresh();
}

pub(crate) fn refresh() {
    if let Some((ui, shelf)) = shelf_window() {
        shelf.refresh(&ui);
    }
}

pub(crate) fn is_empty() -> bool {
    SHELF.with_borrow(|slot| slot.as_ref().is_none_or(|(_, shelf)| shelf.store.lock().unwrap().items.entries.is_empty()))
}

/// Everything in the hand lies on the Shelf already.
pub(crate) fn holds(paths: &[PathBuf]) -> bool {
    SHELF.with_borrow(|slot| {
        slot.as_ref().is_some_and(|(_, shelf)| {
            let store = shelf.store.lock().unwrap();
            paths.iter().all(|path| store.items.entries.iter().any(|entry| entry.member.is_none() && entry.path == *path))
        })
    })
}

/// The picture on the card of this file.
pub(crate) fn picture_of(path: &Path) -> Option<Image> {
    let (ui, _) = shelf_window()?;
    let location = path.display().to_string();
    ui.get_rows().iter().find(|row| row.location == location.as_str()).map(|row| row.picture)
}

/// Lets go of files that a move took to another folder, also when they were dragged there.
pub(crate) fn moved_away(sources: Vec<PathBuf>) {
    let _ = slint::invoke_from_event_loop(move || {
        let Some((ui, shelf)) = shelf_window() else { return };
        let mut store = shelf.store.lock().unwrap();
        let gone = |entry: &Reference| gone(&entry.path, &sources);
        if !store.items.entries.iter().any(gone) {
            return;
        }
        let result = store.change(|items| items.entries.retain(|entry| !gone(entry)));
        let emptied = store.items.entries.is_empty();
        drop(store);
        match result {
            Err(error) => announce(&error.to_string()),
            Ok(()) if emptied => return shelf.empty_out(&ui),
            Ok(()) => {}
        }
        shelf.refresh(&ui);
    });
}

fn gone(path: &Path, sources: &[PathBuf]) -> bool {
    sources.iter().any(|source| path.starts_with(source)) && path.symlink_metadata().is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
}

fn shelf_window() -> Option<(ShelfWindow, Shelf)> {
    SHELF.with_borrow(|slot| slot.as_ref().map(|(ui, shelf)| (ui.clone_strong(), shelf.clone())))
}

pub(crate) fn snapshot(revision: &str) -> Option<Vec<Reference>> {
    let shelf = SHELF.with_borrow(|slot| slot.as_ref().map(|(_, shelf)| shelf.clone()))?;
    let store = shelf.store.lock().unwrap();
    (store.revision.to_string() == revision).then(|| store.items.entries.clone())
}

pub(crate) fn remove(revision: &str, index: usize) {
    let Some((ui, shelf)) = shelf_window() else {
        return;
    };
    let mut store = shelf.store.lock().unwrap();
    if store.revision.to_string() != revision || index >= store.items.entries.len() {
        return;
    }
    let result = store.change(|items| {
        items.entries.remove(index);
    });
    drop(store);
    if let Err(error) = result {
        announce(&error.to_string());
    }
    shelf.refresh(&ui);
}

/// Takes every reference off the Shelf. The files stay where they are.
pub(crate) fn clear(revision: &str) {
    let Some((ui, shelf)) = shelf_window() else {
        return;
    };
    let mut store = shelf.store.lock().unwrap();
    if store.revision.to_string() != revision {
        return;
    }
    let result = store.change(|items| items.entries.clear());
    drop(store);
    match result {
        Ok(()) => shelf.empty_out(&ui),
        Err(error) => announce(&error.to_string()),
    }
}

fn announce(message: &str) {
    let windows = WORKSPACES.with_borrow(Clone::clone);
    for ui in windows.iter().filter_map(slint::Weak::upgrade) {
        ui.global::<FileDesk>().set_shelf_message(message.into());
    }
}

pub(crate) struct Review {
    pub sources: file_jobs::Reviewed,
    pub destination: Identity,
    pub unavailable: usize,
    /// Items that are in the destination already, so nothing happens to them.
    pub settled: usize,
}

pub(crate) fn review(
    entries: Vec<Reference>,
    destination: &Path,
    moving: bool,
) -> anyhow::Result<Review> {
    let target = file_jobs::file_identity(destination)?;
    let _destination_handles = file_jobs::pin_reviewed_folder(destination, target)?;
    let destination = destination.canonicalize()?;
    anyhow::ensure!(destination.is_dir(), "Choose a destination folder");
    let mut checked = file_jobs::Reviewed::new();
    let mut paths = Vec::new();
    let mut unavailable = Vec::new();
    let mut settled = 0;
    // A folder takes along what is inside it.
    let folders: Vec<PathBuf> = if moving {
        entries.iter().filter(|entry| entry.member.is_none() && entry.online() && entry.path.is_dir()).map(|entry| entry.path.clone()).collect()
    } else {
        Vec::new()
    };
    for entry in entries {
        if folders.iter().any(|folder| entry.path != *folder && entry.path.starts_with(folder)) {
            continue;
        }
        let valid = entry.identity.and_then(|expected| {
            let actual = file_jobs::file_identity(&entry.path).ok()?;
            (entry.member.is_none() && expected.same_object(actual)).then_some(actual)
        });
        let Some(identity) = valid else {
            unavailable.push(entry.title());
            continue;
        };
        let source = entry.path.canonicalize()?;
        anyhow::ensure!(
            entry.path.file_name().is_some(),
            "A whole drive cannot be transferred"
        );
        anyhow::ensure!(
            !destination.starts_with(&source),
            "A folder cannot be transferred into itself"
        );
        if moving && source.parent() == Some(destination.as_path()) {
            settled += 1;
            continue;
        }
        anyhow::ensure!(
            !paths
                .iter()
                .any(|other: &PathBuf| other.starts_with(&source) || source.starts_with(other)),
            "Remove overlapping files or folders from the Shelf before transferring"
        );
        paths.push(source);
        checked.insert(entry.path, identity);
    }
    if checked.is_empty() {
        anyhow::ensure!(settled == 0, "Everything on the Shelf is in this folder already");
        if let Some(first) = unavailable.first() {
            anyhow::bail!("None of these Shelf references can be transferred. Check {first}");
        }
        anyhow::bail!("The Shelf is empty");
    }
    Ok(Review {
        sources: checked,
        destination: target,
        unavailable: unavailable.len(),
        settled,
    })
}

/// Remove only the exact references confirmed as moved by the transfer queue.
pub(crate) fn settled_moves(sources: file_jobs::Reviewed) {
    let _ = slint::invoke_from_event_loop(move || {
        let Some((ui, shelf)) = shelf_window() else {
            return;
        };
        let mut store = shelf.store.lock().unwrap();
        let moved = |entry: &Reference| {
            entry.member.is_none()
                && entry.identity.is_some_and(|old| {
                    sources
                        .get(&entry.path)
                        .is_some_and(|actual| old.same_object(*actual))
                })
        };
        if !store.items.entries.iter().any(moved) {
            return;
        }
        let result = store.change(|items| items.entries.retain(|entry| !moved(entry)));
        let emptied = store.items.entries.is_empty();
        drop(store);
        if let Err(error) = result {
            announce(&error.to_string());
        } else if emptied {
            return shelf.empty_out(&ui);
        }
        shelf.refresh(&ui);
    });
}

pub(crate) fn initialize(runtime: Handle, path: Option<PathBuf>) -> anyhow::Result<()> {
    let ui = ShelfWindow::new()?;
    let read = match path.as_ref().map(std::fs::read_to_string).transpose() {
        Ok(text) => text
            .map(|text| toml::from_str::<Items>(&text))
            .transpose()
            .map_err(anyhow::Error::from),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    };
    let (items, read_error) = match read {
        Ok(items) => (items.unwrap_or_default(), None),
        Err(error) => (
            Items::default(),
            Some(format!("Could not open Shelf settings · {error}")),
        ),
    };
    let shelf = Shelf {
        store: Arc::new(Mutex::new(Store {
            path,
            items,
            read_error,
            revision: 0,
        })),
        pictured: Arc::default(),
        runtime,
    };
    shelf.wire(&ui);
    SHELF.with_borrow_mut(|slot| *slot = Some((ui, shelf)));
    Ok(())
}

pub(crate) fn show(dark: bool) {
    SHELF.with_borrow(|slot| {
        if let Some((ui, shelf)) = slot {
            ui.set_dark(dark);
            let _ = ui.show();
            crate::options::dress(ui);
            shelf.refresh(ui);
        }
    });
}

pub(crate) fn add(paths: Vec<PathBuf>, member: Option<String>) {
    SHELF.with_borrow(|slot| {
        if let Some((ui, shelf)) = slot {
            let store = shelf.store.clone();
            let weak = ui.as_weak();
            shelf.runtime.spawn_blocking(move || {
                let entries = paths
                    .into_iter()
                    .filter(|path| path.is_absolute())
                    .take(250)
                    .map(|path| Reference {
                        identity: file_jobs::file_identity(&path).ok(),
                        path,
                        member: member.clone(),
                        tag: 0,
                    })
                    .collect::<Vec<_>>();
                let message = store
                    .lock()
                    .unwrap()
                    .change(move |items| {
                        for entry in entries {
                            if items.entries.len() >= 500 {
                                break;
                            }
                            if !items
                                .entries
                                .iter()
                                .any(|old| old.path == entry.path && old.member == entry.member)
                            {
                                items.entries.push(entry);
                            }
                        }
                    })
                    .map_or_else(|error| error.to_string(), |_| "Shelf updated".into());
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    ui.set_message(message.into());
                    announce(ui.get_message().as_str());
                    ui.invoke_refresh();
                });
            });
        }
    });
}

/// Bytes read at most for the picture on a card.
const PICTURE_LIMIT: u64 = 32 * 1024 * 1024;
const PICTURE_EDGE: u32 = 128;

/// A short name that still shows how the file ends.
fn label(name: &str) -> String {
    let letters: Vec<char> = name.chars().collect();
    if letters.len() <= 16 {
        return name.to_owned();
    }
    let (start, end) = (&letters[..8], &letters[letters.len() - 7..]);
    format!("{}…{}", start.iter().collect::<String>().trim_end(), end.iter().collect::<String>().trim_start())
}

impl Shelf {
    /// The drawer slides away with its cards still in it.
    fn empty_out(&self, ui: &ShelfWindow) {
        for workspace in WORKSPACES.with_borrow(Clone::clone).iter().filter_map(slint::Weak::upgrade) {
            workspace.global::<FileDesk>().set_shelf_open(false);
        }
        let (weak, shelf) = (ui.as_weak(), self.clone());
        slint::Timer::single_shot(std::time::Duration::from_millis(200), move || {
            if let Some(ui) = weak.upgrade() {
                shelf.refresh(&ui);
            }
        });
    }

    /// Loads the missing pictures one after the other and stops when the Shelf changes.
    fn picture(&self, ui: &ShelfWindow, wanted: Vec<PathBuf>, revision: u64) {
        if wanted.is_empty() {
            return;
        }
        let (weak, store, pictured) = (ui.as_weak(), self.store.clone(), self.pictured.clone());
        self.runtime.spawn_blocking(move || {
            for path in wanted {
                if store.lock().unwrap().revision != revision {
                    return;
                }
                let picture = crate::workspace::card_picture(&path, PICTURE_LIMIT, PICTURE_EDGE);
                pictured.lock().unwrap().insert(path.clone());
                let Some(picture) = picture else { continue };
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    let (rows, location) = (ui.get_rows(), path.display().to_string());
                    let Some(at) = rows.iter().position(|row| row.location == location.as_str()) else { return };
                    let mut row = rows.row_data(at).unwrap();
                    row.picture = Image::from_rgba8(SharedPixelBuffer::clone_from_slice(picture.as_raw(), picture.width(), picture.height()));
                    rows.set_row_data(at, row);
                });
            }
        });
    }

    fn refresh(&self, ui: &ShelfWindow) {
        let (entries, revision, problem) = {
            let store = self.store.lock().unwrap();
            (
                store.items.entries.clone(),
                store.revision,
                store.read_error.clone(),
            )
        };
        if let Some(problem) = problem {
            ui.set_message(problem.into());
        }
        let weak = ui.as_weak();
        let (store, shelf) = (self.store.clone(), self.clone());
        self.runtime.spawn_blocking(move || {
            shelf.pictured.lock().unwrap().retain(|path| entries.iter().any(|entry| entry.path == *path));
            let found = entries
                .into_iter()
                .map(|entry| {
                    let online = entry.online();
                    let folder = online && entry.member.is_none() && entry.path.is_dir();
                    (entry, online, folder)
                })
                .collect::<Vec<_>>();
            let _ = weak.upgrade_in_event_loop(move |ui| {
                if store.lock().unwrap().revision == revision {
                    let wanted = {
                        let pictured = shelf.pictured.lock().unwrap();
                        let plain = |entry: &Reference| entry.member.is_none() && !pictured.contains(&entry.path);
                        found.iter().filter(|(entry, online, folder)| *online && !folder && plain(entry)).map(|(entry, ..)| entry.path.clone()).collect()
                    };
                    let shown = ui.get_rows();
                    let next = found
                        .into_iter()
                        .map(|(entry, online, folder)| {
                            let (name, location) = (entry.title(), entry.path.display().to_string());
                            let old = shown.iter().find(|row| row.location == location.as_str() && row.name == name.as_str());
                            ShelfRow {
                                label: label(&name).into(),
                                category: crate::file_icon_category(entry.member.as_ref().map_or(entry.path.as_path(), Path::new)).into(),
                                name: name.into(),
                                location: location.into(),
                                tag: entry.tag,
                                unresolved: !online,
                                folder,
                                picture: old.map(|row| row.picture).unwrap_or_default(),
                            }
                        })
                        .collect();
                    // Cards that stay keep their place, so only new ones rise and gaps close.
                    let rows = crate::models::with_rows(shown, |model: &VecModel<ShelfRow>| {
                        crate::models::sync(model, next, |old, new| old.location == new.location && old.name == new.name);
                    });
                    shelf.picture(&ui, wanted, revision);
                    ui.set_rows(rows.clone());
                    ui.set_revision(revision.to_string().into());
                    let windows = WORKSPACES.with_borrow(Clone::clone);
                    for workspace in windows.iter().filter_map(slint::Weak::upgrade) {
                        let desk = workspace.global::<FileDesk>();
                        desk.set_shelf_rows(rows.clone());
                        desk.set_shelf_revision(revision.to_string().into());
                    }
                }
            });
        });
    }

    fn wire(&self, ui: &ShelfWindow) {
        let weak = ui.as_weak();
        let shelf = self.clone();
        ui.on_refresh(move || {
            if let Some(ui) = weak.upgrade() {
                shelf.refresh(&ui);
            }
        });
        for remove in [true, false] {
            let weak = ui.as_weak();
            let shelf = self.clone();
            let edit = move |index: i32| {
                let Some(ui) = weak.upgrade() else {
                    return;
                };
                let mut store = shelf.store.lock().unwrap();
                if ui.get_revision().as_str() != store.revision.to_string() {
                    return;
                }
                let changed = store.change(|items| {
                    if index < 0 || index as usize >= items.entries.len() {
                        return;
                    }
                    if remove {
                        items.entries.remove(index as usize);
                    } else if let Some(entry) = items.entries.get_mut(index as usize) {
                        entry.tag = (entry.tag + 1) % 4;
                    }
                });
                drop(store);
                if let Err(error) = changed {
                    ui.set_message(error.to_string().into());
                }
                shelf.refresh(&ui);
            };
            if remove {
                ui.on_remove_reference(edit);
            } else {
                ui.on_tag_reference(edit);
            }
        }
        let shelf = self.clone();
        let weak = ui.as_weak();
        ui.on_open_reference(move |index| {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let store = shelf.store.lock().unwrap();
            if ui.get_revision().as_str() != store.revision.to_string() {
                return;
            }
            let Some(entry) = store.items.entries.get(index as usize).cloned() else {
                return;
            };
            drop(store);
            let weak = ui.as_weak();
            shelf.runtime.spawn_blocking(move || {
                if !entry.online() {
                    let _ = weak.upgrade_in_event_loop(|ui| {
                        ui.set_message("This reference is unavailable".into());
                        ui.invoke_refresh();
                    });
                    return;
                }
                if let Some(member) = entry.member {
                    let _ = weak.upgrade_in_event_loop(move |_| {
                        crate::archives::open(entry.path, Some(member))
                    });
                } else if crate::workspace::open_from_worker(&entry.path).is_err() {
                    let _ = weak.upgrade_in_event_loop(|ui| {
                        ui.set_message("Could not open this reference".into())
                    });
                }
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn reference(path: PathBuf) -> Reference {
        Reference {
            identity: Some(file_jobs::file_identity(&path).unwrap()),
            path,
            member: None,
            tag: 0,
        }
    }

    #[test]
    fn a_long_name_on_a_card_keeps_its_end() {
        assert_eq!(label("Mars.jpg"), "Mars.jpg");
        assert_eq!(label("Holiday budget 2026.xlsx"), "Holiday…26.xlsx");
        assert_eq!(label("ÄÖÜ ÄÖÜ ÄÖÜ ÄÖÜ ÄÖÜ.txt"), "ÄÖÜ ÄÖÜ…ÄÖÜ.txt");
    }

    #[test]
    fn review_rejects_a_replacement_even_if_the_name_is_the_same() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("photo.png");
        let destination = root.path().join("output");
        fs::create_dir(&destination).unwrap();
        fs::write(&source, "old").unwrap();
        let entry = reference(source.clone());
        let checked = review(vec![entry.clone()], &destination, true).unwrap();
        assert!(checked.sources.contains_key(&source));
        fs::rename(&destination, root.path().join("former output")).unwrap();
        fs::create_dir(&destination).unwrap();
        assert!(file_jobs::pin_reviewed_folder(&destination, checked.destination).is_err());
        fs::rename(&source, root.path().join("former photo.png")).unwrap();
        fs::write(&source, "new").unwrap();
        assert!(review(vec![entry.clone()], &destination, true).is_err());
        let other = root.path().join("other.png");
        fs::write(&other, "available").unwrap();
        let subset = review(vec![entry, reference(other.clone())], &destination, true).unwrap();
        assert_eq!(subset.unavailable, 1);
        assert_eq!(subset.sources.len(), 1);
        assert!(subset.sources.contains_key(&other));
    }

    #[test]
    fn review_rejects_nested_sources_and_a_destination_inside_a_source() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("collected");
        let nested = source.join("nested");
        let outside = root.path().join("outside");
        fs::create_dir_all(&nested).unwrap();
        fs::create_dir(&outside).unwrap();
        assert!(review(vec![reference(source.clone())], &nested, false).is_err());
        assert!(review(vec![reference(source), reference(nested)], &outside, false).is_err());
    }

    #[test]
    fn a_move_leaves_out_what_is_there_already_or_inside_a_moved_folder() {
        let root = tempfile::tempdir().unwrap();
        let (folder, there) = (root.path().join("album"), root.path().join("there"));
        fs::create_dir_all(&folder).unwrap();
        fs::create_dir(&there).unwrap();
        let (inside, settled) = (folder.join("cover.png"), there.join("done.png"));
        fs::write(&inside, "x").unwrap();
        fs::write(&settled, "x").unwrap();
        let entries = [&folder, &inside, &settled].map(|path| reference(path.clone())).to_vec();
        let checked = review(entries, &there, true).unwrap();
        assert_eq!((checked.sources.len(), checked.settled), (1, 1));
        assert!(checked.sources.contains_key(&folder));
        let error = review(vec![reference(settled)], &there, true).err().unwrap();
        assert!(error.to_string().contains("already"), "{error}");
    }

    #[test]
    fn only_files_that_really_left_come_off_the_shelf() {
        let root = tempfile::tempdir().unwrap();
        let (stays, left) = (root.path().join("stays.txt"), root.path().join("left"));
        fs::write(&stays, "x").unwrap();
        assert!(!gone(&stays, &[stays.clone()]));
        assert!(gone(&left.join("inner.txt"), &[left.clone()]));
        assert!(!gone(&left, &[stays]));
    }
}
