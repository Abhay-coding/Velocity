//! The Settings page, and what it remembers about colors and starting with Windows.
use std::{
    cell::{Cell, RefCell},
    path::{Path, PathBuf},
    rc::Rc,
};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, Weak};

use crate::{commands, explorer_menu::registry::Key, folder_setup, glass, workspace, SearchBar, SettingsDesk, Theme, TourDesk};

mod style;

/// The argument for a start that waits near the clock.
pub(crate) const BACKGROUND: &str = "--background";

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Look {
    #[default]
    System,
    Light,
    Dark,
    Charcoal,
    Rose,
    VioletDark,
    VioletLight,
}

impl Look {
    fn named(name: &str) -> Self {
        match name {
            "light" => Self::Light,
            "dark" => Self::Dark,
            _ => Self::System,
        }
    }

    pub(crate) fn prefers_dark(self) -> bool {
        !matches!(self, Self::Light | Self::Rose | Self::VioletLight)
    }
}

/// What the text sizes in Settings stand for.
const TEXT_SIZES: [f32; 4] = [1., 1.1, 1.25, 1.5];

#[derive(Clone, Deserialize, Serialize)]
#[serde(default)]
struct Saved {
    /// Absent while config.toml decides.
    #[serde(skip_serializing_if = "Option::is_none")]
    theme: Option<Look>,
    windows_accent: bool,
    glass: bool,
    animations: bool,
    hover_folder_peeks: bool,
    cascade_folders: bool,
    recycle_shot: bool,
    /// Apps that ask for a file get Velocity instead of the window of Windows.
    choose_files: bool,
    /// Windows+E brings back the last tab instead of Home.
    key_continues: bool,
    style: style::Style,
    sidebar: Sidebar,
    language: usize,
    home: Home,
    /// A place in the list of text sizes.
    text_size: usize,
    /// Two fingers sideways on the touchpad go back and forward.
    swipe: bool,
    ask_before_deleting: bool,
    /// The question about opening folders was answered.
    welcomed: bool,
    /// The tour was opened, or its line on Home was closed.
    toured: bool,
    /// Velocity added itself to the Start menu once. Later only Settings does.
    start_menu: bool,
    /// Another Velocity is on this PC, and this copy was asked to stay beside it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    separate: bool,
}

impl Default for Saved {
    fn default() -> Self {
        Self { theme: None, windows_accent: false, glass: false, animations: true, hover_folder_peeks: true, cascade_folders: true, recycle_shot: false, choose_files: false, key_continues: false, style: style::Style::default(), sidebar: Sidebar::default(), language: 0, home: Home::default(), text_size: 0, swipe: true, ask_before_deleting: true, welcomed: false, toured: false, start_menu: false, separate: false }
    }
}

fn read_settings(path: &Path) -> anyhow::Result<Saved> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(toml::from_str(&text)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Saved::default()),
        Err(error) => Err(error.into()),
    }
}

fn read(path: &Path) -> Saved {
    read_settings(path).unwrap_or_else(|error| {
        tracing::warn!(%error, "Could not read appearance settings");
        Saved::default()
    })
}

/// The colors for a window that opens without the rest of Velocity.
pub(crate) fn saved_look(configured: &str) -> (Look, bool) {
    let saved = folder_setup::settings_path("appearance.toml").map(|path| read(&path)).unwrap_or_default();
    (saved.theme.unwrap_or_else(|| Look::named(configured)), saved.windows_accent)
}

pub(crate) fn is_separate(settings: &Path) -> bool {
    read(settings).separate
}

pub(crate) fn set_separate() {
    if let Some(desk) = desk().filter(|desk| !desk.saved.borrow().separate) {
        desk.change(|saved| saved.separate = true);
    }
}

/// The language of another copy, for a window that opens in its name.
pub(crate) fn use_language(settings: &Path) {
    let language = read(settings).language.min(LANGUAGES.len() - 1);
    crate::words::choose(language);
}

struct Desk {
    ui: Weak<SearchBar>,
    path: Option<PathBuf>,
    saved: RefCell<Saved>,
    load_problem: Option<String>,
    revision: Cell<u64>,
    configured: Look,
    windows_dark: Cell<bool>,
    style: style::Editor,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(default)]
struct Sidebar {
    density: i32,
    order: [i32; 5],
    tags: bool,
    dividers: bool,
    dock_devices: bool,
    icons_only: bool,
    tabs: bool,
}

