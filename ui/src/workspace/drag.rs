//! Windows drag and drop, between panes, tabs and places and with every other app.
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    ffi::OsString,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Component, Path, PathBuf},
    sync::{mpsc, Arc, Mutex},
    time::{Duration, Instant},
};

use slint::{platform::WindowEvent, ComponentHandle, Image, LogicalPosition, Model, ModelRc, VecModel};
use windows::Win32::{
    Foundation::{BOOL, DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, HWND, POINT, POINTL, S_OK},
    System::{
        Com::{CoCreateInstance, IDataObject, CLSCTX_INPROC_SERVER, DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL},
        Ole::{
            IDropSource, IDropSource_Impl, IDropTarget, IDropTarget_Impl, OleInitialize, OleUninitialize, RegisterDragDrop, ReleaseStgMedium,
            RevokeDragDrop, CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE,
            DROPEFFECT_NONE,
        },
        SystemServices::{MK_CONTROL, MK_LBUTTON, MK_RBUTTON, MK_SHIFT, MODIFIERKEYS_FLAGS},
    },
    UI::Shell::{
        BHID_DataObject, CLSID_DragDropHelper, Common::ITEMIDLIST, DragQueryFileW, IDropTargetHelper,
        SHCreateShellItemArrayFromIDLists, SHDoDragDrop, SHParseDisplayName, HDROP,
    },
};
use windows_core::{implement, HRESULT};

use super::{
    archive::{After, Here},
    cascade::{Cascade, Hit},
    queue::{Kind, Request},
    places::Destination,
    Browser,
};
use crate::{archives::unpack::Shape, FileDesk, WorkspaceWindow};

/// Files that this app is dragging right now. A drop from another app never matches.
static LEAVING: Mutex<Option<Leaving>> = Mutex::new(None);

#[derive(Clone)]
struct Leaving {
    paths: Vec<PathBuf>,
    /// Files in an archive or on a phone only exist on this PC once they are dropped.
    origin: Option<Origin>,
}

#[derive(Clone)]
enum Origin {
    Archive(Here),
    Phone(super::phones::Here),
}

impl Origin {
    fn request(&self, folder: Option<PathBuf>) -> Request {
        match self {
            Self::Archive(here) => here.request(Kind::Extract(Shape::Here), folder),
            Self::Phone(here) => here.request(folder),
        }
    }

    /// The names that the files get outside, with whether each is a folder.
    fn places(&self) -> Vec<(bool, PathBuf)> {
        match self {
            Self::Archive(here) => {
                let request = self.request(None);
                request.pick.iter().flat_map(|pick| pick.places()).map(|(name, place)| (here.is_folder(name), place.into())).collect()
            }
            Self::Phone(here) => here.chosen.iter().map(|(path, folder)| (*folder, super::folder_name(path).into())).collect(),
        }
    }

    fn chosen(&self) -> Vec<PathBuf> {
        match self {
            Self::Archive(here) => here.chosen.clone(),
            Self::Phone(here) => here.chosen.iter().map(|(path, _)| path.clone()).collect(),
        }
    }

    fn title(&self) -> String {
        let (what, from) = match self {
            Self::Archive(here) => (super::archive::what(here), here.title()),
            Self::Phone(here) => (here.what(), here.title()),
        };
        format!("Drag {what} out of {from}")
    }
}

const OPEN_TAB_AFTER: Duration = Duration::from_millis(650);

thread_local! {
    static REGISTERED: RefCell<HashMap<isize, IDropTarget>> = RefCell::default();
}

#[derive(Clone, Debug, PartialEq)]
enum Spot {
    Folder(PathBuf),
    Cascade(PathBuf, crate::file_jobs::Identity),
    Shelf,
    Bin,
    /// A folder in an archive that can be changed.
    Archive(PathBuf, String),
}

#[derive(Default)]
struct Over {
    paths: Vec<PathBuf>,
    own: bool,
    origin: Option<Origin>,
    tab: Option<((i32, i32), Instant)>,
    /// The files may disappear right after the drop.
    temporary: bool,
    cascade: Arc<Mutex<Cascade>>,
}

#[implement(IDropTarget)]
struct Target {
    hwnd: isize,
    browser: Browser,
    ui: slint::Weak<WorkspaceWindow>,
    helper: Option<IDropTargetHelper>,
    over: RefCell<Over>,
}

fn dropped_files(data: &IDataObject) -> Vec<PathBuf> {
    let format = FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    let Ok(mut medium) = (unsafe { data.GetData(&format) }) else { return vec![] };
    let drop = HDROP(unsafe { medium.u.hGlobal }.0);
    let paths = (0..unsafe { DragQueryFileW(drop, u32::MAX, None) })
        .map(|index| {
            let length = unsafe { DragQueryFileW(drop, index, None) } as usize;
            let mut name = vec![0; length + 1];
            let length = unsafe { DragQueryFileW(drop, index, Some(&mut name)) } as usize;
            PathBuf::from(OsString::from_wide(&name[..length]))
        })
        .filter(|path| path.is_absolute())
        .collect();
    unsafe { ReleaseStgMedium(&mut medium) };
    paths
}

