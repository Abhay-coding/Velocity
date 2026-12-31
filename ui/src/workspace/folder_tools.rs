use std::{cell::RefCell, path::{Path, PathBuf}, sync::{Arc, Mutex}};

use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, Model, ModelRc, VecModel};

use super::{model::{Category, Location, ViewSettings}, Browser};
use crate::{FolderTools, WorkspaceWindow};

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Limits {
    pub minimum: Option<u64>,
    pub maximum: Option<u64>,
    pub since: Option<u64>,
    pub until: Option<u64>,
}

impl Limits {
    pub fn includes(&self, size: Option<u64>, modified: Option<u64>) -> bool {
        self.minimum.is_none_or(|min| size.is_some_and(|size| size >= min))
            && self.maximum.is_none_or(|max| size.is_some_and(|size| size <= max))
            && self.since.is_none_or(|first| modified.is_some_and(|time| time >= first))
            && self.until.is_none_or(|last| modified.is_some_and(|time| time < last))
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Preset {
    name: String,
    query: String,
    category: i32,
    recursive: bool,
    limits: Limits,
}

#[derive(Clone, Serialize, Deserialize)]
struct Rule {
    folder: PathBuf,
    descendants: bool,
    layout: ViewSettings,
    descending: bool,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Preferences {
    filters: Vec<Preset>,
    views: Vec<Rule>,
}

/// So many places keep a view of their own. The ones that were changed longest ago leave first.
const MOST_VIEWS: usize = 1_000;

struct Store {
    file: Option<PathBuf>,
    data: Mutex<Result<Preferences, String>>,
    /// Views that were just changed, with a number for each change. They leave once they are in the file.
    recent: Mutex<(u64, Vec<(u64, Rule)>)>,
    io: Mutex<()>,
}

// Options and window callbacks run on the UI thread.
thread_local! {
    static STORE: RefCell<Option<Arc<Store>>> = const { RefCell::new(None) };
}

pub(crate) fn configure(file: Option<PathBuf>) {
    let data = read_preferences(file.as_deref());
    STORE.set(Some(Arc::new(Store { file, data: Mutex::new(data), recent: Mutex::default(), io: Mutex::new(()) })));
}

fn store() -> Arc<Store> {
    STORE.with_borrow_mut(|slot| slot.get_or_insert_with(|| Arc::new(Store {
        file: None, data: Mutex::new(Ok(Preferences::default())), recent: Mutex::default(), io: Mutex::new(()),
    })).clone())
}

fn read_preferences(file: Option<&Path>) -> Result<Preferences, String> {
    crate::folder_setup::index_settings(file)
        .map_err(|error| error.replace("index settings", "folder filter and view settings"))
}

fn selected_preset(prefs: &Preferences, name: &str) -> Result<usize, String> {
    prefs.filters.iter().position(|preset| preset.name.eq_ignore_ascii_case(name))
        .ok_or_else(|| "This saved filter is no longer available. Choose another filter.".into())
}

impl Preferences {
    /// Gives a folder this view. One that also counts for its subfolders goes on doing so.
    fn keep_view(&mut self, mut rule: Rule) {
        let folder = key(&rule.folder);
        self.views.retain(|old| {
            let same = key(&old.folder) == folder;
            rule.descendants |= same && old.descendants;
            !same
        });
        self.views.push(rule);
        let mut extra = self.views.len().saturating_sub(MOST_VIEWS);
        self.views.retain(|rule| {
            let leaves = extra > 0 && !rule.descendants;
            extra -= usize::from(leaves);
            !leaves
        });
    }
}

impl Store {
    fn change(&self, edit: impl FnOnce(&mut Preferences) -> Result<(), String>) -> Result<(), String> {
        let _io = self.io.lock().unwrap();
        let mut next = match self.file.as_deref() {
            Some(file) => read_preferences(Some(file))?,
            None => self.data.lock().unwrap().clone()?,
        };
        let recent = self.recent.lock().unwrap().1.clone();
        recent.iter().for_each(|(_, rule)| next.keep_view(rule.clone()));
        edit(&mut next)?;
        if let Some(file) = &self.file {
            crate::folder_setup::save(file, &next).map_err(|error| error.to_string())?;
        }
        *self.data.lock().unwrap() = Ok(next);
        self.recent.lock().unwrap().1.retain(|(number, _)| recent.iter().all(|(written, _)| written != number));
        Ok(())
    }
}

#[cfg(test)]
fn change(edit: impl FnOnce(&mut Preferences) -> Result<(), String>) -> Result<(), String> {
    store().change(edit)
}

fn key(folder: &Path) -> String {
    folder.to_string_lossy().to_lowercase()
}

/// What the views of a place are kept under. All archives share one, and so do all searches of the whole PC.
fn place(location: &Location) -> Option<PathBuf> {
    // No folder has a name like these.
    let named = |name: &str| Some(PathBuf::from(format!("place:{name}")));
    match location {
        Location::Folder { path } => Some(path.clone()),
        Location::Home => None,
        Location::Indexed => named("search"),
        Location::Computer => named("computer"),
        Location::Archive { .. } => named("archive"),
        Location::Tag { id, .. } => named(&format!("tag:{id}")),
        Location::Namespace { address, .. } => named(address),
        Location::Phone { path } => named(&path.to_string_lossy()),
    }
}

/// The view that somebody gave this place, or a folder around it together with its subfolders.
pub(super) fn view(location: &Location) -> Option<(ViewSettings, bool)> {
    let folder = place(location)?;
    let around: Vec<_> = folder.ancestors().map(key).collect();
    STORE.with_borrow(|store| {
        let store = store.as_ref()?;
        let shown = |rule: &Rule| (rule.layout.clone(), rule.descending);
        if let Some((_, rule)) = store.recent.lock().unwrap().1.iter().find(|(_, rule)| key(&rule.folder) == around[0]) {
            return Some(shown(rule));
        }
        let data = store.data.lock().unwrap();
        let depth = |rule: &Rule| {
            let folder = key(&rule.folder);
            around.iter().position(|name| *name == folder).filter(|depth| *depth == 0 || rule.descendants)
        };
        data.as_ref().ok()?.views.iter().filter_map(|rule| Some((depth(rule)?, rule))).min_by_key(|(depth, _)| *depth).map(|(_, rule)| shown(rule))
    })
}

/// Keeps the view of this place from now on. The file follows a moment later.
pub(super) fn remember(location: &Location, layout: &ViewSettings, descending: bool) {
    let Some(folder) = place(location) else { return };
    let store = store();
    let layout = ViewSettings { category: Category::All, ..layout.clone() };
    {
        let (number, recent) = &mut *store.recent.lock().unwrap();
        *number += 1;
        let name = key(&folder);
        recent.retain(|(_, rule)| key(&rule.folder) != name);
        recent.push((*number, Rule { folder, descendants: false, layout, descending }));
    }
    let write = {
        let store = store.clone();
        move || if let Err(error) = store.change(|_| Ok(())) {
            tracing::warn!(%error, "The view of a folder is only kept until Velocity closes");
        }
    };
    match store.file.clone() {
        Some(file) => if let Err(error) = crate::settings_write::later(file, move |_| write()) {
            tracing::warn!(%error, "The view of a folder cannot be saved");
        },
        None => write(),
    }
}

const UNITS: [(&str, u64); 4] = [("GB", 1 << 30), ("MB", 1 << 20), ("KB", 1 << 10), ("B", 1)];

/// Reads "10 MB" or "1.5gb". A number alone counts KB, as Windows shows sizes.
fn bytes(text: &str) -> Option<u64> {
    let split = text.find(|letter: char| letter.is_ascii_alphabetic()).unwrap_or(text.len());
    let (number, unit) = (text[..split].trim(), text[split..].trim().to_ascii_uppercase());
    let unit = match unit.as_str() {
        "" | "K" | "KIB" => "KB",
        "M" | "MIB" => "MB",
        "G" | "GIB" => "GB",
        unit => unit,
    };
    let scale = UNITS.iter().find(|(name, _)| *name == unit)?.1;
    if let Ok(whole) = number.parse::<u64>() { return whole.checked_mul(scale); }
    let size = number.replace(',', ".").parse::<f64>().ok()? * scale as f64;
    (size.is_finite() && (0. ..=1e18).contains(&size)).then_some(size.round() as u64)
}

/// The shortest way to write a size that reads back as the same number.
fn size_text(bytes: u64) -> String {
    let (unit, scale) = UNITS.into_iter().find(|(_, scale)| bytes >= *scale && bytes % scale == 0).unwrap_or(("KB", 1 << 10));
    format!("{} {unit}", bytes / scale)
}

fn fields(minimum: &str, maximum: &str, since: &str, until: &str) -> Result<Limits, String> {
    let parse_size = |text: &str| -> Result<Option<u64>, String> {
        let text = text.trim();
        if text.is_empty() { return Ok(None); }
        bytes(text).map(Some).ok_or_else(|| "Write a size like 500 KB, 10 MB or 2 GB.".into())
    };
    let parse_day = |text: &str, inclusive_end| -> Result<Option<u64>, String> {
        let text = text.trim();
        if text.is_empty() { return Ok(None); }
        chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d").ok()
            .and_then(|day| if inclusive_end { day.succ_opt() } else { Some(day) })
            .and_then(|day| day.and_hms_opt(0, 0, 0))
            .and_then(|day| day.and_local_timezone(chrono::Local).earliest())
            .and_then(|day| u64::try_from(day.timestamp()).ok())
            .map(Some).ok_or_else(|| "Write a date like 2026-08-31.".into())
    };
    let limits = Limits {
        minimum: parse_size(minimum)?,
        maximum: parse_size(maximum)?,
        since: parse_day(since, false)?,
        until: parse_day(until, true)?,
    };
    if limits.minimum.zip(limits.maximum).is_some_and(|(min, max)| min > max)
        || limits.since.zip(limits.until).is_some_and(|(first, last)| first >= last)
    {
        return Err("The first size or date must come before the last one.".into());
    }
    Ok(limits)
}

/// The month that holds a row. The first rows of the months come in order.
fn month_at(starts: impl Iterator<Item = i32>, row: i32) -> i32 {
    (starts.take_while(|start| *start <= row).count() as i32 - 1).max(0)
}

fn paint(ui: &WorkspaceWindow) {
    let desk = ui.global::<FolderTools>();
    let store = store();
    let data = store.data.lock().unwrap();
    let names = data.as_ref().ok().map(|prefs| {
        prefs.filters.iter().map(|preset| preset.name.as_str().into()).collect::<Vec<_>>()
    }).unwrap_or_default();
    desk.set_names(ModelRc::new(VecModel::from(names)));
}

const DUPLICATE: &str = "That name already exists. Choose Replace saved filter to update it.";

fn save_preset(prefs: &mut Preferences, preset: Preset, replace: bool) -> Result<(), String> {
    match (selected_preset(prefs, &preset.name), replace) {
        (Ok(index), true) => prefs.filters[index] = preset,
        (Err(_), false) => prefs.filters.push(preset),
        (Ok(_), false) => return Err(DUPLICATE.into()),
        (Err(error), true) => return Err(error),
    }
    Ok(())
}

fn update_on_worker(
    browser: &Browser, ui: &WorkspaceWindow, duplicate_name: Option<String>,
    task: impl FnOnce(&Store) -> Result<&'static str, String> + Send + 'static,
) {
    let desk = ui.global::<FolderTools>();
    desk.set_busy(true);
    let (store, weak) = (store(), ui.as_weak());
    browser.services.runtime.spawn_blocking(move || {
        let result = task(&store);
        let _ = weak.upgrade_in_event_loop(move |ui| {
            let desk = ui.global::<FolderTools>();
            desk.set_busy(false);
            if !desk.get_open() { return; }
            let selected = desk.get_names().row_data(desk.get_selected() as usize);
            paint(&ui);
            let names = desk.get_names();
            desk.set_selected(selected.and_then(|name| names.iter().position(|entry| entry == name))
                .map_or(-1, |index| index as i32));
            let duplicate = result.as_ref().is_err_and(|error| error == DUPLICATE);
            desk.set_update_name(if duplicate { duplicate_name.unwrap_or_default().into() } else { "".into() });
            desk.set_failed(result.is_err());
            desk.set_message(result.map_or_else(|error| error, str::to_owned).into());
        });
    });
}

impl Browser {
    pub(super) fn wire_folder_tools(&self, ui: &WorkspaceWindow) {
        let desk = ui.global::<FolderTools>();
        let (weak, browser) = (ui.as_weak(), self.clone());
        desk.on_show(move || {
            let Some(ui) = weak.upgrade() else { return };
            let state = browser.state.lock().unwrap();
            let Some(pane) = state.active().map(|tab| tab.active()).filter(|pane| pane.view().location.path().is_some()) else { return };
            let desk = ui.global::<FolderTools>();
            desk.set_query(pane.view().query.as_str().into());
            desk.set_recursive(pane.view().recursive);
            desk.set_category(pane.layout.category as i32);
            let limits = &pane.view().limits;
            let size = |bytes: Option<u64>| bytes.map(size_text).unwrap_or_default();
            let day = |seconds: Option<u64>, end: bool| {
                seconds.and_then(|seconds| chrono::DateTime::from_timestamp(seconds as i64, 0))
                    .map(|date| date.with_timezone(&chrono::Local).date_naive())
                    .and_then(|date| if end { date.pred_opt() } else { Some(date) })
                    .map(|date| date.format("%Y-%m-%d").to_string())
                    .unwrap_or_default()
            };
            desk.set_minimum(size(limits.minimum).into());
            desk.set_maximum(size(limits.maximum).into());
            desk.set_since(day(limits.since, false).into());
            desk.set_until(day(limits.until, true).into());
            desk.set_name("".into());
            desk.set_selected(-1);
            desk.set_update_name("".into());
            desk.set_failed(false);
            desk.set_message("".into());
            paint(&ui);
            desk.set_open(true);
            if !desk.get_busy() {
                let (store, weak) = (store(), ui.as_weak());
                browser.services.runtime.spawn_blocking(move || {
                    let _io = store.io.lock().unwrap();
                    if let Some(file) = &store.file {
                        let data = read_preferences(Some(file));
                        *store.data.lock().unwrap() = data;
                    }
                    let _ = weak.upgrade_in_event_loop(move |ui| {
                        let desk = ui.global::<FolderTools>();
                        if !desk.get_open() || desk.get_busy() || !desk.get_message().is_empty() { return; }
                        paint(&ui);
                        let error = self::store().data.lock().unwrap().as_ref().err().cloned();
                        desk.set_failed(error.is_some());
                        desk.set_message(error.unwrap_or_default().into());
                    });
                });
            }
        });
        let (weak, browser) = (ui.as_weak(), self.clone());
        super::lines::wire(ui);
        ui.global::<crate::FileDesk>().on_photo_month(|starts, row| month_at(starts.iter(), row));
        desk.on_day(|ago| {
            let today = chrono::Local::now().date_naive();
            today.checked_sub_days(chrono::Days::new(ago.max(0) as u64)).unwrap_or(today).format("%Y-%m-%d").to_string().into()
        });
        desk.on_act(move |action| {
            let Some(ui) = weak.upgrade() else { return };
            let desk = ui.global::<FolderTools>();
            if desk.get_busy() && matches!(action, 2..=8) { return; }
            // The model belongs to this window. Another window may have removed an earlier row.
            let selected = desk.get_names().row_data(desk.get_selected() as usize);
            let preset = || -> Result<Preset, String> {
                let name = desk.get_name().trim().to_owned();
                let query = desk.get_query().trim().to_owned();
                let limits = fields(&desk.get_minimum(), &desk.get_maximum(), &desk.get_since(), &desk.get_until())?;
                Ok(Preset { name, query, limits, category: desk.get_category(), recursive: desk.get_recursive() })
            };
            let run = |preset: Preset| {
                browser.navigate(&ui, |pane| pane.set_filter(preset.query, preset.recursive, Category::from_number(preset.category), preset.limits));
                desk.set_open(false);
                ui.invoke_focus_list();
            };
            let result = match action {
                0 => { desk.set_open(false); ui.invoke_focus_list(); return; }
                1 => preset().map(|preset| { run(preset); "Filter applied." }),
                2 | 8 => preset().and_then(|preset| {
                    if preset.name.is_empty() || preset.name.chars().count() > 64 || preset.name.chars().any(char::is_control) {
                        return Err("Enter a name of up to 64 characters.".into());
                    }
                    let replace = action == 8;
                    if replace && desk.get_name() != desk.get_update_name() {
                        return Err("Confirm the name again before replacing a filter.".into());
                    }
                    update_on_worker(&browser, &ui, Some(desk.get_name().to_string()), move |store| {
                        store.change(|prefs| save_preset(prefs, preset, replace))?;
                        Ok(if replace { "Saved filter replaced." } else { "Filter saved. Find it at the top." })
                    });
                    Ok("Saving filter…")
                }),
                3 => {
                    let saved = (|| {
                        let name = selected.as_ref().ok_or_else(|| "Choose a saved filter.".to_owned())?;
                        let store = store();
                        let data = store.data.lock().unwrap();
                        let prefs = data.as_ref().map_err(Clone::clone)?;
                        selected_preset(prefs, name).map(|index| prefs.filters[index].clone())
                    })();
                    saved.map(|preset| { run(preset); "Saved filter applied." })
                }
                4 => {
                    update_on_worker(&browser, &ui, None, move |store| {
                        store.change(|prefs| {
                            let name = selected.as_ref().ok_or_else(|| "Choose a saved filter.".to_owned())?;
                            let index = selected_preset(prefs, name)?;
                            prefs.filters.remove(index);
                            Ok(())
                        })?;
                        Ok("Saved filter removed.")
                    });
                    Ok("Removing filter…")
                }
                5 | 6 | 7 => {
                    let state = browser.state.lock().unwrap();
                    let Some(pane) = state.active().map(|tab| tab.active()) else { return };
                    let Some(folder) = pane.view().location.path().map(Path::to_owned) else { return };
                    let rule = Rule { folder: folder.clone(), descendants: action == 6, layout: pane.layout.clone(), descending: pane.descending };
                    drop(state);
                    update_on_worker(&browser, &ui, None, move |store| {
                        store.change(|prefs| {
                            let folder = key(&folder);
                            prefs.views.retain(|rule| key(&rule.folder) != folder);
                            if action != 7 { prefs.views.push(rule); }
                            Ok(())
                        })?;
                        Ok(match action {
                            5 => "View saved for this folder.",
                            6 => "View saved for this folder and its subfolders.",
                            _ => "Saved view cleared for this folder.",
                        })
                    });
                    Ok("Saving view…")
                }
                _ => return,
            };
            desk.set_failed(result.is_err());
            desk.set_message(result.map_or_else(|error| error, str::to_owned).into());
        });
    }
}

#[test]
fn a_duplicate_filter_requires_explicit_replacement() {
    let mut preferences = Preferences::default();
    let preset = |name: &str, query: &str| Preset {
        name: name.into(), query: query.into(), category: 0, recursive: false, limits: Limits::default(),
    };
    save_preset(&mut preferences, preset("Photos", "original"), false).unwrap();
    assert!(save_preset(&mut preferences, preset("photos", "updated"), false).is_err());
    assert_eq!(preferences.filters[0].query, "original");
    save_preset(&mut preferences, preset("photos", "updated"), true).unwrap();
    assert_eq!(preferences.filters.len(), 1);
    assert_eq!(preferences.filters[0].query, "updated");
}

#[test]
fn saved_filter_selection_survives_changes_in_another_window() {
    let preset = |name: &str| Preset {
        name: name.into(), query: String::new(), category: 0, recursive: false, limits: Limits::default(),
    };
    let mut preferences = Preferences { filters: vec![preset("First"), preset("Second"), preset("Third")], ..Preferences::default() };
    preferences.filters.remove(0);
    assert_eq!(selected_preset(&preferences, "Second").unwrap(), 0);
    assert!(selected_preset(&preferences, "First").is_err());
}

#[test]
fn a_bad_settings_update_cannot_replace_saved_filters() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("folder-views-and-filters.toml");
    configure(Some(file.clone()));
    change(|prefs| {
        prefs.filters.push(Preset {
            name: "Photos".into(), query: String::new(), category: 2, recursive: true, limits: Limits::default(),
        });
        Ok(())
    }).unwrap();
    let saved = std::fs::read(&file).unwrap();
    std::fs::write(&file, b"[filters").unwrap();
    assert!(change(|prefs| { prefs.filters.clear(); Ok(()) }).is_err());
    assert_eq!(std::fs::read(&file).unwrap(), b"[filters");
    std::fs::write(&file, saved).unwrap();
    change(|prefs| { assert_eq!(prefs.filters[0].name, "Photos"); Ok(()) }).unwrap();
    STORE.set(None);
}

#[test]
fn the_nearest_folder_rule_wins_without_leaking_to_siblings() {
    let root = PathBuf::from(r"C:\pictures");
    let child = root.join("2026");
    let deep = child.join("winter");
    configure(None);
    change(|prefs| {
        prefs.views.push(Rule { folder: root.clone(), descendants: true, layout: ViewSettings::default(), descending: true });
        prefs.views.push(Rule { folder: child.clone(), descendants: false, layout: ViewSettings::default(), descending: false });
        Ok(())
    }).unwrap();
    let view = |folder: &Path| view(&Location::folder(folder.to_path_buf())).map(|(_, reverse)| reverse);
    assert_eq!(view(&child), Some(false));
    assert_eq!(view(&deep), Some(true));
    assert!(view(Path::new(r"C:\pictures-extra")).is_none());
    STORE.set(None);
}

#[test]
fn every_place_remembers_its_own_view() {
    use super::model::ViewMode;
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("views.toml");
    configure(Some(file.clone()));
    let look = |mode| ViewSettings { mode, category: Category::Images, ..ViewSettings::default() };
    let folder = |name: &str| Location::folder(Path::new(r"C:\Made up").join(name));
    let gallery = Location::Namespace { name: "Gallery".into(), address: "shell:::{gallery}".into() };
    let phone = Location::Phone { path: r"Phone\DCIM".into() };
    let archive = |name: &str| Location::Archive { path: name.into(), inside: String::new() };
    let places = [
        (folder("Pictures"), ViewMode::Grid), (folder("Downloads"), ViewMode::Details), (gallery.clone(), ViewMode::Thumbnails),
        (phone, ViewMode::Photos), (Location::Computer, ViewMode::Compact), (Location::Indexed, ViewMode::Grid), (archive("one.zip"), ViewMode::Columns),
    ];
    for (place, mode) in &places {
        remember(place, &look(*mode), true);
    }
    remember(&Location::Home, &look(ViewMode::Grid), true);
    let check = || {
        for (place, mode) in &places {
            let (layout, descending) = view(place).unwrap();
            assert_eq!((layout.mode, layout.category, descending), (*mode, Category::All, true), "{place:?}");
        }
        assert_eq!(view(&archive("two.7z")).unwrap().0.mode, ViewMode::Columns);
        assert!(view(&folder(r"Pictures\2026")).is_none() && view(&Location::Home).is_none());
    };
    check();
    crate::settings_write::flush();
    configure(Some(file.clone()));
    check();

    // A view for the subfolders too keeps counting for them when it changes.
    change(|prefs| { prefs.keep_view(Rule { folder: r"C:\Made up\Pictures".into(), descendants: true, layout: look(ViewMode::Grid), descending: false }); Ok(()) }).unwrap();
    remember(&folder("PICTURES"), &look(ViewMode::Photos), false);
    crate::settings_write::flush();
    assert_eq!(view(&folder(r"Pictures\2026")).unwrap().0.mode, ViewMode::Photos);

    // A damaged file stays as it is, and the views still work until the end.
    std::fs::write(&file, b"[views").unwrap();
    remember(&folder("Downloads"), &look(ViewMode::Photos), false);
    crate::settings_write::flush();
    assert_eq!(std::fs::read(&file).unwrap(), b"[views");
    assert_eq!(view(&folder("Downloads")).unwrap().0.mode, ViewMode::Photos);
    STORE.set(None);
}

#[test]
fn the_oldest_views_make_room_for_new_ones() {
    let mut preferences = Preferences::default();
    let rule = |name: String, descendants| Rule { folder: name.into(), descendants, layout: ViewSettings::default(), descending: false };
    preferences.keep_view(rule("tree".into(), true));
    for index in 0..MOST_VIEWS + 5 {
        preferences.keep_view(rule(format!("folder {index}"), false));
    }
    let has = |name: &str| preferences.views.iter().any(|rule| rule.folder == Path::new(name));
    assert_eq!(preferences.views.len(), MOST_VIEWS);
    assert!(has("tree") && !has("folder 5") && has("folder 6") && has("folder 1004"));
}

#[test]
fn filter_size_and_date_bounds_are_checked() {
    let limits = fields("1", "3", "2026-02-01", "2026-02-01").unwrap();
    assert!(limits.includes(Some(2048), limits.since));
    assert!(!limits.includes(Some(2048), limits.until));
    assert!(!limits.includes(None, limits.since));
    assert!(fields("3", "1", "", "").is_err());
}

#[test]
fn the_date_bar_follows_the_rows() {
    let month = |row| month_at([0, 4, 5, 20].into_iter(), row);
    assert_eq!([0, 3, 4, 5, 19, 20, 99].map(month), [0, 0, 1, 2, 2, 3, 3]);
    assert_eq!(month_at(std::iter::empty(), 7), 0);
}

#[test]
fn sizes_are_read_and_written_with_their_unit() {
    for (text, size) in [("3", 3 << 10), ("10 MB", 10 << 20), ("1.5gb", 3 << 29), ("0,5 mb", 1 << 19), ("700 b", 700), ("0", 0)] {
        assert_eq!(bytes(text), Some(size), "{text}");
        assert_eq!(bytes(&size_text(size)), Some(size), "{text}");
    }
    for text in ["ten", "5 TBs", "-1", "99999999999999999999 GB", "MB", "nan"] {
        assert_eq!(bytes(text), None, "{text}");
    }
    assert_eq!(size_text(100 << 20), "100 MB");
}