const SIDEBAR_ORDER: [i32; 5] = [0, 1, 2, 3, 4];
const LANGUAGES: [&str; 3] = ["en", "es", "fr"];

fn sidebar_order(mut order: [i32; 5]) -> [i32; 5] {
    let saved = order;
    order.sort_unstable();
    if order == SIDEBAR_ORDER { saved } else { SIDEBAR_ORDER }
}

pub(crate) fn sidebar_sections() -> [i32; 5] {
    desk().map_or(SIDEBAR_ORDER, |desk| sidebar_order(desk.saved.borrow().sidebar.order))
}

impl Default for Sidebar {
    fn default() -> Self {
        Self { density: 1, order: SIDEBAR_ORDER, tags: true, dividers: true, dock_devices: false, icons_only: false, tabs: false }
    }
}

/// The page that new tabs show.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct Home {
    pub(crate) in_new_tabs: bool,
    /// Blocks by their names, first to last. Unknown names do no harm.
    pub(crate) order: Vec<String>,
    pub(crate) hidden: Vec<String>,
    pub(crate) pins: Vec<PathBuf>,
}

impl Default for Home {
    fn default() -> Self {
        Self { in_new_tabs: true, order: Vec::new(), hidden: Vec::new(), pins: Vec::new() }
    }
}

pub(crate) fn home() -> Home {
    desk().map(|desk| desk.saved.borrow().home.clone()).unwrap_or_default()
}

pub(crate) fn change_home(change: impl FnOnce(&mut Home)) {
    if let Some(desk) = desk() {
        desk.change(|saved| change(&mut saved.home));
    }
}

thread_local! {
    static DESK: RefCell<Option<Rc<Desk>>> = const { RefCell::new(None) };
}

fn desk() -> Option<Rc<Desk>> {
    DESK.with_borrow(Clone::clone)
}

impl Desk {
    fn look(&self) -> Look {
        self.saved.borrow().theme.unwrap_or(self.configured)
    }

    fn dark(&self) -> bool {
        match self.look() {
            Look::System => self.windows_dark.get(),
            look => look.prefers_dark(),
        }
    }

    fn each(&self, mut update: impl FnMut(&SearchBar)) {
        if let Some(ui) = self.ui.upgrade() {
            update(&ui);
        }
        workspace::for_each_detached(update);
    }

    fn paint(&self, problem: Option<&str>) {
        let (look, dark, saved) = (self.look(), self.dark(), self.saved.borrow().clone());
        if let Err(error) = slint::select_bundled_translation(LANGUAGES[saved.language.min(LANGUAGES.len() - 1)]) {
            tracing::debug!(%error, "Could not select the interface language");
        }
        crate::words::choose(saved.language.min(LANGUAGES.len() - 1));
        let ready = glass::available();
        self.each(|ui| {
            ui.set_dark(dark);
            let theme = ui.global::<Theme>();
            // The window passes it on a moment later, which is too late for the title bar.
            theme.set_dark(dark);
            self.style.paint(&theme, &ui.global::<SettingsDesk>(), look, dark, &saved.style);
            theme.set_sidebar_density(saved.sidebar.density.clamp(0, 2));
            theme.set_sidebar_tags(saved.sidebar.tags);
            theme.set_sidebar_dividers(saved.sidebar.dividers);
            theme.set_dock_devices(saved.sidebar.dock_devices);
            theme.set_sidebar_icons_only(saved.sidebar.icons_only);
            theme.set_sidebar_tabs(saved.sidebar.tabs);
            theme.set_windows_accent(saved.windows_accent);
            theme.set_animations(saved.animations);
            theme.set_hover_folder_peeks(saved.hover_folder_peeks);
            theme.set_cascade_folders(saved.cascade_folders);
            theme.set_text_size(TEXT_SIZES[saved.text_size.min(TEXT_SIZES.len() - 1)]);
            theme.set_glass(saved.glass && ready);
            theme.set_accelerated(glass::accelerated());
            glass::dress(ui);
            let sheet = ui.global::<SettingsDesk>();
            sheet.set_theme(look as i32);
            sheet.set_windows_accent(saved.windows_accent);
            sheet.set_glass(saved.glass);
            sheet.set_glass_ready(ready);
            sheet.set_animations(saved.animations);
            sheet.set_hover_folder_peeks(saved.hover_folder_peeks);
            sheet.set_cascade_folders(saved.cascade_folders);
            sheet.set_recycle_shot(saved.recycle_shot);
            sheet.set_choose_files(saved.choose_files);
            sheet.set_key_continues(saved.key_continues);
            sheet.set_text_size(saved.text_size as i32);
            sheet.set_swipe(saved.swipe);
            sheet.set_ask_delete(saved.ask_before_deleting);
            sheet.set_language(saved.language.min(LANGUAGES.len() - 1) as i32);
            sheet.set_sidebar_sections(slint::ModelRc::new(slint::VecModel::from(sidebar_order(saved.sidebar.order).to_vec())));
            sheet.set_sidebar_density(saved.sidebar.density.clamp(0, 2));
            sheet.set_sidebar_tags(saved.sidebar.tags);
            sheet.set_sidebar_dividers(saved.sidebar.dividers);
            sheet.set_dock_devices(saved.sidebar.dock_devices);
            sheet.set_sidebar_icons_only(saved.sidebar.icons_only);
            sheet.set_sidebar_tabs(saved.sidebar.tabs);
            sheet.set_home_tabs(saved.home.in_new_tabs);
            // Who already uses Velocity gets a line on Home and no window.
            ui.global::<TourDesk>().set_offered(saved.welcomed && !saved.toured);
            if let Some(problem) = self.load_problem.as_deref().or(problem) {
                sheet.set_problem(problem.into());
            }
        });
        crate::bookmarks::refresh_theme();
    }

