//! Labels on files and folders. They are kept in Velocity's settings, so the files never change.
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex, MutexGuard,
    },
    time::UNIX_EPOCH,
};

use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, Model, ModelRc, VecModel};

use super::{
    model::{entry, sort, Listing, Location, ReadRequest},
    Browser,
};
use crate::{TagDesk, TagRow, WorkspaceWindow};

/// Colors in the theme. A tag keeps its color in light and dark mode.
const COLORS: i32 = 8;
/// A row has room for this many dots.
const DOTS: usize = 4;
const NAME_LENGTH: usize = 40;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub(super) struct Tag {
    pub id: u32,
    pub name: String,
    pub color: i32,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
struct Item {
    path: PathBuf,
    tags: BTreeSet<u32>,
}

#[derive(Default, Deserialize, Serialize)]
struct Saved {
    #[serde(default)]
    tags: Vec<Tag>,
    #[serde(default)]
    items: Vec<Item>,
}

#[derive(Default)]
struct Store {
    file: Option<PathBuf>,
    /// Set when the saved tags could not be read. They are left as they are.
    broken: Option<String>,
    changed: bool,
    tags: Vec<Tag>,
    // Windows ignores letter case, so the key does too.
    items: BTreeMap<String, Item>,
}

static STORE: Mutex<Store> = Mutex::new(Store {
    file: None,
    broken: None,
    changed: false,
    tags: Vec::new(),
    items: BTreeMap::new(),
});
static SAVING: Mutex<()> = Mutex::new(());

fn store() -> MutexGuard<'static, Store> {
    STORE.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn key(path: &Path) -> Option<String> {
    path.to_str().map(str::to_lowercase)
}

impl Store {
    fn open(file: Option<PathBuf>) -> Self {
        let mut store = Self { file, ..Self::default() };
        let text = match store.file.as_deref().map(fs::read_to_string) {
            Some(Ok(text)) => Some(text),
            Some(Err(error)) if error.kind() != io::ErrorKind::NotFound => {
                store.broken = Some(format!("Could not read the saved tags · {error}"));
                return store;
            }
            _ => None,
        };
        let Some(text) = text else {
            for (name, color) in [("Important", 0), ("In progress", 2), ("Done", 3)] {
                let _ = store.create(name, color);
            }
            store.changed = false;
            return store;
        };
        match toml::from_str::<Saved>(&text) {
            Ok(saved) => {
                let known: BTreeSet<_> = saved.tags.iter().map(|tag| tag.id).collect();
                store.tags = saved.tags;
                for mut item in saved.items {
                    item.tags.retain(|id| known.contains(id));
                    if let Some(key) = key(&item.path).filter(|_| item.path.is_absolute() && !item.tags.is_empty()) {
                        store.items.insert(key, item);
                    }
                }
            }
            Err(error) => store.broken = Some(format!("Could not read the saved tags · {error}")),
        }
        store
    }

    fn ready(&self) -> Result<(), String> {
        self.broken.clone().map_or(Ok(()), Err)
    }

    fn free_name(&self, name: &str, except: Option<u32>) -> Result<String, String> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > NAME_LENGTH || name.chars().any(char::is_control) {
            return Err(format!("Enter a tag name of 1–{NAME_LENGTH} characters"));
        }
        let folded = name.to_lowercase();
        if self.tags.iter().any(|tag| Some(tag.id) != except && tag.name.to_lowercase() == folded) {
            return Err(format!("There is already a tag named {name}"));
        }
        Ok(name.to_owned())
    }

    fn create(&mut self, name: &str, color: i32) -> Result<u32, String> {
        self.ready()?;
        let name = self.free_name(name, None)?;
        let id = self.tags.iter().map(|tag| tag.id).max().unwrap_or(0) + 1;
        self.tags.push(Tag { id, name, color: color.clamp(0, COLORS - 1) });
        self.changed = true;
        Ok(id)
    }

    fn edit(&mut self, id: u32, name: &str, color: i32) -> Result<(), String> {
        self.ready()?;
        let name = self.free_name(name, Some(id))?;
        let tag = self.tags.iter_mut().find(|tag| tag.id == id).ok_or("This tag was removed")?;
        (tag.name, tag.color) = (name, color.clamp(0, COLORS - 1));
        self.changed = true;
        Ok(())
    }

    fn remove(&mut self, id: u32) -> Result<(), String> {
        self.ready()?;
        self.tags.retain(|tag| tag.id != id);
        self.items.retain(|_, item| {
            item.tags.remove(&id);
            !item.tags.is_empty()
        });
        self.changed = true;
        Ok(())
    }

    fn mark(&mut self, paths: &[PathBuf], id: u32, on: bool) -> Result<(), String> {
        self.ready()?;
        if !self.tags.iter().any(|tag| tag.id == id) {
            return Err("This tag was removed".into());
        }
        let mut refused = 0;
        for path in paths {
            let Some(key) = key(path) else {
                refused += 1;
                continue;
            };
            if on {
                let item = self.items.entry(key).or_insert_with(|| Item { path: path.clone(), tags: BTreeSet::new() });
                item.tags.insert(id);
            } else if let Some(item) = self.items.get_mut(&key) {
                item.tags.remove(&id);
                if item.tags.is_empty() {
                    self.items.remove(&key);
                }
            }
        }
        self.changed = true;
        if refused > 0 {
            return Err(format!("{refused} names use characters that cannot be saved"));
        }
        Ok(())
    }

    /// Follows an item, and everything tagged inside it, to a new address.
    fn moved(&mut self, from: &Path, to: &Path) {
        let (Some(old), Some(_)) = (key(from), key(to)) else { return };
        if self.items.is_empty() || from == to {
            return;
        }
        let inside = format!("{}\\", old.trim_end_matches('\\'));
        let affected: Vec<_> = self
            .items
            .range(inside.clone()..)
            .map(|(key, _)| key)
            .take_while(|key| key.starts_with(&inside))
            .chain(self.items.get_key_value(&old).map(|(key, _)| key))
            .cloned()
            .collect();
        if affected.is_empty() {
            return;
        }
        let taken: Vec<_> = affected.iter().filter_map(|key| self.items.remove(key)).collect();
        for mut item in taken {
            let rest: PathBuf = item.path.components().skip(from.components().count()).collect();
            let place = if rest.as_os_str().is_empty() { to.to_path_buf() } else { to.join(rest) };
            let Some(key) = key(&place) else { continue };
            item.path = place;
            self.items.insert(key, item);
        }
        self.changed = true;
    }

    fn look(&self, path: &Path) -> (i32, String) {
        if self.items.is_empty() {
            return Default::default();
        }
        let Some(item) = key(path).and_then(|key| self.items.get(&key)) else {
            return Default::default();
        };
        let tags: Vec<_> = self.tags.iter().filter(|tag| item.tags.contains(&tag.id)).collect();
        let dots = tags.iter().take(DOTS).rev().fold(0, |dots, tag| dots * 16 + tag.color + 1);
        let names = tags.iter().map(|tag| tag.name.as_str()).collect::<Vec<_>>().join(", ");
        (dots, names)
    }

    fn save(&self) -> Option<(PathBuf, Saved)> {
        let file = self.file.clone().filter(|_| self.changed && self.broken.is_none())?;
        Some((file, Saved { tags: self.tags.clone(), items: self.items.values().cloned().collect() }))
    }
}

