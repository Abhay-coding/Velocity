use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, OnceLock,
    },
};

use slint::ComponentHandle;

use super::{
    model::ReadKey,
    queue::{Kind, Request},
    Browser,
};
use crate::{file_jobs, RecycleShotDesk, Theme, WorkspaceWindow};

struct Shot {
    context: ReadKey,
    paths: Vec<PathBuf>,
    identities: Arc<file_jobs::Reviewed>,
    target: i32,
    flying: Option<i32>,
}

fn scores(aim: i32, target: i32) -> bool {
    (0..=100).contains(&aim) && aim.abs_diff(target) <= 6
}

// Short filtered noise bursts for release and landing. Nothing is stored on disk.
fn effect(landing: bool) {
    #[link(name = "winmm")]
    extern "system" {
        fn PlaySoundW(sound: *const u16, module: usize, flags: u32) -> i32;
    }
    const SND_ASYNC: u32 = 0x0001;
    const SND_NODEFAULT: u32 = 0x0002;
    const SND_MEMORY: u32 = 0x0004;
    static RELEASE: OnceLock<Vec<u8>> = OnceLock::new();
    static LANDING: OnceLock<Vec<u8>> = OnceLock::new();
    let sound = if landing { &LANDING } else { &RELEASE }.get_or_init(|| noise(landing));
    // Static storage keeps the wave buffer alive during async playback.
    unsafe {
        PlaySoundW(
            sound.as_ptr().cast(),
            0,
            SND_ASYNC | SND_NODEFAULT | SND_MEMORY,
        )
    };
}

fn noise(landing: bool) -> Vec<u8> {
    let samples = if landing { 1550u32 } else { 2600u32 };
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
        let mix = if landing { 0.11 } else { 0.32 };
        filtered += (sample - filtered) * mix;
        let time = i as f32 / samples as f32;
        let volume = (1. - time).powi(2) * (time * if landing { 65. } else { 8. }).min(1.) * 0.24;
        data.extend(((filtered * volume) as i16).to_le_bytes());
    }
    data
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
            desk.set_target(56 + (version % 4) as i32 * 9);
            desk.set_aim(35.0);
            desk.set_flying(false);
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
                desk.set_message("Swipe upward or use the aim slider and Take shot.".into());
            });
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
                if ui.global::<Theme>().get_reduce_motion()
                    || ui.global::<Theme>().get_high_contrast()
                {
                    return;
                }
                let mut state = current.borrow_mut();
                let Some(shot) = state.as_mut().filter(|shot| shot.flying.is_none()) else {
                    return;
                };
                shot.flying = Some(desk.get_aim().round() as i32);
                if desk.get_sound() {
                    effect(false);
                }
                desk.set_flying(true);
                return;
            }
            if action == 4 {
                if let Some(shot) = current.borrow_mut().as_mut() {
                    shot.flying = None;
                }
                desk.set_flying(false);
                return;
            }
            if action == 2 {
                if crate::window_placement::window_handle(ui.window()).is_some_and(|hwnd| {
                    hwnd as usize != crate::window_placement::foreground_window()
                }) {
                    current.borrow_mut().take();
                    desk.set_flying(false);
                    desk.set_open(false);
                    ui.set_action_notice(
                        "Recycle Shot canceled when the window lost focus.".into(),
                    );
                    return;
                }
                let hit = current
                    .borrow_mut()
                    .as_mut()
                    .and_then(|shot| shot.flying.take().map(|aim| scores(aim, shot.target)));
                desk.set_flying(false);
                if hit.is_some() && desk.get_sound() {
                    effect(true);
                }
                match hit {
                    Some(true) => {}
                    Some(false) => {
                        desk.set_message(
                            "Missed. The files are still in place. Adjust your aim and try again."
                                .into(),
                        );
                        return;
                    }
                    None => return,
                }
            } else if action != 3 {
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
fn shot_scoring_checks_both_boundaries_and_never_accepts_an_invalid_aim() {
    assert!(scores(54, 60));
    assert!(scores(66, 60));
    assert!(!scores(67, 60));
    assert!(!scores(-1, 3));
}