    fn save(&self, next: Saved) {
        let revision = self.revision.get().wrapping_add(1);
        self.revision.set(revision);
        *self.saved.borrow_mut() = next.clone();
        self.paint(Some(""));
        if self.load_problem.is_some() {
            return;
        }
        let Some(path) = &self.path else { return };
        let result = crate::settings_write::save(path.clone(), next, move |error| {
            if let Some(error) = error {
                tracing::warn!(%error, "Could not save appearance settings");
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(desk) = desk().filter(|desk| desk.revision.get() == revision) {
                        desk.save_failed(&error);
                    }
                });
            }
        });
        if let Err(error) = result {
            self.save_failed(&error.to_string());
        }
    }

    fn save_failed(&self, error: &str) {
        self.each(|ui| ui.global::<SettingsDesk>().set_problem(
            format!("This works until Velocity closes, but could not be saved. {error}").into()
        ));
    }

    fn change(&self, change: impl FnOnce(&mut Saved)) {
        let mut next = self.saved.borrow().clone();
        change(&mut next);
        self.save(next);
    }
}

/// The other windows look like the main one.
pub(crate) fn mirror(source: &Theme, target: &Theme) {
    target.set_dark(source.get_dark());
    style::mirror(source, target);
    target.set_sidebar_density(source.get_sidebar_density());
    target.set_sidebar_tags(source.get_sidebar_tags());
    target.set_sidebar_dividers(source.get_sidebar_dividers());
    target.set_dock_devices(source.get_dock_devices());
    target.set_sidebar_icons_only(source.get_sidebar_icons_only());
    target.set_sidebar_tabs(source.get_sidebar_tabs());
    target.set_high_contrast(source.get_high_contrast());
    target.set_windows_reduce_motion(source.get_windows_reduce_motion());
    target.set_animations(source.get_animations());
    target.set_hover_folder_peeks(source.get_hover_folder_peeks());
    target.set_cascade_folders(source.get_cascade_folders());
    target.set_windows_text_scale(source.get_windows_text_scale());
    target.set_text_size(source.get_text_size());
    target.set_system_canvas(source.get_system_canvas());
    target.set_system_ink(source.get_system_ink());
    target.set_system_highlight(source.get_system_highlight());
    target.set_system_highlight_ink(source.get_system_highlight_ink());
    target.set_windows_accent_on_dark(source.get_windows_accent_on_dark());
    target.set_windows_accent_on_light(source.get_windows_accent_on_light());
    target.set_windows_accent(source.get_windows_accent());
    target.set_glass(source.get_glass());
    target.set_accelerated(source.get_accelerated());
}

/// Call after a window beside the main one was shown.
pub(crate) fn dress<T: ComponentHandle>(window: &T)
where
    for<'a> Theme<'a>: slint::Global<'a, T>,
{
    if let Some(ui) = desk().and_then(|desk| desk.ui.upgrade()) {
        mirror(&ui.global::<Theme>(), &window.global::<Theme>());
    }
    glass::dress(window);
}

