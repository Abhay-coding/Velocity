//! Velocity as the place to choose files for other apps. When an app opens its file window, that window stays out of
//! sight, the workspace opens with a bar at the bottom, and the choice goes back into the app's own window.
use std::{
    cell::RefCell,
    collections::HashMap,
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

use crate::{reveal, window_placement as placement, workspace::Browser, PickDesk, SearchBar};

/// Windows has enough to do right after the start.
const WARM_UP: Duration = Duration::from_secs(if cfg!(feature = "desktop-acceptance") { 1 } else { 4 });
/// How long the app may take to close its window, before it is shown with whatever it has to say.
const ACCEPT: Duration = Duration::from_secs(3);

/// How long the folder may take to appear before the window opens without it.
const PATIENCE: Duration = Duration::from_millis(200);

struct Request {
    dialog: Dialog,
    /// The program that asks.
    app: PathBuf,
    /// When the app's window was there in full. Until then it cannot take an answer.
    ready: Option<Instant>,
    /// The folder is there and waits to be drawn.
    listed: bool,
    /// The person sees Velocity.
    open: bool,
    /// Velocity was open before and stays open after.
    stays: bool,
    several: Option<bool>,
    answered: Option<Instant>,
    /// The name that the app proposes.
    proposed: String,
    moving: Option<Move>,
    asked: Instant,
    /// Follows the window while it waits for an answer.
    timer: slint::Timer,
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
    /// Where each program got its last file, as Windows remembers it too.
    static FOLDERS: RefCell<HashMap<PathBuf, PathBuf>> = RefCell::new(HashMap::new());
    static ICONS: RefCell<HashMap<PathBuf, slint::Image>> = RefCell::new(HashMap::new());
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
        Ok(catcher) => {
            CATCHER.set(Some(catcher));
            // Drawing for the first time takes longest, so that happens before anybody waits for it.
            slint::Timer::single_shot(WARM_UP, || {
                let waits = CATCHER.with_borrow(Option::is_some) && REQUEST.with_borrow(Option::is_none);
                if let Some((ui, _)) = desk().filter(|_| waits) { reveal::warm(&ui); }
            });
        }
        Err(error) => tracing::warn!(%error, "Could not watch for the file windows of apps"),
    }
}

/// A test build notes when each step of the opening was done.
#[cfg(feature = "desktop-acceptance")]
pub(crate) use trial::step;
#[cfg(not(feature = "desktop-acceptance"))]
pub(crate) fn step(_: &str) {}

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

/// Gets everything ready out of sight, while the app still prepares its own window.
fn asked(dialog: Dialog) {
    let Some((ui, browser)) = desk().filter(|_| REQUEST.with_borrow(Option::is_none) && dialog.hidden()) else {
        return dialog.give_back();
    };
    let started = Instant::now();
    step("asked");
    let stays = ui.window().is_visible() && !placement::window_handle(ui.window()).is_some_and(minimized);
    let app = app_path(dialog::requester(dialog.window)).unwrap_or_default();
    if !stays { reveal::hold(&ui); }
    // Before the window asks for the keyboard, or the tour would take it along.
    crate::tour::close(&ui);
    ui.global::<crate::SettingsDesk>().set_open(false);

    let desk = ui.global::<PickDesk>();
    desk.set_kind(dialog.kind as i32);
    desk.set_app(app_name(&app).into());
    desk.set_icon(Default::default());
    desk.set_problem(Default::default());
    desk.set_wants(Default::default());
    desk.set_name(Default::default());
    desk.set_chosen(0);
    desk.set_several(false);
    desk.set_slides(stays);
    desk.set_active(true);
    picture(&ui, &app);

    reveal::quietly(|| crate::set_up_window(&ui, dialog::behind(dialog.window) as usize, wish(stays)));
    step("window");
    let folder = FOLDERS.with_borrow(|folders| folders.get(&app).cloned()).or_else(|| LAST_FOLDER.with_borrow(Clone::clone));
    browser.browse(&ui, folder.filter(|folder| folder.is_dir()).or_else(crate::workspace::downloads_address));
    step("folder");

    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(5), follow);
    REQUEST.set(Some(Request { dialog, app, ready: None, listed: false, open: false, stays, several: None, answered: None, proposed: String::new(), moving: None, asked: started, timer }));
}

