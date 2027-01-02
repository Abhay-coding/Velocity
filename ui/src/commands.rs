use std::{
    cell::RefCell,
    collections::{BTreeMap, HashSet},
    io,
    path::{Path, PathBuf},
    rc::Rc,
};

use serde::{Deserialize, Serialize};
use slint::{platform::Key, ComponentHandle, ModelRc, SharedString, VecModel};

use crate::workspace::hidden;
use crate::{CommandItem, CommandState};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Ord, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Action {
    Terminal,
    PowerShell,
    Notepad,
    FindTab,
    VisitedFolders,
    SwitchPane,
    Preview,
    Mark,
    CopyPath,
    CopyPickerPaths,
    CopyName,
    OpenContaining,
    OpenWorkspace,
    Split,
    NewTab,
    CloseTab,
    SearchTab,
    ReopenTab,
    DuplicateTab,
    DetachTab,
    NewWindow,
    ClosePane,
    PinHome,
    MoveTabLeft,
    MoveTabRight,
    Reveal,
    FolderSize,
    FindCopies,
    HiddenItems,
    Tags,
    Favorite,
    AddToShelf,
    Shelf,
    Bookmarks,
    RecycleShot,
    SendToDevice,
    PairedDevices,
    TemporarySearch,
    Downloads,
    Discovery,
    Shortcuts,
    Cut,
    Copy,
    Paste,
    Rename,
    Delete,
    NewFolder,
    Undo,
    UndoHistory,
    Redo,
    SelectAll,
    Refresh,
    Back,
    Forward,
    Up,
    Address,
    Filter,
    SearchBox,
    Places,
    Toolbar,
    ExplorerMenu,
    Settings,
    CleanUp,
    Tour,
    Properties,
    OpenWith,
    NewTextFile,
    RunAsAdmin,
    CreateShortcut,
    InvertSelection,
    WindowsMenu,
    Eject,
}

