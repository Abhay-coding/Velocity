use std::{
    cell::RefCell,
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use chrono::{Local, NaiveDate, TimeZone};
use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, ModelRc, Timer, TimerMode, VecModel};
use tokio::runtime::Handle;

use crate::{
    file_jobs::{self, Identity},
    DownloadRow, DownloadsWindow,
};

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Reminders {
    watching: bool,
    scope: Option<PathBuf>,
    arrivals: Vec<Arrival>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Arrival {
    path: PathBuf,
    identity: Identity,
    status: Status,
    due: Option<i64>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Status {
    Existing,
    New,
    Scheduled,
    Unsure,
    Kept,
    Dismissed,
    Missing,
}

struct State {
    reminders: Reminders,
    path: Option<PathBuf>,
    pending: HashMap<PathBuf, Identity>,
    scanning: bool,
    revision: u64,
    read_error: Option<String>,
}

impl State {
    fn save(&mut self, next: Reminders) -> anyhow::Result<()> {
        if let Some(error) = &self.read_error {
            anyhow::bail!("{error}");
        }
        if let Some(path) = &self.path {
            crate::folder_setup::save(path, &next)?;
        }
        self.reminders = next;
        self.revision = self.revision.wrapping_add(1);
        Ok(())
    }
}

#[derive(Clone)]
struct Inbox {
    state: Arc<Mutex<State>>,
    runtime: Handle,
}
thread_local! {
    static INBOX: RefCell<Option<(DownloadsWindow, Inbox, Timer)>> = const { RefCell::new(None) };
    static TRAY: RefCell<Option<tray_icon::menu::MenuItem>> = const { RefCell::new(None) };
}

pub(crate) fn bind_tray(item: tray_icon::menu::MenuItem) {
    TRAY.with_borrow_mut(|slot| *slot = Some(item));
}

pub(crate) fn initialize(runtime: Handle, path: Option<PathBuf>) -> anyhow::Result<()> {
    let ui = DownloadsWindow::new()?;
    let (reminders, read_error) = match path.as_ref().map(fs::read_to_string).transpose() {
        Ok(Some(text)) => match toml::from_str::<Reminders>(&text) {
            Ok(settings) => (settings, None),
            Err(error) => (
                Reminders::default(),
                Some(format!("Could not read reminder settings · {error}")),
            ),
        },
        Ok(None) => (Reminders::default(), None),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (Reminders::default(), None),
        Err(error) => (
            Reminders::default(),
            Some(format!("Could not read reminder settings · {error}")),
        ),
    };
    let inbox = Inbox {
        state: Arc::new(Mutex::new(State {
            reminders,
            path,
            pending: HashMap::new(),
            scanning: false,
            revision: 0,
            read_error,
        })),
        runtime,
    };
    inbox.wire(&ui);
    let timer = Timer::default();
    let weak = ui.as_weak();
    let tick = inbox.clone();
    timer.start(TimerMode::Repeated, Duration::from_secs(15), move || {
        if let Some(ui) = weak.upgrade() {
            tick.paint(&ui);
            tick.scan(&ui);
        }
    });
    INBOX.with_borrow_mut(|slot| *slot = Some((ui, inbox, timer)));
    Ok(())
}

pub(crate) fn show(dark: bool) {
    INBOX.with_borrow(|slot| {
        if let Some((ui, inbox, _)) = slot {
            ui.set_dark(dark);
            let _ = ui.show();
            crate::options::dress(ui);
            inbox.paint(ui);
            inbox.scan(ui);
        }
    });
}

fn visible(reminders: &Reminders) -> impl Iterator<Item = &Arrival> {
    reminders.arrivals.iter().filter(|entry| {
        !matches!(
            entry.status,
            Status::Existing | Status::Dismissed | Status::Kept
        )
    })
}

fn examine(folder: &Path) -> anyhow::Result<(HashMap<PathBuf, Identity>, bool)> {
    let _dir = file_jobs::pin_folders(folder)?;
    let mut current = HashMap::new();
    let mut incomplete = false;
    for (count, entry) in fs::read_dir(folder)?.enumerate() {
        if count >= 5_000 {
            incomplete = true;
            break;
        }
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let path = entry.path();
        if path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                matches!(
                    ext.to_ascii_lowercase().as_str(),
                    "crdownload" | "download" | "part" | "partial" | "tmp"
                )
            })
        {
            continue;
        }
        // Requiring read sharing with no write or delete sharing filters active downloads.
        if let Ok(identity) = file_jobs::file_identity(&path) {
            current.insert(path, identity);
        }
    }
    Ok((current, incomplete))
}

