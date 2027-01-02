//! Archives open in tabs like folders. What lies in them has a path that goes on behind the archive,
//! such as `D:\old.zip\docs\letter.txt`, and never reaches Windows.
use std::{
    collections::{HashMap, HashSet},
    io,
    path::{Path, PathBuf},
    sync::{atomic::Ordering, Arc},
    time::{Duration, Instant},
};

use slint::{ComponentHandle, ModelRc, VecModel};

use crate::{
    archives::{
        edit::Change,
        shown,
        tree::{self, Locked, Opened, Spot},
        unpack::{self, Pick, Shape, Switches},
        Secret,
    },
    format_bytes, plural, FileCommand, FileDesk, WorkspaceWindow,
};

use super::{
    clipboard,
    commands::Action,
    context_menu::{Choice, Row},
    model::{self, Entry, Listing, Location, Pane, ReadKey, ReadRequest, TabSnapshot, ViewMode, MAX_ITEMS},
    paint_pane,
    queue::{Kind, Request, Task},
    Browser,
};

/// What a pane knows about the archive that it shows.
#[derive(Clone)]
pub(super) struct Summary {
    pub opened: Arc<Opened>,
    /// Where the archive lies in the outer one. Empty for the outer one.
    pub lead: String,
    /// A folder beside the archive with the same names and sizes.
    pub extracted: Option<PathBuf>,
}