impl Action {
    pub(crate) const ALL: [Self; 72] = [
        Self::FindTab,
        Self::VisitedFolders,
        Self::SwitchPane,
        Self::Preview,
        Self::Mark,
        Self::CopyPath,
        Self::CopyPickerPaths,
        Self::CopyName,
        Self::OpenContaining,
        Self::OpenWorkspace,
        Self::Split,
        Self::NewTab,
        Self::CloseTab,
        Self::SearchTab,
        Self::ReopenTab,
        Self::DuplicateTab,
        Self::DetachTab,
        Self::NewWindow,
        Self::ClosePane,
        Self::PinHome,
        Self::MoveTabLeft,
        Self::MoveTabRight,
        Self::Reveal,
        Self::FolderSize,
        Self::FindCopies,
        Self::HiddenItems,
        Self::Tags,
        Self::Favorite,
        Self::AddToShelf,
        Self::Shelf,
        Self::Bookmarks,
        Self::RecycleShot,
        Self::SendToDevice,
        Self::PairedDevices,
        Self::TemporarySearch,
        Self::Downloads,
        Self::Discovery,
        Self::Terminal,
        Self::PowerShell,
        Self::Notepad,
        Self::Shortcuts,
        Self::Cut,
        Self::Copy,
        Self::Paste,
        Self::Rename,
        Self::Delete,
        Self::NewFolder,
        Self::Undo,
        Self::UndoHistory,
        Self::Redo,
        Self::SelectAll,
        Self::Refresh,
        Self::Back,
        Self::Forward,
        Self::Up,
        Self::Address,
        Self::Filter,
        Self::SearchBox,
        Self::Places,
        Self::Toolbar,
        Self::ExplorerMenu,
        Self::Settings,
        Self::CleanUp,
        Self::Tour,
        Self::Properties,
        Self::OpenWith,
        Self::NewTextFile,
        Self::RunAsAdmin,
        Self::CreateShortcut,
        Self::InvertSelection,
        Self::WindowsMenu,
        Self::Eject,
    ];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Terminal => "Open Windows Terminal here",
            Self::PowerShell => "Open PowerShell here",
            Self::Notepad => "Open selected file in Notepad",
            Self::FindTab => "Find tab",
            Self::VisitedFolders => "Visited folders",
            Self::SwitchPane => "Switch pane",
            Self::Preview => "Toggle preview",
            Self::Mark => "Toggle selection",
            Self::CopyPath => "Copy path",
            Self::CopyPickerPaths => "Copy for upload or Open dialog",
            Self::CopyName => "Copy filename",
            Self::OpenContaining => "Open containing folder",
            Self::OpenWorkspace => "Open workspace",
            Self::Split => "Toggle split panes",
            Self::NewTab => "New tab",
            Self::CloseTab => "Close tab",
            Self::SearchTab => "New search tab",
            Self::ReopenTab => "Reopen closed tab",
            Self::DuplicateTab => "Duplicate tab",
            Self::DetachTab => "Detach tab",
            Self::NewWindow => "New window here",
            Self::ClosePane => "Close pane",
            Self::PinHome => "Pin to Overview",
            Self::MoveTabLeft => "Move tab left",
            Self::MoveTabRight => "Move tab right",
            Self::Reveal => "Show in other pane",
            Self::FolderSize => "Calculate folder size",
            Self::FindCopies => "Find identical files",
            Self::HiddenItems => "Show or hide hidden items",
            Self::Tags => "Edit tags",
            Self::Favorite => "Add or remove favorite",
            Self::AddToShelf => "Add to Shelf",
            Self::Shelf => "Open Shelf",
            Self::Bookmarks => "Web bookmarks",
            Self::RecycleShot => "Recycle Shot",
            Self::SendToDevice => "Send to paired device",
            Self::PairedDevices => "Browse paired devices",
            Self::TemporarySearch => "Open temporary folder search",
            Self::Downloads => "Downloads reminders",
            Self::Discovery => "Find in files",
            Self::Shortcuts => "Keyboard shortcuts",
            Self::Cut => "Cut",
            Self::Copy => "Copy",
            Self::Paste => "Paste",
            Self::Rename => "Rename",
            Self::Delete => "Delete",
            Self::NewFolder => "New folder",
            Self::Undo => "Undo",
            Self::UndoHistory => "Undo history",
            Self::Redo => "Redo",
            Self::SelectAll => "Select all",
            Self::Refresh => "Refresh",
            Self::Back => "Back",
            Self::Forward => "Forward",
            Self::Up => "Up one folder",
            Self::Address => "Edit folder address",
            Self::Filter => "Filter this folder",
            Self::SearchBox => "Search files",
            Self::Places => "Show or hide place names",
            Self::Toolbar => "Customize toolbar",
            Self::ExplorerMenu => "File Explorer menu",
            Self::Settings => "Settings",
            Self::CleanUp => "Free Up Space",
            Self::Tour => "Show the tour",
            Self::Properties => "Properties",
            Self::OpenWith => "Open with another app",
            Self::NewTextFile => "New text file",
            Self::RunAsAdmin => "Run as administrator",
            Self::CreateShortcut => "Create shortcut",
            Self::InvertSelection => "Invert selection",
            Self::WindowsMenu => "Full Windows menu",
            Self::Eject => "Eject USB drive",
        }
    }

    /// The name in saved settings.
    pub(crate) fn id(self) -> String {
        toml::Value::try_from(self).ok().and_then(|value| value.as_str().map(str::to_owned)).unwrap_or_default()
    }

    /// A shorter name for the toolbar.
    pub(crate) fn caption(self) -> &'static str {
        match self {
            Self::Tour => "Tour",
            Self::Terminal => "Terminal",
            Self::PowerShell => "PowerShell",
            Self::Notepad => "Notepad",
            Self::Preview => "Preview",
            Self::Mark => "Mark",
            Self::OpenContaining => "Show folder",
            Self::Split => "Split",
            Self::SearchTab => "Search tab",
            Self::Reveal => "Reveal",
            Self::FolderSize => "Folder size",
            Self::FindCopies => "Identical files",
            Self::HiddenItems => "Hidden items",
            Self::Tags => "Tags",
            Self::Favorite => "Favorite",
            Self::Shelf => "Shelf",
            Self::Downloads => "Downloads",
            Self::Shortcuts => "Shortcuts",
            Self::Up => "Up",
            Self::Address => "Address",
            Self::Filter => "Filter",
            Self::SearchBox => "Search",
            Self::Places => "Places",
            Self::Toolbar => "Toolbar",
            Self::OpenWith => "Open with",
            Self::RunAsAdmin => "Run as admin",
            Self::CreateShortcut => "Shortcut",
            Self::InvertSelection => "Invert",
            Self::WindowsMenu => "Windows menu",
            Self::Eject => "Eject",
            _ => self.name(),
        }
    }

    pub(crate) fn icon(self) -> &'static str {
        match self {
            Self::Cut => "cut",
            Self::Copy | Self::DuplicateTab | Self::FindCopies => "copy",
            Self::Paste => "paste",
            Self::Rename | Self::Address => "rename",
            Self::Delete | Self::RecycleShot => "delete",
            Self::NewFolder => "new-folder",
            Self::Undo | Self::UndoHistory | Self::ReopenTab => "undo",
            Self::Redo => "redo",
            Self::SelectAll | Self::Mark => "select",
            Self::Refresh => "refresh",
            Self::Back | Self::MoveTabLeft => "back",
            Self::Forward | Self::MoveTabRight => "forward",
            Self::Up => "up",
            Self::Filter => "filter",
            Self::Places => "places",
            Self::Toolbar | Self::ExplorerMenu | Self::Settings => "options",
            Self::CleanUp => "clean",
            Self::Tour => "tour",
            Self::Terminal | Self::PowerShell => "terminal",
            Self::Notepad | Self::CopyName | Self::NewTextFile => "text",
            Self::FindTab | Self::SearchTab | Self::SearchBox | Self::Discovery | Self::TemporarySearch => "search",
            Self::VisitedFolders | Self::OpenWorkspace | Self::OpenWith => "open",
            Self::SwitchPane => "convert",
            Self::Preview => "preview",
            Self::HiddenItems => "eye",
            Self::CopyPath | Self::CopyPickerPaths | Self::Bookmarks => "link",
            Self::SendToDevice | Self::PairedDevices => "phone",
            Self::OpenContaining | Self::DetachTab | Self::NewWindow | Self::Reveal => "reveal",
            Self::Split => "split",
            Self::NewTab => "plus",
            Self::CloseTab | Self::ClosePane => "close",
            Self::FolderSize | Self::Properties => "properties",
            Self::Tags => "tag",
            Self::Favorite | Self::PinHome => "favorite",
            Self::AddToShelf | Self::Shelf | Self::Downloads => "shelf",
            Self::Shortcuts => "keyboard",
            Self::RunAsAdmin => "shield",
            Self::CreateShortcut => "shortcut",
            Self::InvertSelection => "invert",
            Self::WindowsMenu => "more",
            Self::Eject => "eject",
        }
    }

    /// What a toolbar button waits for: 1 a selected item, 2 an open folder. Then whether a running job blocks it.
    pub(crate) fn needs(self) -> (i32, bool) {
        match self {
            Self::Rename => (1, true),
            Self::NewFolder | Self::NewTextFile => (2, true),
            Self::OpenWith | Self::RunAsAdmin | Self::WindowsMenu => (1, false),
            Self::CreateShortcut => (1, true),
            Self::Properties => (2, false),
            Self::Cut | Self::Copy | Self::Delete | Self::Notepad | Self::Reveal | Self::FolderSize | Self::Tags | Self::PinHome => (1, false),
            action if action.file() => (1, false),
            Self::Paste | Self::Terminal | Self::PowerShell | Self::FindCopies | Self::Favorite => (2, false),
            _ => (0, false),
        }
    }

    /// Runs the command on the search results. False when it is not one for them.
    pub(crate) fn on_results(self, ui: &crate::SearchBar) -> bool {
        let command = match self {
            Self::Cut => crate::FileCommand::Cut,
            Self::Copy => crate::FileCommand::Copy,
            Self::Rename => crate::FileCommand::Rename,
            Self::Delete => crate::FileCommand::Delete,
            Self::Undo => crate::FileCommand::Undo,
            _ => return false,
        };
        // The preview covers the results, so nothing happens behind it.
        if !ui.get_preview_open() {
            ui.invoke_result_command(command);
        }
        true
    }

    /// These work on the list. While a name or an address is being typed, the keys belong to the text.
    fn edits(self) -> bool {
        self.file()
            || matches!(
                self,
                Self::Cut
                    | Self::Copy
                    | Self::Paste
                    | Self::Rename
                    | Self::Delete
                    | Self::NewFolder
                    | Self::NewTextFile
                    | Self::Undo
                    | Self::Redo
                    | Self::SelectAll
                    | Self::InvertSelection
                    | Self::CreateShortcut
                    | Self::Tags
            )
    }

    fn default_key(self) -> &'static str {
        match self {
            Self::FindTab => "Ctrl+P",
            Self::VisitedFolders => "Ctrl+Shift+P",
            Self::SwitchPane => "F6",
            Self::Preview => "Alt+P",
            Self::Mark => "Ctrl+Space",
            Self::CopyPath => "Ctrl+Shift+C",
            Self::CopyName => "Alt+C",
            Self::OpenContaining => "Alt+O",
            Self::Tags => "Alt+T",
            Self::NewTab => "Ctrl+T",
            Self::NewWindow => "Ctrl+N",
            Self::AddToShelf => "Ctrl+Alt+B",
            Self::CloseTab => "Ctrl+W",
            Self::ReopenTab => "Ctrl+Shift+T",
            Self::Cut => "Ctrl+X",
            Self::Copy => "Ctrl+C",
            Self::Paste => "Ctrl+V",
            Self::Rename => "F2",
            Self::Delete => "Del",
            Self::NewFolder => "Ctrl+Shift+N",
            Self::Undo => "Ctrl+Z",
            Self::UndoHistory => "Ctrl+Alt+Z",
            Self::Redo => "Ctrl+Y",
            Self::SelectAll => "Ctrl+A",
            Self::Refresh => "F5",
            Self::Back => "Alt+Left",
            Self::Forward => "Alt+Right",
            Self::Up => "Alt+Up",
            Self::Address => "Ctrl+L",
            Self::Filter => "Ctrl+F",
            Self::SearchBox => "Ctrl+E",
            Self::Places => "F9",
            Self::HiddenItems => "Ctrl+H",
            Self::Settings => "Ctrl+,",
            Self::Properties => "Alt+Enter",
            _ => "",
        }
    }

    fn file(self) -> bool {
        matches!(
            self,
            Self::CopyPath | Self::CopyPickerPaths | Self::CopyName | Self::OpenContaining | Self::Mark | Self::AddToShelf
        )
    }
}

