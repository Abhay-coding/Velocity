//! Velocity in the place of File Explorer: folders, drives and Windows+E open here. Only for this user, only when
//! the user says so, and turning it off puts back what was there.
use std::{cell::RefCell, path::{Path, PathBuf}, rc::Rc};

use anyhow::{Context, Result};
use slint::ComponentHandle;

use crate::{folder_key::Catcher, explorer_menu::registry::{self, Key}, options, tour::{self, First}, SearchBar, SettingsDesk, WelcomeDesk};

/// Followed by the folder. Without one, This PC opens.
pub(crate) const BROWSE: &str = "--browse";
pub(crate) const REVEAL: &str = "--reveal";
const FILE_VERB: &str = "Velocity.Reveal";
/// The entry in the menus of Windows, and the place where Velocity remembers what was there.
const VERB: &str = "Velocity.Folders";
const PLACES: [&str; 2] = ["Directory", "Drive"];
/// What Windows+E starts.
const NEW_WINDOW: &str = r"CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}";
const NEW_WINDOW_COMMAND: &str = r"shell\opennewwindow\command";
const DELEGATE: &str = "DelegateExecute";
/// Where the earlier delegate of the new window is kept: NO_DELEGATE, or "=" and its text.
const OLD_DELEGATE: &str = "NewWindowDelegate";
const NO_DELEGATE: &str = "none";

#[derive(Debug, Eq, PartialEq)]
enum State {
    Off,
    On,
    /// Chosen, but Windows holds only a part of it or something else for the rest.
    Broken,
    /// Another program, by its name.
    Elsewhere(String),
}

struct Door {
    classes: Key,
    exe: PathBuf,
}

impl Door {
    fn here() -> Result<Self> {
        Ok(Self { classes: Key::user(r"Software\Classes"), exe: std::env::current_exe()? })
    }

    fn home(&self) -> Key {
        self.classes.at(VERB)
    }

    fn owner(&self) -> Option<PathBuf> {
        self.home().text("Executable").map(PathBuf::from)
    }

    fn state(&self) -> State {
        let shell = self.classes.at("Directory").at("shell");
        match shell.text("").filter(|verb| !verb.is_empty() && !verb.eq_ignore_ascii_case("none")) {
            Some(verb) if verb == VERB => match self.owner() {
                Some(owner) if owner.is_file() && !same(&owner, &self.exe) => State::Elsewhere(owner.display().to_string()),
                _ if self.whole() => State::On,
                _ => State::Broken,
            },
            Some(verb) => {
                let command = shell.at(&verb).at("command").text("").unwrap_or_default();
                let program = command.trim_start_matches('"').split(['"', '%']).next().unwrap_or_default().trim().to_owned();
                let name = Path::new(&program).file_stem().map(|name| name.to_string_lossy().into_owned());
                State::Elsewhere(name.filter(|name| !name.is_empty()).unwrap_or(verb))
            }
            None => State::Off,
        }
    }

    /// Folders, drives and the new window all start this copy.
    fn whole(&self) -> bool {
        let Some(exe) = self.exe.to_str() else { return false };
        let window = self.classes.at(NEW_WINDOW).at(NEW_WINDOW_COMMAND);
        PLACES.into_iter().all(|place| {
            let shell = self.classes.at(place).at("shell");
            shell.text("").as_deref() == Some(VERB) && shell.at(VERB).at("command").text("") == Some(folder_command(exe))
        }) && window.text("") == Some(window_command(exe)) && window.text(DELEGATE).as_deref() == Some("")
    }

    /// Folders open in Velocity, in this copy or in another one.
    fn velocity(&self) -> bool {
        self.classes.at("Directory").at("shell").text("").as_deref() == Some(VERB)
    }

    fn enable(&self) -> Result<()> {
        self.write().inspect_err(|_| {
            let _ = self.disable();
        })?;
        registry::announce();
        Ok(())
    }