fn folded(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

/// Explorer's rules: same drive moves, another drive copies, Ctrl copies and Shift moves.
fn choose(keys: MODIFIERKEYS_FLAGS, allowed: DROPEFFECT, paths: &[PathBuf], spot: &Spot, temporary: bool) -> DROPEFFECT {
    let Some(first) = paths.first() else { return DROPEFFECT_NONE };
    let folder = match spot {
        Spot::Folder(folder) | Spot::Cascade(folder, _) => folder,
        Spot::Shelf => return if !temporary && allowed.contains(DROPEFFECT_COPY) { DROPEFFECT_COPY } else { DROPEFFECT_NONE },
        Spot::Bin => return if temporary || !allowed.contains(DROPEFFECT_MOVE) { DROPEFFECT_NONE } else { DROPEFFECT_MOVE },
        Spot::Archive(archive, _) => return if !allowed.contains(DROPEFFECT_COPY)
            || paths.iter().any(|path| folded(path) == folded(archive))
        { DROPEFFECT_NONE } else { DROPEFFECT_COPY },
    };
    let (copy, shift) = (keys.contains(MK_CONTROL), keys.contains(MK_SHIFT));
    if copy && shift {
        return DROPEFFECT_NONE;
    }
    let target = Path::new(&folded(folder)).to_owned();
    if paths.iter().any(|path| target.starts_with(folded(path))) {
        return DROPEFFECT_NONE;
    }
    let moves = !copy && !temporary && allowed.contains(DROPEFFECT_MOVE) && (shift || same_drive(first, folder));
    if !moves {
        return if allowed.contains(DROPEFFECT_COPY) { DROPEFFECT_COPY } else { DROPEFFECT_NONE };
    }
    if paths.iter().all(|path| path.parent().is_some_and(|parent| folded(parent) == folded(folder))) {
        return DROPEFFECT_NONE;
    }
    DROPEFFECT_MOVE
}

fn same_drive(a: &Path, b: &Path) -> bool {
    let drive = |path: &Path| match path.components().next() {
        Some(Component::Prefix(prefix)) => Some(prefix.as_os_str().to_ascii_lowercase()),
        _ => None,
    };
    drive(a).is_some() && drive(a) == drive(b)
}

/// Archive tools drag files out of a temporary folder and delete them right after the drop.
fn temporary(paths: &[PathBuf]) -> bool {
    // Either side may use short names such as ABHAYK~1.
    let full = |path: &Path| folded(&path.canonicalize().unwrap_or_else(|_| path.to_owned()));
    let folder = std::env::temp_dir();
    let (plain, folder) = (folded(&folder), full(&folder));
    // Dragged files share a folder, so a few of them tell enough and thousands stay quick.
    paths.iter().any(|path| Path::new(&folded(path)).starts_with(&plain))
        || paths.iter().take(20).any(|path| Path::new(&full(path)).starts_with(&folder))
}

/// Gives short-lived files a second name, so the copy can run after the other app removed the first.
fn keep(paths: &[PathBuf]) -> std::io::Result<(tempfile::TempDir, Vec<PathBuf>)> {
    fn link(from: &Path, to: &Path, left: &mut usize) -> std::io::Result<()> {
        *left = left.checked_sub(1).ok_or_else(|| std::io::Error::other("Too many temporary files"))?;
        let kind = from.symlink_metadata()?.file_type();
        if kind.is_dir() {
            std::fs::create_dir(to)?;
            for child in std::fs::read_dir(from)? {
                let child = child?;
                link(&child.path(), &to.join(child.file_name()), left)?;
            }
            Ok(())
        } else if kind.is_file() {
            std::fs::hard_link(from, to)
        } else {
            Ok(())
        }
    }
    let hold = tempfile::Builder::new().prefix("velocity-drop-").tempdir()?;
    let mut left = 20_000;
    let mut kept = Vec::new();
    for path in paths {
        let to = hold.path().join(path.file_name().unwrap_or_default());
        link(path, &to, &mut left)?;
        kept.push(to);
    }
    Ok((hold, kept))
}

impl Target_Impl {
    fn track(&self, keys: MODIFIERKEYS_FLAGS, point: &POINTL, allowed: DROPEFFECT, releasing: bool) -> (DROPEFFECT, Option<Spot>) {
        let Some(ui) = self.ui.upgrade() else { return (DROPEFFECT_NONE, None) };
        let mut at = windows_sys::Win32::Foundation::POINT { x: point.x, y: point.y };
        unsafe { windows_sys::Win32::Graphics::Gdi::ScreenToClient(self.hwnd as _, &mut at) };
        let scale = ui.window().scale_factor();
        let position = LogicalPosition::new(at.x as f32 / scale, at.y as f32 / scale);
        let mut over = self.over.borrow_mut();
        let over = &mut *over;
        let runtime = &self.browser.services.runtime;
        let desk = ui.global::<FileDesk>();
        let cascades = ui.global::<crate::Theme>().get_cascade_folders();
        let hit = if cascades { Cascade::hit(&over.cascade, &ui, position, releasing, runtime) } else { Hit::Outside };
        let outside = matches!(hit, Hit::Outside);
        let spot = match hit {
            Hit::Outside => {
                self.browser.drag_over(&ui, position, &mut over.tab);
                self.browser.drop_spot(&ui)
            }
            Hit::Blocked => { desk.set_drop_kind(0); None }
            Hit::Folder(folder, identity) => { desk.set_drop_kind(0); Some(Spot::Cascade(folder, identity)) }
        };
        // What is dragged out of the drawer can go back, but not twice.
        let spot = spot.filter(|spot| !matches!(spot, Spot::Shelf) || !crate::shelf::holds(&over.paths));
        let effect = spot.as_ref().map_or(DROPEFFECT_NONE, |spot| {
            match (&over.origin, spot) {
                (Some(_), Spot::Folder(_)) => DROPEFFECT_COPY,
                (Some(_), _) => DROPEFFECT_NONE,
                (None, _) => choose(keys, allowed, &over.paths, spot, over.temporary),
            }
        });
        if !releasing && outside {
            let tile = (desk.get_drop_width() > 0.).then(|| (desk.get_drop_x(), desk.get_drop_top(), desk.get_drop_width(), desk.get_drop_height()));
            let seed = match &spot {
                Some(Spot::Folder(path)) if cascades && over.origin.is_none() && desk.get_drop_kind() == 1 && effect != DROPEFFECT_NONE => Some(path.clone()),
                _ => None,
            };
            if seed.is_some() {
                desk.set_cascade_slot(desk.get_drop_slot());
                desk.set_cascade_index(desk.get_drop_index());
            }
            Cascade::root(&over.cascade, &ui, position, tile, seed, runtime);
        }
        if !releasing {
            let landing = (effect != DROPEFFECT_NONE).then(|| named(&over.paths));
            Cascade::land(&over.cascade, &ui, landing);
        }
        show_hint(&ui, &over.paths, spot.as_ref(), effect);
        (effect, spot)
    }

    fn end(&self) {
        *self.over.borrow_mut() = Over::default();
        if let Some(ui) = self.ui.upgrade() {
            let desk = ui.global::<FileDesk>();
            desk.set_dropping(false);
            desk.set_drop_kind(0);
            desk.set_drop_hint("".into());
            desk.set_drop_count(0);
            desk.set_drag_pictures(ModelRc::default());
            desk.set_shelf_invites(false);
            super::cascade::leave(&ui, 0);
            let _ = ui.window().dispatch_event_with_result(WindowEvent::PointerExited);
        }
    }

    fn point(point: &POINTL) -> POINT {
        POINT { x: point.x, y: point.y }
    }
}

fn named(paths: &[PathBuf]) -> String {
    match paths {
        [path] => path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned(),
        _ => format!("{} items", paths.len()),
    }
}

fn show_hint(ui: &WorkspaceWindow, paths: &[PathBuf], spot: Option<&Spot>, effect: DROPEFFECT) {
    let desk = ui.global::<FileDesk>();
    let what = named(paths);
    let hint = match (effect, spot) {
        (DROPEFFECT_COPY, Some(Spot::Archive(archive, folder))) => {
            let place = folder.rsplit('/').next().filter(|name| !name.is_empty()).map_or_else(|| super::folder_name(archive), str::to_owned);
            format!("Add {what} to {place}")
        }
        (DROPEFFECT_COPY, Some(Spot::Folder(folder))) => format!("Copy {what} to {}", super::folder_name(folder)),
        (DROPEFFECT_MOVE, Some(Spot::Folder(folder))) => format!("Move {what} to {}", super::folder_name(folder)),
        (DROPEFFECT_COPY, Some(Spot::Cascade(folder, _))) => format!("Copy {what} to {}", folder.display()),
        (DROPEFFECT_MOVE, Some(Spot::Cascade(folder, _))) => format!("Move {what} to {}", folder.display()),
        (DROPEFFECT_MOVE, Some(Spot::Bin)) => format!("Move {what} to the Recycle Bin"),
        (DROPEFFECT_COPY, Some(Spot::Shelf)) => format!("Keep {what} on the Shelf"),
        _ => String::new(),
    };
    desk.set_drop_ok(!hint.is_empty());
    if desk.get_drop_hint() != hint.as_str() {
        desk.set_drop_hint(hint.into());
    }
}

impl IDropTarget_Impl for Target_Impl {
    fn DragEnter(&self, data: Option<&IDataObject>, keys: MODIFIERKEYS_FLAGS, point: &POINTL, effect: *mut DROPEFFECT) -> windows_core::Result<()> {
        let own = LEAVING.lock().unwrap().clone();
        let (own, origin, paths) = match own {
            Some(leaving) => (true, leaving.origin, leaving.paths),
            None => (false, None, data.map(dropped_files).unwrap_or_default()),
        };
        let temporary = !own && temporary(&paths);
        *self.over.borrow_mut() = Over { own, origin, temporary, paths, ..Over::default() };
        if let Some(ui) = self.ui.upgrade() {
            let desk = ui.global::<FileDesk>();
            let over = self.over.borrow();
            desk.set_drop_count(over.paths.len().min(i32::MAX as usize) as i32);
            let pictures = if over.own && over.paths.len() > 1 {
                self.browser.drag_pictures(&ui, &over.paths)
            } else {
                Vec::new()
            };
            desk.set_drag_pictures(ModelRc::new(VecModel::from(pictures)));
            desk.set_shelf_invites(over.origin.is_none() && choose(keys, unsafe { *effect }, &over.paths, &Spot::Shelf, over.temporary) != DROPEFFECT_NONE);
            desk.set_dropping(true);
        }
        let allowed = unsafe { *effect };
        let (chosen, _) = self.track(keys, point, allowed, false);
        unsafe { *effect = chosen };
        if let (Some(helper), Some(data)) = (&self.helper, data) {
            let _ = unsafe { helper.DragEnter(HWND(self.hwnd as _), data, &Self::point(point), chosen) };
        }
        Ok(())
    }

    fn DragOver(&self, keys: MODIFIERKEYS_FLAGS, point: &POINTL, effect: *mut DROPEFFECT) -> windows_core::Result<()> {
        let (chosen, _) = self.track(keys, point, unsafe { *effect }, false);
        unsafe { *effect = chosen };
        if let Some(helper) = &self.helper {
            let _ = unsafe { helper.DragOver(&Self::point(point), chosen) };
        }
        Ok(())
    }

    fn DragLeave(&self) -> windows_core::Result<()> {
        if let Some(helper) = &self.helper {
            let _ = unsafe { helper.DragLeave() };
        }
        self.end();
        Ok(())
    }

    fn Drop(&self, data: Option<&IDataObject>, keys: MODIFIERKEYS_FLAGS, point: &POINTL, effect: *mut DROPEFFECT) -> windows_core::Result<()> {
        let (chosen, spot) = self.track(keys, point, unsafe { *effect }, true);
        if let (Some(helper), Some(data)) = (&self.helper, data) {
            let _ = unsafe { helper.Drop(data, &Self::point(point), chosen) };
        }
        let Over { paths, own, origin, temporary, .. } = self.over.take();
        self.end();
        // Another app may delete its files when it hears "moved". The queue has not started yet, so never say it.
        unsafe { *effect = if chosen == DROPEFFECT_MOVE && !own { DROPEFFECT_NONE } else { chosen } };
        if let (Some(ui), Some(spot)) = (self.ui.upgrade(), spot.filter(|_| chosen != DROPEFFECT_NONE)) {
            unsafe { windows_sys::Win32::UI::WindowsAndMessaging::SetForegroundWindow(self.hwnd as _) };
            match (origin, spot) {
                (Some(origin), Spot::Folder(folder)) => self.browser.enqueue(&ui, origin.request(Some(folder))),
                (Some(_), _) => {}
                (None, spot) => self.browser.drop_files(&ui, paths, spot, chosen, temporary),
            }
        }
        Ok(())
    }
}

fn drop_helper() -> Option<IDropTargetHelper> {
    unsafe { CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER) }.ok()
}

