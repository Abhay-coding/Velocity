use std::{
    cell::RefCell,
    io::{Read, Write},
    path::{Path, PathBuf},
    rc::Rc,
};

use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::{BookmarkPair, BookmarkRow, BookmarksWindow};

const INBOX: &str = "Inbox";
const MAX_IMPORT_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Clone, Serialize, Deserialize)]
struct Bookmark {
    title: String,
    url: String,
    collection: String,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Library {
    entries: Vec<Bookmark>,
    collections: Vec<String>,
}

struct Store {
    path: Option<PathBuf>,
    library: Result<Library, String>,
    visible: Vec<usize>,
    editing: Option<usize>,
}

thread_local! {
    static WINDOW: RefCell<Option<BookmarksWindow>> = const { RefCell::new(None) };
    static SETTINGS: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

pub(crate) fn configure(path: Option<PathBuf>) {
    SETTINGS.set(path);
}

pub(crate) fn refresh_theme() {
    WINDOW.with_borrow(|window| {
        if let Some(ui) = window {
            crate::options::dress(ui);
        }
    });
}

pub(crate) fn open(dark: bool) {
    let window = WINDOW.with_borrow(|slot| slot.as_ref().map(ComponentHandle::clone_strong));
    let ui = match window {
        Some(ui) => ui,
        None => {
            let Ok(ui) = BookmarksWindow::new() else {
                return;
            };
            let path = SETTINGS.with_borrow(Clone::clone);
            let library = match path.as_ref().map(std::fs::read_to_string).transpose() {
                Ok(Some(text)) => toml::from_str(&text).map_err(|_| {
                    "Could not read the saved web collections. The file was left unchanged."
                        .to_owned()
                }),
                Ok(None) => Ok(Library::default()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    Ok(Library::default())
                }
                Err(error) => Err(format!("Could not read web collections · {error}")),
            };
            let store = Rc::new(RefCell::new(Store {
                path,
                library,
                visible: Vec::new(),
                editing: None,
            }));
            wire(&ui, store);
            WINDOW.set(Some(ui.clone_strong()));
            ui
        }
    };
    ui.set_dark(dark);
    let _ = ui.show();
    crate::options::dress(&ui);
    crate::window_placement::raise(ui.window());
    ui.invoke_focus_search();
}

fn checked_url(input: &str) -> Result<url::Url, &'static str> {
    let input = input.trim();
    if input.len() > 4096 || input.chars().any(char::is_control) {
        return Err("Enter a valid web address of up to 4,096 bytes.");
    }
    let url =
        url::Url::parse(input).map_err(|_| "Enter a complete http:// or https:// address.")?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("Use an HTTP(S) address without sign-in details.");
    }
    Ok(url)
}

fn validate_label(input: &str, limit: usize) -> Result<&str, &'static str> {
    let label = input.trim();
    if label.chars().count() > limit || label.chars().any(char::is_control) {
        return Err("The name is too long or includes an unsupported character.");
    }
    Ok(label)
}

fn collection_name(input: &str) -> Result<&str, &'static str> {
    let name = validate_label(input, 60)?;
    if name.eq_ignore_ascii_case("All collections") {
        return Err("Choose a different collection name.");
    }
    Ok(if name.is_empty() || name.eq_ignore_ascii_case(INBOX) {
        INBOX
    } else {
        name
    })
}

impl Library {
    fn canonical_collection(&mut self, name: &str) -> String {
        if name == INBOX {
            return INBOX.into();
        }
        if let Some(saved) = self
            .collections
            .iter()
            .find(|saved| saved.eq_ignore_ascii_case(name))
        {
            return saved.clone();
        }
        self.collections.push(name.into());
        name.into()
    }