    fn install_reveal(&self, exe: &str) -> Result<()> {
        let entry = self.classes.at("*").at("shell").at(FILE_VERB);
        entry.set("", "Show in folder with Velocity")?;
        entry.set("Icon", &format!("\"{exe}\",0"))?;
        entry.set("MultiSelectModel", "Single")?;
        entry.at("command").set("", &format!("\"{exe}\" {REVEAL} \"%1\""))
    }

    fn write(&self) -> Result<()> {
        let exe = self.exe.to_str().context("Windows cannot start Velocity from this folder name")?;
        let home = self.home();
        // First, so that a change that was only made in part can still be undone.
        home.set("Executable", exe)?;
        for place in PLACES {
            let shell = self.classes.at(place).at("shell");
            match shell.text("") {
                Some(before) if before != VERB => home.set(place, &before)?,
                Some(_) => {}
                None => home.remove(place)?,
            }
            let entry = shell.at(VERB);
            entry.set("", "Open in Velocity")?;
            entry.set("Icon", &format!("\"{exe}\",0"))?;
            entry.at("command").set("", &folder_command(exe))?;
            shell.set("", VERB)?;
        }
        let window = self.classes.at(NEW_WINDOW).at(NEW_WINDOW_COMMAND);
        if !window.text("").is_some_and(|command| command.contains(BROWSE)) {
            home.set(OLD_DELEGATE, &window.text(DELEGATE).map_or(NO_DELEGATE.into(), |before| format!("={before}")))?;
        }
        match window.text("") {
            Some(before) if !before.contains(BROWSE) => home.set("NewWindow", &before)?,
            Some(_) => {}
            None => home.remove("NewWindow")?,
        }
        // Empty, or Windows would still ask File Explorer.
        window.set(DELEGATE, "")?;
        window.set("", &window_command(exe))?;
        self.install_reveal(exe)
    }

    /// Puts back what was there. A program that took over since then keeps its place.
    fn disable(&self) -> Result<()> {
        let home = self.home();
        for place in PLACES {
            let class = self.classes.at(place);
            let shell = class.at("shell");
            if shell.text("").as_deref() == Some(VERB) {
                match home.text(place) {
                    Some(before) => shell.set("", &before)?,
                    None => shell.remove("")?,
                }
            }
            shell.at(VERB).delete()?;
            shell.delete_empty();
            class.delete_empty();
        }
        let class = self.classes.at(NEW_WINDOW);
        let window = class.at(NEW_WINDOW_COMMAND);
        if window.text("").is_some_and(|command| command.contains(BROWSE)) {
            match home.text("NewWindow") {
                Some(before) => window.set("", &before)?,
                None => window.remove("")?,
            }
            match home.text(OLD_DELEGATE).as_deref() {
                Some(before) => match before.strip_prefix('=') {
                    Some(before) => window.set(DELEGATE, before)?,
                    None => window.remove(DELEGATE)?,
                },
                // Turned on before the delegate was kept. The earlier program needs the empty one.
                None if home.text("NewWindow").is_some() => {}
                None => window.remove(DELEGATE)?,
            }
        }
        for key in [window, class.at(r"shell\opennewwindow"), class.at("shell"), class, self.classes.at("CLSID")] {
            key.delete_empty();
        }
        let files = self.classes.at("*");
        let shell = files.at("shell");
        shell.at(FILE_VERB).delete()?;
        shell.delete_empty();
        files.delete_empty();
        home.delete()?;
        registry::announce();
        Ok(())
    }

    /// Velocity is portable, so its file can move. Folders must still open then. With `newest` an older copy
    /// hands over too, or an update in another folder would leave Windows with the old one.
    fn repair(&self, newest: bool) -> Result<()> {
        let Some(owner) = self.owner() else { return Ok(()) };
        if !self.velocity() {
            return Ok(());
        }
        if !owner.is_file() || (newest && (outdated(&owner, &self.exe) || (same(&owner, &self.exe) && !self.whole()))) {
            return self.enable();
        }
        // Upgrade an already opted-in portable copy without rewriting the saved defaults.
        if newest && self.state() == State::On && self.classes.at("*").at("shell").at(FILE_VERB).at("command").text("").is_none() {
            self.install_reveal(self.exe.to_str().context("Invalid executable path")?)?;
            registry::announce();
        }
        Ok(())
    }
}