impl Summary {
    pub fn text(&self) -> String {
        let top = &self.opened.nodes[0];
        let mut parts = Vec::new();
        if let Some(folder) = &self.extracted {
            parts.push(format!("Already extracted? {} has the same names and sizes", super::folder_name(folder)));
        }
        parts.push(plural(top.files, "file"));
        match top.size {
            Some(size) => {
                parts.push(format!("{} unpacked", format_bytes(size)));
                parts.push(format!("{} packed", format_bytes(self.opened.bytes)));
                if size > self.opened.bytes {
                    parts.push(format!("{}% saved", u128::from(size - self.opened.bytes) * 100 / u128::from(size)));
                }
            }
            None => parts.push(format!("{} packed. The full size is known after unpacking", format_bytes(self.opened.bytes))),
        }
        parts.push(if self.opened.locked { "Encrypted" } else { "Not encrypted" }.into());
        if self.opened.skipped > 0 {
            parts.push(format!("{} left out as links, unsafe or repeated names", self.opened.skipped));
        }
        parts.join(" · ")
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Stage {
    Asked = 1,
    Checking,
    Wrong,
}

/// What goes on once the password is right.
#[derive(Clone)]
pub(super) enum After {
    Show,
    Open(PathBuf),
    /// Shows the full preview.
    Look,
    Extract,
    ExtractTo,
    Copy,
    /// The user drags the files again.
    Rest,
}

/// A pane that waits for a password.
pub(super) struct Lock {
    lead: String,
    pub stage: Stage,
    pub after: After,
}

impl Lock {
    pub fn new(lead: String) -> Self {
        Self { lead, stage: Stage::Asked, after: After::Show }
    }

    pub fn text(&self) -> &'static str {
        match self.after {
            After::Show => "Its file names are hidden too. Enter the password to see what is inside.",
            _ => "Enter the password to use its files. It is kept only while the archive is open.",
        }
    }
}

fn as_io(error: anyhow::Error) -> io::Error {
    match error.downcast::<io::Error>() {
        Ok(error) => error,
        Err(error) => match error.downcast::<Locked>() {
            Ok(locked) => io::Error::other(locked),
            Err(error) => io::Error::other(format!("{error:#}")),
        },
    }
}

pub(super) fn locked(error: &io::Error) -> Option<String> {
    error.get_ref()?.downcast_ref::<Locked>().map(|Locked(lead)| lead.clone())
}

pub(super) fn trouble(error: &io::Error) -> String {
    match error.kind() {
        io::ErrorKind::NotFound => "This place is no longer in the archive, or the archive was moved".into(),
        io::ErrorKind::PermissionDenied => "Access to this archive was denied".into(),
        _ => format!("Could not open this archive · {error}"),
    }
}

/// The place in the archive that a path stands for.
fn inside(archive: &Path, path: &Path) -> String {
    path.strip_prefix(archive).map(|rest| rest.to_string_lossy().replace('\\', "/")).unwrap_or_default()
}

pub(super) fn display(archive: &Path, place: &str) -> String {
    super::display(&shown(archive, place))
}

/// Finds the archive in a typed path. Looks at the drive.
pub(super) fn find(path: &Path) -> Option<Location> {
    let archive = path.ancestors().find(|part| crate::archives::opens(part) && part.is_file())?;
    Some(Location::Archive { path: archive.to_owned(), inside: inside(archive, path) })
}

pub(super) fn may_lead_inside(path: &Path) -> bool {
    path.ancestors().any(crate::archives::opens)
}

/// This place and every place above it, from the drive on.
pub(super) fn trail(location: &Location) -> Vec<(String, Location)> {
    if let Some(path) = location.phone() {
        let places = crate::phones::trail(path).into_iter().map(|path| (super::folder_name(&path), Location::Phone { path }));
        return std::iter::once(("This PC".to_owned(), Location::Computer)).chain(places).collect();
    }
    let folder = match location {
        Location::Archive { path, .. } => path.parent(),
        _ => location.path(),
    };
    let mut trail: Vec<_> = folder.map(super::crumbs).unwrap_or_default().into_iter().map(|path| (super::folder_name(path), Location::folder(path.to_owned()))).collect();
    if let Some((path, inside)) = location.archive() {
        trail.push((super::folder_name(path), Location::Archive { path: path.to_owned(), inside: String::new() }));
        let mut place = String::new();
        for name in inside.split('/').filter(|name| !name.is_empty()) {
            place = tree::join(&place, name);
            trail.push((name.to_owned(), Location::Archive { path: path.to_owned(), inside: place.clone() }));
        }
    }
    trail
}

fn row(opened: &Opened, node: usize, path: PathBuf, parent: Option<String>) -> Entry {
    let node = &opened.nodes[node];
    // ZIP files without dates say 1 January 1980.
    let modified = node.modified.filter(|&time| time > 315_619_200);
    let mut entry = model::entry(path, node.name.to_string(), node.folder, node.size, modified, false);
    entry.shell = true;
    entry.packed = node.packed;
    entry.row.packed = node.packed.map(format_bytes).unwrap_or_default().into();
    entry.row.saved = entry.saved().map(|saved| format!("{saved}%")).unwrap_or_default().into();
    entry.row.parent = parent.unwrap_or_default().into();
    entry
}

/// The folder beside the archive that extracting it would have made, if it still holds all its files.
fn extracted(path: &Path, opened: &Opened) -> Option<PathBuf> {
    // Opening an archive must not wait for a slow drive.
    let until = Instant::now() + Duration::from_millis(200);
    let beside = path.parent()?;
    let own = match opened.nodes[0].children[..] {
        [only] if opened.nodes[only as usize].folder => Some((beside.join(&*opened.nodes[only as usize].name), only as usize)),
        _ => None,
    };
    let (folder, _) = own.into_iter().chain([(beside.join(unpack::stem(path)), 0)]).find(|(folder, node)| {
        opened.nodes[*node].files > 0 && folder.symlink_metadata().is_ok_and(|found| found.is_dir()) && holds(folder, opened, *node, until)
    })?;
    Some(folder)
}

/// All files of an archive folder are in this folder with the same sizes. More files may be there.
fn holds(folder: &Path, opened: &Opened, node: usize, until: Instant) -> bool {
    let mut pending = vec![(folder.to_owned(), node)];
    while let Some((folder, node)) = pending.pop() {
        let children = &opened.nodes[node].children;
        if children.is_empty() {
            continue;
        }
        let Ok(items) = std::fs::read_dir(&folder) else { return false };
        // Windows gives the sizes together with the names.
        let mut found = HashMap::new();
        for item in items.flatten() {
            if Instant::now() > until {
                return false;
            }
            let Ok(about) = item.metadata() else { continue };
            found.insert(item.file_name().to_string_lossy().to_lowercase(), (about.is_dir(), about.len()));
        }
        for &child in children {
            let node = &opened.nodes[child as usize];
            match found.get(&node.name.to_lowercase()) {
                Some((true, _)) if node.folder => pending.push((folder.join(&*node.name), child as usize)),
                Some((false, size)) if !node.folder && node.size == Some(*size) => {}
                _ => return false,
            }
        }
    }
    true
}

pub(super) fn list(request: &ReadRequest, path: &Path, place: &str) -> io::Result<Listing> {
    let switches = Switches { cancel: request.cancelled.clone(), ..Switches::default() };
    let spot = tree::visit(path, place, &switches).map_err(as_io)?;
    let opened = &spot.opened;
    let terms: Vec<_> = request.view.query.split_whitespace().map(str::to_lowercase).collect();
    let top = super::folder_name(path);
    let (mut entries, mut partial) = (Vec::new(), false);
    let mut pending = vec![(spot.node, shown(path, place))];
    'folders: while let Some((folder, base)) = pending.pop() {
        if request.cancelled.load(Ordering::Acquire) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let parent = request.view.recursive.then(|| inside(path, &base)).map(|parent| if parent.is_empty() { top.clone() } else { parent });
        for &child in &opened.nodes[folder].children {
            let node = &opened.nodes[child as usize];
            let place = base.join(&*node.name);
            if request.view.recursive && node.folder {
                pending.push((child as usize, place.clone()));
            }
            if !terms.is_empty() {
                let name = node.name.to_lowercase();
                if !terms.iter().all(|term| name.contains(term)) {
                    continue;
                }
            }
            if entries.len() == MAX_ITEMS {
                partial = true;
                break 'folders;
            }
            entries.push(row(opened, child as usize, place, parent.clone()));
        }
    }
    model::sort(&mut entries, request.descending, &request.layout);
    let extracted = place.is_empty().then(|| extracted(path, opened)).flatten();
    let mut siblings = Vec::new();
    if request.layout.mode == ViewMode::Columns && spot.node != 0 {
        let above = tree::visit(path, tree::split(place).0, &switches).map_err(as_io)?;
        let base = shown(path, tree::split(place).0);
        let folders = above.opened.nodes[above.node].children.iter().map(|&child| child as usize).filter(|&child| above.opened.nodes[child].folder);
        siblings = folders.map(|child| row(&above.opened, child, base.join(&*above.opened.nodes[child].name), None)).collect();
    }
    Ok(Listing { entries, partial, hidden: 0, siblings, archive: Some(Summary { extracted, opened: spot.opened, lead: spot.lead }), room: None })
}