#[derive(Clone, Default, Deserialize, Serialize)]
struct Preferences {
    #[serde(default)]
    bindings: BTreeMap<Action, String>,
    /// Commands above the files, in order. Absent until it is changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    toolbar: Option<Vec<String>>,
    /// Whether folders show hidden items. Absent while File Explorer decides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hidden_items: Option<bool>,
}

#[derive(Clone)]
pub(crate) struct Commands(Rc<RefCell<Settings>>, Rc<RefCell<Vec<Box<dyn Fn()>>>>);

struct Settings {
    path: Option<PathBuf>,
    preferences: Preferences,
    global: String,
    folders: Vec<PathBuf>,
}

impl Commands {
    pub(crate) fn new(path: Option<PathBuf>) -> Self {
        let mut settings = Settings {
            path,
            preferences: Preferences::default(),
            global: String::new(),
            folders: vec![],
        };
        if let Some(saved) = settings
            .path
            .as_deref()
            .and_then(|path| std::fs::read_to_string(path).ok())
        {
            match toml::from_str::<Preferences>(&saved) {
                Ok(preferences) => {
                    // All of them first: two actions may have traded their keys.
                    settings.preferences = preferences;
                    // This command is newer than some saved keys, and those stay with what the user chose.
                    let bindings = &mut settings.preferences.bindings;
                    if !bindings.contains_key(&Action::SearchBox) && bindings.values().any(|chord| chord == Action::SearchBox.default_key()) {
                        bindings.insert(Action::SearchBox, String::new());
                    }
                    let refused: Vec<_> = settings
                        .preferences
                        .bindings
                        .iter()
                        .filter(|(&action, chord)| {
                            !chord.is_empty() && (!valid_chord(chord) || settings.conflict(action, chord).is_some())
                        })
                        .map(|(&action, _)| action)
                        .collect();
                    for action in refused {
                        settings.preferences.bindings.remove(&action);
                    }
                }
                Err(error) => tracing::warn!(%error, "Could not read command shortcuts"),
            }
        }
        hidden::start(settings.preferences.hidden_items);
        Self(Rc::new(RefCell::new(settings)), Rc::default())
    }

    /// Runs after a shortcut or the toolbar changes.
    pub(crate) fn on_change(&self, listener: impl Fn() + 'static) {
        self.1.borrow_mut().push(Box::new(listener));
    }

    fn changed(&self) {
        self.1.borrow().iter().for_each(|listener| listener());
    }

    fn assign(&self, action: Action, chord: &str) -> Result<(), String> {
        let result = self.0.borrow_mut().assign(action, chord);
        if result.is_ok() {
            self.changed();
        }
        result
    }

    pub(crate) fn toolbar(&self) -> Option<Vec<String>> {
        self.0.borrow().preferences.toolbar.clone()
    }

    pub(crate) fn set_toolbar(&self, toolbar: Option<Vec<String>>) -> Result<(), String> {
        let next = Preferences { toolbar, ..self.0.borrow().preferences.clone() };
        self.0.borrow_mut().store(next)?;
        self.changed();
        Ok(())
    }

    pub(crate) fn show_hidden(&self, shown: bool) -> Result<(), String> {
        let next = Preferences { hidden_items: Some(shown), ..self.0.borrow().preferences.clone() };
        self.0.borrow_mut().store(next)?;
        hidden::start(Some(shown));
        self.changed();
        Ok(())
    }

    pub(crate) fn shortcut_label(&self, action: Action) -> SharedString {
        self.0.borrow().binding(action).into()
    }

    pub(crate) fn global_shortcut(&self, key: &str) {
        self.0.borrow_mut().global = key.to_owned();
    }

    pub(crate) fn folders(&self) -> Vec<PathBuf> {
        self.0.borrow().folders.clone()
    }