fn register(window: &slint::Window, target: impl FnOnce(isize) -> IDropTarget) {
    let Some(hwnd) = crate::window_placement::window_handle(window).map(|hwnd| hwnd as isize) else {
        return;
    };
    if REGISTERED.with_borrow(|known| known.contains_key(&hwnd)) {
        return;
    }
    let target = target(hwnd);
    let window = HWND(hwnd as _);
    let registered = unsafe {
        // The window library registers a simpler handler first.
        let _ = RevokeDragDrop(window);
        RegisterDragDrop(window, &target)
    };
    match registered {
        Ok(()) => REGISTERED.with_borrow_mut(|known| {
            known.insert(hwnd, target);
        }),
        Err(error) => tracing::warn!(%error, "Could not accept dropped files"),
    }
}

impl Browser {
    /// Takes over file drops for a window once it exists.
    pub(crate) fn accept_drops(&self, ui: &WorkspaceWindow) {
        register(ui.window(), |hwnd| {
            Target { hwnd, browser: self.clone(), ui: ui.as_weak(), helper: drop_helper(), over: RefCell::default() }.into()
        });
    }

    pub(super) fn wire_drag(&self, ui: &WorkspaceWindow) {
        let (weak, this) = (ui.as_weak(), self.clone());
        ui.global::<FileDesk>().on_drag_out(move |slot, index| {
            let Some(ui) = weak.upgrade() else { return };
            let paths = this.drag_selection(&ui, slot, index);
            if let Some(here) = this.archive_here() {
                if !here.chosen.is_empty() && this.unlocked(&ui, &here, After::Rest) {
                    this.drag_from(&ui, Origin::Archive(here));
                }
            } else if let Some(here) = this.phone_here() {
                if !here.chosen.is_empty() {
                    this.drag_from(&ui, Origin::Phone(here));
                }
            } else {
                begin(&ui, paths);
            }
        });
        let (weak, this) = (ui.as_weak(), self.clone());
        ui.global::<FileDesk>().on_window_shown(move || {
            // The window itself exists a moment after it is shown.
            let (weak, this) = (weak.clone(), this.clone());
            slint::Timer::single_shot(Duration::from_millis(60), move || {
                if let Some(ui) = weak.upgrade() {
                    this.accept_drops(&ui);
                }
            });
        });
    }

