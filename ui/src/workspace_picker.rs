//! Pre-dialog adapter for isolated desktop acceptance builds only.
use crate::{default_explorer, workspace::Browser, SearchBar};
use slint::{ComponentHandle, Model};
use std::{
    env,
    path::{Path, PathBuf},
    sync::OnceLock,
    time::Duration,
};

struct Session {
    requester: usize,
    root: PathBuf,
    host: &'static str,
}
static SESSION: OnceLock<Session> = OnceLock::new();

fn enabled() -> bool {
    env::var_os("VELOCITY_TRIAL_OFF").is_none() && default_explorer::registered_picker()
}

pub fn report_mode() {
    println!("VELOCITY_MODE={}", enabled());
}

pub fn init(folder: Option<&Path>) {
    let host = match env::var("VELOCITY_TRIAL_HOST").as_deref() {
        Ok("Chrome") => "Chrome",
        Ok("Codex") => "Codex",
        _ => return,
    };
    let Some(root) = folder.filter(|p| p.is_dir()) else {
        return;
    };
    if !enabled() {
        std::process::exit(2);
    }
    let _ = SESSION.set(Session {
        root: root.to_owned(),
        requester: crate::window_placement::foreground_window(),
        host,
    });
}

pub fn active() -> bool {
    SESSION.get().is_some()
}

fn within(root: &Path, path: &Path) -> bool {
    path.is_file()
        && path
            .canonicalize()
            .ok()
            .zip(root.canonicalize().ok())
            .is_some_and(|(p, r)| p.starts_with(r))
}

pub fn choose(ui: &SearchBar, path: &Path) -> bool {
    let Some(session) = SESSION.get() else {
        return false;
    };
    if !enabled() {
        let _ = slint::quit_event_loop();
        return true;
    }
    if !within(&session.root, path) {
        ui.set_action_notice("Choose a regular file inside the trial folder.".into());
        return true;
    }
    if let Ok(value) = serde_json::to_string(path) {
        println!("VELOCITY_SELECTION={value}");
        let _ = slint::quit_event_loop();
    }
    true
}

pub fn start(ui: &SearchBar, browser: &Browser) -> Option<slint::Timer> {
    let session = SESSION.get()?;
    browser.browse(ui, Some(session.root.clone()));
    ui.window().set_size(slint::LogicalSize::new(1100., 740.));
    let origin = env::var("VELOCITY_TRIAL_ORIGIN").unwrap_or_default();
    ui.set_action_notice(
        format!(
            "Choose a file for {} {origin} · Select and press Enter · Esc cancels",
            session.host
        )
        .into(),
    );
    ui.on_return_to_search(|| {
        let _ = slint::quit_event_loop();
    });
    ui.on_escape_pressed(|| {
        let _ = slint::quit_event_loop();
    });
    ui.window().on_close_requested(|| {
        let _ = slint::quit_event_loop();
        slint::CloseRequestResponse::HideWindow
    });
    use crate::window_placement as placement;
    placement::position(
        ui.window(),
        session.requester,
        velocity_core::config::SearchPlacement::ActiveMonitor,
    );
    let mut pinned = false;
    if placement::foreground_window() == session.requester {
        placement::raise(ui.window());
    }
    let weak = ui.as_weak();
    let timer = slint::Timer::default();
    let automated = env::var_os("VELOCITY_FIXTURE_ROW").is_some();
    let cancel = env::var_os("VELOCITY_FIXTURE_CANCEL").is_some();
    let mut ticks = 0;
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(150),
        move || {
            let Some(ui) = weak.upgrade() else { return };
            ticks += 1;
            if !enabled() || !ui.window().is_visible() || ticks > 1000 {
                let _ = slint::quit_event_loop();
                return;
            }
            if let Some(hwnd) = placement::window_handle(ui.window()) {
                use windows_sys::Win32::UI::WindowsAndMessaging::*;
                let foreground = placement::foreground_window();
                let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
                if pinned && foreground != session.requester {
                    unsafe {
                        SetWindowPos(hwnd, HWND_NOTOPMOST, 0, 0, 0, 0, flags);
                    }
                    pinned = false;
                }
                if ticks == 1
                    && foreground == session.requester
                    && foreground != 0
                    && session.host == "Chrome"
                {
                    let mut name = [0u8; 64];
                    let n = unsafe { GetClassNameA(foreground as _, name.as_mut_ptr(), 64) };
                    if &name[..n as usize] == b"Chrome_WidgetWin_1" {
                        placement::raise(ui.window());
                        if placement::foreground_window() == foreground {
                            pinned =
                                unsafe { SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, flags) != 0 };
                        }
                    }
                }
                if ticks == 4 {
                    eprintln!(
                        "Picker foreground={} temporary_topmost={}",
                        placement::foreground_window() == hwnd as usize,
                        pinned
                    );
                }
            }
            if automated && ticks >= 8 && ui.get_browsing() && !ui.get_first().loading {
                let file = session.root.join("velocity-fixture.txt");
                if std::fs::read(&file).as_deref().ok()
                    != Some(b"Velocity pre-dialog fixture".as_slice())
                {
                    return;
                }
                if let Some(index) = ui
                    .get_first()
                    .rows
                    .iter()
                    .position(|row| row.name == "velocity-fixture.txt")
                {
                    eprintln!("Verified live workspace and file row for {}", session.host);
                    if cancel {
                        ui.invoke_return_to_search();
                        return;
                    }
                    ui.invoke_select_row(index as i32);
                    ui.invoke_open_row(index as i32);
                }
            }
        },
    );
    Some(timer)
}