    pub(crate) fn visit(&self, path: &Path) {
        let mut settings = self.0.borrow_mut();
        settings.folders.retain(|prior| prior != path);
        settings.folders.insert(0, path.to_path_buf());
        settings.folders.truncate(100);
    }
}

/// Second keys that people know from other file managers. A key that the user gave to something else keeps it.
fn also(chord: &str) -> Option<Action> {
    Some(match chord {
        "Ctrl+Alt+W" => Action::ReopenTab,
        "Ctrl+Shift+Z" => Action::Redo,
        "F4" => Action::Terminal,
        "F11" => Action::Preview,
        "F3" => Action::Split,
        "Alt+D" => Action::Address,
        _ => return None,
    })
}

const RESERVED: &[&str] = &[
    "Ctrl+K",
    "Shift+F10",
    "Ctrl+Tab",
    "Ctrl+Shift+Tab",
    "Ctrl+Shift+L",
    "Alt+F4",
    "Alt+Space",
    // The window takes these for tabs, panes and their layout before any command.
    "Ctrl+1", "Ctrl+2", "Ctrl+3", "Ctrl+4", "Ctrl+5", "Ctrl+6", "Ctrl+7", "Ctrl+8", "Ctrl+9",
    "Alt+1", "Alt+2", "Alt+3", "Alt+4",
    "Alt+Shift+U", "Alt+Shift+V", "Alt+Shift+H", "Alt+Shift+T", "Alt+Shift+C", "Alt+Shift+W",
    "Alt+Shift+Right", "Alt+Shift+Down",
];

impl Settings {
    fn binding(&self, action: Action) -> &str {
        self.preferences
            .bindings
            .get(&action)
            .map_or(action.default_key(), String::as_str)
    }

    fn conflict(&self, action: Action, chord: &str) -> Option<String> {
        if chord.eq_ignore_ascii_case(&self.global) {
            return Some("That shortcut already opens compact search.".into());
        }
        if RESERVED.contains(&chord) {
            return Some("That shortcut is reserved by Velocity or Windows.".into());
        }
        Action::ALL
            .into_iter()
            .find(|&other| other != action && self.binding(other) == chord)
            .map(|other| format!("Already assigned to {}.", other.name()))
    }

    fn assign(&mut self, action: Action, chord: &str) -> Result<(), String> {
        if !chord.is_empty() {
            if let Some(message) = self.conflict(action, chord) {
                return Err(message);
            }
        }
        let mut next = self.preferences.clone();
        if chord == action.default_key() {
            next.bindings.remove(&action);
        } else {
            next.bindings.insert(action, chord.to_owned());
        }
        self.store(next)
    }