    fn rename(&mut self, index: usize, name: &str) -> Result<(), &'static str> {
        let name = collection_name(name)?;
        if name == INBOX
            || self
                .collections
                .iter()
                .enumerate()
                .any(|(i, other)| i != index && other.eq_ignore_ascii_case(name))
        {
            return Err("That collection name is already in use.");
        }
        let previous = std::mem::replace(&mut self.collections[index], name.into());
        for entry in self
            .entries
            .iter_mut()
            .filter(|entry| entry.collection == previous)
        {
            entry.collection = name.into();
        }
        Ok(())
    }

    fn remove_collection(&mut self, index: usize) {
        let removed = self.collections.remove(index);
        let mut inbox: std::collections::HashSet<_> = self
            .entries
            .iter()
            .filter(|entry| entry.collection == INBOX)
            .map(|entry| entry.url.clone())
            .collect();
        self.entries.retain_mut(|entry| {
            if entry.collection != removed {
                return true;
            }
            entry.collection = INBOX.into();
            inbox.insert(entry.url.clone())
        });
    }

    fn merge(&mut self, incoming: Library) -> Result<usize, &'static str> {
        let mut seen: std::collections::HashSet<_> = self
            .entries
            .iter()
            .map(|entry| (entry.collection.clone(), entry.url.clone()))
            .collect();
        for name in incoming.collections {
            self.canonical_collection(collection_name(&name)?);
        }
        let existing = self.entries.len();
        for link in incoming.entries {
            let url = checked_url(&link.url)?;
            let title = validate_label(&link.title, 120)?;
            let collection = self.canonical_collection(collection_name(&link.collection)?);
            if seen.insert((collection.clone(), url.to_string())) {
                self.entries.push(Bookmark {
                    title: if title.is_empty() {
                        url.host_str().unwrap_or_default().into()
                    } else {
                        title.into()
                    },
                    url: url.into(),
                    collection,
                });
            }
        }
        Ok(self.entries.len() - existing)
    }
}

fn read_import(path: &Path) -> Result<Library, String> {
    let file = std::fs::File::open(path).map_err(|error| error.to_string())?;
    let mut contents = String::new();
    file.take(MAX_IMPORT_BYTES + 1)
        .read_to_string(&mut contents)
        .map_err(|error| error.to_string())?;
    if contents.len() as u64 > MAX_IMPORT_BYTES {
        return Err("The bookmark file exceeds 4 MiB.".into());
    }
    toml::from_str(&contents).map_err(|_| "Choose a valid Velocity bookmarks TOML file.".into())
}

fn export_library(folder: &Path, library: &Library) -> Result<(), String> {
    let content = toml::to_string(library).map_err(|error| error.to_string())?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|error| error.to_string())?
        .as_millis();
    let path = folder.join(format!("velocity-bookmarks-{stamp}.toml"));
    let mut file = std::fs::File::create_new(&path).map_err(|error| error.to_string())?;
    if let Err(error) = file
        .write_all(content.as_bytes())
        .and_then(|_| file.sync_all())
    {
        drop(file);
        let _ = std::fs::remove_file(&path);
        return Err(error.to_string());
    }
    Ok(())
}

impl Store {
    fn change(
        &mut self,
        edit: impl FnOnce(&mut Library) -> Result<(), &'static str>,
    ) -> Result<(), String> {
        let mut next = self.library.as_ref().map_err(Clone::clone)?.clone();
        edit(&mut next).map_err(str::to_owned)?;
        if let Some(path) = &self.path {
            crate::folder_setup::save(path, &next).map_err(|error| error.to_string())?;
        }
        self.library = Ok(next);
        Ok(())
    }