#[test]
fn selection_cannot_leave_trial_root() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let inside = root.join("résumé.txt");
    let outside = tmp.path().join("other.txt");
    std::fs::write(&inside, b"ok").unwrap();
    std::fs::write(&outside, b"no").unwrap();
    assert!(within(&root, &inside));
    assert!(!within(&root, &root));
    assert!(!within(&root, &root.join("../other.txt")));
}

// Chrome native messaging in acceptance builds. The browser cannot supply a
// filesystem path. Return only the chosen filename and bounded bytes, never the path.
pub fn native_host() -> bool {
    if env::args_os().nth(1).as_deref()
        != Some(std::ffi::OsStr::new(
            "chrome-extension://ikafchiopelneckjgdlpmeollabnabcl/",
        ))
    {
        return false;
    }
    let _ = serve();
    true
}

fn serve() -> std::io::Result<()> {
    use serde_json::{json, Value};
    use std::io::{Read, Write};
    let mut input = std::io::stdin().lock();
    let mut out = std::io::stdout().lock();
    loop {
        let mut size = [0; 4];
        input.read_exact(&mut size)?;
        let len = u32::from_le_bytes(size);
        if len > 1024 {
            return Ok(());
        }
        let mut data = vec![0; len as usize];
        input.read_exact(&mut data)?;
        let msg: Value = serde_json::from_slice(&data)?;
        let reply = match msg["op"].as_str() {
            Some("mode") => json!({"enabled":enabled()}),
            Some("pick") => {
                let origin = msg["origin"].as_str().unwrap_or("");
                json!({"file":trial_file(origin).ok().flatten()})
            }
            _ => return Ok(()),
        };
        let bytes = serde_json::to_vec(&reply)?;
        out.write_all(&(bytes.len() as u32).to_le_bytes())?;
        out.write_all(&bytes)?;
        out.flush()?;
    }
}

fn trial_file(origin: &str) -> std::io::Result<Option<serde_json::Value>> {
    let local = origin
        .strip_prefix("http://127.0.0.1:")
        .is_some_and(|p| p.parse::<u16>().is_ok());
    if !(local
        || origin.strip_prefix("https://").is_some_and(|s| {
            !s.is_empty()
                && s.len() < 200
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-:".contains(&b))
        }))
        || !enabled()
    {
        return Ok(None);
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("target/verification/pre-dialog/files");
    let mut child = std::process::Command::new(env::current_exe()?);
    child
        .arg("--temporary-folder")
        .arg(&root)
        .env("VELOCITY_TRIAL_HOST", "Chrome")
        .env("VELOCITY_TRIAL_ORIGIN", origin);
    if !local {
        child.env_remove("VELOCITY_FIXTURE_ROW");
    }
    let result = child.output()?;
    if !result.status.success() || !enabled() {
        return Ok(None);
    }
    let Some(file) = String::from_utf8_lossy(&result.stdout)
        .lines()
        .find_map(|l| serde_json::from_str::<PathBuf>(l.strip_prefix("VELOCITY_SELECTION=")?).ok())
    else {
        return Ok(None);
    };
    if !within(&root, &file) {
        return Ok(None);
    }
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(&file)?
        .take(131073)
        .read_to_end(&mut bytes)?;
    if bytes.len() > 131072 || !enabled() {
        return Ok(None);
    }
    Ok(Some(
        serde_json::json!({"name":file.file_name().and_then(|n|n.to_str()),"bytes":bytes}),
    ))
}
