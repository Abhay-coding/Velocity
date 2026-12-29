//! Clean up: finds temporary files and caches, shows them, and removes only what the user leaves checked.
use std::{
    cell::RefCell,
    collections::BTreeMap,
    path::PathBuf,
    rc::Rc,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, SystemTime},
};

use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use velocity_core::config::SearchPlacement;

use crate::{file_jobs, folder_setup, format_bytes, grouped, plural, window_placement, CleanRow, CleanupWindow, KindShare};

mod rules;
mod sweep;
mod storage;

pub(crate) use rules::Places;
use rules::{Rule, GROUPS};
use sweep::{Finding, Progress, State, Swept};

/// How many of the biggest files a row shows.
const SHOWN: usize = 6;

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
struct Saved {
    /// Seconds since 1970, and what was freed.
    last: Option<(u64, u64)>,
    total: u64,
    /// Rules that the user turned on or off.
    chosen: BTreeMap<String, bool>,
}

#[derive(Default)]
struct Desk {
    rules: Vec<Rule>,
    findings: Vec<Finding>,
    on: Vec<bool>,
    open: Option<usize>,
    token: Arc<AtomicBool>,
    places: Option<Places>,
    path: Option<PathBuf>,
    saved: Saved,
    show: Option<Show>,
    storage: storage::Storage,
    duplicates: Option<Show>,
}

/// Opens a folder in the main window.
type Show = Rc<dyn Fn(PathBuf)>;

thread_local! {
    static WINDOW: RefCell<Option<(CleanupWindow, Rc<RefCell<Desk>>)>> = const { RefCell::new(None) };
    #[cfg(feature = "desktop-acceptance")]
    static MADE_UP: RefCell<Option<Places>> = const { RefCell::new(None) };
}

/// Tests clean a made-up PC, never this one.
#[cfg(feature = "desktop-acceptance")]
pub(crate) fn pretend(places: Places) -> Option<CleanupWindow> {
    MADE_UP.set(Some(places));
    open(true, None, |_| {}, |_| {});
    WINDOW.with_borrow(|slot| slot.as_ref().map(|(ui, _)| ui.clone_strong()))
}

fn places() -> Option<Places> {
    #[cfg(feature = "desktop-acceptance")]
    return MADE_UP.with_borrow(Clone::clone);
    #[cfg(not(feature = "desktop-acceptance"))]
    Places::here()
}

fn settings() -> Option<PathBuf> {
    if cfg!(feature = "desktop-acceptance") {
        return None;
    }
    folder_setup::settings_path("cleanup.toml").ok()
}

fn administrator() -> bool {
    #[link(name = "shell32")]
    extern "system" {
        fn IsUserAnAdmin() -> i32;
    }
    unsafe { IsUserAnAdmin() != 0 }
}

/// `show` opens a folder in the main window.
pub(crate) fn open(dark: bool, scope: Option<PathBuf>, show: impl Fn(PathBuf) + 'static, duplicates: impl Fn(PathBuf) + 'static) {
    if WINDOW.with_borrow(Option::is_none) {
        let ui = match CleanupWindow::new() {
            Ok(ui) => ui,
            Err(error) => return tracing::warn!(%error, "Could not open Clean up"),
        };
        let path = settings();
        let saved = path.as_deref().and_then(|path| std::fs::read_to_string(path).ok()).and_then(|text| toml::from_str(&text).ok()).unwrap_or_default();
        let desk = Rc::new(RefCell::new(Desk { rules: rules::rules(), path, saved, ..Desk::default() }));
        wire(&ui, &desk);
        WINDOW.set(Some((ui, desk)));
    }
    let Some((ui, desk)) = WINDOW.with_borrow(|slot| slot.as_ref().map(|(ui, desk)| (ui.clone_strong(), desk.clone()))) else { return };
    let foreground = window_placement::foreground_window();
    let shown = ui.window().is_visible();
    {
        let mut desk = desk.borrow_mut();
        desk.show = Some(Rc::new(show));
        desk.duplicates = Some(Rc::new(duplicates));
        storage::set_scope(&ui, &mut desk.storage, scope);
    }
    ui.set_dark(dark);
    if ui.show().is_err() {
        return;
    }
    crate::options::dress(&ui);
    if !shown {
        window_placement::position(ui.window(), foreground, SearchPlacement::ActiveMonitor);
        // Looking only reads, so it can begin at once.
        look(&ui, &desk);
    }
    if ui.get_tab() == 1 { storage::scan(&ui, &desk); }
    window_placement::raise(ui.window());
    ui.invoke_focus_keys();
}

