use std::{
    cell::RefCell,
    rc::Rc,
    sync::{Arc, Mutex, OnceLock},
};

use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, ModelRc, VecModel};
use tokio::runtime::Handle;

use crate::{
    launcher_catalog::{self, Entry, Target},
    open_path,
    quick_access::QuickAccess,
    shell_open, LaunchItem, OpenError, SearchBar,
};

const MAX_RESULTS: usize = 12;
const MAX_HISTORY: usize = 128;

#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct Usage {
    key: String,
    opens: u16,
    queries: Vec<String>,
}

pub(crate) fn prune(usage: &mut Vec<Usage>) {
    usage.truncate(MAX_HISTORY);
    for item in usage {
        item.queries.truncate(8);
    }
}

fn remember(usage: &mut Vec<Usage>, key: String, query: &str) {
    let mut entry = usage
        .iter()
        .position(|item| item.key == key)
        .map(|position| usage.remove(position))
        .unwrap_or(Usage {
            key,
            ..Usage::default()
        });
    entry.opens = entry.opens.saturating_add(1);
    if !query.is_empty() && query.len() <= 128 {
        entry.queries.retain(|known| known != query);
        entry.queries.insert(0, query.into());
    }
    usage.insert(0, entry);
    prune(usage);
}

pub(crate) struct Launcher {
    access: Rc<QuickAccess>,
    runtime: Handle,
    catalog: RefCell<Arc<OnceLock<Vec<Entry>>>>,
    visible: Arc<Mutex<Visible>>,
}

#[derive(Default)]
struct Visible {
    generation: i32,
    query: String,
    rows: Vec<Entry>,
}

impl Launcher {
    pub(crate) fn wire(ui: &SearchBar, access: Rc<QuickAccess>, runtime: Handle) -> Rc<Self> {
        ui.set_launcher_enabled(access.history.borrow().launcher_enabled);
        let launcher = Rc::new(Self {
            access,
            runtime,
            catalog: RefCell::default(),
            visible: Arc::default(),
        });
        let weak = ui.as_weak();
        let controls = launcher.clone();
        ui.on_launcher_setting(move |toggle| {
            let Some(ui) = weak.upgrade() else { return };
            let mut history = controls.access.history.borrow().clone();
            if toggle {
                history.launcher_enabled = !history.launcher_enabled;
            }
            if !toggle || !history.launcher_enabled {
                history.launch_usage.clear();
            }
            let enabled = history.launcher_enabled;
            if controls.access.persist(&ui, history) {
                ui.set_launcher_enabled(enabled);
                if toggle {
                    *controls.catalog.borrow_mut() = Arc::default();
                    if enabled && ui.get_launcher_view() {
                        ui.invoke_refresh_search();
                    } else {
                        ui.invoke_restore_search(
                            if enabled { ">" } else { "" }.into(),
                            ui.get_result_filter(),
                        );
                    }
                } else {
                    ui.invoke_refresh_search();
                }
            }
        });
        let weak = ui.as_weak();
        let actions = launcher.clone();
        ui.on_launch_item(move |index| {
            let Some(ui) = weak.upgrade() else { return };
            if !ui.get_launcher_view() || !ui.get_launcher_enabled() {
                return;
            }
            let (row, query) = {
                let visible = actions.visible.lock().unwrap();
                if visible.generation != ui.get_search_generation() {
                    return;
                }
                let Some(row) = visible.rows.get(index as usize) else {
                    return;
                };
                (row.clone(), visible.query.clone())
            };
            match launch(&row) {
                Ok(()) => {
                    if actions.access.history.borrow().recent_enabled {
                        let mut history = actions.access.history.borrow().clone();
                        remember(&mut history.launch_usage, row.key(), &query);
                        actions.access.persist(&ui, history);
                        ui.invoke_refresh_search();
                    }
                }
                Err(OpenError::Missing) => {
                    ui.set_launcher_message("This app is no longer available".into())
                }
                Err(OpenError::Other(error)) => ui.set_launcher_message(error.into()),
            }
        });
        launcher
    }

