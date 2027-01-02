//! File and folder selection for prompts owned by Velocity.
use std::{
    cell::{Cell, RefCell},
    fs, io,
    path::{Path, PathBuf},
    rc::Rc,
};

use slint::{ComponentHandle, ModelRc, VecModel};
use windows_sys::Win32::{
    Foundation::HWND,
    Storage::FileSystem::GetLogicalDrives,
    UI::Input::KeyboardAndMouse::{EnableWindow, IsWindowEnabled},
    UI::WindowsAndMessaging::SetForegroundWindow,
};

slint::slint! {
    import { Button, LineEdit, ListView } from "std-widgets.slint";

    export struct PickerRow { label: string, folder: bool }

    export component PickerWindow inherits Window {
        in property <string> prompt;
        title: prompt;
        preferred-width: 690px;
        preferred-height: 510px;
        min-width: 450px;
        min-height: 330px;
        in-out property <string> address;
        in-out property <string> filter;
        in property <[PickerRow]> rows;
        in-out property <int> selected: -1;
        in property <string> message;
        in property <bool> folders-only;
        in property <bool> can-confirm;
        in property <bool> loading;
        callback place(int);
        callback go(string);
        callback filtered(string);
        callback pick(int);
        callback open(int);
        callback confirm();
        callback cancel();

        FocusScope { width: parent.width; height: parent.height;
            key-pressed(event) => {
                if event.text == Key.Escape { root.cancel(); return accept; }
                return reject;
            }
            VerticalLayout {
                padding: 16px; spacing: 9px;
                HorizontalLayout {
                    spacing: 6px;
                    Button { text: "Up"; clicked => { root.place(0); } }
                    Button { text: "This PC"; clicked => { root.place(1); } }
                    Button { text: "Home"; clicked => { root.place(2); } }
                    Button { text: "Downloads"; clicked => { root.place(3); } }
                }
                HorizontalLayout {
                    spacing: 6px;
                    address-field := LineEdit {
                        text <=> root.address; horizontal-stretch: 1;
                        placeholder-text: "Enter a file or folder path"; accessible-label: "File or folder path";
                        init => { self.focus(); }
                        accepted => { root.go(self.text); }
                    }
                    Button { text: "Go"; clicked => { root.go(address-field.text); } }
                }
                LineEdit {
                    text <=> root.filter; placeholder-text: "Filter this folder"; accessible-label: "Filter this folder";
                    edited(text) => { root.filtered(text); }
                }
                ListView {
                    vertical-stretch: 1;
                    for row[index] in root.rows: Button {
                        height: 32px;
                        text: (row.folder ? "Folder   " : "File   ") + row.label;
                        primary: root.selected == index;
                        clicked => {
                            if root.selected == index { root.open(index); }
                            else { root.pick(index); }
                        }
                    }
                }
                Text { text: root.message; wrap: word-wrap; }
                HorizontalLayout {
                    spacing: 8px; alignment: end;
                    Button { text: "Cancel"; clicked => { root.cancel(); } }
                    Button {
                        primary: true;
                        text: root.folders-only ? "Choose folder" : "Open";
                        enabled: !root.loading && root.can-confirm;
                        clicked => { root.confirm(); }
                    }
                }
            }
        }
    }
}

#[derive(Clone)]
struct Entry {
    path: PathBuf,
    label: String,
    folder: bool,
}

fn entries(folder: Option<&Path>, folders_only: bool) -> io::Result<Vec<Entry>> {
    let Some(folder) = folder else {
        let drives = unsafe { GetLogicalDrives() };
        return Ok((0..26u8)
            .filter(|index| drives & (1 << index) != 0)
            .map(|index| {
                let label = format!("{}:\\", char::from(b'A' + index));
                Entry {
                    path: PathBuf::from(&label),
                    label,
                    folder: true,
                }
            })
            .collect());
    };
    let mut rows: Vec<_> = fs::read_dir(folder)?
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let kind = entry.file_type().ok()?;
            let folder = kind.is_dir() || kind.is_symlink() && entry.path().is_dir();
            if folders_only && !folder {
                return None;
            }
            Some(Entry {
                path: entry.path(),
                label: entry.file_name().to_string_lossy().into_owned(),
                folder,
            })
        })
        .collect();
    rows.sort_by_cached_key(|entry| (!entry.folder, entry.label.to_lowercase()));
    Ok(rows)
}

type Answer = Box<dyn FnOnce(Result<Option<PathBuf>, String>)>;

struct Picker {
    id: u64,
    ui: PickerWindow,
    owner: Option<HWND>,
    answer: RefCell<Option<Answer>>,
    folder: RefCell<Option<PathBuf>>,
    all: RefCell<Vec<Entry>>,
    shown: RefCell<Vec<Entry>>,
    generation: Cell<u64>,
    folders_only: bool,
}

