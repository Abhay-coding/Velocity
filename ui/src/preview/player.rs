//! Video and audio playback. Windows decodes the file in a helper process that draws
//! into a child of the preview pane. Nothing plays until the user presses Play.
use std::{
    cell::RefCell,
    ffi::OsString,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{ChildStdin, Command, Stdio},
    ptr::null_mut,
    rc::Rc,
    sync::mpsc::{self, Receiver},
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use slint::ComponentHandle;
use windows::{
    core::{HSTRING, PROPVARIANT},
    Win32::{Foundation::HWND, Media::MediaFoundation::*},
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::worker::Process;
use crate::PreviewHost;

const LOADING: i32 = 1;
const PLAYING: i32 = 2;
const PAUSED: i32 = 3;
const FAILED: i32 = 4;

struct Player {
    path: slint::SharedString,
    surface: HWND,
    bounds: [i32; 4],
    input: ChildStdin,
    updates: Receiver<(i32, f32, f32)>,
    seen: Instant,
    process: Process,
}

impl Drop for Player {
    fn drop(&mut self) {
        // The helper owns a child of this surface, so it goes first.
        let _ = self.process.child.kill();
        let _ = self.process.child.wait();
        unsafe { DestroyWindow(self.surface.0) };
    }
}

impl Player {
    fn start(parent: windows_sys::Win32::Foundation::HWND, path: slint::SharedString, volume: f32) -> Result<Self> {
        let surface = unsafe {
            CreateWindowExW(0, windows_sys::core::w!("STATIC"), null_mut(), WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS, 0, 0, 1, 1, parent, null_mut(), null_mut(), null_mut())
        };
        anyhow::ensure!(!surface.is_null(), "No video surface");
        let process = Process::start(
            Command::new(super::program()?)
                .args(["--preview-worker", "play"])
                .arg(PathBuf::from(path.as_str()))
                .arg((surface as usize).to_string())
                .arg(volume.to_string())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped()),
        );
        let mut process = process.inspect_err(|_| unsafe { DestroyWindow(surface); })?;
        let input = process.child.stdin.take().context("No player input")?;
        let output = process.child.stdout.take().context("No player output")?;
        let (send, updates) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                let mut parts = line.split(' ');
                let update = (|| Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?, parts.next()?.parse().ok()?)))();
                if update.is_some_and(|update| send.send(update).is_err()) { break; }
            }
            let _ = send.send((FAILED, 0., 0.));
        });
        Ok(Self { path, surface: HWND(surface), bounds: [0; 4], input, updates, seen: Instant::now(), process })
    }
}

/// Connects one window's previews to its own player.
pub(super) fn connect<T: ComponentHandle + 'static>(ui: &T, host: fn(&T) -> PreviewHost<'_>) {
    let state = Rc::new(RefCell::new(None::<Player>));
    let stop = |ui: &T, state: &RefCell<Option<Player>>, host: fn(&T) -> PreviewHost<'_>, result: i32| {
        if let Ok(mut player) = state.try_borrow_mut() {
            if player.take().is_some() || result == FAILED {
                let host = host(ui);
                host.set_media_state(result);
                host.set_media_position(0.);
                ui.window().request_redraw();
            }
        }
    };
    let timer = Rc::new(slint::Timer::default());
    let (weak, current, ticking) = (ui.as_weak(), state.clone(), timer.clone());
    host(ui).on_media_play(move |path| {
        let Some(ui) = weak.upgrade() else { return };
        let view = host(&ui);
        let Some(parent) = crate::window_placement::window_handle(ui.window()) else { return };
        stop(&ui, &current, host, 0);
        match Player::start(parent, path.clone(), view.get_media_volume()) {
            Ok(player) => {
                *current.borrow_mut() = Some(player);
                view.set_media_path(path);
                view.set_media_duration(0.);
                view.set_media_state(LOADING);
            }
            Err(error) => {
                tracing::warn!(%error, "Media preview could not start");
                view.set_media_path(path);
                view.set_media_state(FAILED);
                return;
            }
        }
        let (weak, current, timer) = (weak.clone(), current.clone(), Rc::downgrade(&ticking));
        ticking.start(slint::TimerMode::Repeated, Duration::from_millis(60), move || {
            let Some(ui) = weak.upgrade() else { return };
            let view = host(&ui);
            let mut last = None;
            let mut gone = false;
            if let Ok(mut state) = current.try_borrow_mut() {
                match state.as_mut() {
                    Some(player) => {
                        while let Ok(update) = player.updates.try_recv() { last = Some(update); }
                        // The pane closed or the file changed, so nothing places the surface.
                        gone = player.seen.elapsed() > Duration::from_millis(700);
                    }
                    None => if let Some(timer) = timer.upgrade() { timer.stop(); },
                }
            }
            if gone { return stop(&ui, &current, host, 0); }
            if let Some((state, position, duration)) = last {
                if state == FAILED { return stop(&ui, &current, host, FAILED); }
                view.set_media_state(state);
                view.set_media_position(position);
                view.set_media_duration(duration);
            }
        });
    });
    let current = state.clone();
    host(ui).on_media_send(move |verb, value| {
        if let Some(player) = current.borrow_mut().as_mut() {
            let _ = writeln!(player.input, "{verb} {value}").and_then(|_| player.input.flush());
        }
    });
    let (weak, current) = (ui.as_weak(), state.clone());
    host(ui).on_media_stop(move || {
        if let Some(ui) = weak.upgrade() { stop(&ui, &current, host, 0); }
    });
    let weak = ui.as_weak();
    host(ui).on_media_place(move |path, x, y, w, h, visible| {
        let (Some(ui), Ok(mut state)) = (weak.upgrade(), state.try_borrow_mut()) else { return };
        let Some(player) = state.as_mut().filter(|player| player.path == path) else { return };
        player.seen = Instant::now();
        let scale = ui.window().scale_factor();
        let bounds = [x, y, w, h].map(|side| (side * scale).round() as i32);
        let bounds = if visible { bounds } else { [bounds[0], bounds[1], 0, 0] };
        if player.bounds != bounds {
            player.bounds = bounds;
            let show = if visible { SWP_SHOWWINDOW } else { SWP_HIDEWINDOW };
            unsafe { SetWindowPos(player.surface.0, null_mut(), bounds[0], bounds[1], bounds[2], bounds[3], SWP_NOACTIVATE | SWP_NOCOPYBITS | show) };
            let _ = writeln!(player.input, "size {}", bounds[2].max(0) as i64 * 100_000 + bounds[3].max(0) as i64).and_then(|_| player.input.flush());
        }
    });
}