fn folder_command(exe: &str) -> String {
    format!("\"{exe}\" {BROWSE} \"%1\"")
}

fn window_command(exe: &str) -> String {
    format!("\"{exe}\" {BROWSE}")
}

/// Whether `old` is an earlier Velocity than `new`: by its version, and by its date within one version.
pub(crate) fn outdated(old: &Path, new: &Path) -> bool {
    let age = |path: &Path| path.metadata().and_then(|data| data.modified()).ok().map(|time| (version(path), time));
    !same(old, new) && age(old).zip(age(new)).is_some_and(|(old, new)| old < new)
}

/// The version in the file of a program.
pub(crate) fn version(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW, VS_FIXEDFILEINFO};
    let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    unsafe {
        let size = GetFileVersionInfoSizeW(name.as_ptr(), std::ptr::null_mut());
        // Aligned for the numbers inside.
        let mut data = vec![0u32; (size as usize).div_ceil(4)];
        if size == 0 || GetFileVersionInfoW(name.as_ptr(), 0, size, data.as_mut_ptr().cast()) == 0 {
            return None;
        }
        let (mut info, mut length) = (std::ptr::null_mut(), 0);
        let found = VerQueryValueW(data.as_ptr().cast(), windows_sys::core::w!("\\"), &mut info, &mut length) != 0;
        if !found || info.is_null() || (length as usize) < size_of::<VS_FIXEDFILEINFO>() {
            return None;
        }
        let info = info.cast::<VS_FIXEDFILEINFO>().read_unaligned();
        Some(u64::from(info.dwFileVersionMS) << 32 | u64::from(info.dwFileVersionLS))
    }
}

/// The program to show a folder with, when folders belong to Velocity.
pub(crate) fn browser() -> Option<PathBuf> {
    if cfg!(feature = "desktop-acceptance") {
        return None;
    }
    Door::here().ok().filter(|door| door.state() == State::On).map(|door| door.exe)
}

/// Follow the same opt-in state displayed in Settings for Velocity-owned prompts.
pub(crate) fn picker_enabled() -> bool {
    browser().is_some()
}

/// Read the registered copy's setting from a separate acceptance process.
#[cfg(feature = "desktop-acceptance")]
pub(crate) fn registered_picker() -> bool {
    let Ok(mut door) = Door::here() else { return false };
    let Some(owner) = door.owner().filter(|path| path.is_file()) else { return false };
    door.exe = owner;
    door.state() == State::On
}