thread_local! {
    static ACTIVE: RefCell<Option<Rc<Picker>>> = const { RefCell::new(None) };
    static LAST_FOLDER: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    static NEXT: Cell<u64> = const { Cell::new(0) };
}

impl Picker {
    fn finish(&self, result: Result<Option<PathBuf>, String>) {
        let Some(answer) = self.answer.borrow_mut().take() else {
            return;
        };
        if result.as_ref().is_ok_and(Option::is_some) {
            LAST_FOLDER.set(self.folder.borrow().clone());
        }
        let _ = self.ui.hide();
        if let Some(owner) = self.owner {
            unsafe {
                EnableWindow(owner, 1);
                SetForegroundWindow(owner);
            }
        }
        ACTIVE.set(None);
        answer(result);
    }

    fn paint(&self) {
        let query = self.ui.get_filter().trim().to_lowercase();
        let rows: Vec<_> = self
            .all
            .borrow()
            .iter()
            .filter(|entry| query.is_empty() || entry.label.to_lowercase().contains(&query))
            .cloned()
            .collect();
        let display = rows
            .iter()
            .map(|entry| PickerRow {
                label: entry.label.as_str().into(),
                folder: entry.folder,
            })
            .collect::<Vec<_>>();
        self.ui.set_message(if rows.is_empty() {
            "No matching items.".into()
        } else {
            "".into()
        });
        self.shown.replace(rows);
        self.ui.set_selected(-1);
        self.ui
            .set_can_confirm(self.folders_only && self.folder.borrow().is_some());
        self.ui.set_rows(ModelRc::new(VecModel::from(display)));
    }

    fn load(&self, requested: Option<PathBuf>, permit_file: bool, confirm: bool) {
        let generation = self.generation.get().wrapping_add(1);
        self.generation.set(generation);
        self.ui.set_loading(true);
        self.ui.set_message("Reading location…".into());
        let weak = self.ui.as_weak();
        let id = self.id;
        let folders_only = self.folders_only;
        let task = std::thread::Builder::new().spawn(move || {
            let result: io::Result<Loaded> = (|| {
                if let Some(path) = requested.as_ref() {
                    let data = fs::metadata(path)?;
                    if (permit_file && !folders_only && data.is_file())
                        || (confirm && folders_only && data.is_dir())
                    {
                        return Ok(Loaded::Choice(path.clone()));
                    }
                    if !data.is_dir() {
                        return Err(io::Error::other("Choose an existing folder"));
                    }
                }
                Ok(Loaded::Listing(
                    entries(requested.as_deref(), folders_only)?,
                    requested,
                ))
            })();
            let _ = weak.upgrade_in_event_loop(move |ui| {
                let picker = ACTIVE.with_borrow(|active| active.as_ref().cloned());
                let Some(picker) = picker
                    .filter(|picker| picker.id == id && picker.generation.get() == generation)
                else {
                    return;
                };
                ui.set_loading(false);
                match result {
                    Ok(Loaded::Choice(path)) => picker.finish(Ok(Some(path))),
                    Ok(Loaded::Listing(rows, folder)) => {
                        ui.set_address(
                            folder
                                .as_ref()
                                .map(|path| path.to_string_lossy().into_owned())
                                .unwrap_or_default()
                                .into(),
                        );
                        ui.set_filter("".into());
                        picker.folder.replace(folder);
                        picker.all.replace(rows);
                        picker.paint();
                    }
                    Err(error) => {
                        ui.set_message(format!("Could not open this location. {error}").into())
                    }
                }
            });
        });
        if let Err(error) = task {
            self.ui.set_loading(false);
            self.ui
                .set_message(format!("Could not read this location. {error}").into());
        }
    }

    fn entry(&self, index: i32) -> Option<Entry> {
        self.shown
            .borrow()
            .get(usize::try_from(index).ok()?)
            .cloned()
    }
}

enum Loaded {
    Choice(PathBuf),
    Listing(Vec<Entry>, Option<PathBuf>),
}

