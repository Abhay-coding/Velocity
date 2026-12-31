//! A download is a second file. When Velocity is already on this PC, the new file takes the place of that one,
//! so that there is one Velocity with one set of settings.
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::Command,
    sync::{atomic::{AtomicBool, Ordering}, Arc},
    time::{Duration, Instant},
};

use slint::ComponentHandle;

use crate::{app_icon, default_explorer::version, desktop_appearance, integration, options, words::say, Theme, UpdateWindow};

/// Starts a copy that was asked to stay on its own.
pub(crate) const SEPARATE: &str = "--separate";
/// Starts the Velocity that is in use after this window. It has nothing to ask.
pub(crate) const UPDATED: &str = "--updated";
const SETTINGS: &str = "appearance.toml";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Age {
    /// The one on this PC is older.
    Older,
    Same,
    Newer,
}

#[derive(Debug, Eq, PartialEq)]
struct Found {
    exe: PathBuf,
    age: Age,
}

fn same_file(one: &Path, other: &Path) -> bool {
    let real = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_owned());
    real(one).as_os_str().eq_ignore_ascii_case(real(other).as_os_str())
}

fn same_content(one: &Path, other: &Path) -> io::Result<bool> {
    use std::io::Read;
    let (one, other) = (fs::File::open(one)?, fs::File::open(other)?);
    let size = one.metadata()?.len();
    if size != other.metadata()?.len() {
        return Ok(false);
    }
    let (mut one, mut other) = (one, other);
    let (mut left, mut right) = (vec![0; 1 << 20], vec![0; 1 << 20]);
    let mut rest = size;
    while rest > 0 {
        let part = rest.min(1 << 20) as usize;
        one.read_exact(&mut left[..part])?;
        other.read_exact(&mut right[..part])?;
        if left[..part] != right[..part] {
            return Ok(false);
        }
        rest -= part as u64;
    }
    Ok(true)
}

/// How old `other` is beside `exe`. Within one version the date decides, unless both are the same file.
fn age(other: &Path, exe: &Path) -> Age {
    use std::cmp::Ordering;
    let changed = |path: &Path| path.metadata().and_then(|data| data.modified()).ok();
    match version(other).cmp(&version(exe)) {
        Ordering::Less => Age::Older,
        Ordering::Greater => Age::Newer,
        Ordering::Equal if same_content(other, exe).unwrap_or(true) => Age::Same,
        Ordering::Equal if changed(other) < changed(exe) => Age::Older,
        Ordering::Equal => Age::Newer,
    }
}

/// The Velocity that is already in use: behind an icon that Velocity made, or beside this file with its settings.
/// A download often stays beside the Velocity that it updated, so without an icon only an older one counts there.
/// `separate` says that this folder has a copy that was asked to stay on its own.
fn find(exe: &Path, icons: impl IntoIterator<Item = PathBuf>, separate: bool, is_velocity: impl Fn(&Path) -> bool) -> Option<Found> {
    let home = exe.parent()?;
    let icons: Vec<_> = icons.into_iter().collect();
    if icons.iter().any(|icon| same_file(icon, exe)) {
        return None;
    }
    let program = |path: &Path| path.extension().is_some_and(|kind| kind.eq_ignore_ascii_case("exe")) && path.is_file() && !same_file(path, exe);
    let mut beside: Vec<_> = if home.join(SETTINGS).is_file() {
        fs::read_dir(home).into_iter().flatten().flatten().map(|item| item.path())
            .filter(|path| path.file_name().is_some_and(|name| name.to_string_lossy().to_lowercase().starts_with("velocity")))
            .filter(|path| program(path) && is_velocity(path))
            .collect()
    } else {
        Vec::new()
    };
    let icons: Vec<_> = icons.into_iter().filter(|path| program(path)).collect();
    let found = |path: PathBuf| Found { age: age(&path, exe), exe: path };
    // The one with the icon, or the newest.
    let has_icon = |path: &Path| icons.iter().any(|icon| same_file(icon, path));
    beside.sort_by_key(|path| (has_icon(path), version(path)));
    beside.into_iter().rev().map(|path| (has_icon(&path), found(path))).find(|(has_icon, found)| *has_icon || found.age == Age::Older)
        .map(|(_, found)| found)
        .or_else(|| icons.iter().find(|_| !separate).cloned().map(found))
}

