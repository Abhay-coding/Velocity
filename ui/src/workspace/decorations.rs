use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Mutex,
};

use serde::{Deserialize, Serialize};

use crate::file_jobs::{self, Identity};

#[derive(Clone, Serialize, Deserialize)]
struct Decoration {
    identity: Identity,
    color: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    icon: Option<PathBuf>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Colors {
    folders: BTreeMap<String, Decoration>,
}

#[derive(Default)]
struct Store {
    settings: Option<PathBuf>,
    colors: Colors,
}

static COLORS: Mutex<Store> = Mutex::new(Store {
    settings: None,
    colors: Colors {
        folders: BTreeMap::new(),
    },
});

pub(crate) fn start(path: Option<PathBuf>) {
    let path = path.map(|path| path.with_file_name("folder-colors.toml"));
    let colors = read_settings(path.as_deref()).unwrap_or_else(|error| {
        tracing::warn!(%error, "Could not load folder decorations");
        Colors::default()
    });
    *COLORS.lock().unwrap() = Store {
        settings: path,
        colors,
    };
}

fn read_settings(path: Option<&Path>) -> anyhow::Result<Colors> {
    let Some(path) = path else { return Ok(Colors::default()) };
    match std::fs::read_to_string(path) {
        Ok(text) => toml::from_str(&text).map_err(|_| anyhow::anyhow!(
            "Folder decorations could not be saved. Repair or rename folder-colors.toml."
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Colors::default()),
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn color(path: &Path) -> i32 {
    read_color(&COLORS, path)
}

fn read_color(store: &Mutex<Store>, path: &Path) -> i32 {
    decoration(store, path).map_or(0, |entry| entry.color.clamp(0, 8))
}

fn decoration(store: &Mutex<Store>, path: &Path) -> Option<Decoration> {
    let key = path.to_str()?;
    let decoration = store.lock().unwrap().colors.folders.get(key).cloned();
    decoration
        .filter(|entry| {
            file_jobs::file_identity(path).is_ok_and(|current| current.same_object(entry.identity))
        })
}

pub(super) fn has_icon(path: &Path) -> bool {
    path.to_str().is_some_and(|key| COLORS.lock().unwrap().colors.folders.get(key).is_some_and(|entry| entry.icon.is_some()))
}

pub(super) fn icon(path: &Path) -> Option<PathBuf> {
    decoration(&COLORS, path)?.icon
}

pub(super) fn picture(path: &Path, limit: u64, edge: u32, stop: &std::sync::atomic::AtomicBool) -> Option<image::RgbaImage> {
    let image = icon(path)?;
    crate::preview::load_thumbnail(&image, limit, edge, stop)
}

pub(super) fn set_icon(path: &Path, icon: Option<PathBuf>) -> anyhow::Result<()> {
    if let Some(image) = &icon {
        anyhow::ensure!(crate::preview::can_read_local(image)
            && crate::preview::load_thumbnail(image, 24 * 1024 * 1024, 64, &Default::default()).is_some(),
            "Choose a readable local image");
    }
    write_decoration(&COLORS, path, |entry| entry.icon = icon)
}

pub(super) fn set(path: &Path, color: i32) -> anyhow::Result<()> {
    write_color(&COLORS, path, color)
}

fn write_color(store: &Mutex<Store>, path: &Path, color: i32) -> anyhow::Result<()> {
    write_decoration(store, path, |entry| entry.color = color.clamp(0, 8))
}

fn write_decoration(store: &Mutex<Store>, path: &Path, update: impl FnOnce(&mut Decoration)) -> anyhow::Result<()> {
    let key = path
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("This path cannot be saved in settings"))?;
    anyhow::ensure!(crate::preview::can_read_local(path), "Choose a local folder");
    let _folder = file_jobs::pin_folders(path)?;
    let identity = file_jobs::file_identity(path)?;
    let mut store = store.lock().unwrap();
    let mut next = match store.settings.as_deref() {
        Some(path) => read_settings(Some(path))?,
        None => store.colors.clone(),
    };
    let mut entry = next.folders.remove(key)
        .filter(|entry| identity.same_object(entry.identity))
        .unwrap_or(Decoration { identity, color: 0, icon: None });
    update(&mut entry);
    if entry.color != 0 || entry.icon.is_some() {
        anyhow::ensure!(next.folders.len() < 500, "Reset an unused folder decoration first");
        next.folders.insert(key.to_owned(), entry);
    }
    if let Some(settings) = &store.settings {
        crate::folder_setup::save(settings, &next)?;
    }
    store.colors = next;
    Ok(())
}

#[test]
fn a_recreated_folder_does_not_inherit_its_color() {
    let root = tempfile::tempdir().unwrap();
    let store = Mutex::new(Store::default());
    let path = root.path().join("folder");
    std::fs::create_dir(&path).unwrap();
    write_color(&store, &path, 6).unwrap();
    assert_eq!(read_color(&store, &path), 6);
    std::fs::rename(&path, root.path().join("old folder")).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert_eq!(read_color(&store, &path), 0);
}

#[test]
fn damaged_settings_survive_edits_and_can_be_repaired() {
    let root = tempfile::tempdir().unwrap();
    let settings = root.path().join("folder-colors.toml");
    let folder = root.path().join("folder");
    std::fs::create_dir(&folder).unwrap();
    let store = Mutex::new(Store { settings: Some(settings.clone()), ..Store::default() });
    write_color(&store, &folder, 4).unwrap();
    let original = std::fs::read(&settings).unwrap();
    std::fs::write(&settings, b"[folders").unwrap();

    assert!(write_color(&store, &folder, 6).is_err());
    assert_eq!(std::fs::read(&settings).unwrap(), b"[folders");
    assert_eq!(read_color(&store, &folder), 4);

    std::fs::write(&settings, original).unwrap();
    write_color(&store, &folder, 6).unwrap();
    assert_eq!(read_color(&store, &folder), 6);
}

#[test]
fn resetting_an_icon_keeps_the_folder_color() {
    let root = tempfile::tempdir().unwrap();
    let store = Mutex::new(Store::default());
    let path = root.path().join("folder");
    let icon = root.path().join("sample.png");
    std::fs::create_dir(&path).unwrap();
    write_color(&store, &path, 6).unwrap();
    write_decoration(&store, &path, |entry| entry.icon = Some(icon.clone())).unwrap();
    assert_eq!(read_color(&store, &path), 6);
    assert_eq!(decoration(&store, &path).unwrap().icon.as_ref(), Some(&icon));
    write_color(&store, &path, 4).unwrap();
    assert_eq!(decoration(&store, &path).unwrap().icon.as_ref(), Some(&icon));
    write_decoration(&store, &path, |entry| entry.icon = None).unwrap();
    assert_eq!(read_color(&store, &path), 4);
    assert!(decoration(&store, &path).unwrap().icon.is_none());
}
