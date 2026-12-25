//! Phones open in tabs like folders. Velocity reads from them and never changes them.
use std::{
    cell::RefCell,
    io,
    path::{Path, PathBuf},
    sync::{atomic::{AtomicBool, Ordering}, Arc, Mutex},
    time::Duration,
};

use slint::ComponentHandle;

use crate::{
    archives::{tree::Held, unpack::Switches},
    format_bytes,
    phones::{self, Room},
    plural, FileCommand, FileDesk, WorkspaceWindow,
};

use super::{
    clipboard,
    commands::Action,
    context_menu::{Choice, Row},
    model::{self, Entry, Listing, Location, Pane, ReadRequest, ViewMode, MAX_ITEMS},
    queue::{Kind, Request},
    Browser,
};

/// Larger files get a progress line and can be canceled while they come from the phone.
const LARGE: u64 = 48 * 1024 * 1024;
const LOOK_EVERY: Duration = Duration::from_secs(3);
const READ_ONLY: &str = "Velocity only copies from phones and never changes them";

thread_local! {
    static LOOK: RefCell<slint::Timer> = RefCell::default();
    static WINDOWS: RefCell<Vec<slint::Weak<WorkspaceWindow>>> = RefCell::default();
}

/// Phones that were there when Windows last told about a change.
static THERE: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// What windows tell themselves through `phone-action`, with -1 or a pane.
const CHANGED: i32 = 10;
const ASK: i32 = 11;
const READY: i32 = 12;

fn tell_windows(what: i32) {
    let windows = WINDOWS.with_borrow_mut(|windows| {
        windows.retain(|window| window.upgrade().is_some());
        windows.clone()
    });
    for ui in windows.iter().filter_map(slint::Weak::upgrade) {
        ui.global::<FileDesk>().invoke_phone_action(-1, what);
    }
}

fn row(path: PathBuf, item: &phones::Item, parent: Option<String>) -> Entry {
    let mut entry = model::entry(path, item.name.clone(), item.folder, item.size, item.modified, false);
    entry.shell = true;
    entry.row.parent = parent.unwrap_or_default().into();
    entry
}

/// Rows for This PC.
pub(super) fn devices() -> Vec<(Entry, Option<String>)> {
    let row = |name: String| {
        let mut entry = model::entry(phones::root(&name), name, true, None, None, false);
        entry.shell = true;
        entry.row.kind = "Phone".into();
        entry.row.category = "phone".into();
        entry
    };
    phones::connected().into_iter().map(|(name, id)| (row(name), id)).collect()
}

/// `part` gets the rows that are ready while a long folder is read.
pub(super) fn list(request: &ReadRequest, path: &Path, part: &dyn Fn(Vec<Entry>)) -> io::Result<Listing> {
    let cancel = &request.cancelled;
    let terms: Vec<_> = request.view.query.split_whitespace().map(str::to_lowercase).collect();
    let fits = |item: &phones::Item| {
        let name = item.name.to_lowercase();
        terms.iter().all(|term| name.contains(term))
    };
    let (mut entries, mut partial) = (Vec::new(), false);
    let mut pending = vec![path.to_owned()];
    'folders: while let Some(folder) = pending.pop() {
        let mut early = |items: &[phones::Item]| {
            if !request.view.recursive {
                let mut rows: Vec<_> = items.iter().filter(|item| fits(item)).take(MAX_ITEMS).map(|item| row(folder.join(&item.name), item, None)).collect();
                model::sort(&mut rows, request.descending, &request.layout);
                part(rows);
            }
        };
        let items = match phones::list(&folder, cancel, &mut early) {
            Ok(items) => items,
            Err(error) if folder == path || phones::lost(&error) || cancel.load(Ordering::Acquire) => return Err(error),
            Err(_) => {
                partial = true;
                continue;
            }
        };
        let parent = request.view.recursive.then(|| phones::display(&folder));
        for item in items.iter() {
            let place = folder.join(&item.name);
            if request.view.recursive && item.folder {
                pending.push(place.clone());
            }
            if !fits(item) {
                continue;
            }
            if entries.len() == MAX_ITEMS {
                partial = true;
                break 'folders;
            }
            entries.push(row(place, item, parent.clone()));
        }
    }
    model::sort(&mut entries, request.descending, &request.layout);
    let mut siblings = Vec::new();
    if request.layout.mode == ViewMode::Columns {
        if let (Some(items), Some(above)) = (phones::beside(path), phones::above(path)) {
            siblings = items.iter().filter(|item| item.folder).map(|item| row(above.join(&item.name), item, None)).collect();
        }
    }
    Ok(Listing { entries, partial, siblings, room: phones::room(path), ..Listing::default() })
}