    fn store(&mut self, next: Preferences) -> Result<(), String> {
        if let Some(path) = &self.path {
            crate::folder_setup::save(path, &next).map_err(|error| error.to_string())?;
        }
        self.preferences = next;
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct Context {
    pub workspace: bool,
    pub split: bool,
    pub files: bool,
    pub preview: bool,
    pub folder: bool,
    pub local_folder: bool,
    pub editable_file: bool,
    pub tabs: Vec<(i32, String, String)>,
}

impl Context {
    fn allows(&self, action: Action) -> bool {
        match action {
            Action::CopyPickerPaths => self.files && crate::default_explorer::picker_enabled(),
            Action::Terminal | Action::PowerShell | Action::FindCopies => self.local_folder,
            Action::Notepad => self.editable_file,
            Action::Tags => self.workspace && self.files,
            Action::PinHome => self.files,
            Action::Favorite => self.local_folder || self.folder,
            Action::OpenWorkspace => !self.workspace,
            Action::Shortcuts | Action::VisitedFolders | Action::Shelf | Action::Bookmarks | Action::TemporarySearch | Action::Downloads | Action::Discovery | Action::ExplorerMenu | Action::Settings | Action::CleanUp | Action::Tour => true,
            Action::RecycleShot => self.workspace && self.local_folder && self.files && crate::options::recycle_shot_enabled(),
            Action::SendToDevice => self.workspace && self.local_folder && self.files,
            Action::PairedDevices => self.workspace,
            Action::Properties => self.files || self.local_folder,
            Action::OpenWith => self.files && !self.folder && (!self.workspace || self.editable_file),
            Action::RunAsAdmin => self.files && !self.folder && (!self.workspace || self.editable_file),
            Action::CreateShortcut | Action::WindowsMenu => self.files,
            Action::NewTextFile => self.local_folder,
            // With nothing selected the key goes to what the drawer holds.
            Action::AddToShelf => self.files || (self.workspace && !crate::shelf::is_empty()),
            Action::SwitchPane | Action::ClosePane => self.split,
            Action::Preview => self.preview,
            // Search results take these too. The rest needs a folder.
            Action::Cut | Action::Copy | Action::Rename | Action::Delete | Action::Undo => self.workspace || self.files,
            Action::Reveal => self.split && self.files,
            Action::FolderSize => self.folder,
            action if action.file() => self.files,
            _ => self.workspace,
        }
    }
}

#[derive(Clone)]
pub(crate) enum Target {
    Action(Action),
    Tab(i32),
    Folder(PathBuf),
}

#[derive(Clone, Copy)]
enum Mode {
    Actions,
    Files,
    Tabs,
    Folders,
    Bindings,
    Capture(Action),
}

#[derive(Clone)]
enum Choice {
    Run(Target),
    Bind(Action),
    Reset(Action),
    Clear(Action),
    ResetAll,
}

struct Row {
    label: String,
    detail: String,
    shortcut: String,
    choice: Choice,
}

struct Palette {
    mode: Mode,
    matches: Vec<Choice>,
}

impl Palette {
    fn render<T: ComponentHandle>(
        &mut self,
        ui: &T,
        menu: Mode,
        context: Context,
        config: &Settings,
    ) where
        for<'a> CommandState<'a>: slint::Global<'a, T>,
    {
        self.mode = menu;
        let surface = ui.global::<CommandState>();
        let (title, message) = match menu {
            Mode::Actions => ("Commands", ""),
            Mode::Files => ("File actions", ""),
            Mode::Tabs => ("Find tab", ""),
            Mode::Folders => ("Visited folders", ""),
            Mode::Bindings => (
                "Keyboard shortcuts",
                "Choose an action to change its shortcut.",
            ),
            Mode::Capture(action) => (
                action.name(),
                "Use Ctrl or Alt with a letter, number, or Space. Function keys and Delete can be used alone.",
            ),
        };
        surface.set_title(title.into());
        surface.set_capture(matches!(menu, Mode::Capture(_)));
        let mut rows: Vec<Row> = match menu {
            Mode::Actions | Mode::Files | Mode::Bindings => Action::ALL
                .into_iter()
                .filter(|&action| match menu {
                    Mode::Actions => context.allows(action),
                    Mode::Files => {
                        (context.files && action.file() && context.allows(action))
                            || (context.folder && action == Action::FolderSize)
                    }
                    _ => action != Action::Shortcuts,
                })
                .map(|action| Row {
                    label: action.name().into(),
                    detail: String::new(),
                    shortcut: config.binding(action).into(),
                    choice: if matches!(menu, Mode::Bindings) {
                        Choice::Bind(action)
                    } else {
                        Choice::Run(Target::Action(action))
                    },
                })
                .collect(),
            Mode::Tabs => context
                .tabs
                .into_iter()
                .map(|(id, label, detail)| Row {
                    label,
                    detail,
                    shortcut: String::new(),
                    choice: Choice::Run(Target::Tab(id)),
                })
                .collect(),
            Mode::Folders => config
                .folders
                .iter()
                .map(|path| Row {
                    label: path
                        .file_name()
                        .unwrap_or(path.as_os_str())
                        .to_string_lossy()
                        .into_owned(),
                    detail: path.to_string_lossy().into_owned(),
                    shortcut: String::new(),
                    choice: Choice::Run(Target::Folder(path.clone())),
                })
                .collect(),
            Mode::Capture(action) => vec![
                Row {
                    label: "Use default shortcut".into(),
                    detail: String::new(),
                    shortcut: action.default_key().into(),
                    choice: Choice::Reset(action),
                },
                Row {
                    label: "Remove this shortcut".into(),
                    detail: String::new(),
                    shortcut: String::new(),
                    choice: Choice::Clear(action),
                },
            ],
        };
        if matches!(menu, Mode::Bindings) && !config.preferences.bindings.is_empty() {
            rows.push(Row {
                label: "Restore all default shortcuts".into(),
                detail: String::new(),
                shortcut: String::new(),
                choice: Choice::ResetAll,
            });
        }
        let query = surface.get_query().to_lowercase();
        rows.retain(|row| {
            let label = row.label.to_lowercase();
            let detail = row.detail.to_lowercase();
            query
                .split_whitespace()
                .all(|word| label.contains(word) || detail.contains(word))
        });
        self.matches = rows.iter().map(|row| row.choice.clone()).collect();
        surface.set_rows(ModelRc::new(VecModel::from(
            rows.into_iter()
                .map(|row| CommandItem {
                    label: row.label.into(),
                    detail: row.detail.into(),
                    shortcut: row.shortcut.into(),
                })
                .collect::<Vec<_>>(),
        )));
        let message = if self.matches.is_empty() {
            if matches!(menu, Mode::Folders) && query.is_empty() {
                "No folders visited yet."
            } else {
                "No matches."
            }
        } else {
            message
        };
        surface.set_message(message.into());
    }
}

pub(crate) fn wire<T: ComponentHandle + 'static>(
    ui: &T,
    commands: Commands,
    context: impl Fn(&T) -> Context + 'static,
    run: impl Fn(&T, Target) + 'static,
) where
    for<'a> CommandState<'a>: slint::Global<'a, T>,
{
    let palette = Rc::new(RefCell::new(Palette {
        mode: Mode::Actions,
        matches: vec![],
    }));
    let context = Rc::new(context);
    let run = Rc::new(run);
    let display = {
        let (palette, context, config) = (palette.clone(), context.clone(), commands.0.clone());
        Rc::new(move |ui: &T, mode, reset| {
            let surface = ui.global::<CommandState>();
            if reset {
                surface.set_query("".into());
            }
            palette
                .borrow_mut()
                .render(ui, mode, context(ui), &config.borrow());
            surface.set_open(true);
        })
    };
    let invoke = {
        let display = display.clone();
        Rc::new(move |ui: &T, target| {
            let mode = match target {
                Target::Action(Action::FindTab) => Some(Mode::Tabs),
                Target::Action(Action::VisitedFolders) => Some(Mode::Folders),
                Target::Action(Action::Shortcuts) => Some(Mode::Bindings),
                _ => None,
            };
            if let Some(mode) = mode {
                display(ui, mode, true);
            } else {
                ui.global::<CommandState>().set_open(false);
                run(ui, target);
            }
        })
    };

    let surface = ui.global::<CommandState>();
    let (weak, show) = (ui.as_weak(), display.clone());
    surface.on_show(move |mode| {
        if let Some(ui) = weak.upgrade() {
            let mode = if mode == 1 {
                Mode::Files
            } else if mode == 2 {
                Mode::Tabs
            } else if mode == 3 {
                Mode::Bindings
            } else {
                Mode::Actions
            };
            show(&ui, mode, true);
        }
    });
    let (weak, menu, show) = (ui.as_weak(), palette.clone(), display.clone());
    surface.on_filter(move |_| {
        if let Some(ui) = weak.upgrade() {
            let mode = menu.borrow().mode;
            show(&ui, mode, false);
        }
    });
    let (weak, menu, show, config, action) = (
        ui.as_weak(),
        palette.clone(),
        display.clone(),
        commands.clone(),
        invoke.clone(),
    );
    surface.on_choose(move |index| {
        let Some(ui) = weak.upgrade() else { return };
        let choice = menu.borrow().matches.get(index as usize).cloned();
        match choice {
            Some(Choice::Run(target)) => action(&ui, target),
            Some(Choice::Bind(command)) => show(&ui, Mode::Capture(command), true),
            Some(Choice::ResetAll) => {
                let next = Preferences { bindings: BTreeMap::new(), ..config.0.borrow().preferences.clone() };
                let result = config.0.borrow_mut().store(next);
                match result {
                    Ok(()) => {
                        config.changed();
                        show(&ui, Mode::Bindings, true);
                    }
                    Err(error) => ui.global::<CommandState>().set_message(error.into()),
                }
            }
            Some(change @ (Choice::Reset(command) | Choice::Clear(command))) => {
                let chord = if matches!(change, Choice::Reset(_)) { command.default_key() } else { "" };
                match config.assign(command, chord) {
                    Ok(()) => {
                        // Rendering the binding list reads the same configuration.
                        ui.global::<CommandState>().set_open(false);
                    }
                    Err(error) => ui.global::<CommandState>().set_message(error.into()),
                }
            }
            None => {}
        }
    });
    let weak = ui.as_weak();
    surface.on_dismiss(move || {
        if let Some(ui) = weak.upgrade() {
            ui.global::<CommandState>().set_open(false);
        }
    });
    let weak = ui.as_weak();
    surface.on_key_input(move |text, control, alt, shift, typing| {
        let Some(ui) = weak.upgrade() else {
            return false;
        };
        let surface = ui.global::<CommandState>();
        let chord = chord(text.as_str(), control, alt, shift);
        if surface.get_open() {
            if let Mode::Capture(command) = palette.borrow().mode {
                if let Some(chord) = chord.filter(|chord| valid_chord(chord)) {
                    let result = commands.assign(command, &chord);
                    match result {
                        Ok(()) => surface.set_open(false),
                        Err(error) => surface.set_message(error.into()),
                    }
                } else if text.chars().all(|ch| !ch.is_control()) {
                    surface.set_message(
                        "Choose a function key or a shortcut with Ctrl or Alt.".into(),
                    );
                }
                return true;
            }
            return false;
        }
        let Some(chord) = chord else { return false };
        let menu = match chord.as_str() {
            "Ctrl+K" => Some(Mode::Actions),
            "Shift+F10" => Some(Mode::Files),
            _ => None,
        };
        if let Some(menu) = menu {
            display(&ui, menu, true);
            return true;
        }
        let options = context(&ui);
        let config = commands.0.borrow();
        let action = Action::ALL.into_iter().find(|&action| {
            options.allows(action)
                && (!typing || !(action.edits() || (control && alt)))
                && config.binding(action) == chord
        });
        let taken = || Action::ALL.into_iter().any(|action| config.binding(action) == chord);
        let action = action.or_else(|| also(&chord).filter(|&action| !taken() && options.allows(action) && !(typing && (action.edits() || (control && alt)))));
        drop(config);
        if let Some(action) = action {
            invoke(&ui, Target::Action(action));
            true
        } else {
            false
        }
    });
}

pub(crate) fn chord(text: &str, control: bool, alt: bool, shift: bool) -> Option<String> {
    let mut parts = Vec::with_capacity(4);
    if control {
        parts.push("Ctrl".to_owned());
    }
    if alt {
        parts.push("Alt".to_owned());
    }
    if shift {
        parts.push("Shift".to_owned());
    }
    let key = [
        (Key::F1, "F1"),
        (Key::F2, "F2"),
        (Key::F3, "F3"),
        (Key::F4, "F4"),
        (Key::F5, "F5"),
        (Key::F6, "F6"),
        (Key::F7, "F7"),
        (Key::F8, "F8"),
        (Key::F9, "F9"),
        (Key::F10, "F10"),
        (Key::F11, "F11"),
        (Key::F12, "F12"),
        (Key::Space, "Space"),
        (Key::Delete, "Del"),
        (Key::LeftArrow, "Left"),
        (Key::RightArrow, "Right"),
        (Key::UpArrow, "Up"),
        (Key::DownArrow, "Down"),
        (Key::Return, "Enter"),
    ]
    .into_iter()
    .find_map(|(key, name)| (SharedString::from(key).as_str() == text).then_some(name));
    parts.push(if let Some(key) = key {
        key.into()
    } else if text.len() == 1 && (text == "," || text.as_bytes()[0].is_ascii_alphanumeric()) {
        text.to_ascii_uppercase()
    } else {
        return None;
    });
    Some(parts.join("+"))
}

fn valid_chord(text: &str) -> bool {
    let key = text.rsplit('+').next().unwrap_or_default();
    let function = key
        .strip_prefix('F')
        .and_then(|n| n.parse::<u8>().ok())
        .is_some_and(|n| (1..=12).contains(&n));
    // Ctrl and Shift with an arrow move and extend the selection.
    let arrow = matches!(text, "Alt+Left" | "Alt+Right" | "Alt+Up" | "Alt+Down");
    function
        || arrow
        || matches!(text, "Del" | "Ctrl+Del" | "Alt+Del" | "Alt+Enter" | "Ctrl+,")
        || ((text.starts_with("Ctrl+") || text.starts_with("Alt+"))
            && (key == "Space" || (key.len() == 1 && key.as_bytes()[0].is_ascii_alphanumeric())))
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(from = "Vec<PathBuf>", into = "Vec<PathBuf>")]
pub(crate) struct Marks {
    // Batch renaming numbers files in the order they were marked.
    order: Vec<PathBuf>,
    lookup: HashSet<PathBuf>,
}

impl From<Vec<PathBuf>> for Marks {
    fn from(paths: Vec<PathBuf>) -> Self {
        let mut marks = Self::default();
        paths.iter().for_each(|path| marks.insert(path));
        marks
    }
}

impl From<Marks> for Vec<PathBuf> {
    fn from(marks: Marks) -> Self {
        marks.order
    }
}

impl Marks {
    pub(crate) fn insert(&mut self, path: &Path) {
        if self.lookup.insert(path.to_path_buf()) {
            self.order.push(path.to_path_buf());
        }
    }

