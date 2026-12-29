use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, OnceLock,
    },
    time::{Duration, Instant},
};

use slint::ComponentHandle;

use super::{
    model::ReadKey,
    queue::{Kind, Request},
    Browser,
};
use crate::{file_jobs, RecycleShotDesk, Theme, WorkspaceWindow};

mod flight;
use flight::{End, Flight, Touch};

struct Shot {
    context: ReadKey,
    paths: Vec<PathBuf>,
    identities: Arc<file_jobs::Reviewed>,
    target: i32,
    /// The ball in the air and when it last moved.
    flying: Option<(Flight, Instant)>,
}

/// How far back a swipe counts. A hand that stops first throws nothing.
const SWIPE: Duration = Duration::from_millis(100);
/// A hand is faster than paper.
const EASE: f32 = 0.7;

/// Where the pointer was, in units of the court.
type Trail = Vec<(Instant, f32, f32)>;

fn swipe_speed(trail: &Trail) -> Option<(f32, f32)> {
    let last = trail.last()?;
    let first = trail.iter().find(|point| last.0 - point.0 <= SWIPE)?;
    let seconds = (last.0 - first.0).as_secs_f32().max(0.01);
    Some(((last.1 - first.1) / seconds * EASE, (last.2 - first.2) / seconds * EASE))
}