pub(super) fn trouble(error: &io::Error) -> String {
    match error.kind() {
        io::ErrorKind::NotFound => "This folder is no longer on the phone".into(),
        _ => error.to_string(),
    }
}

pub(super) fn summary(path: &Path, room: Option<Room>) -> String {
    let mut parts = vec![phones::name(path)];
    parts.extend(room.map(|room| format!("{} free of {}", format_bytes(room.free), format_bytes(room.all))));
    parts.push("Nothing on the phone is changed".into());
    parts.join(" · ")
}

/// A phone pane and what is selected in it, with whether it is a folder.
#[derive(Clone)]
pub(super) struct Here {
    path: PathBuf,
    pub chosen: Vec<(PathBuf, bool)>,
    all: Vec<PathBuf>,
    /// The folder is still read, so `all` misses files.
    early: bool,
}

impl Here {
    fn of(pane: &Pane) -> Option<Self> {
        let path = pane.view().location.phone()?.to_owned();
        let chosen = pane.chosen_items();
        let folder = |path: &Path| pane.entries.iter().any(|entry| entry.row.folder && entry.path == path);
        let chosen = chosen.into_iter().map(|path| (folder(&path), path)).map(|(folder, path)| (path, folder)).collect();
        Some(Self { path, chosen, all: pane.entries.iter().map(|entry| entry.path.clone()).collect(), early: pane.loading() })
    }

    pub fn title(&self) -> String {
        phones::name(&self.path)
    }

    pub fn what(&self) -> String {
        match self.chosen.as_slice() {
            [(one, _)] => super::folder_name(one),
            many => plural(many.len(), "item"),
        }
    }

    /// Copies the chosen items, or everything when nothing is chosen.
    pub fn request(&self, folder: Option<PathBuf>) -> Request {
        let chosen: Vec<_> = self.chosen.iter().map(|(path, _)| path.clone()).collect();
        Request::new(Kind::Import, if chosen.is_empty() { self.all.clone() } else { chosen }, folder)
    }
}

/// A copy that other apps may read. They cannot save into it, because that would never reach the phone.
fn take(path: &Path, switches: &Switches) -> io::Result<Arc<Held>> {
    phones::hold(path, switches, u64::MAX)
}

fn show(held: &Held) -> Result<(), String> {
    #[cfg(feature = "desktop-acceptance")]
    crate::desktop_acceptance::record_open(&held.path);
    if cfg!(test) {
        return Ok(());
    }
    super::open_from_worker(&held.path).map_err(|error| match error {
        crate::OpenError::Missing => "it is no longer there".into(),
        crate::OpenError::Other(message) => message,
    })
}

impl Browser {
    pub(super) fn wire_phones(&self, ui: &WorkspaceWindow) {
        let (weak, this) = (ui.as_weak(), self.clone());
        ui.global::<FileDesk>().on_phone_action(move |slot, action| {
            let Some(ui) = weak.upgrade() else { return };
            match action {
                CHANGED => this.phones_changed(&ui),
                ASK => this.ask_again(&ui),
                READY => this.phone_ready(&ui, slot as usize),
                _ => {
                    ui.invoke_activate_pane(slot);
                    this.phone_action(&ui, action);
                }
            }
        });
        WINDOWS.with_borrow_mut(|windows| windows.push(ui.as_weak()));
    }

    pub(super) fn phone_here(&self) -> Option<Here> {
        let state = self.state.lock().unwrap();
        let tab = state.active()?;
        Here::of(tab.active())
    }

    pub(super) fn phone_action(&self, ui: &WorkspaceWindow, action: i32) {
        let Some(here) = self.phone_here() else { return };
        if here.chosen.is_empty() && here.early {
            return ui.set_action_notice("The phone is still listing its files".into());
        }
        match action {
            0 => match crate::folder_setup::choose_titled(ui.window(), windows::core::w!("Choose where to copy the files")) {
                Ok(Some(folder)) => self.enqueue(ui, here.request(Some(folder))),
                Ok(None) => {}
                Err(error) => ui.set_action_notice(error.to_string().into()),
            },
            _ => self.copy_from_phone(ui, &here),
        }
    }

