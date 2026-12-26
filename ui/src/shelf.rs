use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::{
    cell::RefCell,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tokio::runtime::Handle;

use crate::{
    file_jobs::{self, Identity},
    ShelfRow, ShelfWindow,
};

#[derive(Clone, Default, Serialize, Deserialize)]
struct Items {
    entries: Vec<Reference>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Reference {
    path: PathBuf,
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
    runtime: Handle,
}
thread_local! {
    static SHELF: RefCell<Option<(ShelfWindow, Shelf)>> = const { RefCell::new(None) };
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
                    if ui.window().is_visible() {
                        ui.invoke_refresh();
                    }
                });
            });
        }
    });
}

impl Shelf {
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
        let store = self.store.clone();
        self.runtime.spawn_blocking(move || {
            let rows = entries
                .iter()
                .map(|entry| ShelfRow {
                    name: entry.title().into(),
                    location: entry.path.display().to_string().into(),
                    tag: entry.tag,
                    unresolved: !entry.online(),
                })
                .collect::<Vec<_>>();
            let _ = weak.upgrade_in_event_loop(move |ui| {
                if store.lock().unwrap().revision == revision {
                    ui.set_rows(ModelRc::new(VecModel::from(rows)));
                    ui.set_revision(revision.to_string().into());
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
