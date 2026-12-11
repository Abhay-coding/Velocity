use std::{
    collections::HashMap,
    ffi::OsStr,
    os::windows::ffi::OsStrExt,
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use windows_sys::Win32::Storage::FileSystem::{
    GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
};

use super::content::{verified_identity, walk};
use crate::file_jobs::Identity;

#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub(super) struct DriveId {
    guid: String,
    serial: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Catalog {
    drive: DriveId,
    pub label: String,
    mount: PathBuf,
    scope: PathBuf,
    pub last_seen: u64,
    paths: Vec<PathBuf>,
}

pub(super) struct CatalogHit {
    pub display_path: PathBuf,
    pub online: Option<(PathBuf, Identity)>,
    pub label: String,
    pub last_seen: u64,
    pub drive: DriveId,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn relative_path(path: &Path) -> bool {
    path.components()
        .all(|part| matches!(part, Component::Normal(name) if safe_name(name)))
}

fn safe_name(name: &OsStr) -> bool {
    !name.to_string_lossy().contains([':', '\0'])
}

fn identity(volume: &velocity_native::Volume) -> Option<DriveId> {
    let guid = volume.identity.as_deref()?.to_ascii_lowercase();
    Some(DriveId {
        guid,
        serial: volume.serial,
    })
}

impl DriveId {
    pub fn is_mounted_at(&self, path: &Path) -> bool {
        velocity_native::local_volume(path)
            .and_then(|volume| identity(&volume))
            .as_ref()
            == Some(self)
    }
}

fn label(path: &Path) -> String {
    let wide = path
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let mut name = [0u16; 256];
    let result = unsafe {
        GetVolumeInformationW(
            wide.as_ptr(),
            name.as_mut_ptr(),
            name.len() as u32,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            0,
        )
    };
    if result == 0 || name[0] == 0 {
        return "Unnamed drive".into();
    }
    String::from_utf16_lossy(&name[..name.iter().position(|&ch| ch == 0).unwrap_or(name.len())])
}

pub(super) fn collect(root: &Path, cancel: &AtomicBool) -> Result<(Catalog, bool)> {
    let _scope = crate::file_jobs::pin_folders(root)?;
    let volume =
        velocity_native::local_volume(root).context("Windows did not report a mounted volume")?;
    let drive = identity(&volume).context("This location has no stable volume identity")?;
    let scope = root
        .strip_prefix(&volume.mount)
        .context("The selected folder is outside the identified drive")?;
    ensure!(relative_path(scope), "The catalog folder is invalid");
    let scan = walk(root, 12_000, cancel)?;
    let mut paths = Vec::new();
    for path in scan.files {
        ensure!(!cancel.load(Ordering::Acquire), "Canceled");
        if let Ok(path) = path.strip_prefix(&volume.mount) {
            if relative_path(path) {
                paths.push(path.to_owned());
            }
        }
    }
    let record = Catalog {
        drive,
        label: label(&volume.mount),
        mount: volume.mount,
        scope: scope.to_owned(),
        last_seen: now(),
        paths,
    };
    Ok((record, scan.partial || scan.skipped != 0))
}

fn connected(records: &[Catalog]) -> HashMap<DriveId, PathBuf> {
    let mut by_drive = HashMap::new();
    let mask = unsafe { GetLogicalDrives() };
    let mut mounts = (0..26)
        .filter(|letter| mask & (1 << letter) != 0)
        .map(|letter| PathBuf::from(format!("{}:\\", (b'A' + letter) as char)))
        .collect::<Vec<_>>();
    for record in records {
        if record.mount.is_absolute() && !mounts.contains(&record.mount) {
            mounts.push(record.mount.clone());
        }
    }
    for mount in mounts {
        let wide = mount
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<_>>();
        // Mapped shares and optical media are outside the local volume catalog.
        if !matches!(unsafe { GetDriveTypeW(wide.as_ptr()) }, 2 | 3) {
            continue;
        }
        if let Some(volume) = velocity_native::local_volume(&mount) {
            if let Some(id) = identity(&volume) {
                by_drive.entry(id).or_insert(volume.mount);
            }
        }
    }
    by_drive
}

impl Catalog {
    pub fn matches(&self, other: &Self) -> bool {
        self.drive == other.drive && self.scope == other.scope
    }
}

pub(super) fn search(records: &mut [Catalog], query: &str, cancel: &AtomicBool) -> Vec<CatalogHit> {
    let mounted = connected(records);
    search_mounted(records, &mounted, query, cancel)
}

fn search_mounted(
    records: &mut [Catalog],
    mounted: &HashMap<DriveId, PathBuf>,
    query: &str,
    cancel: &AtomicBool,
) -> Vec<CatalogHit> {
    let mut hits = Vec::new();
    let query = query.to_lowercase();
    for record in records {
        if let Some(mount) = mounted.get(&record.drive) {
            if relative_path(&record.scope)
                && crate::file_jobs::pin_folders(&mount.join(&record.scope)).is_ok()
            {
                record.last_seen = now();
                record.mount = mount.clone();
            }
        }
        for relative in &record.paths {
            if cancel.load(Ordering::Acquire) || hits.len() >= 150 {
                return hits;
            }
            if !relative_path(relative)
                || !relative.starts_with(&record.scope)
                || !relative.to_string_lossy().to_lowercase().contains(&query)
            {
                continue;
            }
            let online = mounted.get(&record.drive).and_then(|mount| {
                let path = mount.join(relative);
                verified_identity(&path).ok().map(|id| (path, id))
            });
            hits.push(CatalogHit {
                display_path: relative.clone(),
                online,
                label: record.label.clone(),
                last_seen: record.last_seen,
                drive: record.drive.clone(),
            });
        }
    }
    hits
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_two_volumes_with_the_same_drive_letter() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("shared-name.txt");
        std::fs::write(&file, "fixture").unwrap();
        let cancel = AtomicBool::new(false);
        let (mut record, _) = collect(dir.path(), &cancel).unwrap();
        let replacement = DriveId {
            guid: "replacement".into(),
            serial: record.drive.serial,
        };
        let available_mount = record.mount.clone();
        let mounts = HashMap::from([(replacement, available_mount.clone())]);
        let hits = search_mounted(
            std::slice::from_mut(&mut record),
            &mounts,
            "shared-name",
            &cancel,
        );
        assert_eq!(hits.len(), 1);
        assert!(hits[0].online.is_none());

        record.mount = PathBuf::from("Z:\\");
        let mounts = HashMap::from([(record.drive.clone(), available_mount.clone())]);
        let hits = search_mounted(
            std::slice::from_mut(&mut record),
            &mounts,
            "shared-name",
            &cancel,
        );
        assert_eq!(hits[0].online.as_ref().unwrap().0, file);
        assert_eq!(record.mount, available_mount);
        assert!(!relative_path(Path::new("..\\outside.txt")));
        assert!(!relative_path(Path::new("C:\\outside.txt")));
        assert!(relative_path(Path::new("docs\\note.txt")));
    }

    #[test]
    fn captures_only_names_and_reopens_a_matching_mounted_volume() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("offline-note.txt");
        std::fs::write(&file, "contents are absent from the catalog").unwrap();
        let cancel = AtomicBool::new(false);
        let (record, incomplete) = collect(dir.path(), &cancel).unwrap();
        assert!(!incomplete);
        let saved = toml::to_string(&record).unwrap();
        assert!(!saved.contains("contents are absent"));
        let mut restored = vec![toml::from_str(&saved).unwrap()];
        let hits = search(&mut restored, "offline-note", &cancel);
        assert_eq!(hits[0].online.as_ref().unwrap().0, file);
        std::fs::remove_file(file).unwrap();
        let hits = search(&mut restored, "offline-note", &cancel);
        assert!(hits[0].online.is_none());
    }
}