    /// Runs commands that mean something on a phone. False leaves the command to the usual code.
    pub(super) fn phone_command(&self, ui: &WorkspaceWindow, command: FileCommand) -> bool {
        let Some(here) = self.phone_here() else { return false };
        match command {
            FileCommand::SelectAll | FileCommand::Undo | FileCommand::Redo => return false,
            FileCommand::Copy => self.copy_from_phone(ui, &here),
            _ => ui.set_action_notice(READ_ONLY.into()),
        }
        true
    }

    /// The clipboard needs files that exist, so they come to this PC first.
    fn copy_from_phone(&self, ui: &WorkspaceWindow, here: &Here) {
        if here.chosen.is_empty() {
            return ui.set_action_notice("Select files or folders first".into());
        }
        let folder = match tempfile::Builder::new().prefix(crate::archives::HOLD).tempdir() {
            Ok(folder) => folder,
            Err(error) => return ui.set_action_notice(format!("Could not copy these files · {error}").into()),
        };
        let request = here.request(Some(folder.path().to_owned()));
        let title = format!("Copy {} from {}", here.what(), here.title());
        let then = move |files: Vec<PathBuf>| {
            if files.is_empty() {
                return "Nothing was copied".to_owned();
            }
            if let Err(error) = clipboard::put(&files, false) {
                return format!("Could not use the clipboard · {error}");
            }
            super::archive::keep_copy(folder);
            format!("{} copied. Paste where you want them", plural(files.len(), "item"))
        };
        self.enqueue(ui, Request { title: Some(title), then: Some(Box::new(then)), ..request });
        ui.set_action_notice(format!("Getting {} ready to paste…", here.what()).into());
    }

    pub(super) fn open_on_phone(&self, ui: &WorkspaceWindow, path: PathBuf, folder: bool) {
        if folder {
            self.navigate(ui, |pane| {
                pane.visit_location(Location::Phone { path });
                true
            });
            return;
        }
        if crate::archives::opens(&path) {
            return ui.set_action_notice("Copy this archive to your PC to look inside".into());
        }
        let size = {
            let state = self.state.lock().unwrap();
            state.active().and_then(|tab| tab.active().entries.iter().find(|entry| entry.path == path)?.size)
        };
        let name = super::folder_name(&path);
        if size.is_none_or(|size| size > LARGE) {
            let folder = match tempfile::Builder::new().prefix(crate::archives::HOLD).tempdir() {
                Ok(folder) => folder,
                Err(error) => return ui.set_action_notice(format!("Could not open {name} · {error}").into()),
            };
            let request = Request::new(Kind::Import, vec![path], Some(folder.path().to_owned()));
            let title = format!("Open {name}");
            let then = move |files: Vec<PathBuf>| {
                let Some(file) = files.into_iter().next() else { return "Nothing was opened".into() };
                let held = Held::new(file, folder);
                let shown = show(&held);
                phones::keep(held);
                shown.map_or_else(|error| format!("Could not open {name} · {error}"), |()| "Opened a copy. Changes do not go back to the phone".into())
            };
            return self.enqueue(ui, Request { title: Some(title), then: Some(Box::new(then)), ..request });
        }
        ui.set_action_notice(format!("Opening {name}…").into());
        let weak = ui.as_weak();
        self.services.runtime.spawn_blocking(move || {
            let opened = take(&path, &Switches::default()).map_err(|error| trouble(&error)).and_then(|held| show(&held));
            let notice = opened.map_or_else(|error| format!("Could not open {name} · {error}"), |()| "Opened a copy. Changes do not go back to the phone".into());
            let _ = weak.upgrade_in_event_loop(move |ui| ui.set_action_notice(notice.into()));
        });
    }

    pub(super) fn phone_rows(&self, ui: &WorkspaceWindow, folder: bool) -> Vec<Row> {
        let one = self.phone_here().is_some_and(|here| here.chosen.len() == 1);
        vec![
            (Choice::Open, "Open", "open", one, false),
            (Choice::Command(Action::Preview), if ui.get_preview_shown() { "Hide preview" } else { "Preview" }, "preview", one && !folder && ui.get_preview_enabled(), false),
            (Choice::Phone(0), "Copy to…", "reveal", true, true),
            (Choice::File(FileCommand::Copy), "Copy", "copy", true, false),
        ]
    }

