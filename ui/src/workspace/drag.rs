//! Windows drag and drop, between panes, tabs and places and with every other app.
use std::{
    cell::RefCell,
    collections::HashMap,
    ffi::OsString,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Component, Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};

use slint::{platform::WindowEvent, ComponentHandle, LogicalPosition};
use windows::Win32::{
    Foundation::{HWND, POINT, POINTL},
    System::{
        Com::{CoCreateInstance, IDataObject, CLSCTX_INPROC_SERVER, DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL},
        Ole::{
            IDropTarget, IDropTarget_Impl, OleInitialize, OleUninitialize, RegisterDragDrop, ReleaseStgMedium,
            RevokeDragDrop, CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE,
            DROPEFFECT_NONE,
        },
        SystemServices::{MK_CONTROL, MK_SHIFT, MODIFIERKEYS_FLAGS},
    },
    UI::Shell::{
        BHID_DataObject, CLSID_DragDropHelper, Common::ITEMIDLIST, DragQueryFileW, IDropTargetHelper,
        SHCreateShellItemArrayFromIDLists, SHDoDragDrop, SHParseDisplayName, HDROP,
    },
};
use windows_core::implement;

use super::{
    queue::{Kind, Request},
    places::Destination,
    Browser,
};
use crate::{FileDesk, WorkspaceWindow};

/// Files that this app is dragging right now. A drop from another app never matches.
static LEAVING: Mutex<Option<Vec<PathBuf>>> = Mutex::new(None);
const OPEN_TAB_AFTER: Duration = Duration::from_millis(650);

thread_local! {
    static REGISTERED: RefCell<HashMap<isize, IDropTarget>> = RefCell::default();
}

#[derive(Clone, Debug, PartialEq)]
enum Spot {
    Folder(PathBuf),
    Bin,
}

#[derive(Default)]
struct Over {
    paths: Vec<PathBuf>,
    own: bool,
    tab: Option<(i32, Instant)>,
    /// The files may disappear right after the drop.
    temporary: bool,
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
    let Spot::Folder(folder) = spot else {
        return if temporary { DROPEFFECT_NONE } else { DROPEFFECT_MOVE };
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
        return DROPEFFECT_COPY;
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
    fn track(&self, keys: MODIFIERKEYS_FLAGS, point: &POINTL, allowed: DROPEFFECT) -> (DROPEFFECT, Option<Spot>) {
        let Some(ui) = self.ui.upgrade() else { return (DROPEFFECT_NONE, None) };
        let mut at = windows_sys::Win32::Foundation::POINT { x: point.x, y: point.y };
        unsafe { windows_sys::Win32::Graphics::Gdi::ScreenToClient(self.hwnd as _, &mut at) };
        let scale = ui.window().scale_factor();
        let position = LogicalPosition::new(at.x as f32 / scale, at.y as f32 / scale);
        let mut over = self.over.borrow_mut();
        let over = &mut *over;
        self.browser.drag_over(&ui, position, &mut over.tab);
        let spot = self.browser.drop_spot(&ui);
        let effect = spot.as_ref().map_or(DROPEFFECT_NONE, |spot| {
            choose(keys, allowed, &over.paths, spot, over.temporary)
        });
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
            let _ = ui.window().dispatch_event_with_result(WindowEvent::PointerExited);
        }
    }

    fn point(point: &POINTL) -> POINT {
        POINT { x: point.x, y: point.y }
    }
}

