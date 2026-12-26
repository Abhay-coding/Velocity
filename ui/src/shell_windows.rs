//! What Windows itself shows: Properties, Open with, and the question before a program runs as administrator.
use std::{
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::{mpsc, Mutex, OnceLock},
};

use windows::{
    core::PCWSTR,
    Win32::{
        Foundation::HWND,
        System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED},
        UI::Shell::{SHMultiFileProperties, SHObjectProperties, SHOpenWithDialog, OAIF_ALLOW_REGISTRATION, OAIF_EXEC, OAIF_FORCE_REGISTRATION, OAIF_REGISTER_EXT, OPENASINFO, OPEN_AS_INFO_FLAGS, SHOP_FILEPATH},
    },
};
use windows_sys::Win32::{
    System::Threading::GetCurrentThreadId,
    UI::WindowsAndMessaging::{DispatchMessageW, GetMessageW, PeekMessageW, PostThreadMessageW, TranslateMessage, MSG, PM_NOREMOVE, WM_APP},
};

type Tell = Box<dyn FnOnce(String) + Send>;

pub(crate) struct Apartment;

impl Apartment {
    pub(crate) fn enter() -> windows::core::Result<Self> {
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()? };
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().map(|unit| if unit == u16::from(b'/') { u16::from(b'\\') } else { unit }).chain([0]).collect()
}

/// Windows keeps asking the thread that opened Properties for data, so this one stays and answers.
struct Host {
    work: Mutex<mpsc::Sender<(Vec<PathBuf>, Tell)>>,
    thread: u32,
}

fn host() -> Option<&'static Host> {
    static HOST: OnceLock<Option<Host>> = OnceLock::new();
    HOST.get_or_init(|| {
        let (work, orders) = mpsc::channel::<(Vec<PathBuf>, Tell)>();
        let (ready, started) = mpsc::channel();
        std::thread::Builder::new()
            .name("velocity-properties".into())
            .spawn(move || {
                let Ok(_apartment) = Apartment::enter() else { return };
                let mut message = MSG::default();
                unsafe {
                    // The thread can only get messages once it has asked for one.
                    PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_NOREMOVE);
                    let _ = ready.send(GetCurrentThreadId());
                    while GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) > 0 {
                        TranslateMessage(&message);
                        DispatchMessageW(&message);
                        while let Ok((paths, tell)) = orders.try_recv() {
                            if let Err(error) = show_properties(&paths) {
                                tell(format!("Windows could not show the properties. {error}"));
                            }
                        }
                    }
                }
            })
            .ok()?;
        Some(Host { work: Mutex::new(work), thread: started.recv().ok()? })
    })
    .as_ref()
}

fn show_properties(paths: &[PathBuf]) -> windows::core::Result<()> {
    match paths {
        [path] => {
            let name = wide(path);
            if unsafe { SHObjectProperties(HWND::default(), SHOP_FILEPATH, PCWSTR(name.as_ptr()), PCWSTR::null()) }.as_bool() {
                Ok(())
            } else {
                Err(windows::core::Error::new(windows::Win32::Foundation::E_FAIL, "The item may have been moved or deleted."))
            }
        }
        _ => unsafe { SHMultiFileProperties(&crate::workspace::data_object(paths)?, 0) },
    }
}

/// What tests asked for. They never open windows of Windows itself.
#[cfg(any(test, feature = "desktop-acceptance"))]
pub(crate) static ASKED: Mutex<Vec<(&'static str, Vec<PathBuf>)>> = Mutex::new(Vec::new());

/// Opens the Properties window of File Explorer. `tell` only runs when that fails.
pub(crate) fn properties(paths: Vec<PathBuf>, tell: impl FnOnce(String) + Send + 'static) {
    if paths.is_empty() {
        return;
    }
    #[cfg(any(test, feature = "desktop-acceptance"))]
    if std::env::var_os("VELOCITY_REAL_WINDOWS").is_none() {
        return ASKED.lock().unwrap().push(("properties", paths));
    }
    let Some(host) = host() else { return tell("Windows could not show the properties".into()) };
    if host.work.lock().unwrap().send((paths, Box::new(tell))).is_ok() {
        unsafe { PostThreadMessageW(host.thread, WM_APP, 0, 0) };
    }
}

/// Whether Windows can start this as administrator. A shortcut counts when it leads to a program.
pub(crate) fn can_run_as_admin(path: &Path) -> bool {
    let kind = |path: &Path| path.extension().map(|kind| kind.to_string_lossy().to_lowercase()).unwrap_or_default();
    let program = |path: &Path| matches!(kind(path).as_str(), "exe" | "com" | "bat" | "cmd" | "msc" | "cpl");
    program(path) || (kind(path) == "lnk" && shortcut_target(path).is_some_and(|target| program(&target)))
}

/// Where a shortcut leads, as it is written in the file.
fn shortcut_target(path: &Path) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows::{
        core::Interface,
        Win32::{System::Com::{CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER, STGM_READ}, UI::Shell::{IShellLinkW, ShellLink, SLGP_RAWPATH}},
    };
    // A slow server must not hold up the menu.
    if path.as_os_str().to_string_lossy().starts_with(r"\\") {
        return None;
    }
    let _apartment = Apartment::enter().ok()?;
    let name = wide(path);
    let mut target = [0u16; 1024];
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        link.cast::<IPersistFile>().ok()?.Load(PCWSTR(name.as_ptr()), STGM_READ).ok()?;
        link.GetPath(&mut target, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32).ok()?;
    }
    let end = target.iter().position(|&unit| unit == 0)?;
    (end > 0).then(|| std::ffi::OsString::from_wide(&target[..end]).into())
}