    fn drag_pictures(&self, ui: &WorkspaceWindow, paths: &[PathBuf]) -> Vec<Image> {
        let state = self.state.lock().unwrap();
        let Some(tab) = state.active() else { return Vec::new() };
        let slot = tab.active;
        let pane = tab.active();
        let shown = super::pane_model(ui, slot);
        if shown.revision != super::revision(pane) {
            return Vec::new();
        }
        paths.iter().take(3).map(|path| {
            pane.entries.iter().position(|entry| entry.path == *path)
                .and_then(|row| shown.thumbnails.row_data(row)).or_else(|| crate::shelf::picture_of(path)).unwrap_or_default()
        }).collect()
    }

    /// Dragging an unselected item selects it first. A selected group stays together.
    fn drag_selection(&self, ui: &WorkspaceWindow, slot: i32, index: i32) -> Vec<PathBuf> {
        ui.invoke_activate_pane(slot);
        let kept = {
            let state = self.state.lock().unwrap();
            state.active().is_some_and(|tab| {
                let pane = tab.active();
                pane.entries.get(index as usize).is_some_and(|entry| {
                    pane.view().marks.contains(&entry.path)
                        || (pane.view().marks.count() == 0 && pane.selected() == Some(index as usize))
                })
            })
        };
        if !kept {
            ui.invoke_pick_row(index, false, false);
        }
        self.selected_files()
    }

    /// Moves Slint's pointer, so whatever lies below reports itself.
    fn drag_over(&self, ui: &WorkspaceWindow, position: LogicalPosition, waiting: &mut Option<((i32, i32), Instant)>) {
        let desk = ui.global::<FileDesk>();
        desk.set_drop_kind(0);
        desk.set_drop_y(position.y);
        let _ = ui.window().dispatch_event_with_result(WindowEvent::PointerMoved { position });
        let slot = match desk.get_drop_kind() {
            3 => -1,
            6 => desk.get_drop_slot(),
            _ => {
                *waiting = None;
                return;
            }
        };
        // Resting on a tab opens it, so files can go into one of its folders.
        let tab = (slot, desk.get_drop_index());
        match waiting {
            Some((id, since)) if *id == tab => {
                if since.elapsed() <= OPEN_TAB_AFTER {
                } else if slot < 0 {
                    if ui.get_active_tab() != tab.1 { ui.invoke_activate_tab(tab.1); }
                } else if super::pane_model(ui, slot as usize).tab != tab.1 {
                    ui.global::<crate::TabDesk>().invoke_pane_action(slot, tab.1, 0);
                }
            }
            _ => *waiting = Some((tab, Instant::now())),
        }
    }