/// An archive pane and what is selected in it.
#[derive(Clone)]
pub(super) struct Here {
    pub key: ReadKey,
    pub path: PathBuf,
    pub inside: String,
    pub summary: Summary,
    pub chosen: Vec<PathBuf>,
}

impl Here {
    pub fn of(pane: &Pane, tab: i32) -> Option<Self> {
        let (path, inside) = pane.view().location.archive()?;
        let summary = pane.archive.clone()?;
        Some(Self { key: pane.key(tab), path: path.to_owned(), inside: inside.to_owned(), summary, chosen: pane.chosen_items() })
    }

    /// The name of an item in the archive that the pane shows.
    pub fn name(&self, item: &Path) -> String {
        let place = inside(&self.path, item);
        place.strip_prefix(&*self.summary.lead).unwrap_or(&place).trim_start_matches('/').to_owned()
    }

    pub fn is_folder(&self, name: &str) -> bool {
        self.node(name).is_some_and(|node| self.summary.opened.nodes[node].folder)
    }

    fn node(&self, name: &str) -> Option<usize> {
        let mut parts = name.split('/').filter(|part| !part.is_empty());
        parts.try_fold(0, |at, part| self.summary.opened.child(at, part))
    }

    /// The open folder in the archive that the pane shows.
    pub fn folder(&self) -> String {
        self.inside.strip_prefix(&*self.summary.lead).unwrap_or(&self.inside).trim_start_matches('/').to_owned()
    }

    pub fn secret(&self) -> Secret {
        tree::secret(&self.path, &self.summary.lead)
    }

    pub fn editable(&self) -> bool {
        self.summary.opened.editable
    }

    pub fn title(&self) -> String {
        super::folder_name(&self.summary.opened.file)
    }

    /// Takes out the chosen items, or everything when nothing is chosen.
    pub fn request(&self, kind: Kind, folder: Option<PathBuf>) -> Request {
        let pick = (!self.chosen.is_empty() && kind != Kind::Test).then(|| Arc::new(Pick::new(self.chosen.iter().map(|item| self.name(item)))));
        Request {
            pick,
            secret: self.secret(),
            keep: Some(self.summary.opened.clone() as Arc<_>),
            ..Request::new(kind, vec![self.summary.opened.file.clone()], folder)
        }
    }

    pub fn change(&self, change: Change) -> Request {
        let folder = self.path.parent().map(Path::to_owned);
        Request { secret: self.secret(), task: Some(Task::Change(change)), ..Request::new(Kind::Change, vec![self.path.clone()], folder) }
    }

    /// True when the files cannot be read before the user gives a password.
    pub fn needs_password(&self) -> bool {
        self.summary.opened.locked && self.secret().is_empty()
    }

    fn taken(&self, names: impl Iterator<Item = String>) -> usize {
        let at = self.node(&self.folder());
        let nodes = &self.summary.opened.nodes;
        let used: HashSet<_> = at.iter().flat_map(|&at| &nodes[at].children).map(|&child| nodes[child as usize].name.to_lowercase()).collect();
        names.filter(|name| used.contains(&name.to_lowercase())).count()
    }
}