/// Without a question, files still go to the Recycle Bin.
pub(crate) fn asks_before_deleting() -> bool {
    desk().is_none_or(|desk| desk.saved.borrow().ask_before_deleting)
}

/// Tests drive the real switch, and must leave the apps on this PC alone.
pub(crate) fn follow_file_requests() {
    let on = desk().is_some_and(|desk| desk.saved.borrow().choose_files);
    crate::file_requests::listen(on && !cfg!(feature = "desktop-acceptance"));
}

/// Windows+E goes on with the last tab.
pub(crate) fn key_continues() -> bool {
    desk().is_some_and(|desk| desk.saved.borrow().key_continues)
}

pub(crate) fn recycle_shot_enabled() -> bool {
    desk().is_some_and(|desk| desk.saved.borrow().recycle_shot)
}

pub(crate) fn welcomed() -> bool {
    desk().is_none_or(|desk| desk.saved.borrow().welcomed)
}

pub(crate) fn set_welcomed() {
    if let Some(desk) = desk() {
        desk.change(|saved| saved.welcomed = true);
    }
}

pub(crate) fn toured() -> bool {
    desk().is_none_or(|desk| desk.saved.borrow().toured)
}

pub(crate) fn set_toured() {
    if let Some(desk) = desk().filter(|desk| !desk.saved.borrow().toured) {
        desk.change(|saved| saved.toured = true);
    }
}

pub(crate) fn has_icon() -> bool {
    desk().is_none_or(|desk| desk.saved.borrow().start_menu)
}

pub(crate) fn set_has_icon() {
    if let Some(desk) = desk().filter(|desk| !desk.saved.borrow().start_menu) {
        desk.change(|saved| saved.start_menu = true);
    }
}

/// The graphics card turned out to support glass.
pub(crate) fn repaint() {
    if let Some(desk) = desk() {
        desk.paint(None);
    }
}

/// Call before the first window is painted.
pub(crate) fn start(ui: &SearchBar, path: Option<PathBuf>, configured: &str) {
    workspace::decorations::start(path.clone());
    let loaded = path.as_deref().map(read_settings).transpose();
    let load_problem = loaded.as_ref().err().map(|error| {
        tracing::warn!(%error, "Could not read appearance settings");
        "Changes apply until Velocity closes. Repair or rename appearance.toml and restart Velocity to save changes.".into()
    });
    let saved = loaded.ok().flatten().unwrap_or_default();
    let desk = Rc::new(Desk { ui: ui.as_weak(), path, configured: Look::named(configured), saved: RefCell::new(saved), load_problem, revision: Cell::new(0), windows_dark: Cell::new(true), style: style::Editor::default() });
    DESK.set(Some(desk.clone()));
    desk.paint(None);
    desk.load_wallpaper();
}

/// Windows switched between light and dark.
pub(crate) fn windows_changed(dark: bool) {
    let Some(desk) = desk() else { return };
    if desk.windows_dark.replace(dark) == dark && desk.ui.upgrade().is_some_and(|ui| ui.get_dark() == desk.dark()) {
        return;
    }
    desk.paint(None);
}