    fn paint(&mut self, ui: &BookmarksWindow) {
        let Ok(library) = &self.library else {
            if let Err(error) = &self.library {
                ui.set_message(error.as_str().into());
            }
            return;
        };
        let selected = ui.get_filter();
        let query = ui.get_query().trim().to_lowercase();
        let mut names: Vec<SharedString> = vec!["All collections".into(), INBOX.into()];
        names.extend(library.collections.iter().map(|name| name.as_str().into()));
        if selected < 0 || selected as usize >= names.len() {
            ui.set_filter(0);
        }
        let collection = if selected == 1 {
            Some(INBOX)
        } else {
            library
                .collections
                .get(selected.saturating_sub(2) as usize)
                .map(String::as_str)
                .filter(|_| selected >= 2)
        };
        let mut rows = Vec::new();
        self.visible.clear();
        for (index, item) in library.entries.iter().enumerate() {
            if collection.is_some_and(|name| name != item.collection)
                || (!query.is_empty()
                    && ![&item.title, &item.url, &item.collection]
                        .iter()
                        .any(|value| value.to_lowercase().contains(&query)))
            {
                continue;
            }
            let Ok(url) = checked_url(&item.url) else {
                continue;
            };
            self.visible.push(index);
            rows.push(BookmarkRow {
                index: self.visible.len() as i32 - 1,
                title: item.title.as_str().into(),
                host: url.host_str().unwrap_or_default().into(),
                collection: item.collection.as_str().into(),
            });
        }
        if !ui.get_collections().iter().eq(names.iter().cloned()) {
            ui.set_collections(ModelRc::new(VecModel::from(names)));
        }
        let pairs: Vec<_> = rows
            .chunks(2)
            .map(|pair| BookmarkPair {
                left: pair[0].clone(),
                right: pair.get(1).cloned().unwrap_or_default(),
                has_right: pair.len() == 2,
            })
            .collect();
        ui.set_empty(rows.is_empty());
        ui.set_rows(ModelRc::new(VecModel::from(rows)));
        ui.set_pairs(ModelRc::new(VecModel::from(pairs)));
    }

    fn reset_editor(&mut self, ui: &BookmarksWindow) {
        self.editing = None;
        ui.set_editing(false);
        ui.set_title_input("".into());
        ui.set_url_input("".into());
        ui.set_collection_input("".into());
    }
}

fn wire(ui: &BookmarksWindow, state: Rc<RefCell<Store>>) {
    state.borrow_mut().paint(ui);
    let weak = ui.as_weak();
    ui.on_action(move |action, row| {
        let Some(ui) = weak.upgrade() else { return };
        let shared = &state;
        let mut state = shared.borrow_mut();
        let found = state.visible.get(row as usize).copied();
        let item = found
            .and_then(|index| state.library.as_ref().ok()?.entries.get(index))
            .cloned();
        let selected_collection = || {
            ui.get_filter()
                .checked_sub(2)
                .and_then(|index| usize::try_from(index).ok())
                .filter(|&index| {
                    state
                        .library
                        .as_ref()
                        .is_ok_and(|library| index < library.collections.len())
                })
        };
        let result = match action {
            0 => {
                state.paint(&ui);
                return;
            }
            1 => {
                let editing = state.editing;
                let url = ui.get_url_input();
                let title = ui.get_title_input();
                let collection = ui.get_collection_input();
                let result = state.change(|library| {
                    let url = checked_url(&url)?;
                    let title = validate_label(&title, 120)?;
                    let collection = library.canonical_collection(collection_name(&collection)?);
                    if library.entries.iter().enumerate().any(|(i, entry)| {
                        Some(i) != editing
                            && entry.collection == collection
                            && entry.url == url.as_str()
                    }) {
                        return Err("This address is already in that collection.");
                    }
                    let item = Bookmark {
                        title: if title.is_empty() {
                            url.host_str().unwrap_or_default().to_owned()
                        } else {
                            title.to_owned()
                        },
                        url: url.into(),
                        collection: collection.clone(),
                    };
                    if let Some(existing) = editing.and_then(|index| library.entries.get_mut(index))
                    {
                        *existing = item;
                    } else {
                        library.entries.push(item);
                    }
                    Ok(())
                });
                if result.is_ok() {
                    state.reset_editor(&ui);
                }
                result.map(|_| "Web link saved")
            }
            2 => {
                let Some(item) = item else { return };
                let Ok(url) = checked_url(&item.url) else {
                    return;
                };
                crate::shell_open(std::ffi::OsStr::new(url.as_str()))
                    .map(|_| "Opened in your browser")
                    .map_err(|error| match error {
                        crate::OpenError::Missing => {
                            "Windows could not find a browser for this link.".into()
                        }
                        crate::OpenError::Other(message) => message,
                    })
            }
            3 => {
                let Some(item) = item else { return };
                let Ok(url) = checked_url(&item.url) else {
                    return;
                };
                arboard::Clipboard::new()
                    .and_then(|mut clipboard| clipboard.set_text(url.as_str()))
                    .map(|_| "Link copied")
                    .map_err(|error| error.to_string())
            }
            4 => {
                let Some(item) = item else { return };
                state.editing = found;
                ui.set_editing(true);
                ui.set_title_input(item.title.into());
                ui.set_url_input(item.url.into());
                ui.set_collection_input(item.collection.into());
                ui.invoke_focus_editor();
                return;
            }
            5 => {
                let Some(index) = found else { return };
                let result = state.change(|library| {
                    library.entries.remove(index);
                    Ok(())
                });
                if result.is_ok() {
                    state.reset_editor(&ui);
                }
                result.map(|_| "Link removed")
            }
            6 => {
                state.reset_editor(&ui);
                return;
            }
            7 => {
                let Some(index) = selected_collection() else {
                    return;
                };
                let name = ui.get_collection_name_input();
                state
                    .change(|library| library.rename(index, &name))
                    .map(|_| "Collection renamed")
            }
            8 => {
                let Some(index) = selected_collection() else {
                    return;
                };
                let result = state.change(|library| {
                    library.remove_collection(index);
                    Ok(())
                });
                if result.is_ok() {
                    ui.set_filter(1);
                    state.reset_editor(&ui);
                }
                result.map(|_| "Collection removed. Its links are in Inbox.")
            }
            9 => {
                // Drop the mutable borrow before opening a native modal dialog.
                drop(state);
                let path = crate::folder_setup::choose_existing_file(
                    ui.window(),
                    windows::core::w!("Import Velocity bookmarks"),
                );
                let message = match path {
                    Ok(Some(path)) => read_import(&path)
                        .and_then(|library| {
                            let mut count = 0;
                            let mut store = shared.borrow_mut();
                            store.change(|next| {
                                count = next.merge(library)?;
                                Ok(())
                            })?;
                            store.paint(&ui);
                            Ok(format!("Imported {count} new bookmark(s)."))
                        })
                        .unwrap_or_else(|error| error),
                    Ok(None) => return,
                    Err(error) => error.to_string(),
                };
                ui.set_message(message.into());
                return;
            }
            10 => {
                let library = state.library.clone();
                drop(state);
                let path = crate::folder_setup::choose_titled(
                    ui.window(),
                    windows::core::w!("Export bookmarks to folder"),
                );
                let message = match path {
                    Ok(Some(path)) => library
                        .and_then(|library| export_library(&path, &library))
                        .map_or_else(
                            |error| error,
                            |_| "Exported a Velocity bookmarks TOML file.".into(),
                        ),
                    Ok(None) => return,
                    Err(error) => error.to_string(),
                };
                ui.set_message(message.into());
                return;
            }
            _ => return,
        };
        ui.set_message(match result {
            Ok(message) => message.into(),
            Err(error) => error.into(),
        });
        state.paint(&ui);
    });
}

