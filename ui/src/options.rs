//! The Settings page, and what it remembers about colors and starting with Windows.
use std::{
    cell::{Cell, RefCell},
    path::{Path, PathBuf},
    rc::Rc,
};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, Weak};

use crate::{explorer_menu::registry::Key, folder_setup, workspace, SearchBar, SettingsDesk, Theme};

/// The argument for a start that waits near the clock.
pub(crate) const BACKGROUND: &str = "--background";

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Look {
    #[default]
    System,
    Light,
    Dark,
}

impl Look {
    fn named(name: &str) -> Self {
        match name {
            "light" => Self::Light,
            "dark" => Self::Dark,
            _ => Self::System,
        }
    }
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
struct Saved {
    /// Absent while config.toml decides.
    #[serde(skip_serializing_if = "Option::is_none")]
    theme: Option<Look>,
    windows_accent: bool,
}

fn read(path: &Path) -> Saved {
    match std::fs::read_to_string(path) {
        Ok(text) => toml::from_str(&text).unwrap_or_else(|error| {
            tracing::warn!(%error, "Could not read the colors");
            Saved::default()
        }),
        Err(_) => Saved::default(),
    }
}

/// The colors for a window that opens without the rest of Velocity.
pub(crate) fn saved_look(configured: &str) -> (Look, bool) {
    let saved = folder_setup::settings_path("appearance.toml").map(|path| read(&path)).unwrap_or_default();
    (saved.theme.unwrap_or_else(|| Look::named(configured)), saved.windows_accent)
}

struct Desk {
    ui: Weak<SearchBar>,
    path: Option<PathBuf>,
    saved: RefCell<Saved>,
    configured: Look,
    windows_dark: Cell<bool>,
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
            Look::Light => false,
            Look::Dark => true,
        }
    }

    fn each(&self, mut update: impl FnMut(&SearchBar)) {
        if let Some(ui) = self.ui.upgrade() {
            update(&ui);
        }
        workspace::for_each_detached(update);
    }

    fn paint(&self, problem: Option<&str>) {
        let (look, accent) = (self.look(), self.saved.borrow().windows_accent);
        self.each(|ui| {
            let sheet = ui.global::<SettingsDesk>();
            sheet.set_theme(look as i32);
            sheet.set_windows_accent(accent);
            if let Some(problem) = problem {
                sheet.set_problem(problem.into());
            }
        });
    }

    fn save(&self, next: Saved) {
        let result = self.path.as_deref().map(|path| folder_setup::save(path, &next)).transpose();
        *self.saved.borrow_mut() = next;
        let problem = result.err().map(|error| format!("This works until Velocity closes, but could not be saved. {error}"));
        let (dark, accent) = (self.dark(), self.saved.borrow().windows_accent);
        self.each(|ui| {
            ui.set_dark(dark);
            ui.global::<Theme>().set_windows_accent(accent);
        });
        self.paint(Some(&problem.unwrap_or_default()));
    }
}

/// Call before the first window is painted.
pub(crate) fn start(ui: &SearchBar, path: Option<PathBuf>, configured: &str) {
    let saved = path.as_deref().map(read).unwrap_or_default();
    let desk = Rc::new(Desk { ui: ui.as_weak(), path, configured: Look::named(configured), saved: RefCell::new(saved), windows_dark: Cell::new(true) });
    ui.set_dark(desk.dark());
    ui.global::<Theme>().set_windows_accent(desk.saved.borrow().windows_accent);
    DESK.set(Some(desk.clone()));
    desk.paint(None);
}

/// Windows switched between light and dark.
pub(crate) fn windows_changed(dark: bool) {
    let Some(desk) = desk() else { return };
    if desk.windows_dark.replace(dark) == dark && desk.ui.upgrade().is_some_and(|ui| ui.get_dark() == desk.dark()) {
        return;
    }
    let dark = desk.dark();
    desk.each(|ui| ui.set_dark(dark));
}

/// The sun or moon button and the tray change this directly. That is a choice like the one in Settings.
pub(crate) fn dark_changed(dark: bool) {
    let Some(desk) = desk() else { return };
    if dark != desk.dark() {
        let next = Saved { theme: Some(if dark { Look::Dark } else { Look::Light }), ..desk.saved.borrow().clone() };
        desk.save(next);
    }
}

pub(crate) fn wire(ui: &SearchBar) {
    let sheet = ui.global::<SettingsDesk>();
    sheet.set_version(env!("CARGO_PKG_VERSION").into());
    let weak = ui.as_weak();
    sheet.on_show(move || {
        let Some(ui) = weak.upgrade() else { return };
        crate::explorer_menu::refresh(&ui);
        paint_start(&ui, "");
        let sheet = ui.global::<SettingsDesk>();
        sheet.set_problem("".into());
        sheet.set_open(true);
    });
    sheet.on_choose_theme(|theme| {
        let Some(desk) = desk() else { return };
        let theme = [Look::System, Look::Light, Look::Dark].get(theme as usize).copied();
        let next = Saved { theme, ..desk.saved.borrow().clone() };
        desk.save(next);
    });
    sheet.on_choose_accent(|windows_accent| {
        let Some(desk) = desk() else { return };
        let next = Saved { windows_accent, ..desk.saved.borrow().clone() };
        desk.save(next);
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

    /// Velocity is portable, so its file can move.
    fn repair(&self) -> Result<()> {
        match self.owner() {
            Some(owner) if !owner.is_file() => self.run.set(NAME, &self.command()),
            _ => Ok(()),
        }
    }
}

/// Runs in the background, because the registry can wait for the disk.
pub(crate) fn repair() {
    std::thread::spawn(|| {
        if let Err(error) = Start::here().and_then(|start| start.repair()) {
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
        first.repair().unwrap();
        assert!(!first.on(), "Nothing is turned on without being asked");
        first.turn(true).unwrap();
        assert!(first.on() && first.run.text(NAME).unwrap().ends_with("one.exe\" --background"));

        // Another copy leaves it alone until the first one is gone.
        let second = start("two.exe");
        assert!(!second.on());
        second.repair().unwrap();
        assert!(first.on());
        std::fs::remove_file(&first.exe).unwrap();
        second.repair().unwrap();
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
        folder_setup::save(&path, &Saved { theme: Some(Look::Light), windows_accent: true }).unwrap();
        let saved = read(&path);
        assert!(saved.theme == Some(Look::Light) && saved.windows_accent);
        std::fs::write(&path, "theme = [").unwrap();
        assert!(read(&path).theme.is_none());
        assert_eq!([Look::named("system"), Look::named("light"), Look::named("dark")], [Look::System, Look::Light, Look::Dark]);
    }
}