    pub(crate) fn toggle(&mut self, path: &Path) {
        if self.lookup.remove(path) {
            self.order.retain(|entry| entry != path);
        } else {
            self.insert(path);
        }
    }

    pub(crate) fn contains(&self, path: &Path) -> bool {
        self.lookup.contains(path)
    }

    pub(crate) fn last(&self) -> Option<&PathBuf> {
        self.order.last()
    }

    pub(crate) fn paths(
        &self,
        visible: impl Fn(&Path) -> bool,
        cursor: Option<&Path>,
    ) -> Vec<PathBuf> {
        let selected: Vec<_> = self
            .order
            .iter()
            .filter(|path| visible(path))
            .cloned()
            .collect();
        if selected.is_empty() {
            cursor.map(Path::to_path_buf).into_iter().collect()
        } else {
            selected
        }
    }

    pub(crate) fn count(&self) -> usize {
        self.order.len()
    }

    /// Keeps the order while files get new names. Nothing takes a mark away.
    pub(crate) fn follow(&mut self, now: impl Fn(&Path) -> Option<PathBuf>) {
        if self.order.is_empty() { return; }
        *self = self.order.iter().filter_map(|path| now(path)).collect::<Vec<_>>().into();
    }

    pub(crate) fn retain(&mut self, keep: impl Fn(&Path) -> bool) {
        self.order.retain(|path| keep(path));
        self.lookup.retain(|path| keep(path));
    }
}

pub(crate) fn copy(action: Action, paths: &[PathBuf]) -> io::Result<usize> {
    let text = if action == Action::CopyPickerPaths {
        upload_paths(paths)?
    } else { paths
        .iter()
        .map(|path| {
            if action == Action::CopyName {
                path.file_name()
                    .unwrap_or(path.as_os_str())
                    .to_string_lossy()
            } else {
                path.to_string_lossy()
            }
        })
        .collect::<Vec<_>>()
        .join("\r\n") };
    #[cfg(feature = "desktop-acceptance")]
    if std::env::var_os("VELOCITY_CONTROLS_ACCEPTANCE").is_some() {
        *TEST_CLIPBOARD.lock().unwrap() = text;
        return Ok(paths.len());
    }
    let mut clipboard = arboard::Clipboard::new().map_err(io::Error::other)?;
    clipboard.set_text(text).map_err(io::Error::other)?;
    Ok(paths.len())
}

fn upload_paths(paths: &[PathBuf]) -> io::Result<String> {
    let first = paths.first().ok_or_else(|| io::Error::other("Select one or more files first"))?;
    if paths.iter().any(|path| !path.is_absolute() || !path.is_file()) {
        return Err(io::Error::other("Select existing files on this PC or a network share"));
    }
    if paths.len() == 1 {
        return Ok(first.to_string_lossy().into_owned());
    }
    if paths.iter().any(|path| path.parent() != first.parent()) {
        return Err(io::Error::other("Select files from the same folder or upload them in separate groups"));
    }
    Ok(paths.iter().map(|path| format!("\"{}\"", path.display())).collect::<Vec<_>>().join(" "))
}

#[test]
fn upload_clipboard_text_preserves_spaces_and_quotes_multiple_files() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("one file.txt");
    let other = folder.path().join("résumé two.txt");
    std::fs::write(&file, b"first").unwrap();
    std::fs::write(&other, b"second").unwrap();
    assert_eq!(upload_paths(std::slice::from_ref(&file)).unwrap(), file.to_string_lossy());
    assert_eq!(upload_paths(&[file.clone(), other.clone()]).unwrap(),
        format!("\"{}\" \"{}\"", file.display(), other.display()));
    assert!(upload_paths(&[folder.path().to_owned()]).is_err());
}