/// A window that is open already stays where it is.
fn wish(stays: bool) -> velocity_core::config::SearchPlacement {
    if stays { Default::default() } else { velocity_core::config::SearchPlacement::ActiveMonitor }
}

/// The app's window is there, so it can tell what it wants.
fn listen_to(dialog: Dialog) {
    let Some((ui, _)) = desk() else { return };
    let desk = ui.global::<PickDesk>();
    desk.set_kind(dialog.kind as i32);
    desk.set_wants(wants(&dialog.filter()).into());
    let proposed = if dialog.kind == Kind::Save { dialog.name() } else { String::new() };
    desk.set_name(proposed.as_str().into());
    REQUEST.with_borrow_mut(|request| if let Some(request) = request {
        (request.dialog, request.ready, request.proposed) = (dialog, Some(Instant::now()), proposed);
    });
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
    step("ready");
}

/// Opens the finished window in one go.
fn open_up(ui: &SearchBar) {
    let Some((ready, listed)) = REQUEST.with_borrow(|request| request.as_ref().and_then(|request| Some((request.ready?, request.listed)))) else { return };
    let late = ready.elapsed() > PATIENCE;
    if !listed && !ui.get_first().loading {
        REQUEST.with_borrow_mut(|request| if let Some(request) = request { request.listed = true; });
        // What was drawn until now did not have the files yet.
        reveal::await_picture(ui);
    }
    if !late && !(listed && reveal::ready()) {
        return;
    }
    let Some((window, stays)) = REQUEST.with_borrow_mut(|request| request.as_mut().map(|request| {
        request.open = true;
        request.timer.set_interval(Duration::from_millis(30));
        (request.dialog.window, request.stays)
    })) else { return };
    reveal::show();
    crate::take_keyboard(ui, dialog::behind(window) as usize, wish(stays));
    step("open");
}

/// The icon of the app, so that the person sees at once who asks.
fn picture(ui: &SearchBar, app: &Path) {
    if let Some(icon) = ICONS.with_borrow(|icons| icons.get(app).cloned()) {
        return ui.global::<PickDesk>().set_icon(icon);
    }
    let app = app.to_owned();
    std::thread::spawn(move || {
        let Some(icon) = crate::preview::shell_picture::icon(&app, 64) else { return };
        let _ = slint::invoke_from_event_loop(move || {
            let pixels = slint::SharedPixelBuffer::clone_from_slice(icon.as_raw(), icon.width(), icon.height());
            let icon = slint::Image::from_rgba8(pixels);
            ICONS.with_borrow_mut(|icons| icons.insert(app.clone(), icon.clone()));
            let asks = REQUEST.with_borrow(|request| request.as_ref().is_some_and(|request| request.app == app));
            if let Some((ui, _)) = desk().filter(|_| asks) { ui.global::<PickDesk>().set_icon(icon); }
        });
    });
}

fn remember(folder: &Path) {
    LAST_FOLDER.set(Some(folder.to_owned()));
    if let Some(app) = REQUEST.with_borrow(|request| request.as_ref().map(|request| request.app.clone())) {
        FOLDERS.with_borrow_mut(|folders| folders.insert(app, folder.to_owned()));
    }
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
    if !REQUEST.with_borrow(|request| request.as_ref().is_some_and(|request| request.open)) {
        if REQUEST.with_borrow(|request| request.as_ref().is_some_and(|request| request.ready.is_none())) {
            let Some(dialog) = Dialog::identify(dialog.window) else { return };
            listen_to(dialog);
        }
        return open_up(&ui);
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
        reveal::show();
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
    if let Some(folder) = paths.first().and_then(|path| path.parent()) { remember(folder); }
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
                remember(&folder);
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
            if let Some(parent) = folder.parent() { remember(parent); }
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
fn app_name(exe: &Path) -> String {
    if exe.as_os_str().is_empty() { return "another app".into(); }
    crate::app_icon::described(exe).unwrap_or_else(|| exe.file_stem().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default())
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
