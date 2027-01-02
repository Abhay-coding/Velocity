//! Velocity as the place to choose files for other apps. When an app opens its file window, that window stays out of
//! sight, the workspace opens with a bar at the bottom, and the choice goes back into the app's own window.
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use slint::ComponentHandle;
use windows_sys::Win32::Foundation::HWND;

mod dialog;
#[cfg(feature = "desktop-acceptance")]
pub(crate) mod trial;

pub(crate) use dialog::guard;
use dialog::{Catcher, Dialog, Kind};

use crate::{window_placement as placement, workspace::Browser, PickDesk, SearchBar};

/// How long the app may take to close its window, before it is shown with whatever it has to say.
const ACCEPT: Duration = Duration::from_secs(3);

struct Request {
    dialog: Dialog,
    /// Velocity was open before and stays open after.
    stays: bool,
    several: Option<bool>,
    answered: Option<Instant>,
    /// The name that the app proposes.
    proposed: String,
    moving: Option<Move>,
    asked: Instant,
    /// Follows the window while it waits for an answer.
    _timer: slint::Timer,
}

/// The app's window goes to a folder and keeps its proposed name.
struct Move {
    folder: PathBuf,
    since: Instant,
    /// A window that is in the folder already does nothing. It goes to another one first.
    around: bool,
    went_around: bool,
}

thread_local! {
    static DESK: RefCell<Option<(slint::Weak<SearchBar>, Browser)>> = const { RefCell::new(None) };
    static CATCHER: RefCell<Option<Catcher>> = const { RefCell::new(None) };
    static REQUEST: RefCell<Option<Request>> = const { RefCell::new(None) };
    static LAST_FOLDER: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

pub(crate) fn wire(ui: &SearchBar, browser: &Browser) {
    DESK.set(Some((ui.as_weak(), browser.clone())));
    let desk = ui.global::<PickDesk>();
    desk.on_cancel(|| answer(None));
    desk.on_accept(|| {
        if let Err(problem) = accept() { complain(&problem); }
    });
}

/// Starts or stops taking file windows of other apps.
pub(crate) fn listen(on: bool) {
    if !on {
        drop(CATCHER.take());
        return;
    }
    if CATCHER.with_borrow(Option::is_some) {
        return;
    }
    let found = |dialog: Dialog| {
        #[cfg(feature = "desktop-acceptance")]
        let asked = trial::later;
        if slint::invoke_from_event_loop(move || asked(dialog)).is_err() { dialog.give_back(); }
    };
    match Catcher::start(suits, found) {
        Ok(catcher) => CATCHER.set(Some(catcher)),
        Err(error) => tracing::warn!(%error, "Could not watch for the file windows of apps"),
    }
}

fn minimized(window: HWND) -> bool {
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsIconic(window) != 0 }
}

fn suits(window: HWND) -> bool {
    #[cfg(feature = "desktop-acceptance")]
    return trial::suits(window);
    #[cfg(not(feature = "desktop-acceptance"))]
    return dialog::requester(window) != std::process::id();
}

fn active() -> bool {
    REQUEST.with_borrow(|request| request.as_ref().is_some_and(|request| request.answered.is_none()))
}

fn desk() -> Option<(SearchBar, Browser)> {
    DESK.with_borrow(|desk| desk.as_ref().and_then(|(ui, browser)| Some((ui.upgrade()?, browser.clone()))))
}

fn complain(problem: &str) {
    if let Some((ui, _)) = desk() { ui.global::<PickDesk>().set_problem(problem.into()); }
}

fn asked(dialog: Dialog) {
    let Some((ui, browser)) = desk().filter(|_| REQUEST.with_borrow(Option::is_none) && dialog.hidden()) else {
        return dialog.give_back();
    };
    let started = Instant::now();
    let stays = ui.window().is_visible() && !placement::window_handle(ui.window()).is_some_and(minimized);
    let app = app_name(dialog::requester(dialog.window));
    // Before the window asks for the keyboard, or the tour would take it along.
    crate::tour::close(&ui);
    ui.global::<crate::SettingsDesk>().set_open(false);
    crate::show_window_at(ui.clone_strong(), dialog::behind(dialog.window) as usize, if stays { Default::default() } else { velocity_core::config::SearchPlacement::ActiveMonitor });
    let folder = LAST_FOLDER.with_borrow(Clone::clone).filter(|folder| folder.is_dir()).or_else(crate::workspace::downloads_address);
    browser.browse(&ui, folder);

    let desk = ui.global::<PickDesk>();
    desk.set_kind(dialog.kind as i32);
    desk.set_app(app.into());
    desk.set_problem(Default::default());
    desk.set_wants(wants(&dialog.filter()).into());
    let proposed = if dialog.kind == Kind::Save { dialog.name() } else { String::new() };
    desk.set_name(proposed.as_str().into());
    desk.set_active(true);

    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(30), follow);
    REQUEST.set(Some(Request { dialog, stays, several: None, answered: None, proposed, moving: None, asked: started, _timer: timer }));
    if dialog.kind == Kind::Open {
        std::thread::spawn(move || {
            // The whole value, not its window alone, is what may move to the thread.
            let dialog = dialog;
            let several = dialog.several();
            let _ = slint::invoke_from_event_loop(move || REQUEST.with_borrow_mut(|request| {
                if let Some(request) = request.as_mut().filter(|request| request.dialog == dialog) {
                    request.several = several;
                    if let Some((ui, _)) = self::desk() { ui.global::<PickDesk>().set_several(several.unwrap_or(false)); }
                }
            }));
        });
    }
    desk.set_several(false);
    tracing::debug!(after = ?started.elapsed(), "Choosing for another app");
}