fn show_hint(ui: &WorkspaceWindow, paths: &[PathBuf], spot: Option<&Spot>, effect: DROPEFFECT) {
    let desk = ui.global::<FileDesk>();
    let what = match paths {
        [path] => path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned(),
        _ => format!("{} items", paths.len()),
    };
    let hint = match (effect, spot) {
        (DROPEFFECT_COPY, Some(Spot::Folder(folder))) => format!("Copy {what} to {}", super::folder_name(folder)),
        (DROPEFFECT_MOVE, Some(Spot::Folder(folder))) => format!("Move {what} to {}", super::folder_name(folder)),
        (DROPEFFECT_MOVE, Some(Spot::Bin)) => format!("Move {what} to the Recycle Bin"),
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
        let paths = own.clone().unwrap_or_else(|| data.map(dropped_files).unwrap_or_default());
        let temporary = own.is_none() && temporary(&paths);
        *self.over.borrow_mut() = Over { own: own.is_some(), temporary, paths, tab: None };
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<FileDesk>().set_dropping(true);
        }
        let allowed = unsafe { *effect };
        let (chosen, _) = self.track(keys, point, allowed);
        unsafe { *effect = chosen };
        if let (Some(helper), Some(data)) = (&self.helper, data) {
            let _ = unsafe { helper.DragEnter(HWND(self.hwnd as _), data, &Self::point(point), chosen) };
        }
        Ok(())
    }

    fn DragOver(&self, keys: MODIFIERKEYS_FLAGS, point: &POINTL, effect: *mut DROPEFFECT) -> windows_core::Result<()> {
        let (chosen, _) = self.track(keys, point, unsafe { *effect });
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
        let (chosen, spot) = self.track(keys, point, unsafe { *effect });
        if let (Some(helper), Some(data)) = (&self.helper, data) {
            let _ = unsafe { helper.Drop(data, &Self::point(point), chosen) };
        }
        let Over { paths, own, temporary, .. } = self.over.take();
        self.end();
        // Another app may delete its files when it hears "moved". The queue has not started yet, so never say it.
        unsafe { *effect = if chosen == DROPEFFECT_MOVE && !own { DROPEFFECT_NONE } else { chosen } };
        if let (Some(ui), Some(spot)) = (self.ui.upgrade(), spot.filter(|_| chosen != DROPEFFECT_NONE)) {
            unsafe { windows_sys::Win32::UI::WindowsAndMessaging::SetForegroundWindow(self.hwnd as _) };
            self.browser.drop_files(&ui, paths, spot, chosen, temporary);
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

/// A window that takes copies of files anywhere in it.
#[implement(IDropTarget)]
struct Whole {
    hwnd: isize,
    helper: Option<IDropTargetHelper>,
    react: Box<dyn Fn(Drag) -> bool>,
}

pub(crate) enum Drag {
    /// Files are above the window. The answer tells whether it can take them.
    Over,
    Left,
    /// The folder keeps files of other apps that would be gone soon.
    Dropped(std::io::Result<(Option<tempfile::TempDir>, Vec<PathBuf>)>),
}

impl IDropTarget_Impl for Whole_Impl {
    fn DragEnter(&self, data: Option<&IDataObject>, _: MODIFIERKEYS_FLAGS, point: &POINTL, effect: *mut DROPEFFECT) -> windows_core::Result<()> {
        let chosen = if (self.react)(Drag::Over) { DROPEFFECT_COPY } else { DROPEFFECT_NONE };
        unsafe { *effect = chosen };
        if let (Some(helper), Some(data)) = (&self.helper, data) {
            let _ = unsafe { helper.DragEnter(HWND(self.hwnd as _), data, &Target_Impl::point(point), chosen) };
        }
        Ok(())
    }

    fn DragOver(&self, _: MODIFIERKEYS_FLAGS, point: &POINTL, effect: *mut DROPEFFECT) -> windows_core::Result<()> {
        let chosen = if (self.react)(Drag::Over) { DROPEFFECT_COPY } else { DROPEFFECT_NONE };
        unsafe { *effect = chosen };
        if let Some(helper) = &self.helper {
            let _ = unsafe { helper.DragOver(&Target_Impl::point(point), chosen) };
        }
        Ok(())
    }

    fn DragLeave(&self) -> windows_core::Result<()> {
        if let Some(helper) = &self.helper {
            let _ = unsafe { helper.DragLeave() };
        }
        (self.react)(Drag::Left);
        Ok(())
    }

    fn Drop(&self, data: Option<&IDataObject>, _: MODIFIERKEYS_FLAGS, point: &POINTL, effect: *mut DROPEFFECT) -> windows_core::Result<()> {
        let chosen = if (self.react)(Drag::Over) { DROPEFFECT_COPY } else { DROPEFFECT_NONE };
        unsafe { *effect = chosen };
        if let (Some(helper), Some(data)) = (&self.helper, data) {
            let _ = unsafe { helper.Drop(data, &Target_Impl::point(point), chosen) };
        }
        (self.react)(Drag::Left);
        let own = LEAVING.lock().unwrap().clone();
        let passing = own.is_none();
        let paths = own.unwrap_or_else(|| data.map(dropped_files).unwrap_or_default());
        if chosen == DROPEFFECT_COPY && !paths.is_empty() {
            unsafe { windows_sys::Win32::UI::WindowsAndMessaging::SetForegroundWindow(self.hwnd as _) };
            let files = if passing && temporary(&paths) { keep(&paths).map(|(hold, paths)| (Some(hold), paths)) } else { Ok((None, paths)) };
            (self.react)(Drag::Dropped(files));
        }
        Ok(())
    }
}

/// Lets a window take files. It may be called again for the same window.
pub(crate) fn accept_files(window: &slint::Window, react: impl Fn(Drag) -> bool + 'static) {
    register(window, |hwnd| Whole { hwnd, helper: drop_helper(), react: Box::new(react) }.into());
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
            begin(&ui, paths);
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
    fn drag_over(&self, ui: &WorkspaceWindow, position: LogicalPosition, waiting: &mut Option<(i32, Instant)>) {
        let desk = ui.global::<FileDesk>();
        desk.set_drop_kind(0);
        desk.set_drop_y(position.y);
        let _ = ui.window().dispatch_event_with_result(WindowEvent::PointerMoved { position });
        if desk.get_drop_kind() != 3 {
            *waiting = None;
            return;
        }
        // Resting on a tab opens it, so files can go into one of its folders.
        let tab = desk.get_drop_index();
        match waiting {
            Some((id, since)) if *id == tab => {
                if since.elapsed() > OPEN_TAB_AFTER && ui.get_active_tab() != tab {
                    ui.invoke_activate_tab(tab);
                }
            }
            _ => *waiting = Some((tab, Instant::now())),
        }
    }

    fn drop_spot(&self, ui: &WorkspaceWindow) -> Option<Spot> {
        let desk = ui.global::<FileDesk>();
        let (kind, slot, index) = (desk.get_drop_kind(), desk.get_drop_slot(), desk.get_drop_index());
        let state = self.state.lock().unwrap();
        let place = |location: &super::Location| {
            if location.is_bin() {
                Some(Spot::Bin)
            } else {
                location.path().map(|path| Spot::Folder(path.to_owned()))
            }
        };
        match kind {
            1 | 2 => {
                let pane = state.active()?.panes.get(slot as usize)?;
                let row = pane.entries.get(index as usize).filter(|entry| kind == 1 && entry.row.folder && !entry.shell);
                if let Some(entry) = row {
                    return Some(Spot::Folder(entry.path.clone()));
                }
                desk.set_drop_kind(2);
                place(&pane.view().location)
            }
            3 => place(&state.tabs.iter().find(|tab| tab.id == index)?.active().view().location),
            4 => match &self.places.lock().unwrap().get(index as usize)?.destination {
                Destination::Folder(path) => Some(Spot::Folder(path.clone())),
                Destination::Shell(name) if name == super::recycle_bin::ADDRESS => Some(Spot::Bin),
                _ => None,
            },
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
        let (kind, folder) = match spot {
            Spot::Bin => (Kind::Recycle, None),
            Spot::Folder(folder) if effect == DROPEFFECT_MOVE => (Kind::Move, Some(folder)),
            Spot::Folder(folder) => (Kind::Copy, Some(folder)),
        };
        let verify = ui.get_verify_copy();
        self.enqueue(ui, Request { verify, hold, ..Request::new(kind, paths, folder) });
    }
}

/// Starts dragging. The press is still being handled, so it ends before Windows takes the pointer.
pub(super) fn begin(ui: &WorkspaceWindow, paths: Vec<PathBuf>) {
    let ui = ui.clone_strong();
    slint::Timer::single_shot(Duration::ZERO, move || start_drag(&ui, paths));
}

fn start_drag(ui: &WorkspaceWindow, paths: Vec<PathBuf>) {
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
        *leaving = Some(paths.clone());
    }
    let weak = ui.as_weak();
    // Windows runs its own loop until the drop. On this thread it would freeze the window below the pointer.
    std::thread::spawn(move || {
        let result = drag(hwnd, &paths);
        LEAVING.lock().unwrap().take();
        // The window never saw the button go up. Tell it, or the next click would be lost.
        unsafe {
            use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_LBUTTONUP};
            PostMessageW(hwnd as _, WM_LBUTTONUP, 0, -1);
        }
        let _ = weak.upgrade_in_event_loop(move |ui| {
            if let Err(error) = result {
                ui.set_action_notice(format!("Could not drag these files · {error}").into());
            } else if ui.get_browsing() && !ui.get_renaming() && !ui.get_transfer_busy() {
                // Another app may have moved the files away.
                let gone = paths.iter().take(50).any(|path| path.symlink_metadata().is_err());
                if gone {
                    ui.invoke_transfer_done();
                }
            }
        });
    });
}

fn drag(hwnd: isize, paths: &[PathBuf]) -> windows_core::Result<()> {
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
    unsafe {
        IsGUIThread(1);
        let (own, window) = (GetCurrentThreadId(), GetWindowThreadProcessId(hwnd as _, std::ptr::null_mut()));
        // The pointer belongs to the window's thread. Sharing input lets this one follow the button.
        AttachThreadInput(own, window, 1);
        let button = if GetSystemMetrics(SM_SWAPBUTTON) == 0 { VK_LBUTTON } else { VK_RBUTTON };
        let result = if GetAsyncKeyState(i32::from(button)) < 0 {
            SHDoDragDrop(None, &data, None, DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK).map(drop)
        } else {
            Ok(())
        };
        AttachThreadInput(own, window, 0);
        result
    }
}

/// The same data object that File Explorer offers, so every app understands it.
fn data_object(paths: &[PathBuf]) -> windows_core::Result<IDataObject> {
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
    unsafe { SHCreateShellItemArrayFromIDLists(&items.0)?.BindToHandler(None, &BHID_DataObject) }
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

    thread_local! { static DATA: RefCell<Option<IDataObject>> = RefCell::default(); }

    fn with(ui: &WorkspaceWindow, x: f32, y: f32, act: impl FnOnce(&IDropTarget, POINTL)) {
        let hwnd = crate::window_placement::window_handle(ui.window()).unwrap() as isize;
        let scale = ui.window().scale_factor();
        let mut at = windows_sys::Win32::Foundation::POINT { x: (x * scale) as i32, y: (y * scale) as i32 };
        unsafe { windows_sys::Win32::Graphics::Gdi::ClientToScreen(hwnd as _, &mut at) };
        let target = REGISTERED.with_borrow(|known| known[&hwnd].clone());
        act(&target, POINTL { x: at.x, y: at.y });
    }

    pub(crate) fn enter(ui: &WorkspaceWindow, paths: Vec<PathBuf>, own: bool) {
        let data = data_object(&paths).unwrap();
        *LEAVING.lock().unwrap() = own.then_some(paths);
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

    /// Files of another app fall into the middle of any window that takes them.
    pub(crate) fn drop_on(window: &slint::Window, paths: &[PathBuf], look: impl FnOnce()) {
        let data = data_object(paths).unwrap();
        let hwnd = crate::window_placement::window_handle(window).unwrap() as isize;
        let target = REGISTERED.with_borrow(|known| known[&hwnd].clone());
        let (at, keys) = (POINTL { x: 0, y: 0 }, MODIFIERKEYS_FLAGS(0));
        let mut effect = DROPEFFECT_COPY | DROPEFFECT_MOVE;
        unsafe { target.DragEnter(&data, keys, at, &mut effect) }.unwrap();
        assert!(effect == DROPEFFECT_COPY);
        look();
        unsafe { target.Drop(&data, keys, at, &mut effect) }.unwrap();
    }

    pub(crate) fn recycle(paths: Vec<PathBuf>) {
        let cancel = std::sync::atomic::AtomicBool::new(false);
        crate::file_jobs::recycle_many(&paths, &crate::file_jobs::TransferControl::new(&cancel), |_, _| {});
    }
}