/// Starts a program after Windows has asked. `tell` only runs when that fails, and not when the user says no.
pub(crate) fn run_as_admin(path: PathBuf, tell: impl FnOnce(String) + Send + 'static) {
    #[cfg(any(test, feature = "desktop-acceptance"))]
    if std::env::var_os("VELOCITY_REAL_WINDOWS").is_none() {
        return ASKED.lock().unwrap().push(("run as administrator", vec![path]));
    }
    // Windows waits for the answer in here.
    let _ = std::thread::Builder::new().name("velocity-run-as-admin".into()).spawn(move || {
        use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW};
        let (name, folder) = (wide(&path), wide(path.parent().unwrap_or(&path)));
        let started = Apartment::enter().and_then(|_apartment| {
            let mut request = SHELLEXECUTEINFOW {
                cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
                fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
                lpVerb: windows::core::w!("runas"),
                lpFile: PCWSTR(name.as_ptr()),
                lpDirectory: PCWSTR(folder.as_ptr()),
                nShow: 1,
                ..Default::default()
            };
            unsafe { ShellExecuteExW(&mut request) }
        });
        if let Err(error) = started {
            if error.code() != CANCELLED {
                tell(format!("Windows could not start this program. {}", error.message()));
            }
        }
    });
}

const CANCELLED: windows::core::HRESULT = windows::core::HRESULT(0x8007_04C7_u32 as i32);

/// Lets the user pick an app for this file. Windows then opens it.
pub(crate) fn open_with(path: PathBuf, tell: impl FnOnce(String) + Send + 'static) {
    ask_for_app(path, OAIF_ALLOW_REGISTRATION | OAIF_EXEC, tell, || {});
}

/// Lets the user pick the app for all files of this kind, without opening one. `done` runs when the list has closed.
pub(crate) fn choose_app(path: PathBuf, tell: impl FnOnce(String) + Send + 'static, done: impl FnOnce() + Send + 'static) {
    ask_for_app(path, OAIF_ALLOW_REGISTRATION | OAIF_FORCE_REGISTRATION | OAIF_REGISTER_EXT, tell, done);
}