/// "All files" says nothing that the person has to know.
fn wants(filter: &str) -> String {
    let filter = filter.trim();
    let every = filter.contains("*.*") || !filter.contains('.');
    if every { String::new() } else { filter.to_owned() }
}

/// Looks after the app's window while the person chooses, and after the answer.
fn follow() {
    dialog::pulse();
    let Some((dialog, answered, asked)) = REQUEST.with_borrow(|request| request.as_ref().map(|request| (request.dialog, request.answered, request.asked))) else { return };
    let Some((ui, browser)) = desk() else { return };
    if !dialog.open() {
        return finish();
    }
    if !dialog.hidden() {
        // It was shown again, so the person answers there.
        finish();
        return dialog.bring_forward();
    }
    if let Some(answered) = answered {
        if REQUEST.with_borrow_mut(|request| request.as_mut().is_some_and(|request| travel(request))) {
            return;
        }
        let speaks = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetLastActivePopup(dialog.window) } != dialog.window;
        if speaks || answered.elapsed() > ACCEPT {
            finish();
            dialog.give_back();
            dialog.bring_forward();
        }
        return;
    }
    // Escape in the search, the close button and the shortcut all hide the window.
    if !ui.window().is_visible() {
        return answer(None);
    }
    ui.global::<PickDesk>().set_chosen(browser.chosen_count() as i32);
    // A click on the waiting app brings its hidden window forward.
    let front = placement::foreground_window();
    if front == dialog.window as usize && asked.elapsed() > Duration::from_millis(60) {
        if let Some(window) = placement::window_handle(ui.window()) {
            if minimized(window) { unsafe { windows_sys::Win32::UI::WindowsAndMessaging::ShowWindow(window, windows_sys::Win32::UI::WindowsAndMessaging::SW_RESTORE) }; }
            crate::bring_forward(window);
        }
    }
}

/// True when the app's window got its next step.
fn travel(request: &mut Request) -> bool {
    let Some(travel) = &mut request.moving else { return false };
    let go = |folder: &Path| { request.dialog.accept(&dialog::written(&[folder.join("")])); };
    // Windows puts the proposed name back as soon as the folder is open.
    if request.dialog.holds(&request.proposed) {
        if travel.around {
            travel.around = false;
            go(&travel.folder);
        } else {
            request.moving = None;
            request.dialog.confirm();
        }
    } else if !travel.went_around && travel.since.elapsed() > Duration::from_millis(400) {
        (travel.around, travel.went_around) = (true, true);
        go(travel.folder.parent().unwrap_or(&std::env::temp_dir()));
    } else {
        return false;
    }
    request.answered = Some(Instant::now());
    true
}

fn finish() {
    let Some(request) = REQUEST.take() else { return };
    if let Some((ui, _)) = desk() {
        ui.global::<PickDesk>().set_active(false);
        if !request.stays { let _ = ui.hide(); }
    }
}

/// Gives the app its answer. Without one, the app hears that the person canceled.
fn answer(name: Option<Vec<u16>>) {
    let Some(dialog) = REQUEST.with_borrow(|request| request.as_ref().filter(|request| request.answered.is_none()).map(|request| request.dialog)) else { return };
    let took = match &name {
        Some(name) => dialog.accept(name),
        None => { dialog.cancel(); true }
    };
    if !took {
        finish();
        dialog.give_back();
        return dialog.bring_forward();
    }
    // Windows then returns to the app by itself when its file window closes.
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::SetForegroundWindow(dialog.window) };
    let stays = REQUEST.with_borrow_mut(|request| request.as_mut().is_none_or(|request| { request.answered = Some(Instant::now()); request.stays }));
    if let Some((ui, _)) = desk() {
        ui.global::<PickDesk>().set_active(false);
        if !stays { let _ = ui.hide(); }
    }
}

fn give(paths: &[PathBuf]) {
    if let Some(folder) = paths.first().and_then(|path| path.parent()) { LAST_FOLDER.set(Some(folder.to_owned())); }
    answer(Some(dialog::written(paths)));
}