fn same(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

/// Windows writes the root of a drive as "C:\", where the last quote belongs to the name.
pub(crate) fn asked_folder(argument: &std::ffi::OsStr) -> PathBuf {
    let text = argument.to_string_lossy();
    // A file manager may pass Z: for a mapped root. Never resolve it against
    // the process's last working directory on that drive.
    if matches!(text.as_bytes(), [letter, b':'] if letter.is_ascii_alphabetic()) {
        return PathBuf::from(format!(r"{text}\"));
    }
    match text.strip_suffix('"') {
        Some(drive) => PathBuf::from(format!(r"{}\", drive.trim_end_matches('\\'))),
        None => PathBuf::from(argument),
    }
}

/// Runs in the background, because the registry can wait for the disk.
pub(crate) fn repair() {
    std::thread::spawn(|| {
        if let Err(error) = Door::here().and_then(|door| door.repair(!cfg!(debug_assertions))) {
            tracing::warn!(%error, "Could not repair opening folders");
        }
    });
}

/// The uninstaller calls this. Another copy keeps its place.
pub(crate) fn uninstall() {
    if let Ok(door) = Door::here() {
        if door.owner().is_some_and(|owner| same(&owner, &door.exe)) {
            let _ = door.disable();
        }
    }
}

fn turn(on: bool) -> Result<()> {
    // Tests drive the real buttons, and must leave this PC as it is.
    if cfg!(feature = "desktop-acceptance") {
        return Ok(());
    }
    let done = Door::here().and_then(|door| if on { door.enable() } else { door.disable() });
    follow();
    done
}

/// Runs when Windows+E is pressed, and what catches it.
type Answer = (Rc<dyn Fn()>, Option<Catcher>);

thread_local! {
    static ANSWER: RefCell<Option<Answer>> = const { RefCell::new(None) };
}

/// Windows+E opens folders here for as long as this Velocity runs and folders belong to Velocity.
pub(crate) fn answer_key(open: impl Fn() + 'static) {
    ANSWER.set(Some((Rc::new(open), None)));
    follow();
}

pub(crate) fn stop() {
    crate::file_requests::listen(false);
    ANSWER.take();
}

fn follow() {
    let wanted = !cfg!(feature = "desktop-acceptance") && Door::here().is_ok_and(|door| door.velocity());
    listen(wanted);
}

/// Starts or stops listening, whatever Windows has saved.
pub(crate) fn listen(on: bool) {
    let ended = ANSWER.with_borrow_mut(|answer| {
        let (_, catcher) = answer.as_mut()?;
        if on && catcher.is_none() {
            match Catcher::start(|| { let _ = slint::invoke_from_event_loop(pressed); }) {
                Ok(started) => *catcher = Some(started),
                Err(error) => tracing::warn!(%error, "Could not listen for Windows+E"),
            }
        }
        if on { None } else { catcher.take() }
    });
    drop(ended);
}

fn pressed() {
    let open = ANSWER.with_borrow(|answer| answer.as_ref().map(|(open, _)| open.clone()));
    if let Some(open) = open {
        open();
    }
}

pub(crate) fn refresh(ui: &SearchBar) {
    let state = Door::here().map_or(State::Off, |door| door.state());
    let sheet = ui.global::<SettingsDesk>();
    sheet.set_folders_broken(state == State::Broken);
    sheet.set_folder_key(ANSWER.with_borrow(|answer| answer.as_ref().is_some_and(|(_, catcher)| catcher.is_some())));
    sheet.set_folders(state == State::On);
    sheet.set_folders_elsewhere(match state {
        State::Elsewhere(name) => name.into(),
        _ => Default::default(),
    });
}

pub(crate) fn wire(ui: &SearchBar) {
    let weak = ui.as_weak();
    ui.global::<SettingsDesk>().on_open_folders_here(move |on| {
        let Some(ui) = weak.upgrade() else { return };
        let problem = turn(on).err().map(|error| format!("Windows did not save this. {error:#}"));
        // Newer versions of Windows pass Windows+E on only while Velocity runs. The switch says that it does this.
        if on && problem.is_none() && !cfg!(feature = "desktop-acceptance") && !ui.global::<SettingsDesk>().get_starts() {
            ui.global::<SettingsDesk>().invoke_start_with_windows(true);
        }
        refresh(&ui);
        if let Some(problem) = problem {
            ui.global::<SettingsDesk>().set_problem(problem.into());
        }
    });
    let weak = ui.as_weak();
    ui.global::<WelcomeDesk>().on_answer(move |yes| {
        let Some(ui) = weak.upgrade() else { return };
        let desk = ui.global::<WelcomeDesk>();
        if yes {
            if let Err(error) = turn(true) {
                desk.set_problem(format!("Windows did not save this. {error:#}").into());
                return;
            }
            if desk.get_ready() {
                ui.global::<SettingsDesk>().invoke_start_with_windows(true);
            }
            desk.set_done(true);
        } else {
            desk.set_open(false);
        }
        options::set_welcomed();
        refresh(&ui);
    });
}

pub(crate) fn first_start() -> First {
    let can_ask = Door::here().is_ok_and(|door| door.state() != State::On);
    tour::first_start(options::toured(), options::welcomed(), can_ask)
}

/// The tour and the question come once, on a start that shows the window.
pub(crate) fn welcome(ui: &SearchBar, first: First) {
    match first {
        First::Tour { asks } => tour::show(ui, asks),
        First::Question => ui.global::<WelcomeDesk>().set_open(true),
        First::Nothing => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Room(Key, tempfile::TempDir);
    impl Room {
        fn new(name: &str) -> Self {
            Self(Key::user(&format!(r"Software\Velocity-folders-test-{}-{name}", std::process::id())), tempfile::tempdir().unwrap())
        }
        fn door(&self, exe: &str) -> Door {
            let exe = self.1.path().join(exe);
            std::fs::write(&exe, "").unwrap();
            Door { classes: self.0.at("Classes"), exe }
        }
    }
    impl Drop for Room {
        fn drop(&mut self) {
            let _ = self.0.delete();
        }
    }

    #[test]
    fn folders_open_here_until_it_is_turned_off_and_nothing_stays() {
        let room = Room::new("clean");
        let door = room.door("Velocity.exe");
        door.classes.at("Keep").set("", "me").unwrap();
        let before = room.0.dump();
        assert_eq!(door.state(), State::Off);
        door.repair(true).unwrap();
        assert_eq!(room.0.dump(), before, "Nothing changes without a yes");
        door.enable().unwrap();
        door.enable().unwrap();
        assert_eq!((door.state(), door.velocity()), (State::On, true));
        for place in PLACES {
            let shell = door.classes.at(place).at("shell");
            assert_eq!(shell.text("").as_deref(), Some(VERB));
            assert!(shell.at(VERB).at("command").text("").unwrap().ends_with("Velocity.exe\" --browse \"%1\""));
        }
        assert!(door.classes.at(NEW_WINDOW).at(NEW_WINDOW_COMMAND).text("").unwrap().ends_with("Velocity.exe\" --browse"));
        door.disable().unwrap();
        assert_eq!(room.0.dump(), before);
        door.disable().unwrap();
        assert_eq!(room.0.dump(), before);
    }

    #[test]
    fn reveal_menu_follows_opt_in_and_upgrades_without_changing_file_defaults() {
        let room = Room::new("reveal");
        let door = room.door("Velocity portable.exe");
        let files = door.classes.at("*").at("shell");
        files.set("", "open").unwrap();
        let before = room.0.dump();
        let verb = files.at(FILE_VERB);
        door.repair(true).unwrap();
        assert_eq!(room.0.dump(), before);
        door.enable().unwrap();
        let enabled = room.0.dump();
        assert_eq!(files.text("").unwrap(), "open");
        assert_eq!(verb.at("command").text("").unwrap(), format!("\"{}\" --reveal \"%1\"", door.exe.display()));
        verb.delete().unwrap();
        door.repair(true).unwrap();
        assert_eq!(room.0.dump(), enabled);
        door.disable().unwrap();
        door.repair(true).unwrap();
        assert_eq!(room.0.dump(), before);
    }

    #[test]
    fn another_file_manager_gets_its_place_back() {
        let room = Room::new("other");
        let door = room.door("Velocity.exe");
        let shell = door.classes.at("Directory").at("shell");
        shell.set("", "openother").unwrap();
        shell.at("openother").at("command").set("", r#""C:\Apps\Other Files.exe" "%1""#).unwrap();
        let window = door.classes.at(NEW_WINDOW).at(NEW_WINDOW_COMMAND);
        window.set("", r"C:\Apps\Other.exe").unwrap();
        // Every way in which a program can have registered its delegate comes back.
        for delegate in [None, Some(""), Some("{00000000-0000-0000-0000-000000000001}")] {
            match delegate {
                Some(delegate) => window.set(DELEGATE, delegate).unwrap(),
                None => window.remove(DELEGATE).unwrap(),
            }
            let before = room.0.dump();
            door.enable().unwrap();
            assert_eq!(door.state(), State::On);
            door.enable().unwrap();
            door.disable().unwrap();
            assert_eq!(room.0.dump(), before, "{delegate:?}");
        }
        // Turned on by an earlier Velocity, which did not note the delegate.
        window.set(DELEGATE, "").unwrap();
        let earlier = room.0.dump();
        door.enable().unwrap();
        door.home().remove(OLD_DELEGATE).unwrap();
        door.disable().unwrap();
        assert_eq!(room.0.dump(), earlier);
        let before = room.0.dump();
        assert_eq!(door.state(), State::Elsewhere("Other Files".into()));
        assert!(!door.velocity());
        door.enable().unwrap();
        door.enable().unwrap();
        door.disable().unwrap();
        assert_eq!(room.0.dump(), before);
        // One that takes over later is not touched.
        door.enable().unwrap();
        shell.set("", "openother").unwrap();
        assert_eq!(door.state(), State::Elsewhere("Other Files".into()));
        door.disable().unwrap();
        assert_eq!(shell.text("").as_deref(), Some("openother"));
    }

    #[test]
    fn a_moved_velocity_repairs_the_link_and_a_second_copy_does_not_take_it() {
        let room = Room::new("moved");
        let (first, second) = (room.door("first.exe"), room.door("second.exe"));
        let date = |door: &Door, day: u64| {
            let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(day * 86_400);
            std::fs::File::options().write(true).open(&door.exe).unwrap().set_modified(time).unwrap();
        };
        date(&first, 2);
        date(&second, 1);
        first.enable().unwrap();
        second.repair(true).unwrap();
        assert_eq!(first.state(), State::On);
        assert!(second.velocity(), "Windows+E works in whichever copy runs");
        assert!(matches!(second.state(), State::Elsewhere(path) if path.ends_with("first.exe")));
        // An update in another folder takes over, and the old copy does not take it back.
        date(&second, 3);
        second.repair(false).unwrap();
        assert_eq!(first.state(), State::On);
        second.repair(true).unwrap();
        first.repair(true).unwrap();
        assert_eq!(second.state(), State::On);
        first.enable().unwrap();
        std::fs::remove_file(&first.exe).unwrap();
        second.repair(false).unwrap();
        assert_eq!((second.state(), second.owner().unwrap()), (State::On, second.exe.clone()));
    }

    #[test]
    fn a_part_that_is_missing_is_not_called_on_and_gets_repaired() {
        let room = Room::new("part");
        let door = room.door("Velocity.exe");
        let drive = door.classes.at("Drive").at("shell");
        let window = door.classes.at(NEW_WINDOW).at(NEW_WINDOW_COMMAND);
        let breaks: [&dyn Fn(); 3] = [&|| drive.set("", "none").unwrap(), &|| window.set("", "other.exe").unwrap(), &|| window.remove(DELEGATE).unwrap()];
        for harm in breaks {
            door.enable().unwrap();
            assert_eq!(door.state(), State::On);
            harm();
            assert_eq!(door.state(), State::Broken);
            door.repair(true).unwrap();
            assert_eq!(door.state(), State::On);
        }
    }

    #[test]
    fn a_program_tells_its_version() {
        let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("explorer.exe");
        // Windows calls its own files 6.2 for a program that does not say it knows Windows 10, as these tests.
        assert!(version(&system).is_some_and(|version| version >> 48 >= 6));
        assert_eq!(version(Path::new("no such file")), None);
        assert!(!outdated(&system, &system));
    }

    #[test]
    fn folders_arrive_as_windows_writes_them() {
        for (argument, folder) in [(r#"C:""#, r"C:\"), (r"D:\Work\Plans", r"D:\Work\Plans"), (r"\\server\share", r"\\server\share")] {
            assert_eq!(asked_folder(argument.as_ref()), Path::new(folder));
        }
    }
}