#[test]
fn only_http_links_with_no_embedded_credentials_can_be_opened() {
    assert_eq!(
        checked_url("HTTPS://Example.org/docs").unwrap().as_str(),
        "https://example.org/docs"
    );
    for bad in [
        "file:///C:/Windows",
        "javascript:alert(1)",
        "ms-settings:",
        "https://user:pw@example.org",
        "https://exa\nmple.org",
    ] {
        assert!(checked_url(bad).is_err(), "{bad}");
    }
}

#[test]
fn collection_rename_and_removal_keep_links_and_resolve_inbox_duplicates() {
    let mut library = Library::default();
    library
        .merge(Library {
            collections: vec!["Work".into(), "Reference".into()],
            entries: vec![
                Bookmark {
                    title: "Original".into(),
                    url: "https://example.org/".into(),
                    collection: INBOX.into(),
                },
                Bookmark {
                    title: "Duplicate".into(),
                    url: "https://example.org".into(),
                    collection: "work".into(),
                },
                Bookmark {
                    title: "New".into(),
                    url: "https://example.org/help".into(),
                    collection: "Work".into(),
                },
            ],
        })
        .unwrap();
    assert!(library.rename(0, "reference").is_err());
    library.rename(0, "Office").unwrap();
    assert_eq!(library.entries[1].collection, "Office");
    library.remove_collection(0);
    assert_eq!(library.entries.len(), 2);
    assert_eq!(library.entries[0].title, "Original");
    assert!(library
        .entries
        .iter()
        .all(|entry| entry.collection == INBOX));
}