fn ask_for_app(path: PathBuf, flags: OPEN_AS_INFO_FLAGS, tell: impl FnOnce(String) + Send + 'static, done: impl FnOnce() + Send + 'static) {
    #[cfg(any(test, feature = "desktop-acceptance"))]
    if std::env::var_os("VELOCITY_REAL_WINDOWS").is_none() {
        return ASKED.lock().unwrap().push(("open with", vec![path]));
    }
    // The list waits for an answer, so it gets its own thread.
    let _ = std::thread::Builder::new().name("velocity-open-with".into()).spawn(move || {
        let name = wide(&path);
        let shown = Apartment::enter().and_then(|_apartment| {
            if !path.is_file() {
                return Err(windows::core::Error::new(windows::Win32::Foundation::E_FAIL, "The file may have been moved or deleted."));
            }
            let request = OPENASINFO { pcszFile: PCWSTR(name.as_ptr()), pcszClass: PCWSTR::null(), oaifInFlags: flags };
            unsafe { SHOpenWithDialog(HWND::default(), &request) }
        });
        if let Err(error) = shown {
            if error.code() != CANCELLED {
                tell(format!("Windows could not show the list of apps. {error}"));
            }
        }
        done();
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};
    use windows_sys::Win32::{
        Foundation::{HWND as Window, LPARAM},
        UI::WindowsAndMessaging::{EnumWindows, GetWindowTextW, IsWindowVisible, PostMessageW, WM_CLOSE},
    };

    fn shown() -> Vec<(usize, String)> {
        unsafe extern "system" fn add(window: Window, list: LPARAM) -> i32 {
            let mut title = [0; 200];
            if IsWindowVisible(window) != 0 {
                let length = GetWindowTextW(window, title.as_mut_ptr(), 200);
                (*(list as *mut Vec<(usize, String)>)).push((window as usize, String::from_utf16_lossy(&title[..length as usize])));
            }
            1
        }
        let mut list = Vec::new();
        unsafe { EnumWindows(Some(add), std::ptr::from_mut(&mut list) as LPARAM) };
        list
    }

    #[test]
    fn only_programs_and_their_shortcuts_run_as_administrator() {
        let folder = tempfile::tempdir().unwrap();
        let file = |name: &str| {
            let path = folder.path().join(name);
            std::fs::write(&path, "made up").unwrap();
            path
        };
        let (program, text) = (file("Setup é.EXE"), file("notes.txt"));
        assert!(can_run_as_admin(&program) && can_run_as_admin(&file("start.cmd")));
        assert!(!can_run_as_admin(&text) && !can_run_as_admin(folder.path()) && !can_run_as_admin(&file("broken.lnk")));
        let _apartment = Apartment::enter().unwrap();
        let shortcut = |path: &Path| crate::file_jobs::create_shortcut(path).unwrap().0;
        assert!(can_run_as_admin(&shortcut(&program)));
        assert!(!can_run_as_admin(&shortcut(&text)) && !can_run_as_admin(&shortcut(folder.path())));
    }

    /// Set VELOCITY_REAL_WINDOWS, and VELOCITY_ADMIN_ANSWER to yes or no, and give that answer when Windows asks.
    #[test]
    #[ignore = "asks for administrator rights"]
    fn a_program_gets_administrator_rights_only_after_a_yes() {
        let yes = std::env::var("VELOCITY_ADMIN_ANSWER").unwrap() == "yes";
        let folder = tempfile::Builder::new().prefix("Velocity admin é test ").tempdir().unwrap();
        let (script, result) = (folder.path().join("Velocity test.cmd"), folder.path().join("result.txt"));
        // Only an administrator may run fltmc. The script changes nothing.
        std::fs::write(&script, "@echo off\r\nfltmc >nul 2>&1 && (echo administrator>\"%~dp0result.txt\") || (echo ordinary>\"%~dp0result.txt\")\r\n").unwrap();
        let shortcut = crate::file_jobs::create_shortcut(&script).unwrap().0;
        assert!(can_run_as_admin(&shortcut));
        let (send, told) = std::sync::mpsc::channel::<String>();
        let started = std::time::Instant::now();
        run_as_admin(shortcut, move |message| send.send(message).unwrap());
        // The other end closes once Windows has its answer. A message is only sent for a failure.
        let message = told.recv_timeout(std::time::Duration::from_secs(150));
        println!("answered after {:?}: {message:?}", started.elapsed());
        assert_eq!(message, Err(std::sync::mpsc::RecvTimeoutError::Disconnected));
        let until = std::time::Instant::now() + std::time::Duration::from_secs(if yes { 15 } else { 3 });
        while !result.exists() && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
        let rights = std::fs::read_to_string(&result).ok();
        println!("the script ran with: {rights:?}");
        assert_eq!(rights.as_deref().map(str::trim), yes.then_some("administrator"));
    }

    #[test]
    #[ignore = "opens windows of Windows itself for a moment"]
    fn windows_shows_properties_and_the_list_of_apps() {
        std::env::set_var("VELOCITY_REAL_WINDOWS", "1");
        let folder = tempfile::tempdir().unwrap();
        let files = ["Velocity sample one.txt", "Velocity sample two.txt"].map(|name| folder.path().join(name));
        files.iter().for_each(|file| std::fs::write(file, "sample").unwrap());
        let (tell, told) = mpsc::channel();
        type Ask<'a> = Box<dyn Fn() + 'a>;
        let asks: [(&str, Ask<'_>); 3] = [
            ("one file", Box::new(|| { let tell = tell.clone(); properties(vec![files[0].clone()], move |text| tell.send(text).unwrap()) })),
            ("two files", Box::new(|| { let tell = tell.clone(); properties(files.to_vec(), move |text| tell.send(text).unwrap()) })),
            ("list of apps", Box::new(|| { let tell = tell.clone(); open_with(files[0].clone(), move |text| tell.send(text).unwrap()) })),
        ];
        for (name, ask) in asks {
            let before = shown();
            let started = Instant::now();
            ask();
            let new = loop {
                let new: Vec<_> = shown().into_iter().filter(|(window, title)| !title.is_empty() && before.iter().all(|(old, _)| old != window)).collect();
                if !new.is_empty() || started.elapsed() > Duration::from_secs(10) {
                    break new;
                }
                std::thread::sleep(Duration::from_millis(20));
            };
            println!("{name}: {:?} after {:?}", new.iter().map(|(_, title)| title).collect::<Vec<_>>(), started.elapsed());
            assert!(!new.is_empty(), "{name}: {:?}", told.try_recv());
            std::thread::sleep(Duration::from_millis(500));
            new.iter().for_each(|(window, _)| unsafe { PostMessageW(*window as Window, WM_CLOSE, 0, 0); });
            std::thread::sleep(Duration::from_millis(500));
        }
        // What is gone is explained instead of ignored.
        std::fs::remove_file(&files[0]).unwrap();
        let sender = tell.clone();
        open_with(files[0].clone(), move |text| sender.send(text).unwrap());
        assert!(told.recv_timeout(Duration::from_secs(10)).unwrap().contains("moved or deleted"));
    }
}