impl Inbox {
    fn paint(&self, ui: &DownloadsWindow) {
        let state = self.state.lock().unwrap();
        let saved = &state.reminders;
        let now = Local::now().timestamp();
        let rows = visible(saved)
            .map(|entry| {
                let status = match (entry.status, entry.due) {
                    (Status::Missing, _) => "Unavailable".into(),
                    (_, Some(due)) => {
                        let date = Local
                            .timestamp_opt(due, 0)
                            .single()
                            .map(|date| date.format("%Y-%m-%d %H:%M").to_string())
                            .unwrap_or_default();
                        if due <= now {
                            format!("Due · {date}")
                        } else {
                            format!("Scheduled · {date}")
                        }
                    }
                    _ => "New file".into(),
                };
                DownloadRow {
                    name: entry
                        .path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned()
                        .into(),
                    path: entry.path.display().to_string().into(),
                    status: status.into(),
                }
            })
            .collect::<Vec<_>>();
        let due = visible(saved)
            .filter(|entry| {
                entry.status != Status::Missing && entry.due.is_some_and(|when| when <= now)
            })
            .count();
        let new = visible(saved)
            .filter(|entry| entry.status == Status::New)
            .count();
        TRAY.with_borrow(|slot| {
            if let Some(item) = slot {
                let count = new + due;
                item.set_text(if count == 0 {
                    "Downloads reminders".into()
                } else {
                    format!("Downloads reminders ({count})")
                });
            }
        });
        ui.set_watching(saved.watching);
        ui.set_folder(
            saved
                .scope
                .as_ref()
                .map(|folder| folder.display().to_string())
                .unwrap_or_default()
                .into(),
        );
        ui.set_message(
            state
                .read_error
                .clone()
                .unwrap_or_else(|| format!("{new} new · {due} due · Reminder only"))
                .into(),
        );
        if ui.get_selected() >= rows.len() as i32 {
            ui.set_selected(-1);
        }
        ui.set_rows(ModelRc::new(VecModel::from(rows)));
        ui.set_revision(state.revision.to_string().into());
    }

    fn scan(&self, ui: &DownloadsWindow) {
        let revision = {
            let mut state = self.state.lock().unwrap();
            if state.scanning || !state.reminders.watching {
                return;
            }
            state.scanning = true;
            state.revision
        };
        let store = self.state.clone();
        let weak = ui.as_weak();
        self.runtime.spawn_blocking(move || {
            let result = (|| {
                let folder = crate::workspace::downloads_address()
                    .ok_or_else(|| anyhow::anyhow!("Windows Downloads folder unavailable"))?;
                let (current, incomplete) = examine(&folder)?;
                let mut state = store.lock().unwrap();
                if state.revision != revision {
                    return Ok(());
                }
                let mut next = state.reminders.clone();
                if next.scope.as_ref() != Some(&folder) {
                    next.scope = Some(folder);
                    next.arrivals = current
                        .iter()
                        .map(|(path, identity)| Arrival {
                            path: path.clone(),
                            identity: *identity,
                            status: Status::Existing,
                            due: None,
                        })
                        .collect();
                } else {
                    for entry in &mut next.arrivals {
                        if !incomplete
                            && !current.contains_key(&entry.path)
                            && matches!(
                                entry.status,
                                Status::New | Status::Scheduled | Status::Unsure
                            )
                            && entry
                                .path
                                .symlink_metadata()
                                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
                        {
                            entry.status = Status::Missing;
                        }
                    }
                    for (path, identity) in &current {
                        let prior = next.arrivals.iter_mut().find(|item| item.path == *path);
                        if let Some(prior) = prior {
                            if prior.identity.same_object(*identity)
                                && prior.status != Status::Missing
                            {
                                continue;
                            }
                            if state.pending.get(path) == Some(identity) {
                                *prior = Arrival {
                                    path: path.clone(),
                                    identity: *identity,
                                    status: Status::New,
                                    due: None,
                                };
                            }
                        } else if state.pending.get(path) == Some(identity)
                            && next.arrivals.len() < 7_500
                        {
                            next.arrivals.push(Arrival {
                                path: path.clone(),
                                identity: *identity,
                                status: Status::New,
                                due: None,
                            });
                        }
                    }
                }
                state.pending = current;
                if next.scope != state.reminders.scope || next.arrivals != state.reminders.arrivals
                {
                    state.save(next)?;
                }
                Ok::<_, anyhow::Error>(())
            })();
            store.lock().unwrap().scanning = false;
            let _ = weak.upgrade_in_event_loop(move |ui| {
                ui.invoke_refresh_inbox();
                if let Err(error) = result {
                    ui.set_message(error.to_string().into());
                }
            });
        });
    }