/// Copies from archives stay for a while, because the clipboard only holds their paths.
const COPIES: usize = 4;
static COPIED: std::sync::Mutex<Vec<tempfile::TempDir>> = std::sync::Mutex::new(Vec::new());

pub(super) fn keep_copy(folder: tempfile::TempDir) {
    let mut copied = COPIED.lock().unwrap();
    copied.push(folder);
    if copied.len() > COPIES {
        copied.remove(0);
    }
}

pub(super) fn forget_copies() {
    COPIED.lock().unwrap().clear();
}

const READ_ONLY: &str = "This archive can only be read. Extract the files to change them";

impl Browser {
    pub(super) fn wire_archives(&self, ui: &WorkspaceWindow) {
        let desk = ui.global::<FileDesk>();
        let (weak, this) = (ui.as_weak(), self.clone());
        desk.on_archive_action(move |slot, action| {
            if let Some(ui) = weak.upgrade() {
                ui.invoke_activate_pane(slot);
                this.archive_action(&ui, action);
            }
        });
        let (weak, this) = (ui.as_weak(), self.clone());
        desk.on_archive_unlock(move |slot, text| {
            if let Some(ui) = weak.upgrade() {
                this.unlock_archive(&ui, slot as usize, text.to_string());
            }
        });
        let (weak, this) = (ui.as_weak(), self.clone());
        desk.on_archive_locked(move |lead| {
            if let (Some(ui), Some(here)) = (weak.upgrade(), this.archive_here()) {
                ui.set_quick_files(false);
                this.dock.cancel(Some(&ui), &this.services.runtime);
                this.ask_unlock(&ui, here.key, lead.into(), After::Look);
            }
        });
        let (weak, this) = (ui.as_weak(), self.clone());
        desk.on_archive_leave(move |slot| {
            if let Some(ui) = weak.upgrade() {
                this.leave_lock(&ui, slot as usize);
            }
        });
        if self.detached.is_none() {
            let (weak, this) = (ui.as_weak(), self.clone());
            crate::archives::open_with(move |path, member| {
                if let Some(ui) = weak.upgrade() {
                    crate::tour::close(&ui);
                    crate::show_window(ui.clone_strong());
                    this.open_archive(&ui, path, member);
                }
            });
        }
    }

    /// Opens an archive in a new tab, with one of its files selected when it has a name.
    pub(crate) fn open_archive(&self, ui: &WorkspaceWindow, path: PathBuf, member: Option<String>) {
        let folder = member.as_deref().map_or("", |name| tree::split(name).0).to_owned();
        let mut tab = TabSnapshot::at(Location::Archive { path: path.clone(), inside: folder });
        tab.panes[0].history[0].selected = member.map(|name| shown(&path, &name));
        self.add_tab(ui, tab);
        self.show_window(ui);
    }

    pub(super) fn archive_here(&self) -> Option<Here> {
        let state = self.state.lock().unwrap();
        let tab = state.active()?;
        Here::of(tab.active(), tab.id)
    }

    /// Also true while the archive is read or waits for its password.
    pub(super) fn in_archive(&self) -> bool {
        self.state.lock().unwrap().active().is_some_and(|tab| tab.active().view().location.archive().is_some())
    }

    /// Archives that no tab leads to are forgotten, together with their passwords.
    pub(super) fn tidy_archives(&self) {
        let shown = self.services.keeper.archives();
        self.services.runtime.spawn_blocking(move || tree::keep_only(&shown));
    }

    fn archive_action(&self, ui: &WorkspaceWindow, action: i32) {
        if action == 4 {
            let folder = self.archive_here().and_then(|here| here.summary.extracted);
            if let Some(folder) = folder { self.open_tab(ui, folder, true); }
            return;
        }
        let Some(here) = self.archive_here() else { return };
        match action {
            0 => self.extract_here(ui, &here, Kind::Extract(Shape::Smart)),
            1 => self.extract_elsewhere(ui, &here),
            2 => self.extract_here(ui, &here, Kind::Test),
            3 => self.choose_to_add(ui),
            _ => {}
        }
    }

    /// Asks for the password first when the files need one.
    pub(super) fn unlocked(&self, ui: &WorkspaceWindow, here: &Here, after: After) -> bool {
        let locked = here.needs_password();
        if locked {
            self.ask_unlock(ui, here.key, here.summary.lead.clone(), after);
        }
        !locked
    }

