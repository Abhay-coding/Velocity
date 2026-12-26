//! The windows that belong to Windows itself: Properties and Open with.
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
        const CANCELLED: windows::core::HRESULT = windows::core::HRESULT(0x8007_04C7_u32 as i32);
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
