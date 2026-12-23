use std::{
    cell::RefCell,
    fs,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex},
};

use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, ModelRc, VecModel};
use velocity_core::{index_provider::{Ranking, SearchKind}, VelocityError, VelocityResult};

use crate::{folder_setup, SavedSearchItem, SearchBar, SearchState};

const MAX_SAVED: usize = 20;

#[derive(Clone, Default, Serialize, Deserialize)]
struct SavedSearches {
    searches: Vec<SavedSearch>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SavedSearch {
    query: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    filters: String,
    kind: SearchKind,
    scope: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    roots: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rank: Option<Ranking>,
}

impl SavedSearch {
    fn title(&self) -> String {
        if !self.query.is_empty() {
            crate::assist::in_words(&self.query)
        } else if self.filters.is_empty() {
            "Folder search".into()
        } else {
            crate::assist::in_words(&self.filters)
        }
    }
}

impl SavedSearches {
    fn load(path: &Path) -> VelocityResult<Self> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default())
            }
            Err(error) => return Err(error.into()),
        };
        let mut saved: Self =
            toml::from_str(&text).map_err(|error| VelocityError::Config(error.to_string()))?;
        saved
            .searches
            .retain(|search| search.scope.as_ref().is_none_or(|path| path.is_absolute()));
        saved.searches.truncate(MAX_SAVED);
        Ok(saved)
    }

    fn remember(&mut self, search: SavedSearch) {
        self.searches.retain(|existing| *existing != search);
        self.searches.insert(0, search);
        self.searches.truncate(MAX_SAVED);
    }

    fn show(&self, ui: &SearchBar) {
        let items = self
            .searches
            .iter()
            .map(|search| {
                let location = search.scope.as_ref().map_or_else(
                    || "All indexed folders".into(),
                    |path| path.display().to_string(),
                );
                let location = if search.scope.is_some() || search.roots.is_empty() { location } else {
                    search.roots.iter().map(|root| root.display().to_string()).collect::<Vec<_>>().join(", ")
                };
                let kind = match search.kind {
                    SearchKind::All => "All types",
                    SearchKind::Files => "Files",
                    SearchKind::Folders => "Folders",
                };
                let (tokens, _) = velocity_core::query_syntax::tokenize(&search.filters);
                let mut label = format!("{kind} · {location}");
                for (operator, argument) in tokens.iter().filter_map(|token| token.filter()) {
                    label.push_str(" · ");
                    label.push_str(&operator.label(argument));
                }
                if let Some(rank) = search.rank {
                    label.push_str(" · ");
                    label.push_str(rank.label());
                }
                let expression = if search.query.is_empty() { String::new() } else { crate::query_help::combine(&search.query, &search.filters) };
                SavedSearchItem { title: search.title().into(), expression: expression.into(), scope_label: label.into() }
            })
            .collect::<Vec<_>>();
        ui.set_saved_searches(ModelRc::new(VecModel::from(items)));
    }
}