pub(crate) fn open(window: &slint::Window, title: &str, folders_only: bool, answer: Answer) {
    if let Some(active) = ACTIVE.with_borrow(|active| active.as_ref().cloned()) {
        crate::window_placement::raise(active.ui.window());
        answer(Ok(None));
        return;
    }
    let ui = match PickerWindow::new() {
        Ok(ui) => ui,
        Err(error) => {
            answer(Err(error.to_string()));
            return;
        }
    };
    ui.set_prompt(title.into());
    ui.set_folders_only(folders_only);
    let owner = crate::window_placement::window_handle(window)
        .filter(|handle| unsafe { IsWindowEnabled(*handle) } != 0);
    let picker = Rc::new(Picker {
        id: NEXT.get().wrapping_add(1),
        ui,
        owner,
        answer: RefCell::new(Some(answer)),
        folder: RefCell::new(None),
        all: RefCell::new(vec![]),
        shown: RefCell::new(vec![]),
        generation: Cell::new(0),
        folders_only,
    });
    NEXT.set(picker.id);
    macro_rules! on {
        ($callback:ident, |$this:ident $(, $arg:ident)*| $body:expr) => {{
            let weak = Rc::downgrade(&picker);
            picker.ui.$callback(move |$($arg),*| {
                if let Some($this) = weak.upgrade() { $body }
            });
        }};
    }
    on!(on_place, |picker, place| {
        let path = match place {
            0 => picker
                .folder
                .borrow()
                .as_ref()
                .and_then(|path| path.parent().map(Path::to_owned)),
            2 => std::env::var_os("USERPROFILE").map(PathBuf::from),
            3 => crate::workspace::downloads_address(),
            _ => None,
        };
        picker.load(path, false, false);
    });
    on!(on_go, |picker, address| {
        let address = address.trim().trim_matches('"');
        let path = PathBuf::from(address);
        if !path.is_absolute() {
            picker.ui.set_message(
                "Enter a full path, such as C:\\Users, or choose a location above.".into(),
            );
        } else {
            picker.load(Some(path), true, false);
        }
    });
    on!(on_filtered, |picker, _text| {
        if !picker.ui.get_loading() {
            picker.paint();
        }
    });
    on!(on_pick, |picker, index| {
        picker.ui.set_selected(index);
        picker.ui.set_can_confirm(
            picker.entry(index).is_some()
                || picker.folders_only && picker.folder.borrow().is_some(),
        );
    });
    on!(on_open, |picker, index| {
        if !picker.ui.get_loading() {
            if let Some(entry) = picker.entry(index) {
                picker.load(Some(entry.path), true, false);
            }
        }
    });
    on!(on_confirm, |picker| {
        let entry = picker.entry(picker.ui.get_selected());
        let path = if picker.folders_only {
            entry
                .map(|entry| entry.path)
                .or_else(|| picker.folder.borrow().clone())
        } else if let Some(entry) = entry {
            Some(entry.path)
        } else {
            None
        };
        if let Some(path) = path {
            picker.load(Some(path), true, picker.folders_only);
        }
    });
    on!(on_cancel, |picker| picker.finish(Ok(None)));
    let weak = Rc::downgrade(&picker);
    picker.ui.window().on_close_requested(move || {
        if let Some(picker) = weak.upgrade() {
            picker.finish(Ok(None));
        }
        slint::CloseRequestResponse::HideWindow
    });
    ACTIVE.set(Some(picker.clone()));
    if let Err(error) = picker.ui.show() {
        picker.finish(Err(error.to_string()));
        return;
    }
    if let Some(owner) = owner {
        unsafe { EnableWindow(owner, 0) };
        crate::window_placement::position(picker.ui.window(), owner as usize, Default::default());
    }
    crate::window_placement::raise(picker.ui.window());
    let start = LAST_FOLDER
        .with_borrow(Clone::clone)
        .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from));
    picker.load(start, false, false);
}

#[cfg(feature = "desktop-acceptance")]
pub(crate) fn fixture_go(path: &Path) {
    if let Some(picker) = ACTIVE.with_borrow(Clone::clone) {
        picker
            .ui
            .invoke_go(path.to_string_lossy().into_owned().into());
    }
}

#[cfg(feature = "desktop-acceptance")]
pub(crate) fn fixture_choose_folder(path: &Path) -> bool {
    let Some(picker) = ACTIVE.with_borrow(Clone::clone) else {
        return false;
    };
    if picker.ui.get_loading() || picker.folder.borrow().as_deref() != Some(path) {
        return false;
    }
    picker.ui.invoke_confirm();
    true
}

#[cfg(feature = "desktop-acceptance")]
pub(crate) fn fixture_cancel() {
    if let Some(picker) = ACTIVE.with_borrow(Clone::clone) {
        picker.ui.invoke_cancel();
    }
}

#[test]
fn folder_picker_lists_directories_and_file_picker_lists_both() {
    let directory = tempfile::tempdir().unwrap();
    fs::create_dir(directory.path().join("Subfolder")).unwrap();
    fs::write(directory.path().join("Résumé.txt"), b"example").unwrap();
    let folders = entries(Some(directory.path()), true).unwrap();
    assert_eq!(folders.len(), 1);
    assert_eq!(folders[0].label, "Subfolder");
    let files = entries(Some(directory.path()), false).unwrap();
    assert_eq!(files.len(), 2);
    assert!(files[0].folder);
    assert_eq!(files[1].label, "Résumé.txt");
}