pub(crate) fn wire(ui: &SearchBar) {
    style::wire(ui);
    let sheet = ui.global::<SettingsDesk>();
    sheet.set_version(env!("CARGO_PKG_VERSION").into());
    let weak = ui.as_weak();
    sheet.on_show(move || {
        let Some(ui) = weak.upgrade() else { return };
        crate::explorer_menu::refresh(&ui);
        crate::default_explorer::refresh(&ui);
        paint_start(&ui, "");
        crate::app_icon::paint(&ui);
        crate::default_explorer::refresh(&ui);
        let sheet = ui.global::<SettingsDesk>();
        sheet.set_problem(desk().and_then(|desk| desk.load_problem.clone()).unwrap_or_default().into());
        sheet.set_open(true);
    });
    sheet.on_choose_theme(|theme| {
        let Some(desk) = desk() else { return };
        if let Some(look) = [Look::System, Look::Light, Look::Dark, Look::Charcoal, Look::Rose, Look::VioletDark, Look::VioletLight].get(theme as usize) {
            desk.change(|saved| saved.theme = Some(*look));
        }
    });
    sheet.on_choose_accent(|on| {
        let Some(desk) = desk() else { return };
        desk.change(|saved| saved.windows_accent = on);
    });
    sheet.on_choose_text_size(|size| {
        let Some(desk) = desk() else { return };
        desk.change(|saved| saved.text_size = (size.max(0) as usize).min(TEXT_SIZES.len() - 1));
    });
    sheet.on_choose_language(|language| {
        let (Some(desk), Some(code)) = (desk(), LANGUAGES.get(language as usize)) else { return };
        match slint::select_bundled_translation(code) {
            Ok(()) => desk.change(|saved| saved.language = language as usize),
            Err(error) => desk.save_failed(&error.to_string()),
        }
    });
    sheet.on_move_sidebar_section(|from, direction| {
        let Some(desk) = desk() else { return };
        let to = from.saturating_add(direction);
        if !(-1..=1).contains(&direction) || !(0..5).contains(&from) || !(0..5).contains(&to) {
            return;
        }
        desk.change(|saved| {
            let mut order = sidebar_order(saved.sidebar.order);
            order.swap(from as usize, to as usize);
            saved.sidebar.order = order;
        });
        desk.each(|ui| ui.global::<crate::PlaceDesk>().invoke_changed());
    });
    sheet.on_choose_sidebar_density(|density| {
        if let Some(desk) = desk() { desk.change(|saved| saved.sidebar.density = density.clamp(0, 2)); }
    });
    sheet.on_turn(|name, on| {
        let Some(desk) = desk() else { return };
        desk.change(|saved| match name.as_str() {
            "glass" => saved.glass = on,
            "animations" => saved.animations = on,
            "hover-folder-peeks" => saved.hover_folder_peeks = on,
            "cascade-folders" => saved.cascade_folders = on,
            "recycle-shot" => saved.recycle_shot = on,
            "choose-files" => saved.choose_files = on,
            "key-continues" => saved.key_continues = on,
            "sidebar-tags" => saved.sidebar.tags = on,
            "sidebar-dividers" => saved.sidebar.dividers = on,
            "dock-devices" => saved.sidebar.dock_devices = on,
            "home-tabs" => saved.home.in_new_tabs = on,
            "sidebar-tabs" => saved.sidebar.tabs = on,
            "sidebar-icons-only" => saved.sidebar.icons_only = on,
            "swipe" => saved.swipe = on,
            "ask-delete" => saved.ask_before_deleting = on,
            _ => {}
        });
        if name == "choose-files" { follow_file_requests(); }
    });
    let weak = ui.as_weak();
    sheet.on_record_shortcut(move |key, control, alt, shift| {
        let (Some(ui), Some(chord)) = (weak.upgrade(), commands::chord(&key, control, alt, shift)) else { return false };
        // A letter alone is not a shortcut yet.
        if !(control || alt || chord.starts_with("Shift+F")) {
            return false;
        }
        ui.invoke_save_shortcut(chord.into());
        true
    });
    let weak = ui.as_weak();
    sheet.on_show_page(move |page| {
        let Some(ui) = weak.upgrade() else { return };
        let sheet = ui.global::<SettingsDesk>();
        sheet.set_page(page);
        sheet.invoke_show();
    });
    let weak = ui.as_weak();
    sheet.on_start_with_windows(move |on| {
        let Some(ui) = weak.upgrade() else { return };
        let done = Start::here().and_then(|start| start.turn(on));
        paint_start(&ui, &done.err().map(|error| format!("Windows did not save this. {error:#}")).unwrap_or_default());
    });
    ui.on_open_windows_settings(|| {
        std::thread::spawn(|| {
            if crate::shell_open("ms-settings:".as_ref()).is_err() {
                tracing::warn!("Windows did not open its settings");
            }
        });
    });
    crate::default_explorer::wire(ui);
    crate::tour::wire(ui);
    crate::app_icon::wire(ui);
    if let Some(desk) = desk() {
        desk.paint(None);
    }
}

fn paint_start(ui: &SearchBar, problem: &str) {
    let sheet = ui.global::<SettingsDesk>();
    sheet.set_starts(Start::here().is_ok_and(|start| start.on()));
    sheet.set_problem(problem.into());
}

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// Task Manager keeps its own switch for every program here.
const APPROVED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
const NAME: &str = "Velocity";

/// Starting with Windows, only for this user.
struct Start {
    run: Key,
    approved: Key,
    exe: PathBuf,
}

impl Start {
    fn here() -> Result<Self> {
        Ok(Self { run: Key::user(RUN), approved: Key::user(APPROVED), exe: std::env::current_exe()? })
    }

    fn command(&self) -> String {
        format!("\"{}\" {BACKGROUND}", self.exe.display())
    }

