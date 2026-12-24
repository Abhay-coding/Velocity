//! The Velocity menu in File Explorer. It is off until the user turns it on, and only for this user.
use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
};

use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use slint::ComponentHandle;

use crate::{ExplorerMenu, SearchBar};

mod command;
pub(crate) mod courier;
mod registry;

use registry::Key;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) enum Verb {
    Smart,
    Folder,
    Zip,
    Options,
}

impl Verb {
    const ALL: [Self; 4] = [Self::Smart, Self::Folder, Self::Zip, Self::Options];

    /// Windows finds the handler of an entry by this number. It never changes.
    fn class(self) -> &'static str {
        match self {
            Self::Smart => "{893417FF-BB24-43C7-A64E-648686A64BC4}",
            Self::Folder => "{75CFB44E-2568-4A15-8782-4A85759F3901}",
            Self::Zip => "{F1DC7AE2-8D62-4AFA-9A62-BE1BC4B90465}",
            Self::Options => "{4B97417E-6644-4B53-85F3-690832029651}",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Smart => "Smart extract",
            Self::Folder => "Extract to folder",
            Self::Zip => "Compress to ZIP",
            Self::Options => "Compress…",
        }
    }

    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "extract" => Self::Smart,
            "extract-to-folder" => Self::Folder,
            "zip" => Self::Zip,
            "compress" => Self::Options,
            _ => return None,
        })
    }
}

/// What the user picked in File Explorer.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Order {
    pub verb: Verb,
    pub paths: Vec<PathBuf>,
}

const CLASSES: &str = r"Software\Classes";
/// The submenus, and who they belong to.
const HOME: &str = "Velocity.Menu";
const ENTRY: &str = "Velocity.Archives";
/// The first part of a split set is enough, because Velocity finds the others.
const EXTENSIONS: [&str; 33] = [
    "zip", "zipx", "7z", "rar", "001", "tar", "gz", "tgz", "bz2", "tbz", "tbz2", "xz", "txz", "zst", "tzst", "lzma", "iso", "cab", "jar",
    "war", "ear", "apk", "xpi", "ipa", "whl", "nupkg", "vsix", "appx", "msix", "cbz", "cbr", "cb7", "cbt",
];

fn extensions() -> impl Iterator<Item = &'static str> {
    EXTENSIONS.into_iter().filter(|ext| *ext == "001" || crate::archives::supports(Path::new(&format!("a.{ext}"))))
}

#[derive(Debug, Eq, PartialEq)]
enum State {
    Off,
    On,
    /// The menu belongs to another copy of Velocity, which still exists.
    Elsewhere(PathBuf),
}

fn same(a: &Path, b: &Path) -> bool {
    a.as_os_str().to_string_lossy().to_lowercase() == b.as_os_str().to_string_lossy().to_lowercase()
}

struct Menu {
    classes: Key,
    exe: PathBuf,
}

impl Menu {
    fn here() -> Result<Self> {
        Ok(Self { classes: Key::user(CLASSES), exe: std::env::current_exe()? })
    }

    fn owner(&self) -> Option<PathBuf> {
        self.classes.at(HOME).text("Executable").map(PathBuf::from)
    }

    fn state(&self) -> State {
        match self.owner() {
            None => State::Off,
            Some(owner) if same(&owner, &self.exe) => State::On,
            Some(owner) if owner.is_file() => State::Elsewhere(owner),
            // Moved. The next start repairs the links.
            Some(_) => State::On,
        }
    }

    fn enable(&self) -> Result<()> {
        self.disable()?;
        self.write().inspect_err(|_| {
            let _ = self.disable();
        })?;
        registry::announce();
        Ok(())
    }

