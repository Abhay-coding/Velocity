use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Mutex,
};

use serde::{Deserialize, Serialize};

use crate::file_jobs::{self, Identity};

#[derive(Clone, Copy, Serialize, Deserialize)]
struct Decoration {
    identity: Identity,
    color: i32,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Colors {
    folders: BTreeMap<String, Decoration>,
}

static COLORS: Mutex<Option<(Option<PathBuf>, Colors)>> = Mutex::new(None);

pub(crate) fn start(path: Option<PathBuf>) {
    let path = path.map(|path| path.with_file_name("folder-colors.toml"));
    let colors = path
        .as_ref()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| toml::from_str(&text).ok())
        .unwrap_or_default();
    *COLORS.lock().unwrap() = Some((path, colors));
}

pub(crate) fn color(path: &Path) -> i32 {
    let Some(key) = path.to_str() else { return 0 };
    let decoration = COLORS
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|(_, colors)| colors.folders.get(key))
        .copied();
    decoration
        .filter(|entry| {
            file_jobs::file_identity(path).is_ok_and(|current| current.same_object(entry.identity))
        })
        .map_or(0, |entry| entry.color.clamp(0, 8))
}

pub(super) fn set(path: &Path, color: i32) -> anyhow::Result<()> {
    let key = path
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("This path cannot be saved in settings"))?;
    let selection = if (1..=8).contains(&color) {
        anyhow::ensure!(
            crate::preview::can_read_local(path),
            "Choose a local folder for a color"
        );
        let _folder = file_jobs::pin_folders(path)?;
        Some(Decoration {
            color,
            identity: file_jobs::file_identity(path)?,
        })
    } else {
        None
    };
    let mut store = COLORS.lock().unwrap();
    let (settings, colors) = store.get_or_insert_with(Default::default);
    let mut next = colors.clone();
    if let Some(selection) = selection {
        anyhow::ensure!(
            next.folders.len() < 500 || next.folders.contains_key(key),
            "Reset an unused folder color first"
        );
        next.folders.insert(key.to_owned(), selection);
    } else {
        next.folders.remove(key);
    }
    if let Some(settings) = settings {
        crate::folder_setup::save(settings, &next)?;
    }
    *colors = next;
    Ok(())
}

#[test]
fn a_recreated_folder_does_not_inherit_its_color() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("folder");
    std::fs::create_dir(&path).unwrap();
    set(&path, 6).unwrap();
    assert_eq!(color(&path), 6);
    std::fs::rename(&path, root.path().join("old folder")).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert_eq!(color(&path), 0);
    set(&path, 0).unwrap();
}