    pub(super) fn extract_here(&self, ui: &WorkspaceWindow, here: &Here, kind: Kind) {
        if kind != Kind::Test && !self.unlocked(ui, here, After::Extract) {
            return;
        }
        self.enqueue(ui, here.request(kind, here.path.parent().map(Path::to_owned)));
        ui.set_action_notice(if kind == Kind::Test { "Testing the archive…" } else { "Extracting beside the archive…" }.into());
    }

    pub(super) fn extract_elsewhere(&self, ui: &WorkspaceWindow, here: &Here) {
        if !self.unlocked(ui, here, After::ExtractTo) {
            return;
        }
        // Chosen files go straight into the chosen folder.
        let shape = if here.chosen.is_empty() { Shape::Smart } else { Shape::Here };
        let (browser, here) = (self.clone(), here.clone());
        crate::folder_setup::pick(ui, "Choose where to extract", true, move |ui, result| match result {
            Ok(Some(folder)) => browser.enqueue(ui, here.request(Kind::Extract(shape), Some(folder))),
            Ok(None) => {}
            Err(error) => ui.set_action_notice(error.into()),
        });
    }

    fn choose_to_add(&self, ui: &WorkspaceWindow) {
        let Some(here) = self.archive_here() else { return };
        let folder = here.folder();
        let browser = self.clone();
        crate::folder_setup::pick(ui, "Choose a file to add", false, move |ui, result| match result {
            Ok(Some(path)) => browser.add_into(ui, here, folder, vec![path], None),
            Ok(None) => {}
            Err(error) => ui.set_action_notice(error.into()),
        });
    }

    /// Puts files from this PC into the open folder of the archive.
    pub(super) fn add_to_archive(&self, ui: &WorkspaceWindow, paths: Vec<PathBuf>, hold: Option<tempfile::TempDir>) {
        let Some(here) = self.archive_here() else { return };
        let folder = here.folder();
        self.add_into(ui, here, folder, paths, hold);
    }

    pub(super) fn add_into(&self, ui: &WorkspaceWindow, here: Here, folder: String, mut paths: Vec<PathBuf>, hold: Option<tempfile::TempDir>) {
        if !here.editable() {
            return ui.set_action_notice(READ_ONLY.into());
        }
        let some = !paths.is_empty();
        paths.retain(|path| *path != here.path);
        if paths.is_empty() {
            if some {
                ui.set_action_notice("An archive cannot go into itself".into());
            }
            return;
        }
        let here = Here { inside: folder.clone(), ..here };
        let names = |paths: &[PathBuf]| paths.iter().map(|path| super::folder_name(path)).collect::<Vec<_>>();
        let taken = here.taken(names(&paths).into_iter());
        let places: Vec<_> = names(&paths).iter().map(|name| shown(&here.path, &tree::join(&folder, name))).collect();
        let (one, first) = (paths.len() == 1, super::folder_name(&paths[0]));
        let add = move |this: &Browser, ui: &WorkspaceWindow, replace: bool| {
            let change = Change::Add { paths, inside: folder, replace };
            this.expect(here.key, if replace || taken == 0 { places } else { vec![] });
            this.enqueue(ui, Request { hold, ..here.change(change) });
        };
        if taken == 0 {
            return add(self, ui, false);
        }
        let text = match taken {
            1 if one => format!("{first} is already in this folder of the archive."),
            1 => "One of these names is already in this folder of the archive.".to_owned(),
            _ => format!("{taken} of these names are already in this folder of the archive."),
        };
        self.ask_either(ui, &text, "Replace", "Keep both", add);
    }

    /// Selects items once the pane is read again.
    fn expect(&self, key: ReadKey, places: Vec<PathBuf>) {
        let mut state = self.state.lock().unwrap();
        let pane = state.tabs.iter_mut().filter(|tab| tab.id == key.tab).flat_map(|tab| &mut tab.panes).find(|pane| pane.key(key.tab) == key);
        if let Some(pane) = pane.filter(|_| !places.is_empty()) {
            pane.expect(places, false);
        }
    }