/// Windows lets nobody write to a program that runs.
fn runs(exe: &Path) -> bool {
    const ERROR_SHARING_VIOLATION: i32 = 32;
    fs::OpenOptions::new().write(true).open(exe).is_err_and(|error| error.raw_os_error() == Some(ERROR_SHARING_VIOLATION))
}

/// Puts a copy of `new` in the place of `old`. Until the last moment the old one stays whole.
fn replace(old: &Path, new: &Path) -> io::Result<()> {
    let mut name = old.file_name().ok_or(io::ErrorKind::InvalidInput)?.to_owned();
    name.push(".new");
    let ready = old.with_file_name(name);
    let done = (|| {
        fs::copy(new, &ready)?;
        fs::File::options().write(true).open(&ready)?.sync_all()?;
        fs::rename(&ready, old)
    })();
    if done.is_err() {
        let _ = fs::remove_file(&ready);
    }
    done
}

/// Waits until the old one has ended, and then replaces it. False when it was called off.
fn update(old: &Path, new: &Path, stop: &AtomicBool, waits: impl Fn()) -> io::Result<bool> {
    let (started, mut told) = (Instant::now(), false);
    while runs(old) {
        if stop.load(Ordering::Acquire) {
            return Ok(false);
        }
        if !told && started.elapsed() > Duration::from_secs(4) {
            told = true;
            waits();
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if stop.load(Ordering::Acquire) {
        return Ok(false);
    }
    replace(old, new)?;
    Ok(true)
}

fn number(exe: &Path) -> String {
    version(exe).map(|all| format!("{}.{}.{}", all >> 48, all >> 32 & 0xFFFF, all >> 16 & 0xFFFF)).unwrap_or_default()
}

/// Call for a plain start of a file that is not running yet. True when another Velocity goes on in its place.
pub(crate) fn begin() -> anyhow::Result<bool> {
    let plain = std::env::args_os().len() == 1;
    if !plain || cfg!(debug_assertions) || cfg!(feature = "desktop-acceptance") {
        return Ok(false);
    }
    let exe = std::env::current_exe()?;
    // An installed Velocity is replaced by its own setup.
    if velocity_core::Config::settings_directory()? != exe.parent().unwrap_or(Path::new("")) {
        return Ok(false);
    }
    let separate = options::is_separate(&exe.with_file_name(SETTINGS));
    match find(&exe, app_icon::leads(), separate, app_icon::is_velocity) {
        Some(found) => ask(exe, found),
        None => Ok(false),
    }
}

/// The window. Whatever is chosen, this process ends afterwards.
fn ask(exe: PathBuf, found: Found) -> anyhow::Result<bool> {
    options::use_language(&found.exe.with_file_name(SETTINGS));
    let ui = UpdateWindow::new()?;
    let weak = ui.as_weak();
    let _appearance = desktop_appearance::watch(move |appearance| {
        if let Some(ui) = weak.upgrade() { appearance.apply(&ui.global::<Theme>()); }
    });
    paint(&ui, &found, &exe);

    let stop = Arc::new(AtomicBool::new(false));
    let (weak, own) = (ui.as_weak(), exe.clone());
    ui.on_separate(move || {
        let Some(ui) = weak.upgrade() else { return };
        integration::release();
        leave(&ui, Command::new(&own).arg(SEPARATE));
    });
    let (weak, halt) = (ui.as_weak(), stop.clone());
    let worker = std::rc::Rc::new(std::cell::RefCell::new(None::<std::thread::JoinHandle<()>>));
    let running = worker.clone();
    ui.on_accept(move || {
        let Some(ui) = weak.upgrade() else { return };
        let old = found.exe.clone();
        if found.age != Age::Older {
            return leave(&ui, Command::new(&old).arg(UPDATED));
        }
        if ui.get_busy() {
            return;
        }
        ui.set_busy(true);
        ui.set_problem("".into());
        ui.set_note(say("Updating…", &[]).into());
        let (weak, new, stop) = (ui.as_weak(), exe.clone(), halt.clone());
        *running.borrow_mut() = Some(std::thread::spawn(move || {
            // Older versions do not know this request. They are waited for.
            if runs(&old) {
                let _ = integration::ask_to_quit(&old);
            }
            let waiting = weak.clone();
            let done = update(&old, &new, &stop, || {
                let _ = waiting.upgrade_in_event_loop(|ui| ui.set_note(say("Velocity is still open. Right-click its icon near the clock and choose Quit. The update then goes on by itself.", &[]).into()));
            });
            let _ = weak.upgrade_in_event_loop(move |ui| match done {
                Ok(true) => leave(&ui, Command::new(&old).arg(UPDATED)),
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(%error, "The update failed");
                    ui.set_busy(false);
                    ui.set_note("".into());
                    ui.set_problem(say("The update did not work, and your Velocity is as it was. {}", &[&error]).into());
                }
            });
        }));
    });
    ui.run()?;
    stop.store(true, Ordering::Release);
    // A copy that is being made ends first, so nothing half stays behind.
    if let Some(worker) = worker.borrow_mut().take() {
        let _ = worker.join();
    }
    Ok(true)
}

fn paint(ui: &UpdateWindow, found: &Found, exe: &Path) {
    let (theirs, ours) = (number(&found.exe), number(exe));
    let (heading, text, button) = match found.age {
        Age::Older if theirs.is_empty() || theirs == ours => ("Update Velocity?", say("Velocity is already on this PC. This newer one takes its place. Your settings, tabs and icons stay.", &[]), "Update"),
        Age::Older => ("Update Velocity?", say("Version {} is already on this PC. Version {} takes its place. Your settings, tabs and icons stay.", &[&theirs, &ours]), "Update"),
        Age::Same => ("Velocity is already on this PC", say("You have this version already, so there is nothing to update.", &[]), "Open Velocity"),
        Age::Newer => ("Velocity is already on this PC", say("You have a newer version than this file, so there is nothing to update.", &[]), "Open Velocity"),
    };
    ui.set_heading(say(heading, &[]).into());
    ui.set_message(text.into());
    ui.set_place(found.exe.to_string_lossy().as_ref().into());
    ui.set_accept_text(say(button, &[]).into());
    ui.set_separate_text(say("Keep both", &[]).into());
    ui.set_cancel_text(say("Cancel", &[]).into());
}

fn leave(ui: &UpdateWindow, next: &mut Command) {
    match next.spawn() {
        Ok(_) => drop(ui.hide()),
        Err(error) => {
            ui.set_busy(false);
            ui.set_problem(say("Velocity could not be opened. {}", &[&error]).into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder with made-up programs, the later ones newer.
    fn made(names: &[&str]) -> (tempfile::TempDir, Vec<PathBuf>) {
        let root = tempfile::tempdir().unwrap();
        let start = std::time::SystemTime::now() - Duration::from_secs(1000);
        let files = names.iter().enumerate().map(|(index, name)| {
            let path = root.path().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, format!("program {index}")).unwrap();
            fs::File::options().write(true).open(&path).unwrap().set_modified(start + Duration::from_secs(index as u64)).unwrap();
            path
        }).collect();
        (root, files)
    }

    #[test]
    fn a_download_finds_the_velocity_that_is_in_use() {
        let (root, files) = made(&["Apps/Velocity-Windows-x64.exe", "Downloads/Velocity-Windows-x64.exe", "Downloads/Velocity-Windows-x64 (1).exe", "Downloads/velocity notes.exe"]);
        let find = |exe: &Path, icon: Option<&PathBuf>, separate| find(exe, icon.cloned(), separate, |path| !path.ends_with("velocity notes.exe"));
        // Through its icon.
        assert_eq!(find(&files[1], Some(&files[0]), false), Some(Found { exe: files[0].clone(), age: Age::Older }));
        assert_eq!(find(&files[0], Some(&files[1]), false), Some(Found { exe: files[1].clone(), age: Age::Newer }));
        // Nothing is known about a first one, one that was asked to stay, and itself.
        assert_eq!(find(&files[1], None, false), None);
        assert_eq!(find(&files[1], Some(&files[0]), true), None);
        assert_eq!(find(&files[1], Some(&files[1]), false), None);
        assert_eq!(find(&files[1], Some(&root.path().join("gone.exe")), false), None);
        // Beside it, once that one has settings. This also holds for a folder with a separate copy.
        fs::write(root.path().join("Downloads").join(SETTINGS), "").unwrap();
        for separate in [false, true] {
            assert_eq!(find(&files[2], Some(&files[0]), separate), Some(Found { exe: files[1].clone(), age: Age::Older }));
        }
        fs::copy(&files[1], &files[2]).unwrap();
        // The download still lies beside the Velocity that it updated. Neither asks, unless an icon tells which is which.
        assert_eq!(find(&files[1], None, false), None);
        assert_eq!(find(&files[2], None, false), None);
        assert_eq!(find(&files[1], Some(&files[1]), false), None);
        assert_eq!(find(&files[2], Some(&files[1]), false), Some(Found { exe: files[1].clone(), age: Age::Same }));
        // The next download lies there, and the Velocity in use is opened.
        fs::write(&files[2], "the next one").unwrap();
        assert_eq!(find(&files[1], None, true), None);
        assert_eq!(find(&files[1], Some(&files[1]), false), None);
        assert_eq!(find(&files[2], None, true).unwrap().age, Age::Older);
    }

    #[test]
    fn an_update_takes_the_place_of_the_old_file_and_leaves_nothing_else() {
        let (root, files) = made(&["Apps/Velocity.exe", "Downloads/Velocity.exe"]);
        fs::write(root.path().join("Apps").join(SETTINGS), "swipe = false").unwrap();
        assert!(update(&files[0], &files[1], &AtomicBool::new(false), || panic!("Nothing to wait for")).unwrap());
        assert_eq!(fs::read(&files[0]).unwrap(), b"program 1");
        assert_eq!(fs::read(&files[1]).unwrap(), b"program 1");
        assert_eq!(fs::read_to_string(root.path().join("Apps").join(SETTINGS)).unwrap(), "swipe = false");
        assert_eq!(fs::read_dir(root.path().join("Apps")).unwrap().count(), 2);
        // Without the new file the old one stays.
        assert!(replace(&files[0], &root.path().join("gone.exe")).is_err());
        assert_eq!(fs::read(&files[0]).unwrap(), b"program 1");
        assert_eq!(fs::read_dir(root.path().join("Apps")).unwrap().count(), 2);
    }

    #[test]
    fn an_update_waits_for_a_running_program_and_can_be_called_off() {
        let (_root, files) = made(&["Apps/Velocity.exe", "Downloads/Velocity.exe"]);
        // A program that waits a moment and ends by itself.
        let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/ping.exe");
        fs::copy(system, &files[0]).unwrap();
        let run = |count: &str| Command::new(&files[0]).args(["-n", count, "127.0.0.1"]).stdout(std::process::Stdio::null()).spawn().unwrap();
        let mut first = run("30");
        assert!(runs(&files[0]));
        assert!(!update(&files[0], &files[1], &AtomicBool::new(true), || {}).unwrap());
        assert_ne!(fs::read(&files[0]).unwrap(), b"program 1");
        let _ = first.kill();
        let _ = first.wait();
        let mut second = run("3");
        assert!(update(&files[0], &files[1], &AtomicBool::new(false), || {}).unwrap());
        assert!(second.try_wait().unwrap().is_some(), "It was replaced while it ran");
        assert_eq!(fs::read(&files[0]).unwrap(), b"program 1");
    }
}