    fn wire(&self, ui: &DownloadsWindow) {
        let inbox = self.clone();
        let weak = ui.as_weak();
        ui.on_refresh_inbox(move || {
            if let Some(ui) = weak.upgrade() {
                inbox.paint(&ui);
            }
        });
        let inbox = self.clone();
        let weak = ui.as_weak();
        ui.on_check_now(move || {
            if let Some(ui) = weak.upgrade() {
                inbox.scan(&ui);
            }
        });
        let inbox = self.clone();
        let weak = ui.as_weak();
        ui.on_toggle_monitor(move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let result = {
                let mut state = inbox.state.lock().unwrap();
                let mut next = state.reminders.clone();
                next.watching = !next.watching;
                state.save(next)
            };
            ui.set_selected(-1);
            inbox.paint(&ui);
            if let Err(error) = result {
                ui.set_message(error.to_string().into());
            } else {
                inbox.scan(&ui);
            }
        });
        let inbox = self.clone();
        let weak = ui.as_weak();
        ui.on_update_reminder(move |index, action, date| {
            let Some(ui) = weak.upgrade() else { return; };
            let now = Local::now().timestamp();
            let custom = (action == 5).then(|| {
                NaiveDate::parse_from_str(date.trim(), "%Y-%m-%d").ok()
                    .and_then(|day| day.and_hms_opt(9, 0, 0))
                    .and_then(|time| Local.from_local_datetime(&time).earliest())
                    .map(|time| time.timestamp()).filter(|due| *due > now)
            }).flatten();
            let (status, due) = match action {
                0 => (Status::Scheduled, Some(now + 7200)),
                1 => (Status::Scheduled, Some(now + 86400)),
                2 => (Status::Unsure, Some(now + 4 * 86400)),
                3 => (Status::Dismissed, None),
                4 => (Status::Kept, None),
                5 if custom.is_some() => (Status::Scheduled, custom),
                _ => { ui.set_message("Enter a future date in YYYY-MM-DD format. Reminders are due at 9 AM local time.".into()); return; }
            };
            let result = {
                let mut state = inbox.state.lock().unwrap();
                if ui.get_revision().as_str() != state.revision.to_string() { return; }
                let Some(entry) = visible(&state.reminders).nth(index as usize) else { return; };
                let path = entry.path.clone();
                let identity = entry.identity;
                let mut next = state.reminders.clone();
                if let Some(item) = next.arrivals.iter_mut().find(|item| item.path == path && item.identity == identity) {
                    item.status = status;
                    item.due = due;
                }
                state.save(next)
            };
            if matches!(status, Status::Dismissed | Status::Kept) { ui.set_selected(-1); }
            inbox.paint(&ui);
            if let Err(error) = result { ui.set_message(error.to_string().into()); }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_temporary_downloads_and_detects_replacement_at_same_path() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("report.pdf");
        fs::write(folder.path().join("report.pdf.crdownload"), b"partial").unwrap();
        fs::write(&path, b"finished").unwrap();
        let (first, partial) = examine(folder.path()).unwrap();
        assert!(!partial);
        assert_eq!(first.len(), 1);
        let replacement = folder.path().join("next.pdf");
        fs::write(&replacement, b"replacement").unwrap();
        fs::remove_file(&path).unwrap();
        fs::rename(replacement, &path).unwrap();
        let (second, _) = examine(folder.path()).unwrap();
        assert!(!second[&path].same_object(first[&path]));
    }
}