#[cfg(test)]
thread_local! {
    /// Stands in for the window in front, which a headless window never is.
    pub(super) static IN_FRONT: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

fn in_front(ui: &WorkspaceWindow) -> bool {
    #[cfg(test)]
    if !IN_FRONT.get() {
        return false;
    }
    crate::window_placement::window_handle(ui.window())
        .is_none_or(|hwnd| hwnd as usize == crate::window_placement::foreground_window())
}

#[derive(Clone, Copy)]
enum Sound {
    Release,
    Bounce,
    Landing,
}

impl From<Touch> for Sound {
    fn from(touch: Touch) -> Self {
        if touch == Touch::Entry { Self::Landing } else { Self::Bounce }
    }
}

// Short filtered noise bursts. Nothing is stored on disk.
fn effect(sound: Sound) {
    #[link(name = "winmm")]
    extern "system" {
        fn PlaySoundW(sound: *const u16, module: usize, flags: u32) -> i32;
    }
    const SND_ASYNC: u32 = 0x0001;
    const SND_NODEFAULT: u32 = 0x0002;
    const SND_MEMORY: u32 = 0x0004;
    static WAVES: [OnceLock<Vec<u8>>; 3] = [const { OnceLock::new() }; 3];
    let wave = WAVES[sound as usize].get_or_init(|| noise(sound));
    // Static storage keeps the wave buffer alive during async playback.
    unsafe {
        PlaySoundW(
            wave.as_ptr().cast(),
            0,
            SND_ASYNC | SND_NODEFAULT | SND_MEMORY,
        )
    };
}

fn noise(sound: Sound) -> Vec<u8> {
    // Length, brightness, attack and loudness.
    let (samples, mix, attack, gain) = match sound {
        Sound::Release => (2600u32, 0.32, 8., 0.24),
        Sound::Bounce => (900, 0.2, 90., 0.16),
        Sound::Landing => (1550, 0.11, 65., 0.24),
    };
    let data_bytes = samples * 2;
    let mut data = Vec::with_capacity(44 + data_bytes as usize);
    data.extend(b"RIFF");
    data.extend((36 + data_bytes).to_le_bytes());
    data.extend(b"WAVEfmt ");
    data.extend(16u32.to_le_bytes());
    data.extend(1u16.to_le_bytes()); // PCM
    data.extend(1u16.to_le_bytes()); // mono
    data.extend(22_050u32.to_le_bytes());
    data.extend(44_100u32.to_le_bytes());
    data.extend(2u16.to_le_bytes());
    data.extend(16u16.to_le_bytes());
    data.extend(b"data");
    data.extend(data_bytes.to_le_bytes());
    let mut seed = 0xa31f_52b9u32;
    let mut filtered = 0.;
    for i in 0..samples {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let sample = (seed >> 16) as i16 as f32;
        filtered += (sample - filtered) * mix;
        let time = i as f32 / samples as f32;
        let volume = (1. - time).powi(2) * (time * attack).min(1.) * gain;
        data.extend(((filtered * volume) as i16).to_le_bytes());
    }
    data
}

fn show(desk: &RecycleShotDesk, ball: &Flight) {
    desk.set_ball_x(ball.at.0);
    desk.set_ball_y(ball.at.1);
    desk.set_ball_turn(ball.turn);
}

/// The ball is back where a throw begins.
fn pick_up(desk: &RecycleShotDesk) {
    desk.set_ball_x(flight::START.0);
    desk.set_ball_y(flight::START.1);
    desk.set_ball_turn(0.);
}

fn release(ui: &WorkspaceWindow, shot: &mut Shot, throw: Flight) {
    let theme = ui.global::<Theme>();
    if theme.get_reduce_motion() || theme.get_high_contrast() || shot.flying.is_some() {
        return;
    }
    let desk = ui.global::<RecycleShotDesk>();
    show(&desk, &throw);
    shot.flying = Some((throw, Instant::now()));
    if desk.get_sound() {
        effect(Sound::Release);
    }
    desk.set_crumpled(true);
    desk.set_flying(true);
}

impl Browser {
    pub(super) fn wire_recycle_shot(&self, ui: &WorkspaceWindow) {
        let current = Rc::new(RefCell::new(None::<Shot>));
        let revision = Rc::new(std::cell::Cell::new(0u64));
        let pending = Rc::new(RefCell::new(None::<Arc<AtomicBool>>));
        let desk = ui.global::<RecycleShotDesk>();
        let (browser, weak, current_start, generation) = (
            self.clone(),
            ui.as_weak(),
            current.clone(),
            revision.clone(),
        );
        let previous = pending.clone();
        desk.on_start(move || {
            let Some(ui) = weak.upgrade() else { return };
            if !crate::options::recycle_shot_enabled()
                || !ui.get_browsing()
                || !browser
                    .active_folder()
                    .as_deref()
                    .is_some_and(|path| super::devices::Access::folder(path).recycle)
                || !ui.global::<crate::FileDesk>().get_question().is_empty()
                || ui.get_confirm_recycle()
            {
                return;
            }
            let paths = browser.selected_files();
            if paths.is_empty() {
                return;
            }
            let Some(context) = browser
                .state
                .lock()
                .unwrap()
                .active()
                .map(|tab| tab.active().key(tab.id))
            else {
                return;
            };
            let names = paths
                .iter()
                .take(3)
                .map(|path| super::folder_name(path))
                .collect::<Vec<_>>()
                .join(", ");
            let more = if paths.len() > 3 {
                format!(" and {} more", paths.len() - 3)
            } else {
                String::new()
            };
            let version = generation.get().wrapping_add(1);
            generation.set(version);
            current_start.borrow_mut().take();
            let desk = ui.global::<RecycleShotDesk>();
            desk.set_selection(format!("{names}{more}").into());
            let target = 56 + (version % 4) as i32 * 9;
            desk.set_target(target);
            desk.set_bin_x(flight::place(target as f32));
            desk.set_aim(35.0);
            desk.set_flying(false);
            desk.set_crumpled(false);
            pick_up(&desk);
            desk.set_ready(false);
            desk.set_message("Checking the selected items…".into());
            desk.set_open(true);
            let files = paths.clone();
            let cancel = Arc::new(AtomicBool::new(false));
            if let Some(prior) = previous.replace(Some(cancel.clone())) {
                prior.store(true, Ordering::Release);
            }
            let work = browser.services.runtime.spawn_blocking(move || {
                files
                    .iter()
                    .map(|path| {
                        anyhow::ensure!(!cancel.load(Ordering::Acquire), "Review canceled");
                        if !crate::preview::can_read_local(path) {
                            anyhow::bail!("Choose local files or folders for Recycle Shot");
                        }
                        Ok((path.clone(), file_jobs::file_identity(path)?))
                    })
                    .collect::<anyhow::Result<file_jobs::Reviewed>>()
            });
            let (weak, current, generation) =
                (weak.clone(), current_start.clone(), generation.clone());
            let _ = slint::spawn_local(async move {
                let result = work.await;
                let Some(ui) = weak.upgrade().filter(|_| generation.get() == version) else {
                    return;
                };
                let desk = ui.global::<RecycleShotDesk>();
                if !desk.get_open() {
                    return;
                }
                let identities =
                    match result {
                        Ok(Ok(identities)) => identities,
                        _ => return desk.set_message(
                            "One or more items are unavailable. Close and review the selection."
                                .into(),
                        ),
                    };
                current.replace(Some(Shot {
                    context,
                    paths,
                    identities: Arc::new(identities),
                    target: desk.get_target(),
                    flying: None,
                }));
                desk.set_ready(true);
                desk.set_message("Swipe upward on the court, or aim with the slider and choose Take shot.".into());
            });
        });
        let (weak, state) = (ui.as_weak(), current.clone());
        let trail = RefCell::new(Trail::new());
        // 0 pressed, 1 moved, 2 released, 3 given up.
        desk.on_swipe(move |step, x, y| {
            let Some(ui) = weak.upgrade() else { return };
            let desk = ui.global::<RecycleShotDesk>();
            let mut trail = trail.borrow_mut();
            if step == 0 || step == 3 || !desk.get_open() || !desk.get_ready() || desk.get_flying() {
                trail.clear();
            }
            if step == 3 || !desk.get_open() || !desk.get_ready() || desk.get_flying() {
                return;
            }
            if step == 0 {
                pick_up(&desk);
            } else if trail.is_empty() {
                return;
            }
            let now = Instant::now();
            trail.retain(|point| now - point.0 <= SWIPE);
            trail.push((now, x, y));
            if step != 2 {
                return;
            }
            let speed = swipe_speed(&trail);
            trail.clear();
            let mut state = state.borrow_mut();
            let Some(shot) = state.as_mut() else { return };
            match speed.and_then(|speed| Flight::swiped(speed, shot.target)) {
                Some(throw) => release(&ui, shot, throw),
                None => desk.set_message("Swipe upward a little faster, or use the aim slider.".into()),
            }
        });
        let (weak, browser, state) = (ui.as_weak(), self.clone(), current.clone());
        desk.on_tick(move || {
            let Some(ui) = weak.upgrade() else { return };
            let desk = ui.global::<RecycleShotDesk>();
            if state.borrow().as_ref().is_none_or(|shot| shot.flying.is_none()) {
                return;
            }
            // Looking away for a moment is enough. The ball does not land behind another window.
            if !in_front(&ui) {
                state.borrow_mut().take();
                desk.set_flying(false);
                desk.set_open(false);
                ui.set_action_notice("Recycle Shot canceled when the window lost focus.".into());
                ui.invoke_focus_list();
                return;
            }
            let frame = {
                let mut state = state.borrow_mut();
                let Some((ball, moved)) = state.as_mut().and_then(|shot| shot.flying.as_mut()) else { return };
                let now = Instant::now();
                let frame = ball.advance((now - *moved).as_secs_f32());
                *moved = now;
                show(&desk, ball);
                frame
            };
            if desk.get_sound() {
                if let Some(touch) = frame.touches.last() {
                    effect((*touch).into());
                }
            }
            let Some(end) = frame.end else { return };
            desk.set_flying(false);
            if end == End::Missed {
                if let Some(shot) = state.borrow_mut().as_mut() {
                    shot.flying = None;
                }
                desk.set_message("Missed. The files are still in place. Adjust your aim and try again.".into());
                return;
            }
            let Some(shot) = state.borrow_mut().take() else { return };
            desk.set_open(false);
            ui.invoke_focus_list();
            browser.commit_shot(&ui, shot);
        });
        let (weak, browser) = (ui.as_weak(), self.clone());
        desk.on_action(move |action| {
            let Some(ui) = weak.upgrade() else { return };
            let desk = ui.global::<RecycleShotDesk>();
            if action == 0 {
                if let Some(cancel) = pending.borrow_mut().take() {
                    cancel.store(true, Ordering::Release);
                }
                revision.set(revision.get().wrapping_add(1));
                current.borrow_mut().take();
                desk.set_flying(false);
                desk.set_open(false);
                return;
            }
            if !desk.get_open() || !desk.get_ready() {
                return;
            }
            if action == 1 {
                let mut state = current.borrow_mut();
                let Some(shot) = state.as_mut() else { return };
                let throw = Flight::aimed(desk.get_aim(), shot.target);
                release(&ui, shot, throw);
                return;
            }
            if action == 4 {
                if let Some(shot) = current.borrow_mut().as_mut() {
                    shot.flying = None;
                }
                desk.set_flying(false);
                pick_up(&desk);
                return;
            }
            if action == 5 {
                if !desk.get_flying() {
                    pick_up(&desk);
                }
                return;
            }
            if action != 3 {
                return;
            }
            let Some(shot) = current.borrow_mut().take() else {
                return;
            };
            desk.set_flying(false);
            desk.set_open(false);
            ui.invoke_focus_list();
            browser.commit_shot(&ui, shot);
        });
    }

    fn commit_shot(&self, ui: &WorkspaceWindow, shot: Shot) {
        if !ui.global::<crate::FileDesk>().get_question().is_empty() || ui.get_confirm_recycle() {
            ui.set_action_notice(
                "Finish the open confirmation before recycling these items.".into(),
            );
            return;
        }
        let valid = |browser: &Browser, ui: &WorkspaceWindow| {
            let key = browser
                .state
                .lock()
                .unwrap()
                .active()
                .map(|tab| tab.active().key(tab.id));
            ui.get_browsing() && key == Some(shot.context) && browser.selected_files() == shot.paths
        };
        if !valid(self, ui) {
            ui.set_action_notice("Selection changed. No items were recycled.".into());
            return;
        }
        let prompt = super::file_commands::delete_prompt(&shot.paths);
        let send = move |browser: &Browser, ui: &WorkspaceWindow| {
            let key = browser
                .state
                .lock()
                .unwrap()
                .active()
                .map(|tab| tab.active().key(tab.id));
            if !ui.get_browsing()
                || key != Some(shot.context)
                || browser.selected_files() != shot.paths
            {
                ui.set_action_notice("Selection changed. No items were recycled.".into());
                return;
            }
            let mut request = Request::new(Kind::Recycle, shot.paths, None);
            request.reviewed = Some(shot.identities);
            browser.enqueue(ui, request);
        };
        if crate::options::asks_before_deleting() {
            self.ask(ui, &prompt, "Move to Recycle Bin", send);
        } else {
            send(self, ui);
        }
    }
}

#[test]
fn a_swipe_counts_only_what_the_hand_did_last() {
    let start = Instant::now();
    let point = |ms: u64, x: f32, y: f32| (start + Duration::from_millis(ms), x, y);
    assert!(swipe_speed(&Trail::new()).is_none());
    assert_eq!(swipe_speed(&vec![point(0, 5., 5.)]), Some((0., 0.)));
    // A slow way up, then a quick one.
    let (x, y) = swipe_speed(&vec![point(0, 0., 190.), point(900, 0., 150.), point(1000, 30., 70.)]).unwrap();
    assert!((x - 300. * EASE).abs() < 1. && (y + 800. * EASE).abs() < 1., "{x} {y}");
    // Two events at the same moment do not make an endless speed.
    let (_, y) = swipe_speed(&vec![point(0, 0., 100.), point(0, 0., 90.)]).unwrap();
    assert!(y.is_finite() && y >= -1000.);
}
