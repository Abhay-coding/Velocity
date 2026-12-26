//! The full right-click menu of Windows. Other programs add their own code to it, so it runs in a process of its own.
use std::{
    cell::RefCell,
    io::{BufRead, BufReader, Write},
    os::windows::{ffi::OsStrExt, process::CommandExt},
    path::PathBuf,
    process::{Command, Stdio},
    sync::{atomic::{AtomicBool, AtomicI32, Ordering}, mpsc},
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use windows::{
    core::{Interface, PCSTR, PCWSTR, PSTR},
    Win32::{
        Foundation::{HWND, LPARAM as Lp, LRESULT as Lr, POINT, WPARAM as Wp},
        System::Ole::{OleFlushClipboard, OleInitialize},
        UI::{
            Shell::{
                BHID_SFUIObject, IContextMenu, IContextMenu2, IContextMenu3, SHCreateThreadRef, SHSetInstanceExplorer, SHSetThreadRef,
                CMF_CANRENAME, CMF_EXPLORE, CMINVOKECOMMANDINFO, CMINVOKECOMMANDINFOEX,
            },
            WindowsAndMessaging::HMENU,
        },
    },
};
use windows_sys::Win32::{
    Foundation::{HWND as Window, LPARAM, LRESULT, WPARAM},
    System::{
        Diagnostics::Debug::{SetErrorMode, SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX},
        LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32},
        Threading::{GetCurrentProcess, GetCurrentProcessId, TerminateProcess, CREATE_NO_WINDOW},
    },
    UI::{
        HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2},
        WindowsAndMessaging::{
            AllowSetForegroundWindow, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DispatchMessageW, EnumWindows, GetMenuItemCount,
            GetMenuItemID, GetMenuStringW, GetWindowThreadProcessId, IsWindowVisible, MsgWaitForMultipleObjects, PeekMessageW,
            RegisterClassW, SetForegroundWindow, TrackPopupMenuEx, TranslateMessage, MF_BYPOSITION, MSG, PM_REMOVE, QS_ALLINPUT,
            TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_DRAWITEM, WM_INITMENUPOPUP, WM_MEASUREITEM, WM_MENUCHAR, WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP,
        },
    },
};

pub(crate) const START: &str = "--windows-menu";
/// The first number that Windows may give to a line of the menu.
const FIRST: u32 = 1;
/// Velocity does these itself, so they can be undone and show in its list.
const OWN: [&str; 6] = ["rename", "delete", "cut", "copy", "link", "open"];

#[derive(Serialize, Deserialize)]
struct Order {
    paths: Vec<PathBuf>,
    x: i32,
    y: i32,
    dark: bool,
    /// Without it, the lines are only written down.
    show: bool,
}

#[derive(Debug, PartialEq)]
pub(crate) enum News {
    /// The menu is on the screen.
    Shown,
    /// Something that Velocity does itself.
    Own(String),
    /// The menu and everything it started have ended.
    Ended,
    Problem(String),
}

/// Opens the menu at a place on the screen. `news` is called on another thread.
pub(crate) fn show(paths: Vec<PathBuf>, (x, y): (i32, i32), dark: bool, news: impl Fn(News) + Send + 'static) {
    #[cfg(any(test, feature = "desktop-acceptance"))]
    if std::env::var_os("VELOCITY_REAL_WINDOWS").is_none() {
        crate::shell_windows::ASKED.lock().unwrap().push(("windows menu", paths));
        return news(News::Ended);
    }
    static OPENING: AtomicBool = AtomicBool::new(false);
    if OPENING.swap(true, Ordering::AcqRel) {
        return;
    }
    let started = std::thread::Builder::new().name("velocity-windows-menu".into()).spawn(move || {
        let order = Order { paths, x, y, dark, show: true };
        let result = follow(&order, Duration::from_secs(20), |line| match line.split_once(' ').unwrap_or((line, "")) {
            ("shown", _) => {
                OPENING.store(false, Ordering::Release);
                news(News::Shown);
            }
            ("own", verb) => news(News::Own(verb.to_owned())),
            _ => {}
        });
        OPENING.store(false, Ordering::Release);
        news(match result {
            Ok(()) => News::Ended,
            Err(error) => News::Problem(format!("{error:#}")),
        });
    });
    if started.is_err() {
        OPENING.store(false, Ordering::Release);
    }
}