    fn drop_spot(&self, ui: &WorkspaceWindow) -> Option<Spot> {
        let desk = ui.global::<FileDesk>();
        let (kind, slot, index) = (desk.get_drop_kind(), desk.get_drop_slot(), desk.get_drop_index());
        let state = self.state.lock().unwrap();
        let archive = |pane: &super::Pane, tab: i32| {
            let here = Here::of(pane, tab).filter(Here::editable)?;
            let folder = here.folder();
            Some(Spot::Archive(here.path, folder))
        };
        let place = |pane: &super::Pane, tab: i32| {
            let location = &pane.view().location;
            if location.archive().is_some() {
                archive(pane, tab)
            } else if location.is_bin() {
                Some(Spot::Bin)
            } else {
                location.path().map(|path| Spot::Folder(path.to_owned()))
            }
        };
        match kind {
            1 | 2 => {
                let tab = state.active()?;
                if slot as usize >= tab.visible() { return None; }
                let pane = tab.panes.get(slot as usize)?;
                let row = pane.entries.get(index as usize).filter(|entry| kind == 1 && entry.row.folder);
                if let Some((entry, here)) = row.and_then(|entry| Some((entry, Here::of(pane, tab.id).filter(Here::editable)?))) {
                    return Some(Spot::Archive(here.path.clone(), here.name(&entry.path)));
                }
                if let Some(entry) = row.filter(|entry| !entry.shell) {
                    return Some(Spot::Folder(entry.path.clone()));
                }
                desk.set_drop_kind(2);
                place(pane, tab.id)
            }
            3 => place(state.tabs.iter().find(|tab| tab.id == index)?.active(), index),
            4 => match &self.places.lock().unwrap().get(index as usize)?.destination {
                Destination::Folder(path) => Some(Spot::Folder(path.clone())),
                Destination::Shell(name) if name == super::recycle_bin::ADDRESS => Some(Spot::Bin),
                _ => None,
            },
            5 => Some(Spot::Shelf),
            _ => None,
        }
    }

    fn drop_files(&self, ui: &WorkspaceWindow, paths: Vec<PathBuf>, spot: Spot, effect: DROPEFFECT, temporary: bool) {
        let (paths, hold) = if temporary {
            match keep(&paths) {
                Ok((hold, kept)) => (kept, Some(hold)),
                Err(error) => {
                    ui.set_action_notice(format!("Could not take these temporary files · {error}").into());
                    return;
                }
            }
        } else {
            (paths, None)
        };
        let destination_identity = match &spot {
            Spot::Cascade(_, identity) => Some(*identity),
            _ => None,
        };
        let (kind, folder) = match spot {
            Spot::Shelf => {
                crate::shelf::add(paths, None);
                ui.global::<FileDesk>().set_shelf_open(true);
                return;
            }
            Spot::Archive(archive, folder) => {
                let here = {
                    let state = self.state.lock().unwrap();
                    let panes = state.tabs.iter().flat_map(|tab| tab.panes.iter().map(|pane| (pane, tab.id)));
                    panes.filter_map(|(pane, tab)| Here::of(pane, tab)).find(|here| here.path == archive && here.summary.lead.is_empty())
                };
                if let Some(here) = here {
                    self.add_into(ui, here, folder, paths, hold);
                }
                return;
            }
            Spot::Bin => (Kind::Recycle, None),
            Spot::Folder(folder) | Spot::Cascade(folder, _) if effect == DROPEFFECT_MOVE => (Kind::Move, Some(folder)),
            Spot::Folder(folder) | Spot::Cascade(folder, _) => (Kind::Copy, Some(folder)),
        };
        let verify = ui.get_verify_copy();
        self.enqueue(ui, Request { verify, hold, destination_identity, ..Request::new(kind, paths, folder) });
    }
}

impl Browser {
    /// Drags stand-ins with the right names. The real files are made when they are dropped in another app.
    fn drag_from(&self, ui: &WorkspaceWindow, origin: Origin) {
        let made = tempfile::Builder::new().prefix(crate::archives::HOLD).tempdir().and_then(|hold| {
            let mut paths = Vec::new();
            for (folder, place) in origin.places() {
                let path = hold.path().join(place);
                if folder {
                    std::fs::create_dir(&path)?;
                } else {
                    std::fs::File::create_new(&path)?;
                }
                paths.push(path);
            }
            Ok((hold, paths))
        });
        let (hold, paths) = match made {
            Ok(made) => made,
            Err(error) => return ui.set_action_notice(format!("Could not drag these files · {error}").into()),
        };
        let (ask, asked) = tokio::sync::oneshot::channel::<()>();
        let (tell, told) = mpsc::channel();
        let supply = Supply { ask: RefCell::new(Some(ask)), told, stand_ins: paths.clone(), last: Cell::new(DROPEFFECT_NONE) };
        let chosen = origin.chosen();
        let (weak, this) = (ui.as_weak(), self.clone());
        let job = origin.clone();
        let _ = slint::spawn_local(async move {
            // The folder goes away with this when nothing was dropped.
            let hold = hold;
            let (Ok(()), Some(ui)) = (asked.await, weak.upgrade()) else { return };
            let request = job.request(Some(hold.path().to_owned()));
            let title = job.title();
            let then = move |files: Vec<PathBuf>| {
                let count = files.len();
                super::archive::keep_copy(hold);
                let _ = tell.send(count > 0);
                if count > 0 { format!("{} dragged out", crate::plural(count, "item")) } else { "Nothing was dragged out".into() }
            };
            this.enqueue(&ui, Request { title: Some(title), then: Some(Box::new(then)), ..request });
        });
        let ui = ui.clone_strong();
        slint::Timer::single_shot(Duration::ZERO, move || start_drag(&ui, paths, Some((Leaving { paths: chosen, origin: Some(origin) }, supply))));
    }
}