fn wire(ui: &CleanupWindow, desk: &Rc<RefCell<Desk>>) {
    storage::wire(ui, desk);
    macro_rules! on {
        ($name:ident, |$ui:ident, $desk:ident $(, $argument:ident)*| $body:expr) => {{
            let ($desk, weak) = (desk.clone(), ui.as_weak());
            ui.$name(move |$($argument),*| {
                let Some($ui) = weak.upgrade() else { return };
                $body
            });
        }};
    }
    on!(on_look, |ui, desk| look(&ui, &desk));
    on!(on_stop, |_ui, desk| desk.borrow().token.store(true, Ordering::Relaxed));
    on!(on_turn, |ui, desk, index, on| {
        choose(&desk, &[index as usize], on);
        paint(&ui, &desk.borrow());
    });
    on!(on_turn_group, |ui, desk, group, on| {
        let members = {
            let desk = desk.borrow();
            (0..desk.rules.len()).filter(|&index| desk.rules[index].group == group as usize && desk.findings.get(index).is_some_and(|found| found.state == State::Ready)).collect::<Vec<_>>()
        };
        choose(&desk, &members, on);
        paint(&ui, &desk.borrow());
    });
    on!(on_expand, |ui, desk, index| {
        let index = index as usize;
        let mut desk = desk.borrow_mut();
        desk.open = (desk.open != Some(index)).then_some(index);
        paint(&ui, &desk);
    });
    on!(on_show_folder, |_ui, desk, index| {
        let (root, show) = {
            let desk = desk.borrow();
            (desk.findings.get(index as usize).and_then(|found| found.roots.first().cloned()), desk.show.clone())
        };
        if let (Some(root), Some(show)) = (root, show) {
            show(root);
        }
    });
    on!(on_clean, |ui, desk| clean(&ui, &desk));
    on!(on_dismiss, |ui, desk| {
        desk.borrow().token.store(true, Ordering::Relaxed);
        desk.borrow().storage.stop();
        let _ = ui.hide();
    });
    let desk = desk.clone();
    ui.window().on_close_requested(move || {
        desk.borrow().token.store(true, Ordering::Relaxed);
        desk.borrow().storage.stop();
        slint::CloseRequestResponse::HideWindow
    });
}

fn choose(desk: &RefCell<Desk>, members: &[usize], on: bool) {
    let mut desk = desk.borrow_mut();
    for &index in members {
        let Some(rule) = desk.rules.get(index).cloned() else { continue };
        if let Some(slot) = desk.on.get_mut(index) {
            *slot = on;
        }
        // Emptying the Recycle Bin is decided anew each time.
        if rule.bin {
            continue;
        }
        if rule.on == on {
            desk.saved.chosen.remove(&rule.id);
        } else {
            desk.saved.chosen.insert(rule.id, on);
        }
    }
    save(&desk);
}

fn save(desk: &Desk) {
    let Some(path) = &desk.path else { return };
    let report = |error: Option<String>| {
        if let Some(error) = error {
            tracing::warn!(%error, "Could not remember the choices for Clean up");
        }
    };
    if let Err(error) = crate::settings_write::save(path.clone(), desk.saved.clone(), report) {
        report(Some(error.to_string()));
    }
}

fn begin(desk: &RefCell<Desk>) -> Arc<AtomicBool> {
    let mut desk = desk.borrow_mut();
    desk.token.store(true, Ordering::Relaxed);
    desk.token = Arc::default();
    desk.token.clone()
}

/// Leaves the keyboard and the search alone while it works.
fn quietly(work: impl FnOnce() + Send + 'static) {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
    std::thread::spawn(move || {
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
        work();
    });
}