/// What the person opens goes to the app that waits for a file. Otherwise it opens as always.
pub(crate) fn choose(path: &Path) -> bool {
    if !active() {
        return false;
    }
    let picked = desk().map(|(_, browser)| browser.picked().items).unwrap_or_default();
    // Enter with several marked files means all of them.
    let paths = if picked.len() > 1 && picked.iter().any(|(item, _)| item == path) { picked } else { vec![(path.to_owned(), false)] };
    if let Err(problem) = offer(paths) { complain(&problem); }
    true
}

/// Files in an archive or on a phone have no address that an app could open.
pub(crate) fn refuses() -> bool {
    let refuses = active();
    if refuses { complain("Copy this file to a folder on the PC first. Then the app can open it."); }
    refuses
}

fn offer(items: Vec<(PathBuf, bool)>) -> Result<(), String> {
    let (kind, several) = REQUEST.with_borrow(|request| request.as_ref().map(|request| (request.dialog.kind, request.several))).ok_or("No app is waiting any more.")?;
    if kind == Kind::Folder {
        return Err("This app asks for a folder.".into());
    }
    if items.iter().any(|(_, folder)| *folder) {
        return Err("This app asks for files. Open the folder and choose them there.".into());
    }
    if items.len() > 1 && (kind == Kind::Save || several == Some(false)) {
        return Err("This app takes one file at a time.".into());
    }
    give(&items.into_iter().map(|(path, _)| path).collect::<Vec<_>>());
    Ok(())
}

/// The button of the bar.
fn accept() -> Result<(), String> {
    let (ui, browser) = desk().ok_or("No app is waiting any more.")?;
    let kind = REQUEST.with_borrow(|request| request.as_ref().filter(|request| request.answered.is_none()).map(|request| request.dialog.kind)).ok_or("No app is waiting any more.")?;
    let picked = browser.picked();
    match kind {
        Kind::Open => match picked.items.as_slice() {
            [] => Err("Select a file first.".into()),
            [(_, true)] => { ui.invoke_open_row(ui.get_selected_row()); Ok(()) }
            _ => offer(picked.items),
        },
        Kind::Save => {
            let name = ui.global::<PickDesk>().get_name();
            let name = name.trim();
            if let Some(problem) = name_problem(name) {
                return Err(problem.into());
            }
            let folder = picked.folder.ok_or("Open a folder on this PC to save in.")?;
            // Windows hides the ending of a proposed name and only knows it while nobody writes the name again.
            // So an untouched name stays, and the app's window only goes to the folder.
            let untouched = REQUEST.with_borrow_mut(|request| request.as_mut().is_some_and(|request| {
                request.moving = (request.proposed == name).then(|| Move { folder: folder.clone(), since: Instant::now(), around: false, went_around: false });
                request.moving.is_some()
            }));
            if untouched {
                LAST_FOLDER.set(Some(folder.clone()));
                answer(Some(dialog::written(&[folder.join("")])));
            } else {
                give(&[folder.join(name)]);
            }
            Ok(())
        }
        Kind::Folder => {
            let folder = match picked.items.as_slice() {
                [(folder, true)] => folder.clone(),
                [] | [(_, false)] => picked.folder.ok_or("Open or select a folder on this PC.")?,
                _ => return Err("Select one folder.".into()),
            };
            LAST_FOLDER.set(folder.parent().map(Path::to_owned));
            answer(Some(dialog::written(&[folder])));
            Ok(())
        }
    }
}

/// The name has to stay in the folder on screen.
fn name_problem(name: &str) -> Option<&'static str> {
    if name.is_empty() {
        Some("Enter a file name.")
    } else if name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|']) || name.chars().any(char::is_control) {
        Some("A file name cannot contain / \\ : * ? \" < > or |")
    } else if name.ends_with('.') {
        Some("A file name cannot end with a dot.")
    } else {
        None
    }
}

/// "Google Chrome" rather than chrome.exe.
fn app_name(pid: u32) -> String {
    let Some(exe) = app_path(pid) else { return "another app".into() };
    crate::app_icon::described(&exe).unwrap_or_else(|| exe.file_stem().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default())
}

fn app_path(pid: u32) -> Option<PathBuf> {
    use windows_sys::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION};
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let mut path = [0u16; 1024];
        let mut length = path.len() as u32;
        let known = QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut length) != 0;
        dialog::close(process);
        known.then(|| PathBuf::from(String::from_utf16_lossy(&path[..length as usize])))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_file_stays_in_the_folder_on_screen() {
        assert_eq!(name_problem("résumé, 1.txt"), None);
        for name in ["", ".", "..", r"..\escape", "C:other", "bad/leaf", "name.", "one\ntwo", "a\"b"] {
            assert!(name_problem(name).is_some(), "{name:?}");
        }
    }

    #[test]
    fn only_a_real_filter_is_told() {
        assert_eq!(wants("All Files (*.*)"), "");
        assert_eq!(wants("All Files"), "");
        assert_eq!(wants(" Pictures (*.png;*.jpg) "), "Pictures (*.png;*.jpg)");
    }
}
