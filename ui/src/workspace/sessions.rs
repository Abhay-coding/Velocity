use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use serde::{Deserialize, Serialize};

use super::model::Snapshot;

#[derive(Clone, Default, Serialize, Deserialize)]
struct Library {
    #[serde(default)]
    workspaces: BTreeMap<String, Snapshot>,
}

#[derive(Clone)]
pub(super) struct Sessions {
    path: Option<PathBuf>,
    data: Arc<Mutex<Result<Library, String>>>,
    writes: Arc<Mutex<()>>,
}

impl Sessions {
    pub fn new(path: Option<PathBuf>) -> Self {
        let library = path
            .as_deref()
            .map(read)
            .transpose()
            .map(|data| data.unwrap_or_default());
        Self {
            path,
            data: Arc::new(Mutex::new(library)),
            writes: Arc::default(),
        }
    }

    pub fn names(&self) -> Result<Vec<String>, String> {
        self.data
            .lock()
            .unwrap()
            .as_ref()
            .map(|library| library.workspaces.keys().cloned().collect())
            .map_err(Clone::clone)
    }

    pub fn get(&self, name: &str) -> Result<Snapshot, String> {
        let state = self.data.lock().unwrap();
        let library = state.as_ref().map_err(Clone::clone)?;
        library
            .workspaces
            .get(name)
            .cloned()
            .ok_or_else(|| "Workspace is unavailable".into())
    }

    pub fn save(&self, name: String, snapshot: Snapshot) -> Result<String, String> {
        let _guard = self.writes.lock().unwrap();
        let mut next = self
            .data
            .lock()
            .unwrap()
            .as_ref()
            .map_err(Clone::clone)?
            .clone();
        next.workspaces.insert(name, snapshot);
        if let Some(path) = &self.path {
            crate::folder_setup::save(path, &next)
                .map_err(|error| format!("Could not save workspace · {error}"))?;
        }
        *self.data.lock().unwrap() = Ok(next);
        Ok(if self.path.is_some() {
            "Workspace saved"
        } else {
            "Workspace saved for this app session"
        }
        .into())
    }
}

fn read(path: &Path) -> Result<Library, String> {
    let source = match fs::read_to_string(path) {
        Ok(source) => source,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Library::default()),
        Err(error) => return Err(format!("Could not read workspaces · {error}")),
    };
    let mut library: Library =
        toml::from_str(&source).map_err(|error| format!("Could not read workspaces · {error}"))?;
    library.workspaces.retain(|_, snapshot| valid(snapshot));
    Ok(library)
}

pub(super) fn valid(snapshot: &Snapshot) -> bool {
    !snapshot.tabs.is_empty()
        && snapshot.active < snapshot.tabs.len()
        && snapshot.tabs.iter().all(|tab| {
            (tab.arrangement.count(tab.split)..=super::model::MAX_PANES).contains(&tab.panes.len())
                && tab.active < tab.arrangement.count(tab.split)
                && (tab.areas.is_empty() || (tab.areas.len() == tab.arrangement.count(tab.split) && super::panes::sound(&tab.areas)))
                && tab.panes.iter().flat_map(|pane| std::iter::once(pane).chain(&pane.behind)).all(|pane| {
                    pane.current < pane.history.len()
                        && pane.history.iter().all(|visit| {
                            visit.location.path().is_none_or(Path::is_absolute)
                                && visit.location.phone().is_none_or(crate::phones::is_phone)
                                && visit.selected.as_deref().is_none_or(|path| {
                                    path.is_absolute()
                                        || crate::phones::is_phone(path)
                                        || (matches!(visit.location, super::model::Location::Computer | super::model::Location::Namespace { .. })
                                            && path
                                                .to_str()
                                                .is_some_and(|name| name.starts_with("shell:")))
                                })
                                && visit.scroll.is_finite()
                        })
                })
        })
}