    /// Runs commands that mean something in an archive. False leaves the command to the usual code.
    pub(super) fn archive_command(&self, ui: &WorkspaceWindow, command: FileCommand) -> bool {
        if !self.in_archive() {
            return false;
        }
        if matches!(command, FileCommand::SelectAll | FileCommand::Undo | FileCommand::Redo) {
            return false;
        }
        let Some(here) = self.archive_here() else { return true };
        match command {
            FileCommand::Copy => self.copy_out(ui, here),
            FileCommand::Paste => match clipboard::get() {
                Ok(Some((files, _))) => self.add_to_archive(ui, files, None),
                Ok(None) => ui.set_action_notice("There are no copied files to add".into()),
                Err(_) => ui.set_action_notice("Another app is using the clipboard. Try to paste again".into()),
            },
            FileCommand::Cut | FileCommand::NewFolder => ui.set_action_notice("Extract the files first, or copy them".into()),
            FileCommand::Rename | FileCommand::Delete if !here.editable() => ui.set_action_notice(READ_ONLY.into()),
            FileCommand::Rename if here.chosen.len() == 1 => return false,
            FileCommand::Rename => ui.set_action_notice("Select one item to rename".into()),
            FileCommand::Delete if here.chosen.is_empty() => ui.set_action_notice("Select files or folders first".into()),
            FileCommand::Delete => {
                let what = match here.chosen.as_slice() {
                    [one] => super::folder_name(one),
                    many => plural(many.len(), "item"),
                };
                let text = format!("Delete {what} from {}? Velocity keeps a backup of the archive beside it.", here.title());
                self.ask(ui, &text, "Delete", move |this, ui| {
                    let names = here.chosen.iter().map(|item| here.name(item)).collect();
                    this.enqueue(ui, here.change(Change::Delete(names)));
                });
            }
            _ => return false,
        }
        true
    }

    /// Gives an item in an archive its new name.
    pub(super) fn rename_inside(&self, ui: &WorkspaceWindow, item: &Path, name: &str) {
        let Some(here) = self.archive_here().filter(|here| here.editable() && item.starts_with(&here.path)) else { return };
        if !crate::archives::valid_filename(name) {
            return ui.set_action_notice("Windows cannot use this name".into());
        }
        let from = here.name(item);
        let to = tree::join(tree::split(&from).0, name);
        self.expect(here.key, vec![item.with_file_name(name)]);
        self.enqueue(ui, here.change(Change::Rename { from, to }));
    }

    fn copy_out(&self, ui: &WorkspaceWindow, here: Here) {
        if here.chosen.is_empty() {
            return ui.set_action_notice("Select files or folders first".into());
        }
        if self.unlocked(ui, &here, After::Copy) {
            self.copy_ready(ui, here);
        }
    }

    /// Unpacks the chosen files to a place of their own and puts them on the clipboard.
    pub(super) fn copy_ready(&self, ui: &WorkspaceWindow, here: Here) {
        let folder = match tempfile::Builder::new().prefix(crate::archives::HOLD).tempdir() {
            Ok(folder) => folder,
            Err(error) => return ui.set_action_notice(format!("Could not copy these files · {error}").into()),
        };
        let what = what(&here);
        let title = format!("Copy {what} from {}", here.title());
        let request = here.request(Kind::Extract(Shape::Here), Some(folder.path().to_owned()));
        let then = move |files: Vec<PathBuf>| {
            if files.is_empty() {
                return "Nothing was copied".to_owned();
            }
            if let Err(error) = clipboard::put(&files, false) {
                return format!("Could not use the clipboard · {error}");
            }
            keep_copy(folder);
            format!("{} copied. Paste where you want them", plural(files.len(), "item"))
        };
        self.enqueue(ui, Request { title: Some(title), then: Some(Box::new(then)), ..request });
        ui.set_action_notice(format!("Getting {what} ready to paste…").into());
    }

    /// Opens what a row of an archive stands for.
    pub(super) fn open_inside(&self, ui: &WorkspaceWindow, item: PathBuf, folder: bool) {
        let Some(here) = self.archive_here() else { return };
        if folder || crate::archives::opens(&item) {
            let location = Location::Archive { inside: inside(&here.path, &item), path: here.path };
            self.navigate(ui, |pane| {
                pane.visit_location(location);
                true
            });
            return;
        }
        ui.set_action_notice(format!("Opening {}…", super::folder_name(&item)).into());
        let weak = ui.as_weak();
        let task = self.services.runtime.spawn_blocking({
            let (here, item) = (here.clone(), item.clone());
            move || super::handed::take(&here, &item)
        });
        let browser = self.clone();
        let _ = slint::spawn_local(async move {
            let (Ok(result), Some(ui)) = (task.await, weak.upgrade()) else { return };
            match result {
                Ok(handed) => {
                    ui.set_action_notice(if here.editable() { "" } else { "Opened a copy that can only be read" }.into());
                    browser.watch_handed(&ui, handed);
                }
                Err(error) => match locked(&error) {
                    Some(lead) => {
                        ui.set_action_notice("".into());
                        browser.ask_unlock(&ui, here.key, lead, After::Open(item));
                    }
                    None => ui.set_action_notice(format!("Could not open {} · {error}", super::folder_name(&item)).into()),
                },
            }
        });
    }