/// Starts dragging. The press is still being handled, so it ends before Windows takes the pointer.
pub(super) fn begin(ui: &WorkspaceWindow, paths: Vec<PathBuf>) {
    let ui = ui.clone_strong();
    slint::Timer::single_shot(Duration::ZERO, move || start_drag(&ui, paths, None));
}

fn start_drag(ui: &WorkspaceWindow, paths: Vec<PathBuf>, supply: Option<(Leaving, Supply)>) {
    let _ = ui.window().dispatch_event_with_result(WindowEvent::PointerExited);
    let Some(hwnd) = crate::window_placement::window_handle(ui.window()).map(|hwnd| hwnd as isize) else { return };
    if paths.is_empty() {
        return;
    }
    {
        let mut leaving = LEAVING.lock().unwrap();
        if leaving.is_some() {
            return;
        }
        *leaving = Some(supply.as_ref().map_or_else(|| Leaving { paths: paths.clone(), origin: None }, |(leaving, _)| leaving.clone()));
    }
    let supply = supply.map(|(_, supply)| supply);
    let passing = supply.is_some();
    let weak = ui.as_weak();
    // Windows runs its own loop until the drop. On this thread it would freeze the window below the pointer.
    std::thread::spawn(move || {
        let result = drag(hwnd, &paths, supply);
        LEAVING.lock().unwrap().take();
        // The window never saw the button go up. Tell it, or the next click would be lost.
        unsafe {
            use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_LBUTTONUP};
            PostMessageW(hwnd as _, WM_LBUTTONUP, 0, -1);
        }
        let _ = weak.upgrade_in_event_loop(move |ui| {
            if let Err(error) = result {
                ui.set_action_notice(format!("Could not drag these files · {error}").into());
            } else if !passing && ui.get_browsing() && !ui.get_renaming() && !ui.get_transfer_busy() {
                // Another app may have moved the files away.
                let gone = paths.iter().take(50).any(|path| path.symlink_metadata().is_err());
                if gone {
                    ui.invoke_transfer_done();
                }
            }
        });
    });
}

/// Has the files of an archive unpacked when they are dropped, before the other app reads them.
#[implement(IDropSource)]
struct Supply {
    ask: RefCell<Option<tokio::sync::oneshot::Sender<()>>>,
    told: mpsc::Receiver<bool>,
    stand_ins: Vec<PathBuf>,
    last: Cell<DROPEFFECT>,
}

/// Velocity's own windows unpack straight into the folder below the pointer.
fn over_own_window() -> bool {
    #[cfg(feature = "desktop-acceptance")]
    if rehearse::outside().is_some() {
        return false;
    }
    use windows_sys::Win32::{
        Foundation::POINT,
        System::Threading::GetCurrentProcessId,
        UI::WindowsAndMessaging::{GetCursorPos, GetWindowThreadProcessId, WindowFromPoint},
    };
    unsafe {
        let mut at = POINT { x: 0, y: 0 };
        GetCursorPos(&mut at);
        let mut process = 0;
        GetWindowThreadProcessId(WindowFromPoint(at), &mut process);
        process == GetCurrentProcessId()
    }
}

impl Supply {
    /// Waits for the files. Escape gives up.
    fn ready(&self) -> bool {
        use windows_sys::Win32::UI::{
            Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE},
            WindowsAndMessaging::{DispatchMessageW, PeekMessageW, MSG, PM_REMOVE},
        };
        let Some(ask) = self.ask.take() else { return false };
        for path in &self.stand_ins {
            let gone = if path.is_dir() { std::fs::remove_dir(path) } else { std::fs::remove_file(path) };
            if gone.is_err() {
                return false;
            }
        }
        if ask.send(()).is_err() {
            return false;
        }
        loop {
            match self.told.recv_timeout(Duration::from_millis(15)) {
                Ok(ready) => return ready,
                Err(mpsc::RecvTimeoutError::Disconnected) => return false,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            unsafe {
                if GetAsyncKeyState(i32::from(VK_ESCAPE)) < 0 {
                    return false;
                }
                // Windows sends messages to this thread while it holds the pointer.
                let mut message: MSG = std::mem::zeroed();
                while PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                    DispatchMessageW(&message);
                }
            }
        }
    }
}

impl IDropSource_Impl for Supply_Impl {
    fn QueryContinueDrag(&self, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
        if escape.as_bool() {
            return DRAGDROP_S_CANCEL;
        }
        if keys.contains(MK_LBUTTON) || keys.contains(MK_RBUTTON) {
            return S_OK;
        }
        if over_own_window() {
            return DRAGDROP_S_DROP;
        }
        if self.last.get() == DROPEFFECT_NONE || !self.ready() {
            return DRAGDROP_S_CANCEL;
        }
        DRAGDROP_S_DROP
    }