pub(super) fn open(file: Option<PathBuf>) {
    let opened = Store::open(file);
    *store() = opened;
}

/// Writes changes, if there are any. Reading and writing files happens outside the lock.
pub(super) fn flush() -> Result<(), String> {
    let _one = SAVING.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some((file, saved)) = ({
        let mut store = store();
        let work = store.save();
        store.changed = false;
        work
    }) else {
        return Ok(());
    };
    crate::folder_setup::save(&file, &saved).map_err(|error| {
        store().changed = true;
        format!("Could not save tags · {error}")
    })
}

/// Called after Velocity has moved or renamed something, or has undone that.
pub(crate) fn moved(from: &Path, to: &Path) {
    store().moved(from, to);
}

pub(super) fn all() -> Vec<Tag> {
    store().tags.clone()
}

pub(super) fn name(id: u32) -> Option<String> {
    store().tags.iter().find(|tag| tag.id == id).map(|tag| tag.name.clone())
}

/// Colors as base 16 digits, then the names.
pub(super) fn look_up<'a>(paths: impl Iterator<Item = &'a Path>) -> Vec<(i32, String)> {
    let store = store();
    paths.map(|path| store.look(path)).collect()
}

enum Found {
    Here(fs::Metadata),
    Gone,
    /// Its drive or network folder is away, or access was refused.
    Unknown,
}

fn find(path: &Path) -> Found {
    match path.symlink_metadata() {
        Ok(data) => Found::Here(data),
        Err(error) if error.kind() == io::ErrorKind::NotFound && path.ancestors().last().is_some_and(Path::is_dir) => Found::Gone,
        Err(_) => Found::Unknown,
    }
}

fn paths(id: u32) -> Option<Vec<PathBuf>> {
    let store = store();
    store.tags.iter().any(|tag| tag.id == id).then(|| {
        store.items.values().filter(|item| item.tags.contains(&id)).map(|item| item.path.clone()).collect()
    })
}