    /// The program that starts now.
    fn owner(&self) -> Option<PathBuf> {
        let line = self.run.text(NAME)?;
        Some(PathBuf::from(line.strip_prefix('"')?.split_once('"')?.0))
    }

    fn on(&self) -> bool {
        // An odd first number means that Task Manager turned it off.
        self.run.text(NAME).is_some_and(|line| line.eq_ignore_ascii_case(&self.command()))
            && self.approved.first_byte(NAME).is_none_or(|state| state % 2 == 0)
    }

    fn turn(&self, on: bool) -> Result<()> {
        self.approved.remove(NAME)?;
        if on {
            self.run.set(NAME, &self.command())
        } else {
            self.run.remove(NAME)
        }
    }

    /// Velocity is portable, so its file can move. With `newest` an older copy hands over too.
    fn repair(&self, newest: bool) -> Result<()> {
        match self.owner() {
            Some(owner) if !owner.is_file() || (newest && crate::default_explorer::outdated(&owner, &self.exe)) => self.run.set(NAME, &self.command()),
            _ => Ok(()),
        }
    }
}

/// Runs in the background, because the registry can wait for the disk.
pub(crate) fn repair() {
    std::thread::spawn(|| {
        if let Err(error) = Start::here().and_then(|start| start.repair(!cfg!(debug_assertions))) {
            tracing::warn!(%error, "Could not repair starting with Windows");
        }
    });
}

/// The uninstaller calls this. Another copy keeps its place.
pub(crate) fn uninstall() {
    if let Ok(start) = Start::here() {
        if start.owner().is_some_and(|owner| owner == start.exe) {
            let _ = start.turn(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starting_with_windows_can_be_turned_on_moved_and_removed() {
        let place = format!(r"Software\Velocity-start-test-{}", std::process::id());
        struct Clean(Key);
        impl Drop for Clean {
            fn drop(&mut self) {
                let _ = self.0.delete();
            }
        }
        let root = Clean(Key::user(&place));
        let folder = tempfile::tempdir().unwrap();
        let start = |name: &str| Start { run: root.0.at("Run"), approved: root.0.at("Approved"), exe: folder.path().join(name) };
        std::fs::write(folder.path().join("Velocity one.exe"), "").unwrap();
        let first = start("Velocity one.exe");
        assert!(!first.on() && first.owner().is_none());
        first.repair(false).unwrap();
        assert!(!first.on(), "Nothing is turned on without being asked");
        first.turn(true).unwrap();
        assert!(first.on() && first.run.text(NAME).unwrap().ends_with("one.exe\" --background"));

        // Another copy leaves it alone until the first one is gone.
        let second = start("two.exe");
        assert!(!second.on());
        second.repair(false).unwrap();
        assert!(first.on());
        std::fs::remove_file(&first.exe).unwrap();
        second.repair(false).unwrap();
        assert!(second.on() && !first.on());

        // Task Manager can turn it off. Turning it on again here counts.
        second.approved.set_bytes(NAME, &[3, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8]).unwrap();
        assert!(!second.on());
        second.turn(true).unwrap();
        assert!(second.on());
        second.turn(false).unwrap();
        second.turn(false).unwrap();
        assert!(!second.on() && second.run.text(NAME).is_none());
    }

    #[test]
    fn colors_are_read_again_and_damaged_settings_do_no_harm() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("appearance.toml");
        assert!(read(&path).theme.is_none());
        folder_setup::save(&path, &Saved { theme: Some(Look::Light), windows_accent: true, swipe: false, ..Saved::default() }).unwrap();
        let saved = read(&path);
        assert!(saved.theme == Some(Look::Light) && saved.windows_accent && !saved.swipe);
        // Settings from before the newer switches keep their defaults.
        std::fs::write(&path, "theme = \"dark\"\nwindows_accent = false").unwrap();
        let older = read(&path);
        assert!(older.theme == Some(Look::Dark) && older.swipe && older.ask_before_deleting && older.animations && !older.glass && !older.welcomed && !older.toured && !older.start_menu && !older.separate);
        std::fs::write(&path, "welcomed = true").unwrap();
        let answered = read(&path);
        assert!(answered.welcomed && !answered.toured);
        std::fs::write(&path, "theme = [").unwrap();
        assert!(read_settings(&path).is_err());
        assert!(read(&path).theme.is_none());
        assert_eq!([Look::named("system"), Look::named("light"), Look::named("dark")], [Look::System, Look::Light, Look::Dark]);
    }
}