    pub(super) fn ask_unlock(&self, ui: &WorkspaceWindow, key: ReadKey, lead: String, after: After) {
        let mut state = self.state.lock().unwrap();
        let Some(tab) = state.active_mut().filter(|tab| tab.id == key.tab) else { return };
        let Some(slot) = tab.panes.iter().position(|pane| pane.key(key.tab) == key) else { return };
        tab.panes[slot].lock = Some(Lock { after, ..Lock::new(lead) });
        paint_pane(ui, &tab.panes[slot], slot, false);
    }

    fn unlock_archive(&self, ui: &WorkspaceWindow, slot: usize, text: String) {
        let target = {
            let mut state = self.state.lock().unwrap();
            let Some(tab) = state.active_mut() else { return };
            let id = tab.id;
            let Some(pane) = tab.panes.get_mut(slot) else { return };
            let key = pane.key(id);
            let Some(path) = pane.view().location.archive().map(|(path, _)| path.to_owned()) else { return };
            let Some(lock) = pane.lock.as_mut().filter(|lock| lock.stage != Stage::Checking) else { return };
            lock.stage = Stage::Checking;
            let lead = lock.lead.clone();
            paint_pane(ui, pane, slot, false);
            (key, path, lead)
        };
        let (key, path, lead) = target;
        let task = self.services.runtime.spawn_blocking(move || tree::unlock(&path, &lead, &text, &Switches::default()));
        let (weak, this) = (ui.as_weak(), self.clone());
        let _ = slint::spawn_local(async move {
            let (Ok(result), Some(ui)) = (task.await, weak.upgrade()) else { return };
            let after = {
                let mut state = this.state.lock().unwrap();
                let Some(tab) = state.active_mut().filter(|tab| tab.id == key.tab) else { return };
                let Some(pane) = tab.panes.get_mut(slot).filter(|pane| pane.key(key.tab) == key) else { return };
                let after = match (&result, pane.lock.as_mut()) {
                    (Ok(true), Some(_)) => pane.lock.take().map(|lock| lock.after),
                    (Ok(false), Some(lock)) => {
                        lock.stage = Stage::Wrong;
                        None
                    }
                    (Err(error), Some(_)) => {
                        pane.lock = None;
                        pane.problem = format!("Could not open this archive · {error:#}");
                        None
                    }
                    _ => None,
                };
                paint_pane(&ui, pane, slot, false);
                after
            };
            match after {
                Some(After::Show) => this.present(&ui, Some(slot)),
                Some(After::Open(item)) => this.open_inside(&ui, item, false),
                Some(After::Look) => ui.invoke_show_quick_look(true),
                Some(After::Extract) => this.archive_action(&ui, 0),
                Some(After::ExtractTo) => this.archive_action(&ui, 1),
                Some(After::Copy) => {
                    this.archive_command(&ui, FileCommand::Copy);
                }
                Some(After::Rest) => ui.set_action_notice("Unlocked. The files can be dragged now".into()),
                None => {}
            }
            ui.invoke_focus_list();
        });
    }

    /// Without the names there is nothing to see, so that prompt leads back out.
    fn leave_lock(&self, ui: &WorkspaceWindow, slot: usize) {
        let out = {
            let mut state = self.state.lock().unwrap();
            let Some(pane) = state.active_mut().and_then(|tab| tab.panes.get_mut(slot)) else { return };
            let out = pane.lock.take().is_some_and(|lock| matches!(lock.after, After::Show));
            paint_pane(ui, pane, slot, false);
            out
        };
        ui.invoke_activate_pane(slot as i32);
        if out {
            self.navigate(ui, up);
        }
        ui.invoke_focus_list();
    }

    pub(super) fn archive_rows(&self, ui: &WorkspaceWindow, folder: bool) -> Vec<Row> {
        let here = self.archive_here();
        let (editable, one) = here.as_ref().map_or((false, false), |here| (here.editable(), here.chosen.len() == 1));
        let mut rows: Vec<Row> = vec![
            (Choice::Open, "Open", "open", one, false),
            (Choice::Command(Action::Preview), if ui.get_preview_shown() { "Hide preview" } else { "Preview" }, "preview", one && !folder && ui.get_preview_enabled(), false),
            (Choice::Inside(0), "Extract", "extract", true, true),
            (Choice::Inside(1), "Extract to…", "reveal", true, false),
            (Choice::File(FileCommand::Copy), "Copy", "copy", true, false),
        ];
        if editable {
            rows.push((Choice::File(FileCommand::Rename), "Rename", "rename", one, true));
            rows.push((Choice::File(FileCommand::Delete), "Delete from the archive", "delete", true, false));
        }
        rows
    }