pub(super) fn list(request: &ReadRequest, id: u32) -> io::Result<Listing> {
    let paths = paths(id).ok_or_else(|| io::Error::other("This tag was removed"))?;
    let words: Vec<_> = request.view.query.split_whitespace().map(str::to_lowercase).collect();
    let mut entries = Vec::new();
    for path in paths {
        if request.cancelled.load(Ordering::Acquire) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned();
        let folded = name.to_lowercase();
        if !words.iter().all(|word| folded.contains(word)) {
            continue;
        }
        let found = find(&path);
        let Found::Here(data) = found else {
            let note = if matches!(found, Found::Gone) { "Not found" } else { "Not available now" };
            let parent = super::display(path.parent().unwrap_or(&path));
            let mut row = entry(path, name, false, None, None, false);
            row.row.kind = note.into();
            row.row.parent = format!("{note} · {parent}").into();
            // File actions have nothing to work on.
            row.shell = true;
            entries.push(row);
            continue;
        };
        use std::os::windows::fs::FileTypeExt;
        let folder = data.is_dir() || data.file_type().is_symlink_dir();
        let modified = data
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|time| time.as_secs());
        let mut found = entry(path, name, folder, (!folder).then_some(data.len()), modified, true);
        found.set_created(&data);
        entries.push(found);
    }
    sort(&mut entries, request.descending, &request.layout);
    Ok(Listing { entries, ..Listing::default() })
}

/// Drops tags of items that no longer exist. Items on absent drives stay.
fn forget_gone(cancel: &AtomicBool) -> usize {
    let known: Vec<_> = store().items.values().map(|item| item.path.clone()).collect();
    let gone: Vec<_> = known
        .into_iter()
        .take_while(|_| !cancel.load(Ordering::Acquire))
        .filter(|path| matches!(find(path), Found::Gone))
        .collect();
    let mut store = store();
    let before = store.items.len();
    for path in &gone {
        if let Some(key) = key(path) {
            store.items.remove(&key);
        }
    }
    store.changed |= !gone.is_empty();
    before - store.items.len()
}

impl Location {
    pub fn is_tag(&self) -> bool {
        matches!(self, Self::Tag { .. })
    }
}

impl Browser {
    pub(super) fn wire_tags(&self, ui: &WorkspaceWindow) {
        macro_rules! handle {
            ($event:ident, |$owner:ident, $window:ident $(, $arg:ident)*| $body:block) => {{
                let ($owner, weak) = (self.clone(), ui.as_weak());
                ui.global::<TagDesk>().$event(move |$($arg),*| {
                    let Some($window) = weak.upgrade() else { return };
                    $body
                });
            }};
        }
        handle!(on_toggle, |this, ui, index| {
            let desk = ui.global::<TagDesk>();
            let Some(row) = desk.get_rows().row_data(index as usize).filter(|_| desk.get_can_mark()) else { return };
            let files = this.tagging.borrow().clone();
            let result = store().mark(&files, row.id as u32, row.state != 1);
            this.after_tagging(&ui, result);
        });
        handle!(on_save, |this, ui| {
            let desk = ui.global::<TagDesk>();
            let (id, name, color) = (desk.get_editing() as u32, desk.get_name(), desk.get_color());
            let result = if id == 0 {
                // A new tag goes on the selected items at once.
                // The first lock has to be gone before the second one is taken.
                let made = store().create(&name, color);
                made.and_then(|id| store().mark(&this.tagging.borrow(), id, true))
            } else {
                store().edit(id, &name, color)
            };
            if result.is_ok() {
                desk.set_editing(0);
                desk.set_name("".into());
                desk.set_color((all().len() as i32) % COLORS);
            }
            this.after_tagging(&ui, result);
        });
        handle!(on_remove, |this, ui, id| {
            let result = store().remove(id as u32);
            this.after_tagging(&ui, result);
        });
        handle!(on_dismissed, |this, _ui| {
            this.tagging.borrow_mut().clear();
        });
    }

    /// Opens the tags of these items. Without items, it only manages the tags themselves.
    pub(super) fn edit_tags(&self, ui: &WorkspaceWindow, files: Vec<PathBuf>) {
        let desk = ui.global::<TagDesk>();
        desk.set_title(
            match files.as_slice() {
                [] => "Tags".into(),
                [one] => format!("Tags for {}", one.file_name().unwrap_or_default().to_string_lossy()),
                many => format!("Tags for {} items", many.len()),
            }
            .into(),
        );
        desk.set_can_mark(!files.is_empty());
        desk.set_message(store().broken.clone().unwrap_or_default().into());
        desk.set_editing(0);
        desk.set_name("".into());
        desk.set_color((all().len() as i32) % COLORS);
        *self.tagging.borrow_mut() = files;
        self.show_tags(ui);
        desk.set_open(true);
    }