fn look(ui: &CleanupWindow, desk: &Rc<RefCell<Desk>>) {
    let token = begin(desk);
    let (rules, places) = {
        let mut desk = desk.borrow_mut();
        (desk.findings, desk.open) = (Vec::new(), None);
        desk.places = places();
        (desk.rules.clone(), desk.places.clone())
    };
    ui.set_rows(ModelRc::default());
    ui.set_kinds(ModelRc::default());
    ui.set_done(0.);
    ui.set_size("0 B".into());
    ui.set_note("Looking through temporary files and caches…".into());
    ui.set_last(remember(&desk.borrow().saved).into());
    ui.set_stage(0);
    let Some(places) = places else {
        ui.set_stage(1);
        ui.set_note("Windows did not say where it keeps temporary files".into());
        return;
    };
    let weak = ui.as_weak();
    quietly(move || {
        let count = rules.len();
        let step = (weak.clone(), token.clone());
        let findings = sweep::look_everywhere(&rules, &places, administrator(), &token, |done| {
            let token = step.1.clone();
            let _ = step.0.upgrade_in_event_loop(move |ui| {
                if !token.load(Ordering::Relaxed) {
                    ui.set_done(done as f32 / count as f32);
                }
            });
        });
        let stopped = token.load(Ordering::Relaxed);
        let _ = weak.upgrade_in_event_loop(move |ui| {
            let Some(desk) = WINDOW.with_borrow(|slot| slot.as_ref().map(|(_, desk)| desk.clone())) else { return };
            if !Arc::ptr_eq(&desk.borrow().token, &token) {
                return;
            }
            if stopped {
                ui.set_stage(1);
                ui.set_note("Stopped. Nothing was changed".into());
                return;
            }
            let mut desk = desk.borrow_mut();
            desk.on = desk.rules.iter().map(|rule| desk.saved.chosen.get(&rule.id).copied().unwrap_or(rule.on)).collect();
            desk.findings = findings;
            ui.set_stage(1);
            paint(&ui, &desk);
        });
    });
}

fn chosen(desk: &Desk) -> impl Iterator<Item = usize> + '_ {
    desk.findings.iter().enumerate().filter(|(index, found)| found.state == State::Ready && desk.on[*index]).map(|(index, _)| index)
}

fn biggest(finding: &Finding) -> Vec<(SharedString, SharedString)> {
    let mut files = finding.items.iter().filter(|item| item.size > 0).collect::<Vec<_>>();
    let most = SHOWN.min(files.len());
    if most > 0 {
        files.select_nth_unstable_by_key(most - 1, |item| std::cmp::Reverse(item.size));
        files.truncate(most);
        files.sort_by_key(|item| std::cmp::Reverse(item.size));
    }
    files
        .into_iter()
        .map(|item| {
            // The place is written above the list already.
            let short = finding.roots.iter().find_map(|root| item.path.strip_prefix(root).ok()).unwrap_or(&item.path);
            (short.to_string_lossy().as_ref().into(), format_bytes(item.size).into())
        })
        .collect()
}

fn paint(ui: &CleanupWindow, desk: &Desk) {
    let mut rows = Vec::new();
    let mut apart = Vec::new();
    let mut kinds = Vec::<(usize, u64)>::new();
    for (group, title) in GROUPS.iter().enumerate() {
        let members = (0..desk.findings.len()).filter(|&index| desk.rules[index].group == group).collect::<Vec<_>>();
        let mut ready = members.iter().copied().filter(|&index| desk.findings[index].state == State::Ready).collect::<Vec<_>>();
        ready.sort_by_key(|&index| std::cmp::Reverse(desk.findings[index].bytes));
        for &index in &members {
            if let State::Skipped(reason) = &desk.findings[index].state {
                let size = desk.findings[index].bytes;
                let size = if size > 0 { format_bytes(size) } else { String::new() };
                apart.push(CleanRow { kind: 2, index: index as i32, title: desk.rules[index].name.as_str().into(), note: reason.as_str().into(), size: size.into(), ..CleanRow::default() });
            }
        }
        if ready.is_empty() {
            continue;
        }
        let picked = ready.iter().filter(|&&index| desk.on[index]).map(|&index| desk.findings[index].bytes).sum::<u64>();
        if picked > 0 {
            kinds.push((group, picked));
        }
        let total = ready.iter().map(|&index| desk.findings[index].bytes).sum::<u64>();
        rows.push(CleanRow { kind: 0, index: group as i32, tone: group as i32, title: (*title).into(), size: format_bytes(total).into(), on: ready.iter().all(|&index| desk.on[index]), ..CleanRow::default() });
        for &index in &ready {
            let (rule, found) = (&desk.rules[index], &desk.findings[index]);
            let open = desk.open == Some(index);
            let (names, sizes) = if open { biggest(found).into_iter().unzip() } else { (Vec::new(), Vec::new()) };
            let mut count = plural(found.files as usize, if rule.bin { "item" } else { "file" });
            if found.recent > 0 {
                count += &format!("  ·  {} too new and stay", grouped(&found.recent.to_string()));
            }
            rows.push(CleanRow {
                kind: 1,
                index: index as i32,
                tone: group as i32,
                title: rule.name.as_str().into(),
                note: rule.note.as_str().into(),
                size: format_bytes(found.bytes).into(),
                on: desk.on[index],
                open,
                count: count.into(),
                place: found.roots.iter().map(|root| root.to_string_lossy()).collect::<Vec<_>>().join("\n").into(),
                files: ModelRc::new(VecModel::from(names)),
                sizes: ModelRc::new(VecModel::from(sizes)),
            });
        }
    }
    if !apart.is_empty() {
        rows.push(CleanRow { kind: 3, title: "Left alone for now".into(), ..CleanRow::default() });
        rows.append(&mut apart);
    }
    let (files, bytes, places) = chosen(desk).fold((0, 0, 0), |(files, bytes, places), index| (files + desk.findings[index].files, bytes + desk.findings[index].bytes, places + 1));
    let mut start = 0.;
    let shares = kinds.into_iter().map(|(group, size)| {
        let part = size as f32 / bytes.max(1) as f32;
        let share = KindShare { name: GROUPS[group].into(), detail: format_bytes(size).into(), start, part, tone: group as i32 };
        start += part;
        share
    });
    ui.set_kinds(ModelRc::new(VecModel::from(shares.collect::<Vec<_>>())));
    ui.set_size(format_bytes(bytes).into());
    let found = desk.findings.iter().any(|found| found.state == State::Ready);
    ui.set_note(match (places, found) {
        (0, false) => "Everything is clean already".into(),
        (0, true) => "Choose what to clean below".into(),
        _ => format!("{} in {}", plural(files as usize, "file"), plural(places, "place")).into(),
    });
    ui.set_can_clean(places > 0);
    let bin = chosen(desk).any(|index| desk.rules[index].bin);
    let warning = if bin { "This includes the scanned Recycle Bin items. " } else { "" };
    ui.set_question(format!("{warning}{} will be deleted for good, not moved to the Recycle Bin. Files that are in use stay.", plural(files as usize, "file")).into());
    ui.set_rows(ModelRc::new(VecModel::from(rows)));
}

