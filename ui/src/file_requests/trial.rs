//! Lets a test build take the file windows of the named programs only, and choose in them by itself.
use std::{env, path::PathBuf, sync::OnceLock, time::Duration};

use slint::{ComponentHandle, Model};
use windows_sys::Win32::Foundation::HWND;

use super::{accept, answer, dialog, REQUEST};
use crate::{PickDesk, SearchBar};

/// Program names or process numbers, separated by commas. Without it a test build takes nothing.
fn apps() -> &'static [String] {
    static APPS: OnceLock<Vec<String>> = OnceLock::new();
    APPS.get_or_init(|| env::var("VELOCITY_TRIAL_CATCH").unwrap_or_default().split(',').map(|app| app.trim().to_lowercase()).filter(|app| !app.is_empty()).collect())
}

pub(crate) fn wanted() -> bool {
    !apps().is_empty()
}

pub(super) fn suits(window: HWND) -> bool {
    let pid = dialog::requester(window);
    apps().iter().any(|app| *app == pid.to_string() || app.trim_end_matches(".exe") == program(pid))
}

fn program(pid: u32) -> String {
    super::app_path(pid).and_then(|path| Some(path.file_stem()?.to_string_lossy().to_lowercase())).unwrap_or_default()
}

/// Prints the time since the app's window was hidden.
pub(crate) fn step(name: &str) {
    static BEGAN: std::sync::Mutex<Option<(std::time::Instant, u32)>> = std::sync::Mutex::new(None);
    if !wanted() {
        return;
    }
    let mut began = BEGAN.lock().unwrap();
    if name == "hidden" { *began = Some((std::time::Instant::now(), 0)); }
    let Some((at, frames)) = began.as_mut() else { return };
    if name == "frame" {
        *frames += 1;
        if *frames > 8 { return; }
    }
    eprintln!("STEP {:>5.1} {name}", at.elapsed().as_secs_f64() * 1000.);
}

/// Velocity comes late, so that a camera sees whether the app's own window shows up before.
pub(super) fn later(dialog: dialog::Dialog) {
    let delay = env::var("VELOCITY_TRIAL_DELAY").ok().and_then(|delay| delay.parse().ok()).unwrap_or(0);
    slint::Timer::single_shot(Duration::from_millis(delay), move || super::asked(dialog));
}

/// Starts in this folder and answers as `VELOCITY_TRIAL_AUTO` says.
pub(crate) fn start(ui: &SearchBar, folder: Option<PathBuf>) -> Option<slint::Timer> {
    if !wanted() {
        return None;
    }
    super::LAST_FOLDER.set(folder);
    let auto = env::var("VELOCITY_TRIAL_AUTO").unwrap_or_default();
    let weak = ui.as_weak();
    let timer = slint::Timer::default();
    let mut front = false;
    // Drawing the first window takes longest. Usually Velocity was open at some time before.
    let warm = if env::var_os("VELOCITY_TRIAL_COLD").is_some() { 0 } else { 900 };
    if warm == 0 { let _ = ui.hide(); }
    let ready = ui.as_weak();
    slint::Timer::single_shot(Duration::from_millis(warm), move || {
        if let Some(ui) = ready.upgrade() { let _ = ui.hide(); }
        super::listen(true);
        eprintln!("TRIAL listening={}", super::CATCHER.with_borrow(Option::is_some));
    });
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(15), move || {
        let Some(ui) = weak.upgrade() else { return };
        let Some((asked, kind, several)) = REQUEST.with_borrow(|request| request.as_ref().filter(|request| request.answered.is_none()).map(|request| (request.asked, request.dialog.kind, request.several))) else {
            if front { eprintln!("TRIAL done visible={}", ui.window().is_visible()); }
            front = false;
            return;
        };
        let desk = ui.global::<PickDesk>();
        if !front {
            if crate::window_placement::window_handle(ui.window()).is_some_and(|own| own as usize == crate::window_placement::foreground_window()) {
                front = true;
                eprintln!("TRIAL front_after_ms={} kind={kind:?} app=\"{}\" wants=\"{}\" name=\"{}\"", asked.elapsed().as_millis(), desk.get_app(), desk.get_wants(), desk.get_name());
            }
            return;
        }
        // Time enough to see the bar, and for the app's list to tell whether it takes several files.
        if auto.is_empty() || asked.elapsed() < Duration::from_millis(1400) || ui.get_first().loading {
            return;
        }
        let rows = ui.get_first().rows;
        let find = |name: &str| rows.iter().position(|row| row.name == name).map(|row| row as i32);
        let (what, detail) = auto.split_once(':').unwrap_or((&auto, ""));
        match what {
            "pick" => if let Some(row) = find("velocity-fixture.txt") {
                ui.invoke_select_row(row);
                ui.invoke_open_row(row);
            },
            "several" => if let (Some(first), Some(second)) = (find("velocity-fixture.txt"), find("zweite, datei.txt")) {
                eprintln!("TRIAL several={several:?}");
                ui.invoke_select_row(first);
                ui.invoke_pick_row(second, true, false);
                let _ = accept().map_err(|problem| { eprintln!("TRIAL problem=\"{problem}\""); answer(None) });
            },
            "save" => {
                desk.set_name(detail.into());
                let _ = accept().map_err(|problem| { eprintln!("TRIAL problem=\"{problem}\""); answer(None) });
            }
            "folder" => if let Some(row) = find(detail) {
                ui.invoke_select_row(row);
                let _ = accept().map_err(|problem| { eprintln!("TRIAL problem=\"{problem}\""); answer(None) });
            },
            "missing" => super::give(&[PathBuf::from(r"C:\not-there\not-there.txt")]),
            "cancel" => answer(None),
            "crash" => std::process::abort(),
            "hang" => std::thread::sleep(Duration::from_secs(20)),
            _ => {}
        }
    });
    Some(timer)
}