    fn write(&self) -> Result<()> {
        let exe = self.exe.to_str().context("Windows cannot start Velocity from this folder name")?;
        let app = self.exe.file_name().and_then(OsStr::to_str).context("No file name")?;
        let icon = format!("\"{exe}\",0");
        // First, so that a menu that was only written in part can still be removed.
        let home = self.classes.at(HOME);
        home.set("Executable", exe)?;
        home.set("Version", env!("CARGO_PKG_VERSION"))?;
        for verb in Verb::ALL {
            let class = self.classes.at(r"CLSID").at(verb.class());
            class.set("", &format!("Velocity · {}", verb.label()))?;
            class.at("LocalServer32").set("", &format!("\"{exe}\" --explorer-command"))?;
        }
        // Windows sorts the entries by the names of their keys.
        for (menu, entries) in [
            ("Archive", &[Some(Verb::Smart), Some(Verb::Folder), None, Some(Verb::Zip), Some(Verb::Options)][..]),
            ("Files", &[Some(Verb::Zip), Some(Verb::Options)]),
        ] {
            for (index, verb) in entries.iter().enumerate() {
                let entry = home.at(menu).at("shell").at(&format!("{}{}", index + 1, verb.map_or("Open".into(), |verb| format!("{verb:?}"))));
                entry.set("MUIVerb", verb.map_or("Open in Velocity", Verb::label))?;
                match verb {
                    Some(verb) => {
                        // Without this Windows hides the entry when more than 15 files are selected.
                        entry.set("MultiSelectModel", "Player")?;
                        entry.at("command").set("DelegateExecute", verb.class())?;
                    }
                    None => {
                        entry.set("MultiSelectModel", "Single")?;
                        entry.at("command").set("", &format!("\"{exe}\" --open \"%1\""))?;
                    }
                }
            }
        }
        let attach = |place: Key, menu: &str| -> Result<()> {
            let entry = place.at("shell").at(ENTRY);
            entry.set("MUIVerb", "Velocity")?;
            entry.set("Icon", &icon)?;
            entry.set("MultiSelectModel", "Player")?;
            entry.set("ExtendedSubCommandsKey", &format!(r"{HOME}\{menu}"))
        };
        attach(self.classes.at("*"), "Files")?;
        attach(self.classes.at("Directory"), "Files")?;
        let program = self.classes.at("Applications").at(app);
        program.set("FriendlyAppName", "Velocity")?;
        program.at(r"shell\open\command").set("", &format!("\"{exe}\" --open \"%1\""))?;
        for ext in extensions() {
            attach(self.classes.at("SystemFileAssociations").at(&format!(".{ext}")), "Archive")?;
            program.at("SupportedTypes").set(&format!(".{ext}"), "")?;
        }
        Ok(())
    }

    /// Removes everything that `write` made, for whichever copy made it.
    fn disable(&self) -> Result<()> {
        let owner = self.owner();
        let mut places = vec!["*".to_owned(), "Directory".into()];
        places.extend(EXTENSIONS.iter().map(|ext| format!(r"SystemFileAssociations\.{ext}")));
        for place in places {
            let place = self.classes.at(&place);
            place.at("shell").at(ENTRY).delete()?;
            // Folders that Windows or other apps use are not empty and stay.
            place.at("shell").delete_empty();
            place.delete_empty();
        }
        for verb in Verb::ALL {
            self.classes.at("CLSID").at(verb.class()).delete()?;
        }
        if let Some(app) = owner.as_deref().and_then(Path::file_name).and_then(OsStr::to_str) {
            self.classes.at("Applications").at(app).delete()?;
        }
        for group in ["CLSID", "SystemFileAssociations", "Applications", "*", "Directory"] {
            self.classes.at(group).delete_empty();
        }
        self.classes.at(HOME).delete()?;
        if owner.is_some() {
            registry::announce();
        }
        Ok(())
    }

    /// Velocity is portable, so its file can move. An update can also bring new entries.
    fn repair(&self) -> Result<()> {
        let Some(owner) = self.owner() else { return Ok(()) };
        let own = same(&owner, &self.exe);
        let current = self.classes.at(HOME).text("Version").as_deref() == Some(env!("CARGO_PKG_VERSION"));
        if (own && !current) || (!own && !owner.is_file()) {
            self.enable()?;
        }
        Ok(())
    }
}

/// Runs in the background, because the registry can wait for the disk.
pub(crate) fn repair() {
    std::thread::spawn(|| {
        if let Err(error) = Menu::here().and_then(|menu| menu.repair()) {
            tracing::warn!(%error, "Could not repair the File Explorer menu");
        }
    });
}

/// The uninstaller calls this. The menu of another copy stays.
pub(crate) fn uninstall() {
    if let Ok(menu) = Menu::here() {
        if menu.owner().is_some_and(|owner| same(&owner, &menu.exe)) {
            let _ = menu.disable();
        }
    }
}

pub(crate) fn wire(ui: &SearchBar) {
    let sheet = ui.global::<ExplorerMenu>();
    let weak = ui.as_weak();
    sheet.on_show(move || {
        if let Some(ui) = weak.upgrade() {
            paint(&ui, "");
            ui.global::<ExplorerMenu>().set_open(true);
        }
    });
    let weak = ui.as_weak();
    sheet.on_turn(move |on| {
        let Some(ui) = weak.upgrade() else { return };
        let done = Menu::here().and_then(|menu| if on { menu.enable() } else { menu.disable() });
        paint(&ui, &done.err().map(|error| format!("{error:#}")).unwrap_or_default());
    });
}

fn paint(ui: &SearchBar, problem: &str) {
    let sheet = ui.global::<ExplorerMenu>();
    let state = Menu::here().map_or(State::Off, |menu| menu.state());
    sheet.set_on(state == State::On);
    sheet.set_elsewhere(match state {
        State::Elsewhere(owner) => owner.display().to_string().into(),
        _ => Default::default(),
    });
    sheet.set_problem(problem.into());
}