    fn GiveFeedback(&self, effect: DROPEFFECT) -> HRESULT {
        self.last.set(effect);
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

fn drag(hwnd: isize, paths: &[PathBuf], supply: Option<Supply>) -> windows_core::Result<()> {
    use windows_sys::Win32::{
        System::Threading::{AttachThreadInput, GetCurrentThreadId},
        UI::{
            Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON},
            WindowsAndMessaging::{GetSystemMetrics, GetWindowThreadProcessId, IsGUIThread, SM_SWAPBUTTON},
        },
    };
    unsafe { OleInitialize(None) }?;
    struct Ole;
    impl Drop for Ole {
        fn drop(&mut self) {
            unsafe { OleUninitialize() };
        }
    }
    let _ole = Ole;
    let data = data_object(paths)?;
    #[cfg(feature = "desktop-acceptance")]
    if let Some(folder) = rehearse::outside() {
        return rehearse::drop_in_explorer(&folder, &data, supply.unwrap());
    }
    unsafe {
        IsGUIThread(1);
        let (own, window) = (GetCurrentThreadId(), GetWindowThreadProcessId(hwnd as _, std::ptr::null_mut()));
        // The pointer belongs to the window's thread. Sharing input lets this one follow the button.
        AttachThreadInput(own, window, 1);
        let button = if GetSystemMetrics(SM_SWAPBUTTON) == 0 { VK_LBUTTON } else { VK_RBUTTON };
        let result = if GetAsyncKeyState(i32::from(button)) < 0 {
            match supply {
                Some(supply) => {
                    let source: IDropSource = supply.into();
                    SHDoDragDrop(None, &data, &source, DROPEFFECT_COPY).map(drop)
                }
                None => SHDoDragDrop(None, &data, None, DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK).map(drop),
            }
        } else {
            Ok(())
        };
        AttachThreadInput(own, window, 0);
        result
    }
}

/// The same data object that File Explorer offers, so every app understands it.
pub(crate) fn data_object(paths: &[PathBuf]) -> windows_core::Result<IDataObject> {
    unsafe { shell_items(paths)?.BindToHandler(None, &BHID_DataObject) }
}

pub(crate) fn shell_items(paths: &[PathBuf]) -> windows_core::Result<windows::Win32::UI::Shell::IShellItemArray> {
    struct Items(Vec<*const ITEMIDLIST>);
    impl Drop for Items {
        fn drop(&mut self) {
            for &item in &self.0 {
                unsafe { windows::Win32::System::Com::CoTaskMemFree(Some(item.cast())) };
            }
        }
    }
    let mut items = Items(Vec::with_capacity(paths.len()));
    for path in paths {
        let name: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .map(|unit| if unit == u16::from(b'/') { u16::from(b'\\') } else { unit })
            .chain(Some(0))
            .collect();
        let mut item = std::ptr::null_mut();
        unsafe { SHParseDisplayName(windows_core::PCWSTR(name.as_ptr()), None, &mut item, 0, None) }?;
        items.0.push(item);
    }
    unsafe { SHCreateShellItemArrayFromIDLists(&items.0) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drops_follow_file_explorer_rules() {
        let none = MODIFIERKEYS_FLAGS(0);
        let all = DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK;
        let files = vec![PathBuf::from(r"C:\Work\a.txt")];
        let folder = |path: &str| Spot::Folder(path.into());
        assert_eq!(choose(none, all, &files, &folder(r"C:\Other"), false), DROPEFFECT_MOVE);
        assert_eq!(choose(none, all, &files, &folder(r"D:\Other"), false), DROPEFFECT_COPY);
        assert_eq!(choose(MK_CONTROL, all, &files, &folder(r"C:\Other"), false), DROPEFFECT_COPY);
        assert_eq!(choose(MK_SHIFT, all, &files, &folder(r"D:\Other"), false), DROPEFFECT_MOVE);
        assert_eq!(choose(none, DROPEFFECT_COPY, &files, &folder(r"C:\Other"), false), DROPEFFECT_COPY);
        // Nothing happens in the folder that already holds the file, or inside the dragged folder.
        assert_eq!(choose(none, all, &files, &folder(r"c:\work"), false), DROPEFFECT_NONE);
        assert_eq!(choose(MK_CONTROL, all, &files, &folder(r"C:\Work"), false), DROPEFFECT_COPY);
        let tree = vec![PathBuf::from(r"C:\Work")];
        assert_eq!(choose(none, all, &tree, &folder(r"C:\work\inner"), false), DROPEFFECT_NONE);
        assert_eq!(choose(none, all, &tree, &folder(r"C:\Workshop"), false), DROPEFFECT_MOVE);
        // Files from an archive tool are always copied.
        assert_eq!(choose(MK_SHIFT, all, &files, &folder(r"C:\Other"), true), DROPEFFECT_COPY);
        assert_eq!(choose(none, all, &[], &Spot::Bin, false), DROPEFFECT_NONE);
        assert_eq!(choose(none, DROPEFFECT_COPY, &files, &Spot::Bin, false), DROPEFFECT_NONE);
        assert_eq!(choose(MK_CONTROL, DROPEFFECT_MOVE, &files, &folder(r"C:\Other"), false), DROPEFFECT_NONE);
        assert_eq!(choose(none, DROPEFFECT_MOVE, &files, &folder(r"D:\Other"), false), DROPEFFECT_NONE);
    }

    #[test]
    fn windows_offers_the_dragged_files_and_temporary_ones_survive() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("folder")).unwrap();
        let files = [root.path().join("one é.txt"), root.path().join(r"folder\two.txt")];
        files.iter().for_each(|file| std::fs::write(file, "x").unwrap());
        unsafe { OleInitialize(None) }.unwrap();
        let data = data_object(&files).unwrap();
        // Windows may answer with long names where the temporary folder has a short one.
        let full = |paths: &[PathBuf]| paths.iter().map(|path| path.canonicalize().unwrap()).collect::<Vec<_>>();
        assert_eq!(full(&dropped_files(&data)), full(&files));
        drop(data);
        unsafe { OleUninitialize() };
        assert!(temporary(&files));
        let (hold, kept) = keep(&[files[0].clone(), root.path().join("folder")]).unwrap();
        root.close().unwrap();
        assert_eq!(std::fs::read(&kept[0]).unwrap(), b"x");
        assert!(kept[1].join("two.txt").exists());
        drop(hold);
    }
}