/// Starts the helper and reads what it reports. `patience` only counts until the menu is there.
fn follow(order: &Order, patience: Duration, mut tell: impl FnMut(&str)) -> Result<()> {
    let text = serde_json::to_vec(order).context("Windows cannot show a menu for this name")?;
    let mut child = Command::new(crate::preview::program()?)
        .arg(START)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .context("Windows could not start its menu")?;
    // Only the program in front may pass that place on. Without it, a click elsewhere would not close the menu.
    unsafe { AllowSetForegroundWindow(child.id()) };
    let sent = child.stdin.take().map(|mut pipe| pipe.write_all(&text));
    let (lines, news) = mpsc::channel();
    if let Some(pipe) = child.stdout.take() {
        std::thread::spawn(move || {
            for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                if lines.send(line).is_err() {
                    break;
                }
            }
        });
    }
    let (mut there, mut ended, mut problem) = (false, false, None);
    let deadline = Instant::now() + patience;
    loop {
        if ended {
            break;
        }
        let wait = if there { Duration::from_secs(1) } else { deadline.saturating_duration_since(Instant::now()) };
        match news.recv_timeout(wait) {
            Ok(line) => {
                there |= line == "shown";
                ended |= line == "end";
                if let Some(text) = line.strip_prefix("problem ") {
                    problem = Some(text.to_owned());
                }
                tell(&line);
            }
            // A program that the menu started can hold on to the pipe, so its end says nothing.
            Err(mpsc::RecvTimeoutError::Timeout) if there => {
                if child.try_wait().is_ok_and(|status| status.is_some()) {
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let _ = child.kill();
                let _ = child.wait();
                anyhow::bail!("Windows took too long to open its menu");
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    if ended {
        // It has nothing left to do, so it may not hold anything up.
        let _ = child.kill();
    }
    let _ = child.wait();
    if let Some(problem) = problem {
        anyhow::bail!(problem);
    }
    anyhow::ensure!(ended && sent.is_some_and(|sent| sent.is_ok()), "A program in the Windows menu stopped working. Velocity is not affected");
    Ok(())
}

fn say(line: &str) {
    // Velocity may be gone already.
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}").and_then(|()| out.flush());
}

/// The helper process.
pub(crate) fn run() -> ! {
    // A program that fails in here ends quietly.
    unsafe { SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX) };
    match serde_json::from_reader(std::io::stdin().lock()).context("Invalid request").and_then(|order| serve(&order)) {
        Ok(()) => {}
        Err(error) => say(&format!("problem Windows could not show its menu. {}", format!("{error:#}").replace(['\r', '\n'], " "))),
    }
    say("end");
    // An ordinary exit lets every added library clean up, and some of them wait forever then.
    unsafe { TerminateProcess(GetCurrentProcess(), 0) };
    std::process::exit(0)
}

/// Work that goes on in the background counts itself here.
static BUSY: AtomicI32 = AtomicI32::new(0);

thread_local! {
    static MENU: RefCell<Option<IContextMenu>> = const { RefCell::new(None) };
}

/// Lines such as Send to are filled and drawn only when they are needed.
unsafe extern "system" fn answer(window: Window, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if matches!(message, WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR) {
        if let Some(menu) = MENU.with_borrow(Clone::clone) {
            if let Ok(menu) = menu.cast::<IContextMenu3>() {
                let mut result = Lr(0);
                if menu.HandleMenuMsg2(message, Wp(w), Lp(l), Some(&mut result)).is_ok() {
                    return if message == WM_MENUCHAR { result.0 } else { isize::from(message != WM_INITMENUPOPUP) };
                }
            } else if let Ok(menu) = menu.cast::<IContextMenu2>() {
                if message != WM_MENUCHAR && menu.HandleMenuMsg(message, Wp(w), Lp(l)).is_ok() {
                    return isize::from(message != WM_INITMENUPOPUP);
                }
            }
        }
    }
    DefWindowProcW(window, message, w, l)
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// Windows paints menus dark only for programs that ask in this way.
fn follow_theme(dark: bool) {
    unsafe {
        let library = LoadLibraryExW(wide("uxtheme.dll").as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        if library.is_null() {
            return;
        }
        if let Some(prefer) = GetProcAddress(library, 135 as *const u8) {
            let prefer: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(prefer);
            prefer(if dark { 2 } else { 3 });
        }
        if let Some(refresh) = GetProcAddress(library, 136 as *const u8) {
            let refresh: unsafe extern "system" fn() = std::mem::transmute(refresh);
            refresh();
        }
    }
}

/// The name that programs use for a line of the menu, the same in every language.
fn verb(menu: &IContextMenu, line: u32) -> String {
    const GCS_VERBW: u32 = 4;
    let mut text = [0u16; 260];
    // Some extensions fail for lines that have no name.
    let known = unsafe { menu.GetCommandString(line as usize, GCS_VERBW, None, PSTR(text.as_mut_ptr().cast()), 259) };
    let end = text.iter().position(|&unit| unit == 0).unwrap_or(0);
    known.map(|()| String::from_utf16_lossy(&text[..end]).to_lowercase()).unwrap_or_default()
}

fn serve(order: &Order) -> Result<()> {
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        OleInitialize(None)?;
        let mut count = None;
        SHCreateThreadRef(BUSY.as_ptr(), &mut count)?;
        let count = count.context("Windows did not start")?;
        SHSetThreadRef(&count)?;
        SHSetInstanceExplorer(&count);
        follow_theme(order.dark);
        let class = wide("VelocityWindowsMenu");
        let module = GetModuleHandleW(std::ptr::null());
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(answer), hInstance: module, lpszClassName: class.as_ptr(), ..Default::default() });
        let window = CreateWindowExW(WS_EX_TOOLWINDOW, class.as_ptr(), class.as_ptr(), WS_POPUP, order.x, order.y, 0, 0, std::ptr::null_mut(), std::ptr::null_mut(), module, std::ptr::null());
        anyhow::ensure!(!window.is_null(), std::io::Error::last_os_error());

        let menu: IContextMenu = crate::workspace::shell_items(&order.paths)?.BindToHandler(None, &BHID_SFUIObject)?;
        let list = CreatePopupMenu();
        menu.QueryContextMenu(HMENU(list), 0, FIRST, 0x7FFF, CMF_EXPLORE | CMF_CANRENAME)?;
        if !order.show {
            for at in 0..GetMenuItemCount(list) {
                let (line, mut label) = (GetMenuItemID(list, at), [0u16; 200]);
                let length = GetMenuStringW(list, at as u32, label.as_mut_ptr(), 200, MF_BYPOSITION);
                if line != 0 {
                    let name = if line == u32::MAX { String::new() } else { verb(&menu, line - FIRST) };
                    say(&format!("line {name}\t{}", String::from_utf16_lossy(&label[..length.max(0) as usize])));
                }
            }
            return Ok(());
        }
        MENU.set(Some(menu.clone()));
        SetForegroundWindow(window);
        say("shown");
        let chosen = TrackPopupMenuEx(list, TPM_RETURNCMD | TPM_RIGHTBUTTON, order.x, order.y, window, std::ptr::null()) as u32;
        if chosen < FIRST {
            return Ok(());
        }
        let name = verb(&menu, chosen - FIRST);
        if OWN.contains(&name.as_str()) && (name != "open" || order.paths.len() == 1) {
            say(&format!("own {name}"));
            return Ok(());
        }
        let idle = BUSY.load(Ordering::Acquire);
        let folder: Vec<u16> = order.paths[0].parent().unwrap_or(&order.paths[0]).as_os_str().encode_wide().chain([0]).collect();
        const UNICODE: u32 = 0x4000;
        const PLACE: u32 = 0x2000_0000;
        let line = (chosen - FIRST) as usize;
        let request = CMINVOKECOMMANDINFOEX {
            cbSize: size_of::<CMINVOKECOMMANDINFOEX>() as u32,
            fMask: UNICODE | PLACE,
            hwnd: HWND(window),
            lpVerb: PCSTR(line as *const u8),
            lpVerbW: PCWSTR(line as *const u16),
            lpDirectoryW: PCWSTR(folder.as_ptr()),
            nShow: 1,
            ptInvoke: POINT { x: order.x, y: order.y },
            ..Default::default()
        };
        let result = menu.InvokeCommand(std::ptr::from_ref(&request).cast::<CMINVOKECOMMANDINFO>());
        wait_for_work(idle);
        let _ = OleFlushClipboard();
        if let Err(error) = result {
            const CANCELLED: [u32; 2] = [0x8007_04C7, 0x8027_0000];
            anyhow::ensure!(CANCELLED.contains(&(error.code().0 as u32)), error);
        }
    }
    Ok(())
}