#[cfg(feature = "desktop-acceptance")]
pub(crate) static TEST_CLIPBOARD: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
pub(crate) fn paint_search_marks(ui: &crate::SearchBar, state: &crate::SearchState) {
    ui.set_marked_results(ModelRc::new(VecModel::from(
        state
            .paths
            .iter()
            .map(|path| state.marks.contains(path))
            .collect::<Vec<_>>(),
    )));
    ui.set_marked_count(state.marks.count() as i32);
}

pub(crate) fn wire_search(
    ui: &crate::SearchBar,
    commands: Commands,
    state: std::sync::Arc<std::sync::Mutex<crate::SearchState>>,
    runtime: tokio::runtime::Handle,
    browser: crate::workspace::Browser,
) {
    let (weak, selected) = (ui.as_weak(), state.clone());
    ui.on_mark_result(move |id| {
        let Some(ui) = weak.upgrade() else { return };
        let mut state = selected.lock().unwrap();
        if let Some(path) = state.paths.get(id as usize).cloned() {
            state.marks.toggle(&path);
            paint_search_marks(&ui, &state);
        }
    });
    let selected = state.clone();
    let workspace = browser.clone();
    wire(
        ui,
        commands,
        move |ui| {
            if ui.get_browsing() {
                return workspace.command_context(ui);
            }
            let state = selected.lock().unwrap();
            let cursor = ui.get_detail().id >= 0;
            Context {
                files: cursor || state.marks.count() > 0,
                preview: cursor && ui.get_preview_enabled(),
                ..Context::default()
            }
        },
        move |ui, target| {
            if ui.get_browsing() {
                return browser.run_command(ui, target);
            }
            ui.set_result_notice(false);
            let action = match target {
                Target::Action(Action::OpenWorkspace) => {
                    ui.invoke_show_browsing_workspace();
                    return;
                }
                Target::Action(Action::Preview) => {
                    ui.invoke_toggle_command_preview();
                    return;
                }
                Target::Action(Action::Mark) => {
                    ui.invoke_mark_result(ui.get_detail().id);
                    return;
                }
                Target::Action(Action::Shelf) => {
                    crate::shelf::show(ui.get_dark());
                    return;
                }
                Target::Action(Action::Bookmarks) => {
                    crate::bookmarks::open(ui.get_dark());
                    return;
                }
                Target::Action(Action::TemporarySearch) => {
                    crate::config_recovery::open_temporary_search(ui);
                    return;
                }
                Target::Action(Action::Downloads) => {
                    crate::downloads::show(ui.get_dark());
                    return;
                }
                Target::Action(Action::Discovery) => {
                    ui.invoke_find_in_files();
                    return;
                }
                Target::Action(Action::ExplorerMenu) => {
                    ui.global::<crate::ExplorerMenu>().invoke_show();
                    return;
                }
                Target::Action(Action::CleanUp) => {
                    ui.global::<crate::SettingsDesk>().invoke_clean_up();
                    return;
                }
                Target::Action(Action::Tour) => {
                    ui.global::<crate::SettingsDesk>().invoke_tour();
                    return;
                }
                Target::Action(Action::Settings) => {
                    ui.global::<crate::SettingsDesk>().invoke_show();
                    return;
                }
                Target::Folder(path) => {
                    browser.open_tab(ui, path, ui.get_dark());
                    return;
                }
                Target::Action(action) if action.on_results(ui) => return,
                Target::Action(action) if action.file() || matches!(action, Action::Properties | Action::OpenWith | Action::RunAsAdmin | Action::CreateShortcut | Action::WindowsMenu) => action,
                _ => return,
            };
            let (paths, cursor, archives) = {
                let state = state.lock().unwrap();
                let cursor = state.paths.get(ui.get_detail().id as usize);
                let paths = state.chosen(cursor.map(PathBuf::as_path));
                (paths, cursor.cloned(), state.archives.clone())
            };
            if paths.is_empty() {
                return;
            }
            if browser.found_command(ui, action, &paths, cursor.as_deref(), &archives) {
                return;
            }
            if browser.windows_command(ui, action, &paths) {
                return;
            }
            if action == Action::AddToShelf {
                crate::shelf::add(paths, None);
                crate::shelf::show(ui.get_dark());
                return;
            }
            let weak = ui.as_weak();
            runtime.spawn_blocking(move || {
                if let Some(notice) = file_action(action, paths, cursor) {
                    let _ = weak.upgrade_in_event_loop(move |ui| ui.set_status_text(notice.into()));
                }
            });
        },
    );
}