/// Drives the drop target of a window directly, without taking over the pointer.
#[cfg(feature = "desktop-acceptance")]
pub(crate) mod rehearse {
    use super::*;

    thread_local! {
        static DATA: RefCell<Option<IDataObject>> = RefCell::default();
        static TAKEN: RefCell<Option<Origin>> = RefCell::default();
    }

    /// The next own files come out of the open archive.
    pub(crate) fn take_from_archive(ui: &WorkspaceWindow) {
        let hwnd = crate::window_placement::window_handle(ui.window()).unwrap() as isize;
        let target = REGISTERED.with_borrow(|known| known[&hwnd].clone());
        let target: &Target = unsafe { windows_core::AsImpl::<Target>::as_impl(&target) };
        TAKEN.set(target.browser.archive_here().map(Origin::Archive).or_else(|| target.browser.phone_here().map(Origin::Phone)));
    }

    fn with(ui: &WorkspaceWindow, x: f32, y: f32, act: impl FnOnce(&IDropTarget, POINTL)) {
        let hwnd = crate::window_placement::window_handle(ui.window()).unwrap() as isize;
        let scale = ui.window().scale_factor();
        let mut at = windows_sys::Win32::Foundation::POINT { x: (x * scale) as i32, y: (y * scale) as i32 };
        unsafe { windows_sys::Win32::Graphics::Gdi::ClientToScreen(hwnd as _, &mut at) };
        let target = REGISTERED.with_borrow(|known| known[&hwnd].clone());
        act(&target, POINTL { x: at.x, y: at.y });
    }

    static OUTSIDE: Mutex<Option<PathBuf>> = Mutex::new(None);

    pub(super) fn outside() -> Option<PathBuf> {
        OUTSIDE.lock().unwrap().clone()
    }

    /// Drags the selected rows into a folder of File Explorer.
    pub(crate) fn drag_outside(ui: &WorkspaceWindow, folder: PathBuf) {
        *OUTSIDE.lock().unwrap() = Some(folder);
        ui.global::<FileDesk>().invoke_drag_out(0, 0);
    }

    /// Explorer's own handler for this folder gets the files, exactly as if they were released over it.
    pub(super) fn drop_in_explorer(folder: &Path, data: &IDataObject, supply: Supply) -> windows_core::Result<()> {
        use windows::Win32::UI::Shell::{BHID_SFUIObject, IShellItem, SHCreateItemFromParsingName};
        use windows_sys::Win32::UI::WindowsAndMessaging::{DispatchMessageW, PeekMessageW, MSG, PM_REMOVE};
        let source: IDropSource = supply.into();
        unsafe {
            let item: IShellItem = SHCreateItemFromParsingName(&windows_core::HSTRING::from(folder), None)?;
            let target: IDropTarget = item.BindToHandler(None, &BHID_SFUIObject)?;
            let (at, mut effect) = (POINTL::default(), DROPEFFECT_COPY);
            target.DragEnter(data, MK_LBUTTON, at, &mut effect)?;
            let _ = source.GiveFeedback(effect);
            if source.QueryContinueDrag(false, MODIFIERKEYS_FLAGS(0)) == DRAGDROP_S_DROP {
                effect = DROPEFFECT_COPY;
                target.Drop(data, MODIFIERKEYS_FLAGS(0), at, &mut effect)?;
            } else {
                target.DragLeave()?;
            }
            let end = Instant::now() + Duration::from_secs(3);
            while Instant::now() < end {
                let mut message: MSG = std::mem::zeroed();
                while PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                    DispatchMessageW(&message);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        OUTSIDE.lock().unwrap().take();
        Ok(())
    }

    pub(crate) fn enter(ui: &WorkspaceWindow, paths: Vec<PathBuf>, own: bool) {
        let data = data_object(&paths).unwrap();
        let origin = TAKEN.take();
        let paths = origin.as_ref().map_or(paths, Origin::chosen);
        *LEAVING.lock().unwrap() = own.then_some(Leaving { paths, origin });
        let mut effect = DROPEFFECT_COPY | DROPEFFECT_MOVE;
        with(ui, 1., 1., |target, at| unsafe { target.DragEnter(&data, MODIFIERKEYS_FLAGS(0), at, &mut effect) }.unwrap());
        LEAVING.lock().unwrap().take();
        DATA.with_borrow_mut(|slot| *slot = Some(data));
    }

    pub(crate) fn over(ui: &WorkspaceWindow, x: f32, y: f32) {
        let mut effect = DROPEFFECT_COPY | DROPEFFECT_MOVE;
        with(ui, x, y, |target, at| unsafe { target.DragOver(MODIFIERKEYS_FLAGS(0), at, &mut effect) }.unwrap());
    }

    pub(crate) fn drop_files(ui: &WorkspaceWindow, _paths: Vec<PathBuf>, x: f32, y: f32) {
        let data = DATA.with_borrow_mut(Option::take).unwrap();
        let mut effect = DROPEFFECT_COPY | DROPEFFECT_MOVE;
        with(ui, x, y, |target, at| unsafe { target.Drop(&data, MODIFIERKEYS_FLAGS(0), at, &mut effect) }.unwrap());
    }

    pub(crate) fn leave(ui: &WorkspaceWindow) {
        with(ui, 1., 1., |target, _| unsafe { target.DragLeave() }.unwrap());
    }

    pub(crate) fn recycle(paths: Vec<PathBuf>) {
        let cancel = std::sync::atomic::AtomicBool::new(false);
        crate::file_jobs::recycle_many(&paths, &crate::file_jobs::TransferControl::new(&cancel), |_, _| {});
    }
}