#[test]
fn export_round_trips_and_import_skips_preexisting_links() {
    let temp = tempfile::tempdir().unwrap();
    let mut library = Library::default();
    library
        .merge(Library {
            collections: vec!["Notes".into()],
            entries: vec![Bookmark {
                title: "Example".into(),
                url: "https://example.org/".into(),
                collection: "Notes".into(),
            }],
        })
        .unwrap();
    export_library(temp.path(), &library).unwrap();
    let path = std::fs::read_dir(temp.path())
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let mut imported = Library::default();
    assert_eq!(imported.merge(read_import(&path).unwrap()), Ok(1));
    assert_eq!(imported.merge(read_import(&path).unwrap()), Ok(0));
    assert_eq!(imported.collections, ["Notes"]);
}

#[test]
fn window_filters_and_edits_bookmarks_at_compact_and_wide_sizes() {
    use slint::platform::{
        software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
        Platform, WindowAdapter, WindowEvent,
    };
    struct Headless(Rc<MinimalSoftwareWindow>);
    impl Platform for Headless {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }
    let surface = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(surface.clone()))).unwrap();
    let ui = BookmarksWindow::new().unwrap();
    let store = Rc::new(RefCell::new(Store {
        path: None,
        library: Ok(Library::default()),
        visible: vec![],
        editing: None,
    }));
    wire(&ui, store);
    ui.show().unwrap();
    ui.set_url_input("https://example.org/one".into());
    ui.set_collection_input("Reading".into());
    ui.invoke_action(1, 0);
    ui.set_url_input("https://example.org/two".into());
    ui.invoke_action(1, 0);
    assert_eq!(ui.get_rows().row_count(), 2);
    ui.set_filter(2);
    ui.invoke_action(0, 0);
    assert_eq!(ui.get_rows().row_count(), 1);
    ui.invoke_action(4, 0);
    ui.set_title_input("Edited link".into());
    ui.invoke_action(1, 0);
    assert_eq!(ui.get_rows().row_data(0).unwrap().title, "Edited link");
    ui.set_filter(0);
    ui.invoke_action(0, 0);
    let theme = ui.global::<crate::Theme>();
    theme.set_animations(false);
    theme.set_surface_tint(slint::Color::from_rgb_u8(250, 100, 90));
    theme.set_surface_strength(0.);
    theme.set_dark(false);
    assert_eq!(
        theme.get_surface(),
        slint::Color::from_rgb_u8(255, 255, 255)
    );
    theme.set_dark(true);
    assert_eq!(theme.get_surface(), slint::Color::from_rgb_u8(21, 22, 31));
    let screenshot_folder = std::env::var_os("VELOCITY_WORKSPACE_SCREENSHOTS").map(PathBuf::from);
    for (width, height, scale, dark, grid, screenshot) in [
        (720, 550, 1., true, true, "bookmarks-grid-dark-100.png"),
        (900, 690, 1.5, false, true, "bookmarks-grid-light-150.png"),
        (960, 860, 2., true, false, "bookmarks-list-dark-200.png"),
    ] {
        ui.set_dark(dark);
        theme.set_dark(dark);
        ui.set_grid(grid);
        surface.dispatch_event(WindowEvent::ScaleFactorChanged {
            scale_factor: scale,
        });
        surface.set_size(slint::PhysicalSize::new(width, height));
        surface.request_redraw();
        assert!(surface.draw_if_needed(|renderer| {
            let mut pixels = vec![slint::Rgb8Pixel::default(); width as usize * height as usize];
            renderer.render(&mut pixels, width as usize);
            assert!(pixels.windows(2).any(|pair| pair[0] != pair[1]));
            if let Some(folder) = &screenshot_folder {
                let rgb: Vec<_> = pixels
                    .iter()
                    .flat_map(|pixel| [pixel.r, pixel.g, pixel.b])
                    .collect();
                image::RgbImage::from_raw(width, height, rgb)
                    .unwrap()
                    .save(folder.join(screenshot))
                    .unwrap();
            }
        }));
    }
    ui.hide().unwrap();
}