    pub(super) fn phone_folder_menu(&self) -> Vec<Row> {
        vec![
            (Choice::Phone(0), "Copy all to…", "reveal", true, false),
            (Choice::File(FileCommand::SelectAll), "Select all", "select", true, true),
            (Choice::Refresh, "Refresh", "refresh", true, false),
        ]
    }

    /// Follows phones that come and go, once a pane shows a phone or This PC.
    pub(super) fn follow_phones(&self) {
        let (computer, phone) = {
            let state = self.state.lock().unwrap();
            let Some(tab) = state.active() else { return };
            let shown = || tab.panes.iter().take(if tab.split { 2 } else { 1 }).map(|pane| &pane.view().location);
            (shown().any(|place| *place == Location::Computer), shown().any(|place| place.phone().is_some()))
        };
        if !computer && !phone {
            return;
        }
        self.services.runtime.spawn_blocking(|| {
            phones::watch(|| {
                let there: Vec<_> = phones::connected().into_iter().map(|(name, _)| name).collect();
                phones::forget_missing(&there);
                *THERE.lock().unwrap() = there;
                let _ = slint::invoke_from_event_loop(|| tell_windows(CHANGED));
            });
        });
        if !phone {
            return;
        }
        // Unlocking a phone tells Windows nothing, so a phone that is not ready is asked again.
        LOOK.with_borrow(|timer| {
            if !timer.running() {
                timer.start(slint::TimerMode::Repeated, LOOK_EVERY, || tell_windows(ASK));
            }
        });
    }

    fn phones_changed(&self, ui: &WorkspaceWindow) {
        let there = THERE.lock().unwrap().clone();
        let stale: Vec<_> = {
            let state = self.state.lock().unwrap();
            let Some(tab) = state.active() else { return };
            let count = if tab.split { 2 } else { 1 };
            let stale = |pane: &Pane| match &pane.view().location {
                Location::Computer => true,
                Location::Phone { path } => pane.problem.is_empty() != there.contains(&phones::name(path)),
                _ => false,
            };
            tab.panes.iter().take(count).enumerate().filter(|(_, pane)| stale(pane)).map(|(slot, _)| slot).collect()
        };
        for slot in stale {
            self.present(ui, Some(slot));
        }
    }

    /// Asks a phone again that could not show its files.
    fn ask_again(&self, ui: &WorkspaceWindow) {
        static ASKING: AtomicBool = AtomicBool::new(false);
        let waiting = {
            let state = self.state.lock().unwrap();
            let Some(tab) = state.active() else { return };
            let mut shown = tab.panes.iter().take(if tab.split { 2 } else { 1 }).enumerate();
            shown.find_map(|(slot, pane)| Some((slot as i32, pane.view().location.phone().filter(|_| !pane.problem.is_empty())?.to_owned())))
        };
        let Some((slot, path)) = waiting else { return };
        if ASKING.swap(true, Ordering::AcqRel) {
            return;
        }
        let weak = ui.as_weak();
        self.services.runtime.spawn_blocking(move || {
            let ready = phones::list(&path, &AtomicBool::new(false), &mut |_| {}).is_ok();
            ASKING.store(false, Ordering::Release);
            if ready {
                let _ = weak.upgrade_in_event_loop(move |ui| ui.global::<FileDesk>().invoke_phone_action(slot, READY));
            }
        });
    }

    fn phone_ready(&self, ui: &WorkspaceWindow, slot: usize) {
        let waits = self.state.lock().unwrap().active().is_some_and(|tab| {
            tab.panes.get(slot).is_some_and(|pane| pane.view().location.phone().is_some() && !pane.problem.is_empty())
        });
        if waits {
            self.present(ui, Some(slot));
        }
    }
}

/// Goes to the folder above and keeps the place where it came from selected.
pub(super) fn up(pane: &mut Pane) -> bool {
    let Some(path) = pane.view().location.phone().map(Path::to_owned) else { return false };
    pane.visit_location(phones::above(&path).map_or(Location::Computer, |path| Location::Phone { path }));
    pane.highlight(path);
    true
}