pub(crate) fn wire(
    ui: &SearchBar,
    state: Arc<Mutex<SearchState>>,
    path: Option<PathBuf>,
    assist: Rc<crate::assist::Assist>,
) -> Rc<RefCell<Option<PathBuf>>> {
    let scope = Rc::new(RefCell::new(None::<PathBuf>));
    let saved = match path.as_deref().map(SavedSearches::load).transpose() {
        Ok(saved) => saved.unwrap_or_default(),
        Err(error) => {
            ui.set_saved_message(format!("Could not read saved searches. {error}").into());
            // Keep the on-disk file available for recovery.
            ui.set_save_search_enabled(false);
            SavedSearches::default()
        }
    };
    saved.show(ui);
    let saved = Rc::new(RefCell::new(saved));
    let weak = ui.as_weak();
    let selection_scope = scope.clone();
    ui.on_scope_requested(move |id| {
        let Some(ui) = weak.upgrade() else { return };
        let folder = if id < 0 {
            None
        } else {
            let state = state.lock().unwrap();
            let Some((row, path)) = state
                .page
                .get(id as usize)
                .zip(state.paths.get(id as usize))
            else {
                return;
            };
            if row.is_directory {
                Some(path.clone())
            } else {
                path.parent().map(Path::to_owned)
            }
        };
        set_scope(&ui, &selection_scope, folder);
        ui.invoke_refresh_search();
        ui.invoke_focus_search();
    });
    let weak = ui.as_weak();
    let load_scope = scope.clone();
    let searches = saved.clone();
    let load_assist = assist.clone();
    ui.on_load_search(move |index| {
        let Some(ui) = weak.upgrade() else { return };
        let searches = searches.borrow();
        let Some(search) = searches.searches.get(index as usize) else {
            return;
        };
        ui.set_saved_confirmation("".into());
        ui.invoke_close_saved_panel();
        set_scope(&ui, &load_scope, search.scope.clone());
        load_assist.set_roots(&ui, search.roots.clone());
        if let Some(rank) = search.rank { load_assist.set_rank(&ui, rank); }
        ui.set_visual_filters(search.filters.as_str().into());
        ui.invoke_restore_search(search.query.as_str().into(), kind_index(search.kind));
    });
    let weak = ui.as_weak();
    let save_scope = scope.clone();
    let save_path = path.clone();
    let searches = saved.clone();
    ui.on_save_search(move |query| {
        let Some(ui) = weak.upgrade() else { return };
        if !ui.get_save_search_enabled() {
            return;
        }
        let query = query.trim();
        let filters = ui.get_visual_filters().to_string();
        if query.is_empty() && filters.is_empty() && save_scope.borrow().is_none() {
            ui.set_saved_confirmation("Enter a search or apply a filter first.".into());
            return;
        }
        let search = SavedSearch {
            query: query.into(),
            filters,
            kind: match ui.get_result_filter() {
                1 => SearchKind::Files,
                2 => SearchKind::Folders,
                _ => SearchKind::All,
            },
            scope: save_scope.borrow().clone(),
            roots: assist.roots(),
            rank: Some(assist.rank()),
        };
        let mut next = searches.borrow().clone();
        if next.searches.contains(&search) {
            ui.set_saved_message("".into());
            ui.set_saved_confirmation("This search is already saved.".into());
            return;
        }
        next.remember(search);
        let confirmation = if save_path.is_some() { "Search saved." } else { "Search saved for this session." };
        persist(&ui, save_path.as_deref(), &searches, next, confirmation);
    });
    let weak = ui.as_weak();
    ui.on_remove_search(move |index| {
        let Some(ui) = weak.upgrade() else { return };
        let mut next = saved.borrow().clone();
        if (index as usize) < next.searches.len() {
            next.searches.remove(index as usize);
            persist(&ui, path.as_deref(), &saved, next, "Saved search removed.");
        }
    });
    scope
}

pub(crate) fn set_scope(ui: &SearchBar, scope: &RefCell<Option<PathBuf>>, folder: Option<PathBuf>) {
    ui.set_project_scope(
        folder
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_default()
            .into(),
    );
    *scope.borrow_mut() = folder;
}

fn kind_index(kind: SearchKind) -> i32 {
    match kind {
        SearchKind::All => 0,
        SearchKind::Files => 1,
        SearchKind::Folders => 2,
    }
}

fn persist(
    ui: &SearchBar,
    path: Option<&Path>,
    saved: &RefCell<SavedSearches>,
    next: SavedSearches,
    confirmation: &str,
) {
    if let Err(error) = path.map(|path| folder_setup::save(path, &next)).transpose() {
        ui.set_saved_confirmation("".into());
        ui.set_saved_message(format!("Could not save searches. {error}").into());
    } else {
        ui.set_saved_message("".into());
        ui.set_saved_confirmation(confirmation.into());
        next.show(ui);
        *saved.borrow_mut() = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_query_type_and_scope_together_on_disk() {
        let path = std::env::temp_dir().join(format!(
            "velocity-project-search-{}.toml",
            std::process::id()
        ));
        let mut searches = SavedSearches::default();
        let search = SavedSearch {
            query: "budget".into(),
            filters: "ext:pdf".into(),
            kind: SearchKind::Files,
            scope: Some(PathBuf::from(r"C:\Acme")),
            roots: vec![PathBuf::from("D:/")],
            rank: Some(Ranking::Size),
        };
        searches.remember(search.clone());
        searches.remember(search.clone());
        folder_setup::save(&path, &searches).unwrap();
        let loaded = SavedSearches::load(&path).unwrap();
        fs::remove_file(&path).unwrap();
        assert!(loaded.searches == [search]);
        // Searches saved by an earlier version have no order or locations.
        let old: SavedSearches = toml::from_str("[[searches]]\nquery = \"budget\"\nkind = \"All\"\n").unwrap();
        assert!(old.searches[0].rank.is_none() && old.searches[0].roots.is_empty());
    }
}