/// True when this start was only for File Explorer and is finished.
pub(crate) fn dispatch() -> Result<bool> {
    let mut args = std::env::args_os().skip(1);
    let order = match args.next().as_deref().and_then(OsStr::to_str) {
        Some("--explorer-command") => match command::wait()? {
            Some(order) => order,
            None => return Ok(true),
        },
        Some("--explorer-menu") => {
            let mode = args.next().context("Choose enable or disable")?;
            ensure!((mode == "enable" || mode == "disable") && args.next().is_none(), "Usage: --explorer-menu enable|disable");
            let menu = Menu::here()?;
            if mode == "enable" { menu.enable()? } else { menu.disable()? }
            return Ok(true);
        }
        Some("--archive") => {
            let verb = args.next().as_deref().and_then(OsStr::to_str).and_then(Verb::parse);
            let verb = verb.context("Usage: --archive extract|extract-to-folder|zip|compress FILE…")?;
            Order { verb, paths: args.map(std::path::absolute).collect::<std::io::Result<_>>()? }
        }
        _ => return Ok(false),
    };
    if let Err(error) = run(order) {
        registry::complain(&format!("{error:#}"));
    }
    Ok(true)
}

fn run(order: Order) -> Result<()> {
    ensure!(!order.paths.is_empty(), "Select files or folders on a drive");
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    // A folder that is somebody's working directory cannot be renamed or deleted.
    std::env::set_current_dir(velocity_core::config::Config::settings_directory()?)?;
    let name = courier::address()?;
    match runtime.block_on(courier::deliver(&name, &order))? {
        Some(door) => crate::workspace::quick::run_alone(runtime, name, door, order),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Room(Key, tempfile::TempDir);
    impl Room {
        fn new(name: &str) -> Self {
            let key = Key::user(&format!(r"Software\Velocity-test-{}-{name}", std::process::id()));
            key.set("", "test").unwrap();
            Self(key, tempfile::tempdir().unwrap())
        }
        fn menu(&self, exe: &str) -> Menu {
            let exe = self.1.path().join(exe);
            std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
            std::fs::write(&exe, "").unwrap();
            Menu { classes: self.0.at("Classes"), exe }
        }
    }
    impl Drop for Room {
        fn drop(&mut self) {
            let _ = self.0.delete();
        }
    }

    #[test]
    fn turning_the_menu_off_leaves_nothing_behind() {
        let room = Room::new("off");
        let menu = room.menu("Vélo city 速度.exe");
        // Something of another app next to it.
        let other = menu.classes.at(r"SystemFileAssociations\.zip\shell\other");
        other.set("", "Other").unwrap();
        let before = menu.classes.dump();
        assert_eq!(menu.state(), State::Off);
        menu.enable().unwrap();
        assert_eq!(menu.state(), State::On);
        let dump = menu.classes.dump().join("\n");
        assert!(dump.contains("Vélo city 速度.exe\" --explorer-command"), "{dump}");
        assert!(dump.contains(r"SystemFileAssociations\.7z\shell\Velocity.Archives"));
        // No file type is taken over.
        assert!(!dump.lines().any(|line| line.starts_with(r"\.")), "{dump}");
        menu.enable().unwrap();
        menu.disable().unwrap();
        assert_eq!(menu.classes.dump(), before);
        menu.disable().unwrap();
    }

    #[test]
    fn a_moved_velocity_repairs_its_links_and_leaves_other_copies_alone() {
        let room = Room::new("move");
        let old = room.menu(r"old\Velocity-Windows-x64.exe");
        let new = room.menu(r"new\velocity-ui.exe");
        new.repair().unwrap();
        assert_eq!(new.state(), State::Off, "Repairing must not turn it on");
        old.enable().unwrap();
        new.repair().unwrap();
        assert_eq!(new.state(), State::Elsewhere(old.exe.clone()));
        std::fs::remove_file(&old.exe).unwrap();
        new.repair().unwrap();
        assert!(same(&new.owner().unwrap(), &new.exe));
        assert!(!new.classes.dump().join("\n").contains(r"\old\"), "An old link is left");
        // An update of the same file writes its entries again.
        new.classes.at(HOME).set("Version", "0.0.1").unwrap();
        new.classes.at(r"Directory\shell").at(ENTRY).delete().unwrap();
        new.repair().unwrap();
        assert_eq!(new.classes.at(r"Directory\shell").at(ENTRY).text("MUIVerb").as_deref(), Some("Velocity"));
        new.disable().unwrap();
        assert!(new.classes.dump().is_empty());
    }
}