const HUNDRED_NS: windows::core::GUID = windows::core::GUID::from_u128(0);

/// Entry point of the player process.
pub(crate) fn run(path: &Path, rest: Vec<OsString>) -> Result<()> {
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
    let mut rest = rest.into_iter().filter_map(|value| value.into_string().ok());
    let parent: usize = rest.next().context("Missing surface")?.parse()?;
    let volume: f32 = rest.next().and_then(|value| value.parse().ok()).unwrap_or(0.8);
    let _source = crate::file_jobs::source_file(path)?;
    let (send, commands) = mpsc::channel::<(String, f64)>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            if let Some((verb, value)) = line.split_once(' ') {
                let _ = send.send((verb.to_owned(), value.parse().unwrap_or(0.)));
            }
        }
        std::process::exit(0);
    });
    unsafe {
        SetProcessDpiAwarenessContext(-4);
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let window = CreateWindowExW(0, windows_sys::core::w!("STATIC"), null_mut(), WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS, 0, 0, 1, 1, parent as _, null_mut(), null_mut(), null_mut());
        anyhow::ensure!(!window.is_null(), "No video window");
        let mut player = None;
        MFPCreateMediaPlayer(&HSTRING::from(path.as_os_str()), true, MFP_OPTION_NONE, None, HWND(window), Some(&mut player))?;
        let player: IMFPMediaPlayer = player.context("No media player")?;
        let _ = player.SetVolume(volume.clamp(0., 1.));
        let started = Instant::now();
        let mut opened = false;
        let mut reported = Instant::now() - Duration::from_secs(1);
        let mut last = 0;
        let mut finished = false;
        loop {
            let mut message = MSG::default();
            while PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
            while let Ok((verb, value)) = commands.try_recv() {
                match verb.as_str() {
                    "play" => {
                        if finished {
                            let _ = player.SetPosition(&HUNDRED_NS, &PROPVARIANT::from(0i64));
                            finished = false;
                        }
                        let _ = player.Play();
                    }
                    "pause" => { let _ = player.Pause(); }
                    "seek" => {
                        finished = false;
                        let _ = player.SetPosition(&HUNDRED_NS, &PROPVARIANT::from((value.max(0.) * 1e7) as i64));
                    }
                    "volume" => { let _ = player.SetVolume((value as f32).clamp(0., 1.)); }
                    "size" => {
                        let value = value as i64;
                        MoveWindow(window, 0, 0, (value / 100_000) as i32, (value % 100_000) as i32, 1);
                        let _ = player.UpdateVideo();
                    }
                    _ => {}
                }
                reported -= Duration::from_secs(1);
            }
            let state = player.GetState().unwrap_or(MFP_MEDIAPLAYER_STATE_EMPTY);
            opened |= state == MFP_MEDIAPLAYER_STATE_PLAYING;
            anyhow::ensure!(opened || started.elapsed() < Duration::from_secs(8), "This file cannot be played");
            let seconds = |value: windows::core::Result<PROPVARIANT>| value.ok().and_then(|value| u64::try_from(&value).ok().or_else(|| i64::try_from(&value).ok().map(|value| value as u64))).unwrap_or(0) as f64 / 1e7;
            finished |= opened && state == MFP_MEDIAPLAYER_STATE_STOPPED;
            let shown = if !opened { LOADING } else if state == MFP_MEDIAPLAYER_STATE_PLAYING { PLAYING } else { PAUSED };
            if shown != last || reported.elapsed() > Duration::from_millis(200) {
                (last, reported) = (shown, Instant::now());
                let length = seconds(player.GetDuration(&HUNDRED_NS));
                let position = if finished { length } else { seconds(player.GetPosition(&HUNDRED_NS)) };
                let mut output = std::io::stdout().lock();
                writeln!(output, "{shown} {position:.2} {length:.2}")?;
                output.flush()?;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[link(name = "user32")]
extern "system" {
    fn SetProcessDpiAwarenessContext(value: isize) -> i32;
}
