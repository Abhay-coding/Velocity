//! Windows+E for Velocity. Newer builds of Windows 11 can pass over the entry in the registry that names the
//! program for a new folder window, so the key is caught here while Velocity runs and folders open in it.
//! Every other key goes on at once, unread.
use std::{cell::RefCell, io, ptr::null_mut, sync::mpsc, thread};

use windows_sys::Win32::{
    Foundation::{LPARAM, LRESULT, WPARAM},
    System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
    UI::{
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VK_CONTROL, VK_E, VK_LWIN,
            VK_MENU, VK_RWIN, VK_SHIFT,
        },
        Input::{RegisterRawInputDevices, RAWINPUTDEVICE, RIDEV_REMOVE},
        WindowsAndMessaging::{
            CallNextHookEx, GetMessageW, PeekMessageW, PostThreadMessageW, SetWindowsHookExW, UnhookWindowsHookEx, HC_ACTION,
            KBDLLHOOKSTRUCT, MSG, PM_NOREMOVE, WH_KEYBOARD_LL, WM_KEYDOWN, WM_QUIT, WM_SYSKEYDOWN,
        },
    },
};

/// Means nothing to any program. With it Windows no longer sees the Windows key pressed alone, which would open Start.
const NOTHING: u16 = 0xFF;
/// A held key repeats sooner than this. After longer, the release was missed, as on the lock screen.
const REPEAT: u32 = 1200;

#[derive(Debug, Eq, PartialEq)]
enum Step {
    Pass,
    Keep,
    Open,
}

/// What to do with E. `held` is the time it was last seen pressed for Velocity.
fn step(held: &mut Option<u32>, down: bool, windows_only: bool, time: u32) -> Step {
    if !down {
        return if held.take().is_some() { Step::Keep } else { Step::Pass };
    }
    if !windows_only {
        *held = None;
        return Step::Pass;
    }
    let repeated = held.replace(time).is_some_and(|last| time.wrapping_sub(last) < REPEAT);
    if repeated { Step::Keep } else { Step::Open }
}

struct Catch {
    held: Option<u32>,
    open: Box<dyn Fn()>,
}

thread_local! {
    static CATCH: RefCell<Option<Catch>> = const { RefCell::new(None) };
}

unsafe extern "system" fn hook(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let key = unsafe { &*(data as *const KBDLLHOOKSTRUCT) };
        if key.vkCode == u32::from(VK_E) {
            let pressed = |key: u16| unsafe { GetAsyncKeyState(i32::from(key)) } < 0;
            let windows_only = (pressed(VK_LWIN) || pressed(VK_RWIN)) && ![VK_CONTROL, VK_MENU, VK_SHIFT].into_iter().any(pressed);
            let down = matches!(message as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
            let step = CATCH.with_borrow_mut(|catch| {
                let catch = catch.as_mut()?;
                let step = step(&mut catch.held, down, windows_only, key.time);
                if step == Step::Open {
                    tap(NOTHING);
                    (catch.open)();
                }
                Some(step)
            });
            if matches!(step, Some(Step::Keep | Step::Open)) {
                return 1;
            }
        }
    }
    unsafe { CallNextHookEx(null_mut(), code, message, data) }
}

fn stroke(key: u16, flags: u32) -> INPUT {
    INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: key, wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: 0 } } }
}

fn send(strokes: &[INPUT]) {
    unsafe { SendInput(strokes.len() as u32, strokes.as_ptr(), size_of::<INPUT>() as i32) };
}

fn tap(key: u16) {
    send(&[stroke(key, 0), stroke(key, KEYEVENTF_KEYUP)]);
}

pub(crate) fn tap_nothing() {
    tap(NOTHING);
}

/// Presses the real keys, as a check that nothing but Velocity answers.
#[cfg(feature = "desktop-acceptance")]
pub(crate) fn press() {
    send(&[stroke(VK_LWIN, 0), stroke(VK_E, 0), stroke(VK_E, KEYEVENTF_KEYUP), stroke(VK_LWIN, KEYEVENTF_KEYUP)]);
}

/// Windows does not call a program's own keyboard hook while that program is in front and has asked for raw input.
/// winit asks for it in every program, and nothing here reads it. Without this, Windows+E opened File Explorer as soon
/// as Velocity was in front.
fn no_raw_keys() {
    const KEYBOARD: RAWINPUTDEVICE = RAWINPUTDEVICE { usUsagePage: 1, usUsage: 6, dwFlags: RIDEV_REMOVE, hwndTarget: null_mut() };
    if unsafe { RegisterRawInputDevices(&KEYBOARD, 1, size_of::<RAWINPUTDEVICE>() as u32) } == 0 {
        tracing::warn!(error = %io::Error::last_os_error(), "Windows+E may open File Explorer while Velocity is in front");
    }
}

/// Catches the key until it is dropped.
pub(crate) struct Catcher {
    thread: u32,
    worker: Option<thread::JoinHandle<()>>,
}

impl Catcher {
    /// `open` runs on the thread that catches the key and must return at once.
    pub(crate) fn start(open: impl Fn() + Send + 'static) -> io::Result<Self> {
        no_raw_keys();
        let (send, receive) = mpsc::sync_channel(0);
        let worker = thread::Builder::new().name("velocity-folder-key".into()).spawn(move || {
            let mut message = MSG::default();
            // The queue has to exist before the end can be posted to it.
            unsafe { PeekMessageW(&mut message, null_mut(), 0, 0, PM_NOREMOVE) };
            CATCH.set(Some(Catch { held: None, open: Box::new(open) }));
            let handle = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook), GetModuleHandleW(null_mut()), 0) };
            if handle.is_null() {
                let _ = send.send(Err(io::Error::last_os_error()));
                return;
            }
            if send.send(Ok(unsafe { GetCurrentThreadId() })).is_ok() {
                while unsafe { GetMessageW(&mut message, null_mut(), 0, 0) } > 0 {}
            }
            unsafe { UnhookWindowsHookEx(handle) };
            CATCH.set(None);
        })?;
        let thread = receive.recv().map_err(io::Error::other)??;
        Ok(Self { thread, worker: Some(worker) })
    }
}

impl Drop for Catcher {
    fn drop(&mut self) {
        if unsafe { PostThreadMessageW(self.thread, WM_QUIT, 0, 0) } != 0 {
            let _ = self.worker.take().unwrap().join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_windows_and_e_opens_folders_and_only_once() {
        let mut held = None;
        // A plain E, and one with other keys, belongs to the program in front.
        assert_eq!(step(&mut held, true, false, 0), Step::Pass);
        assert_eq!(step(&mut held, false, false, 5), Step::Pass);
        assert_eq!(step(&mut held, true, true, 100), Step::Open);
        assert_eq!(step(&mut held, true, true, 600), Step::Keep, "A held key opens one window");
        assert_eq!(step(&mut held, true, true, 640), Step::Keep);
        // The Windows key may go up first. No program saw E go down, so none sees it go up.
        assert_eq!(step(&mut held, false, false, 700), Step::Keep);
        assert_eq!(step(&mut held, false, false, 710), Step::Pass);
        assert_eq!(step(&mut held, true, true, 800), Step::Open);
        assert_eq!(step(&mut held, true, true, 800 + REPEAT), Step::Open, "A release that was missed does not block the next press");
        assert_eq!(step(&mut held, true, false, 2100), Step::Pass);
        assert_eq!(step(&mut held, false, false, 2110), Step::Pass);
    }

    #[test]
    fn catching_starts_and_ends() {
        for _ in 0..2 {
            drop(Catcher::start(|| {}).unwrap());
        }
    }
}