fn remember(saved: &Saved) -> String {
    let Some((time, freed)) = saved.last else { return String::new() };
    let days = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_secs().saturating_sub(time) / 86_400;
    let when = match days {
        0 => "today".to_owned(),
        1 => "yesterday".into(),
        days => format!("{days} days ago"),
    };
    format!("Last cleaned {when}, {} removed  ·  {} in total", format_bytes(freed), format_bytes(saved.total))
}

fn clean(ui: &CleanupWindow, desk: &Rc<RefCell<Desk>>) {
    if ui.get_stage() != 1 { return; }
    let (work, bin, places) = {
        let desk = desk.borrow();
        let chosen = chosen(&desk).collect::<Vec<_>>();
        let bin = chosen.iter().find(|&&i| desk.rules[i].bin).map(|&i| desk.findings[i].bin.clone());
        let work = chosen.into_iter().filter(|&index| !desk.rules[index].bin).map(|index| (desk.rules[index].clone(), desk.findings[index].clone())).collect::<Vec<_>>();
        (work, bin, desk.places.clone())
    };
    let Some(places) = places.filter(|_| !work.is_empty() || bin.is_some()) else { return };
    let token = begin(desk);
    let total = work.iter().map(|(_, found)| found.files).sum::<u64>().max(1);
    ui.set_done(0.);
    ui.set_size("0 B".into());
    ui.set_note("Cleaning…".into());
    ui.set_stage(2);
    let weak = ui.as_weak();
    quietly(move || {
        let drive = places.local.clone();
        let before = file_jobs::room(&drive).map(|(free, _)| free);
        let progress = Arc::new(Progress { files: 0.into(), bytes: 0.into() });
        let finished = Arc::new(AtomicBool::new(false));
        let watcher = std::thread::spawn({
            let (progress, finished, weak, token) = (progress.clone(), finished.clone(), weak.clone(), token.clone());
            move || {
                while !finished.load(Ordering::Relaxed) {
                    let (files, bytes) = (progress.files.load(Ordering::Relaxed), progress.bytes.load(Ordering::Relaxed));
                    let token = token.clone();
                    let _ = weak.upgrade_in_event_loop(move |ui| {
                        if !token.load(Ordering::Relaxed) && ui.get_stage() == 2 {
                            ui.set_done(files as f32 / total as f32);
                            ui.set_size(format_bytes(bytes).into());
                        }
                    });
                    std::thread::sleep(Duration::from_millis(60));
                }
            }
        });
        let mut sum = Swept::default();
        let mut opened = 0;
        let mut failures = Vec::new();
        for (rule, finding) in &work {
            if token.load(Ordering::Relaxed) {
                break;
            }
            // The app may have started since the look.
            if !rule.apps.is_empty() && sweep::running().iter().any(|name| rule.apps.contains(&name.as_str())) {
                opened += finding.files;
                continue;
            }
            let swept = sweep::sweep(finding, &places, &token, &progress);
            sum.files += swept.files;
            sum.bytes += swept.bytes;
            sum.busy += swept.busy;
            sum.changed += swept.changed;
            if swept.failed > 0 {
                failures.push(rule.name.clone());
            }
            sum.failed += swept.failed;
            sum.gone += swept.gone;
        }
        if let Some(bin) = bin.filter(|_| places.recycle_bin) {
            use crate::workspace::recycle_bin::BinOutcome;
            let before_bin = sum.failed;
            bin.clean(&token, |outcome| match outcome {
                BinOutcome::Removed(bytes) => {
                    sum.files += 1;
                    sum.bytes = sum.bytes.saturating_add(bytes);
                }
                BinOutcome::Changed => sum.changed += 1,
                BinOutcome::Failed => sum.failed += 1,
            });
            if sum.failed > before_bin {
                failures.push("Recycle Bin".to_owned());
            }
        }
        finished.store(true, Ordering::Relaxed);
        let _ = watcher.join();
        let free = file_jobs::room(&drive).map(|(free, _)| free);
        let stopped = token.load(Ordering::Relaxed);
        let _ = weak.upgrade_in_event_loop(move |ui| {
            let Some(desk) = WINDOW.with_borrow(|slot| slot.as_ref().map(|(_, desk)| desk.clone())) else { return };
            {
                let mut desk = desk.borrow_mut();
                if sum.files > 0 {
                    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_secs();
                    desk.saved.last = Some((now, sum.bytes));
                    desk.saved.total += sum.bytes;
                    save(&desk);
                }
                desk.findings.clear();
            }
            ui.set_done(1.);
            ui.set_size(format_bytes(sum.bytes).into());
            let mut message = report(&sum, opened, stopped);
            if !failures.is_empty() {
                message.push_str(&format!("  ·  Check {}", failures.join(", ")));
            }
            ui.set_note(message.into());
            ui.set_room(match (before, free) {
                (Some(before), Some(free)) => format!("{} is free on this drive now, {} before", format_bytes(free), format_bytes(before)).into(),
                _ => Default::default(),
            });
            ui.set_last(remember(&desk.borrow().saved).into());
            ui.set_rows(ModelRc::default());
            ui.set_stage(3);
        });
    });
}