    fn show_tags(&self, ui: &WorkspaceWindow) {
        let files = self.tagging.borrow();
        let store = store();
        let mut counts = BTreeMap::<u32, i32>::new();
        for id in store.items.values().flat_map(|item| &item.tags) {
            *counts.entry(*id).or_default() += 1;
        }
        let mut chosen = BTreeMap::<u32, usize>::new();
        for item in files.iter().filter_map(|path| store.items.get(&key(path)?)) {
            for id in &item.tags {
                *chosen.entry(*id).or_default() += 1;
            }
        }
        let rows: Vec<_> = store
            .tags
            .iter()
            .map(|tag| TagRow {
                id: tag.id as i32,
                name: tag.name.as_str().into(),
                color: tag.color,
                count: counts.get(&tag.id).copied().unwrap_or(0),
                state: match chosen.get(&tag.id) {
                    None => 0,
                    Some(&count) if count == files.len() => 1,
                    Some(_) => 2,
                },
            })
            .collect();
        ui.global::<TagDesk>().set_rows(ModelRc::new(VecModel::from(rows)));
    }

    fn after_tagging(&self, ui: &WorkspaceWindow, result: Result<(), String>) {
        ui.global::<TagDesk>().set_message(result.err().unwrap_or_default().into());
        self.show_tags(ui);
        self.places_changed();
    }

    /// Asks first, because the tags of deleted items cannot be brought back.
    pub(super) fn forget_missing(&self, ui: &WorkspaceWindow) {
        self.ask(
            ui,
            "Remove the tags of items that no longer exist? Items on drives that are not connected keep theirs.",
            "Remove tags",
            |this, ui| {
                let (weak, this) = (ui.as_weak(), this.clone());
                let runtime = this.services.runtime.clone();
                let (send, receive) = tokio::sync::oneshot::channel();
                runtime.spawn_blocking(move || send.send(forget_gone(&AtomicBool::new(false))));
                let _ = slint::spawn_local(async move {
                    let count = receive.await.unwrap_or(0);
                    if let Some(ui) = weak.upgrade() {
                        this.places_changed();
                        ui.set_action_notice(format!("Removed the tags of {count} missing {}", if count == 1 { "item" } else { "items" }).into());
                    }
                });
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn some(paths: &[&str]) -> Vec<PathBuf> {
        paths.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn tags_follow_moves_and_survive_a_restart() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("tags.toml");
        let mut store = Store::open(Some(file.clone()));
        assert_eq!(store.tags.len(), 3);
        let client = store.create("Client", 6).unwrap();
        assert!(store.create(" client ", 1).is_err(), "Names must differ by more than case");
        store.mark(&some(&[r"C:\Work\Plan.pdf", r"C:\Work\Old\a.txt", r"C:\Workshop\b.txt"]), client, true).unwrap();
        store.mark(&some(&[r"C:\Work\Plan.pdf"]), 1, true).unwrap();
        // Letter case of an address does not matter to Windows.
        assert_eq!(store.look(Path::new(r"c:\work\PLAN.pdf")), (16 * 7 + 1, "Important, Client".into()));

        store.moved(Path::new(r"C:\Work"), Path::new(r"D:\Archive\Work"));
        assert_eq!(store.look(Path::new(r"D:\Archive\Work\Old\a.txt")).1, "Client");
        assert_eq!(store.look(Path::new(r"C:\Work\Plan.pdf")).0, 0);
        assert_eq!(store.look(Path::new(r"C:\Workshop\b.txt")).1, "Client", "A similar name is another folder");
        store.moved(Path::new(r"D:\Archive\Work\Plan.pdf"), Path::new(r"D:\Archive\Work\plan.PDF"));

        let (_, saved) = store.save().unwrap();
        crate::folder_setup::save(&file, &saved).unwrap();
        let mut again = Store::open(Some(file.clone()));
        assert_eq!((&again.tags, again.items.len()), (&store.tags, 3));
        assert!(again.items.values().any(|item| item.path.ends_with("plan.PDF")));
        again.remove(client).unwrap();
        assert_eq!(again.items.len(), 1, "Only the item with another tag stays");

        fs::write(&file, "not a settings file [").unwrap();
        let mut broken = Store::open(Some(file));
        assert!(broken.create("New", 0).is_err() && broken.save().is_none(), "An unreadable file must not be replaced");
    }

    #[test]
    fn missing_items_differ_from_absent_drives() {
        let folder = tempfile::tempdir().unwrap();
        assert!(matches!(find(folder.path()), Found::Here(_)));
        assert!(matches!(find(&folder.path().join("gone.txt")), Found::Gone));
        let free = (b'A'..=b'Z').map(|letter| format!("{}:\\", char::from(letter))).find(|drive| !Path::new(drive).exists());
        if let Some(drive) = free {
            assert!(matches!(find(&Path::new(&drive).join("file.txt")), Found::Unknown));
        }
    }
}