    pub(super) fn archive_folder_menu(&self) -> Vec<Row> {
        let editable = self.archive_here().is_some_and(|here| here.editable());
        vec![
            (Choice::Inside(0), "Extract all", "extract", true, false),
            (Choice::Inside(1), "Extract all to…", "reveal", true, false),
            (Choice::Inside(2), "Test archive", "check", true, false),
            (Choice::Inside(3), "Add files…", "new-folder", editable, true),
            (Choice::File(FileCommand::Paste), "Paste into the archive", "paste", editable && clipboard::has_files(), false),
            (Choice::File(FileCommand::SelectAll), "Select all", "select", true, true),
            (Choice::Refresh, "Refresh", "refresh", true, false),
        ]
    }

    /// The shelf remembers one file of an archive by its name.
    pub(super) fn keep_member(&self, ui: &WorkspaceWindow, action: Action) {
        let Some(here) = self.archive_here() else { return };
        let item = here.chosen.first().filter(|_| action == Action::AddToShelf && here.chosen.len() == 1 && here.summary.lead.is_empty());
        let file = item.map(|item| here.name(item)).filter(|name| !here.is_folder(name));
        match file {
            Some(name) => {
                crate::shelf::add(vec![here.path], Some(name));
                crate::shelf::show(ui.get_dark());
            }
            None if action == Action::AddToShelf => ui.set_action_notice("Choose one file to add it to the Shelf".into()),
            None => ui.set_action_notice("Extract the files first to give them tags".into()),
        }
    }

    pub(super) fn run_inside(&self, ui: &WorkspaceWindow, action: i32) {
        self.archive_action(ui, action);
    }
}

pub(super) fn what(here: &Here) -> String {
    match here.chosen.as_slice() {
        [one] => super::folder_name(one),
        many => plural(many.len(), "item"),
    }
}

/// Goes to the folder above and keeps the place where it came from selected.
pub(super) fn up(pane: &mut Pane) -> bool {
    let location = pane.view().location.clone();
    let trail = trail(&location);
    let Some((_, above)) = trail.len().checked_sub(2).and_then(|at| trail.get(at)) else { return false };
    pane.visit_location(above.clone());
    if let Some((path, inside)) = location.archive() {
        pane.highlight(shown(path, inside));
    }
    true
}

/// The place that a listed item of an archive or a phone leads to.
pub(super) fn place_of(pane: &Pane, item: &Path) -> Option<Location> {
    if pane.view().location.phone().is_some() {
        return Some(Location::Phone { path: item.to_owned() });
    }
    let (path, _) = pane.view().location.archive()?;
    Some(Location::Archive { path: path.to_owned(), inside: inside(path, item) })
}

pub(super) fn visit(path: &Path, item: &Path, switches: &Switches) -> io::Result<(Spot, usize)> {
    let place = inside(path, item);
    let (folder, name) = tree::split(&place);
    let spot = tree::visit(path, folder, switches).map_err(as_io)?;
    let node = spot.child(name).ok_or(io::ErrorKind::NotFound)?;
    Ok((spot, node))
}

/// Unpacks one listed file, so other code can read it.
pub(super) fn fetch(path: &Path, item: &Path, switches: &Switches, most: u64) -> io::Result<(Spot, usize, Arc<tree::Held>)> {
    let (spot, node) = visit(path, item, switches)?;
    let held = spot.opened.fetch(node, &spot.switches(path, switches), most).map_err(|error| {
        if crate::archives::unpack::locked(&error) { io::Error::other(Locked(spot.lead.clone())) } else { as_io(error) }
    })?;
    Ok((spot, node, held))
}

pub(super) fn crumbs(location: &Location) -> ModelRc<crate::WorkspaceCrumb> {
    let trail = trail(location);
    // East Asian letters are about twice as wide.
    let letters = |name: &str| name.chars().map(|letter| if letter >= '\u{2E80}' { 2 } else { 1 }).sum::<i32>() + 4;
    let mut room: i32 = trail.iter().map(|(name, _)| letters(name)).sum();
    let crumbs = trail.into_iter().map(|(name, location)| {
        let shown_from_here = room;
        room -= letters(&name);
        crate::WorkspaceCrumb {
            name: name.into(),
            address: match &location {
                Location::Archive { path, inside } => display(path, inside).into(),
                Location::Phone { path } => crate::phones::display(path).into(),
                Location::Computer => "This PC".into(),
                _ => location.path().map(super::display).unwrap_or_default().into(),
            },
            room: shown_from_here,
        }
    });
    ModelRc::new(VecModel::from(crumbs.collect::<Vec<_>>()))
}