fn report(sum: &Swept, opened: u64, stopped: bool) -> String {
    let mut parts = vec![format!("{} deleted", plural(sum.files as usize, "file"))];
    if stopped {
        parts.insert(0, "Stopped".into());
    }
    if sum.busy > 0 {
        parts.push(format!("{} in use and kept", grouped(&sum.busy.to_string())));
    }
    if sum.changed > 0 {
        parts.push(format!("{} changed since the look and kept", grouped(&sum.changed.to_string())));
    }
    if sum.failed > 0 {
        parts.push(format!("{} failed", sum.failed));
    }
    if sum.gone > 0 {
        parts.push(format!("{} already gone", sum.gone));
    }
    if opened > 0 {
        parts.push(format!("{} kept because their app was opened", grouped(&opened.to_string())));
    }
    parts.join("  ·  ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_report_says_what_stayed() {
        let partial = Swept { failed: 2, gone: 1, ..Swept::default() };
        assert_eq!(report(&partial, 0, true), "Stopped  ·  0 files deleted  ·  2 failed  ·  1 already gone");
        let sum = Swept { files: 1200, bytes: 5, busy: 3, ..Swept::default() };
        assert_eq!(report(&sum, 0, false), "1,200 files deleted  ·  3 in use and kept");
        assert_eq!(report(&Swept::default(), 4, true), "Stopped  ·  0 files deleted  ·  4 kept because their app was opened");
        assert_eq!(remember(&Saved::default()), "");
        assert!(remember(&Saved { last: Some((0, 1024)), total: 2048, ..Saved::default() }).ends_with("1.0 KB removed  ·  2.0 KB in total"));
    }
}