pub(crate) fn file_action(
    action: Action,
    paths: Vec<PathBuf>,
    cursor: Option<PathBuf>,
) -> Option<String> {
    match action {
        Action::CopyPickerPaths => Some(if !crate::default_explorer::picker_enabled() {
            "Turn on Open folders in Velocity to use this command.".into()
        } else {
            match copy(action, &paths) {
                Ok(_) => "Paste into the File name field of the Open dialog.".into(),
                Err(error) => error.to_string(),
            }
        }),
        Action::CopyName | Action::CopyPath => Some(match copy(action, &paths) {
            Ok(1) if action == Action::CopyName => "Filename copied".into(),
            Ok(1) => "Path copied".into(),
            Ok(count) if action == Action::CopyName => format!("{count} filenames copied"),
            Ok(count) => format!("{count} paths copied"),
            Err(error) => format!("Could not copy to the clipboard · {error}"),
        }),
        Action::OpenContaining => {
            let path = cursor.as_ref().unwrap_or(&paths[0]);
            let parent = path
                .parent()
                .filter(|path| path.is_absolute())
                .unwrap_or(path);
            match crate::workspace::open_from_worker(parent) {
                Ok(()) => {
                    #[cfg(feature = "desktop-acceptance")]
                    crate::desktop_acceptance::record_open(parent);
                    None
                }
                Err(crate::OpenError::Missing) => Some("Containing folder is unavailable".into()),
                Err(crate::OpenError::Other(error)) => Some(error),
            }
        }
        _ => None,
    }
}

#[test]
fn traded_shortcuts_and_the_toolbar_survive_a_restart() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("commands.toml");
    let commands = Commands::new(Some(file.clone()));
    let calls = Rc::new(std::cell::Cell::new(0));
    let count = calls.clone();
    commands.on_change(move || count.set(count.get() + 1));
    // Copy and cut trade their keys, so for a moment copy has none.
    assert!(commands.assign(Action::Copy, "Ctrl+X").is_err());
    commands.assign(Action::Copy, "").unwrap();
    commands.assign(Action::Cut, "Ctrl+C").unwrap();
    commands.assign(Action::Copy, "Ctrl+X").unwrap();
    commands.assign(Action::Delete, "").unwrap();
    commands.set_toolbar(Some(vec!["copy".into(), "terminal".into()])).unwrap();
    assert_eq!(calls.get(), 5, "Every successful change is announced");
    assert!(commands.assign(Action::Paste, "Ctrl+K").is_err(), "The command list keeps its key");

    let again = Commands::new(Some(file));
    let keys = [Action::Copy, Action::Cut, Action::Delete, Action::Rename].map(|action| again.shortcut_label(action).to_string());
    assert_eq!(keys, ["Ctrl+X", "Ctrl+C", "", "F2"]);
    assert_eq!(again.toolbar().unwrap(), ["copy", "terminal"]);
    let older = folder.path().join("older.toml");
    std::fs::write(&older, format!("[bindings]\n{} = \"Ctrl+E\"\n", Action::Terminal.id())).unwrap();
    let older = Commands::new(Some(older));
    assert_eq!([Action::Terminal, Action::SearchBox].map(|action| older.shortcut_label(action).to_string()), ["Ctrl+E", ""]);
    for (index, action) in Action::ALL.into_iter().enumerate() {
        let key = action.default_key();
        assert!(!action.id().is_empty(), "{action:?} cannot be saved");
        assert!(key.is_empty() || (valid_chord(key) && !RESERVED.contains(&key)), "{key} cannot be chosen again");
        assert!(key.is_empty() || Action::ALL[..index].iter().all(|other| other.default_key() != key), "{key} is used twice");
    }
}

#[test]
fn keys_from_file_explorer_work_and_the_keys_of_tabs_and_panes_stay_taken() {
    assert_eq!(also("Alt+D"), Some(Action::Address));
    assert_eq!(also("Ctrl+E"), None);
    let commands = Commands::new(None);
    // A second key is free to be given away.
    commands.assign(Action::Copy, "Alt+D").unwrap();
    for key in ["Ctrl+1", "Ctrl+9", "Alt+1", "Alt+4", "Alt+Shift+Right", "Alt+Shift+W"] {
        assert!(commands.assign(Action::Copy, key).is_err(), "{key} would never arrive");
    }
    assert_eq!(commands.shortcut_label(Action::Copy), "Alt+D");
}

#[test]
fn a_saved_key_that_is_now_taken_is_left_out_and_the_others_stay() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("commands.toml");
    let commands = Commands::new(Some(file.clone()));
    commands.assign(Action::Copy, "Ctrl+Alt+7").unwrap();
    commands.assign(Action::Cut, "Ctrl+Alt+8").unwrap();
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains("Ctrl+Alt+7"));
    std::fs::write(&file, text.replace("Ctrl+Alt+7", "Ctrl+7")).unwrap();
    let again = Commands::new(Some(file));
    assert_eq!(again.shortcut_label(Action::Copy), "Ctrl+C");
    assert_eq!(again.shortcut_label(Action::Cut), "Ctrl+Alt+8");
}