    pub(crate) fn search(&self, ui: &SearchBar, text: &str, generation: i32) {
        ui.set_launcher_items(ModelRc::default());
        if !ui.get_launcher_enabled() {
            ui.set_searching(false);
            ui.set_launcher_message(
                "Enable the launcher to search apps, settings, and bookmarks.".into(),
            );
            return;
        }
        ui.set_searching(true);
        ui.set_launcher_message("".into());
        let query = text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        let usage = self.access.history.borrow().launch_usage.clone();
        let visible = self.visible.clone();
        let cache = self.catalog.borrow().clone();
        let weak = ui.as_weak();
        self.runtime.spawn_blocking(move || {
            // A cold scan happens once per enabled launcher session.
            let catalog = cache.get_or_init(launcher_catalog::collect);
            let rows = ranked(catalog, &query, &usage);
            let _ = weak.upgrade_in_event_loop(move |ui| {
                if !ui.get_launcher_view() || ui.get_search_generation() != generation {
                    return;
                }
                let items: Vec<_> = rows
                    .iter()
                    .map(|row| LaunchItem {
                        title: row.title.as_str().into(),
                        description: row.description().into(),
                    })
                    .collect();
                ui.set_searching(false);
                ui.set_result_summary(format!("{} shown", items.len()).into());
                if items.is_empty() {
                    ui.set_launcher_message("No matching apps, settings, or bookmarks".into());
                }
                *visible.lock().unwrap() = Visible {
                    generation,
                    query,
                    rows,
                };
                ui.set_launcher_items(ModelRc::new(VecModel::from(items)));
            });
        });
    }
}

fn ranked(catalog: &[Entry], query: &str, usage: &[Usage]) -> Vec<Entry> {
    let mut matches = catalog
        .iter()
        .filter_map(|entry| {
            let name = entry.title.to_lowercase();
            let description = entry.description().to_lowercase();
            if !query
                .split_whitespace()
                .all(|word| name.contains(word) || description.contains(word))
            {
                return None;
            }
            let key = entry.key();
            let signal = usage.iter().find(|item| item.key == key);
            let related = signal.is_some_and(|item| {
                !query.is_empty() && item.queries.iter().any(|known| known == query)
            });
            let opens = signal.map_or(0, |item| item.opens);
            let relevance = if name == query {
                2
            } else if !query.is_empty() && name.starts_with(query) {
                1
            } else {
                0
            };
            Some(((relevance, related, opens), entry))
        })
        .collect::<Vec<_>>();
    matches.sort_by(|(left, _), (right, _)| right.cmp(left));
    matches
        .into_iter()
        .take(MAX_RESULTS)
        .map(|(_, entry)| entry.clone())
        .collect()
}

fn launch(entry: &Entry) -> Result<(), OpenError> {
    #[cfg(feature = "desktop-acceptance")]
    if std::env::var_os("VELOCITY_CONTROLS_ACCEPTANCE").is_some() {
        if let Target::App(path) = &entry.target {
            if !launcher_catalog::app_exists(path) {
                return Err(OpenError::Missing);
            }
            open_path(path)?;
        }
        crate::desktop_acceptance::record_launcher(&entry.title);
        return Ok(());
    }
    match &entry.target {
        Target::App(path) if launcher_catalog::app_exists(path) => open_path(path),
        Target::App(_) => Err(OpenError::Missing),
        Target::Setting(uri) => shell_open(uri.as_ref()),
        Target::Bookmark(url) => shell_open(url.as_str().as_ref()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_query_preference_breaks_ties_and_resets() {
        let catalog = [
            Entry {
                title: "Display settings".into(),
                target: Target::Setting("ms-settings:display"),
            },
            Entry {
                title: "Text size settings".into(),
                target: Target::Setting("ms-settings:easeofaccess-display"),
            },
        ];
        let mut history = Vec::new();
        remember(&mut history, catalog[0].key(), "display");
        for _ in 0..3 {
            remember(&mut history, catalog[1].key(), "settings");
        }
        assert_eq!(
            ranked(&catalog, "settings", &history)[0].title,
            catalog[1].title
        );
        assert_eq!(ranked(&catalog, "settings", &[])[0].title, catalog[0].title);
        assert_eq!(
            ranked(&catalog, "display", &history)[0].title,
            catalog[0].title
        );
    }
}