/// Windows and copies that the menu started belong to this process. It stays until they are done.
fn wait_for_work(idle: i32) {
    unsafe extern "system" fn look(window: Window, found: LPARAM) -> i32 {
        let mut process = 0;
        GetWindowThreadProcessId(window, &mut process);
        let ours = process == GetCurrentProcessId() && IsWindowVisible(window) != 0;
        *(found as *mut bool) |= ours;
        i32::from(!ours)
    }
    let mut quiet = Instant::now();
    while quiet.elapsed() < Duration::from_secs(3) {
        unsafe {
            MsgWaitForMultipleObjects(0, std::ptr::null(), 0, 50, QS_ALLINPUT);
            let mut message = MSG::default();
            while PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
            let mut open = false;
            EnumWindows(Some(look), std::ptr::from_mut(&mut open) as LPARAM);
            if open || BUSY.load(Ordering::Acquire) > idle {
                quiet = Instant::now();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_helper_builds_the_menu_and_reports_what_went_wrong() {
        let folder = tempfile::tempdir().unwrap();
        let files = ["one.txt", "two é.txt"].map(|name| folder.path().join(name));
        files.iter().for_each(|file| std::fs::write(file, "sample").unwrap());
        let order = |paths: Vec<PathBuf>| Order { paths, x: 0, y: 0, dark: true, show: false };
        for paths in [vec![files[0].clone()], files.to_vec(), vec![folder.path().to_owned()]] {
            let mut lines = Vec::new();
            follow(&order(paths.clone()), Duration::from_secs(60), |line| lines.push(line.to_owned())).unwrap();
            for wanted in ["delete", "properties"] {
                assert!(lines.iter().any(|line| line.starts_with(&format!("line {wanted}\t"))), "{wanted} is missing for {paths:?}: {lines:?}");
            }
        }
        let error = follow(&order(vec![folder.path().join("gone.txt")]), Duration::from_secs(60), |_| {}).unwrap_err().to_string();
        assert!(error.starts_with("Windows could not show its menu"), "{error}");
        let error = follow(&order(files.to_vec()), Duration::ZERO, |_| {}).unwrap_err().to_string();
        assert!(error.contains("too long"), "{error}");
    }
}
