//! Finds files with the same content. Copies go to the Recycle Bin only after a second check.
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::Read,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Mutex,
    },
    time::Instant,
};

use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_REPARSE_POINT,
};

use crate::file_jobs::{self, Identity, TransferControl};

const MOST_FILES: usize = 2_000_000;
/// Enough to tell most different files apart without reading them completely.
const HEAD: u64 = 64 * 1024;

#[derive(Clone, Debug)]
pub(super) struct Copy {
    pub path: PathBuf,
    pub identity: Identity,
    pub modified: u64,
}

#[derive(Clone, Debug)]
pub(super) struct Group {
    pub size: u64,
    pub files: Vec<Copy>,
}

#[derive(Default)]
pub(super) struct Progress {
    pub found: AtomicU64,
    pub read: AtomicU64,
    pub total: AtomicU64,
}

#[derive(Debug, Default)]
pub(super) struct Report {
    pub groups: Vec<Group>,
    pub skipped: usize,
    pub partial: bool,
}

type Hash = [u8; 32];

fn hash(file: &Copy, size: u64, most: u64, progress: &Progress, cancel: &AtomicBool) -> Result<Hash> {
    let mut source = file_jobs::source_file(&file.path)?;
    ensure!(Identity::read(&source)? == file.identity && file.identity.size() == size, "File changed");
    let (mut digest, mut buffer, mut left) = (Sha256::new(), vec![0u8; 256 * 1024], most.min(size));
    while left > 0 {
        ensure!(!cancel.load(Ordering::Acquire), "Canceled");
        let want = usize::try_from(left).unwrap_or(usize::MAX).min(buffer.len());
        let count = source.read(&mut buffer[..want])?;
        ensure!(count > 0, "File changed");
        digest.update(&buffer[..count]);
        left -= count as u64;
        progress.read.fetch_add(count as u64, Ordering::Relaxed);
    }
    ensure!(Identity::read(&source)? == file.identity, "File changed");
    Ok(digest.finalize().into())
}

/// Files that share a size and a hash of their first `most` bytes.
fn same(files: Vec<Copy>, size: u64, most: u64, progress: &Progress, cancel: &AtomicBool, skipped: &mut usize) -> Result<Vec<Vec<Copy>>> {
    let mut hashes: HashMap<Hash, Vec<Copy>> = HashMap::new();
    for file in files {
        match hash(&file, size, most, progress, cancel) {
            Ok(value) => hashes.entry(value).or_default().push(file),
            Err(_) => {
                ensure!(!cancel.load(Ordering::Acquire), "Canceled");
                *skipped += 1;
            }
        }
    }
    Ok(hashes.into_values().filter(|files| files.len() > 1).collect())
}

pub(super) fn search(root: &Path, progress: &Progress, cancel: &AtomicBool) -> Result<Report> {
    let mut report = Report::default();
    let mut sizes: BTreeMap<u64, Vec<PathBuf>> = BTreeMap::new();
    let mut folders = vec![root.to_owned()];
    let mut count = 0;
    while let Some(folder) = folders.pop() {
        let children = match fs::read_dir(&folder) {
            Ok(children) => children,
            Err(error) if folder == root => return Err(error).context("Could not read this folder"),
            Err(_) => {
                report.skipped += 1;
                continue;
            }
        };
        for child in children.flatten() {
            ensure!(!cancel.load(Ordering::Acquire), "Canceled");
            let Ok(data) = child.metadata() else {
                report.skipped += 1;
                continue;
            };
            let away = FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
            if data.file_attributes() & away != 0 {
                report.skipped += 1;
            } else if data.is_dir() {
                folders.push(child.path());
            } else if data.len() > 0 {
                count += 1;
                if count > MOST_FILES {
                    report.partial = true;
                    folders.clear();
                    break;
                }
                sizes.entry(data.len()).or_default().push(child.path());
                progress.found.store(count as u64, Ordering::Relaxed);
            }
        }
    }
    sizes.retain(|_, paths| paths.len() > 1);
    progress.total.store(
        sizes.iter().map(|(size, paths)| size * paths.len() as u64).sum(),
        Ordering::Relaxed,
    );
    // Two readers keep a solid state drive busy without slowing the PC down.
    let work = Mutex::new((sizes, report));
    let failed = Mutex::new(None);
    std::thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| loop {
                // The largest files free the most space, so they come first.
                let Some((size, paths)) = work.lock().unwrap().0.pop_last() else { return };
                let mut skipped = 0;
                let result = compare(size, paths, progress, cancel, &mut skipped);
                let mut work = work.lock().unwrap();
                work.1.skipped += skipped;
                match result {
                    Ok(groups) => work.1.groups.extend(groups),
                    Err(error) => {
                        work.0.clear();
                        *failed.lock().unwrap() = Some(error);
                    }
                }
            });
        }
    });
    if let Some(error) = failed.into_inner().unwrap() {
        return Err(error);
    }
    let mut report = work.into_inner().unwrap().1;
    report.groups.sort_by(|a, b| {
        let waste = |group: &Group| group.size * (group.files.len() as u64 - 1);
        waste(b).cmp(&waste(a)).then_with(|| a.files[0].path.cmp(&b.files[0].path))
    });
    Ok(report)
}

fn compare(size: u64, paths: Vec<PathBuf>, progress: &Progress, cancel: &AtomicBool, skipped: &mut usize) -> Result<Vec<Group>> {
    let mut known = std::collections::HashSet::new();
    let mut files = Vec::new();
    for path in paths {
        ensure!(!cancel.load(Ordering::Acquire), "Canceled");
        match file_jobs::file_identity(&path) {
            // Two names of one file share their space, so deleting one frees nothing.
            Ok(identity) => {
                if identity.size() == size && known.insert(identity.object_key()) {
                    let modified = path.metadata().map(|data| data.last_write_time()).unwrap_or_default();
                    files.push(Copy { path, identity, modified });
                }
            }
            Err(_) => *skipped += 1,
        }
    }
    let mut groups = if files.len() > 1 { same(files, size, HEAD, progress, cancel, skipped)? } else { vec![] };
    if size > HEAD {
        let mut whole = Vec::new();
        for files in groups {
            whole.extend(same(files, size, u64::MAX, progress, cancel, skipped)?);
        }
        groups = whole;
    }
    Ok(groups
        .into_iter()
        .map(|mut files| {
            files.sort_by(|a, b| a.path.cmp(&b.path));
            Group { size, files }
        })
        .collect())
}

/// Reads both files again, byte by byte, right before one of them is removed.
fn identical(a: &Copy, b: &Copy, cancel: &AtomicBool) -> Result<bool> {
    let (mut first, mut second) = (file_jobs::source_file(&a.path)?, file_jobs::source_file(&b.path)?);
    ensure!(
        Identity::read(&first)? == a.identity && Identity::read(&second)? == b.identity,
        "File changed after the search"
    );
    let (mut left, mut right) = (vec![0u8; 256 * 1024], vec![0u8; 256 * 1024]);
    loop {
        ensure!(!cancel.load(Ordering::Acquire), "Canceled");
        let count = first.read(&mut left)?;
        if count == 0 {
            return Ok(second.read(&mut right[..1])? == 0);
        }
        if second.read_exact(&mut right[..count]).is_err() || left[..count] != right[..count] {
            return Ok(false);
        }
    }
}

/// Sends the chosen copies to the Recycle Bin. At least one verified copy of each file always stays.
pub(super) fn clean(
    groups: &[(Group, Vec<bool>)],
    cancel: &AtomicBool,
    mut progress: impl FnMut(usize),
    recycle: impl Fn(&[PathBuf], &TransferControl<'_>, &mut dyn FnMut(&Path, Result<()>)),
) -> (Vec<PathBuf>, u64, Vec<String>) {
    let (mut gone, mut freed, mut problems) = (Vec::new(), 0, Vec::new());
    let mut shown = Instant::now();
    for (group, chosen) in groups {
        let kept: Vec<_> = group.files.iter().zip(chosen).filter(|(_, chosen)| !**chosen).map(|(file, _)| file).collect();
        for file in group.files.iter().zip(chosen).filter(|(_, chosen)| **chosen).map(|(file, _)| file) {
            if cancel.load(Ordering::Acquire) {
                return (gone, freed, problems);
            }
            let name = file.path.display();
            if !kept.iter().any(|kept| identical(kept, file, cancel).unwrap_or(false)) {
                problems.push(format!("{name} · Kept, because no identical copy could be verified"));
                continue;
            }
            recycle(std::slice::from_ref(&file.path), &TransferControl::new(cancel), &mut |path, result| match result {
                Ok(()) => {
                    gone.push(path.to_owned());
                    freed += group.size;
                }
                Err(error) => problems.push(format!("{name} · {error:#}")),
            });
            if shown.elapsed().as_millis() > 250 {
                shown = Instant::now();
                progress(gone.len());
            }
        }
    }
    (gone, freed, problems)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find(root: &Path) -> Report {
        search(root, &Progress::default(), &AtomicBool::new(false)).unwrap()
    }

    fn remove(paths: &[PathBuf], _: &TransferControl<'_>, done: &mut dyn FnMut(&Path, Result<()>)) {
        for path in paths {
            done(path, fs::remove_file(path).map_err(Into::into));
        }
    }

    #[test]
    fn only_identical_content_counts_as_a_copy() {
        let root = tempfile::tempdir().unwrap();
        let at = |name: &str| root.path().join(name);
        fs::create_dir(at("sub")).unwrap();
        let mut long = vec![7u8; 200_000];
        fs::write(at("a.bin"), &long).unwrap();
        fs::write(at("sub/b.bin"), &long).unwrap();
        // Same size and same beginning, but a different end.
        *long.last_mut().unwrap() = 8;
        fs::write(at("c.bin"), &long).unwrap();
        fs::write(at("small 1.txt"), "alpha").unwrap();
        fs::write(at("small 2.txt"), "alpha").unwrap();
        fs::write(at("small 3.txt"), "omega").unwrap();
        fs::write(at("empty 1"), "").unwrap();
        fs::write(at("empty 2"), "").unwrap();
        fs::hard_link(at("small 1.txt"), at("second name.txt")).unwrap();
        let report = find(root.path());
        assert_eq!(report.groups.iter().map(|group| (group.size, group.files.len())).collect::<Vec<_>>(), [(200_000, 2), (5, 2)]);
        assert!(search(root.path(), &Progress::default(), &AtomicBool::new(true)).is_err());
    }

    #[test]
    fn cleaning_always_keeps_one_verified_copy() {
        let root = tempfile::tempdir().unwrap();
        let at = |name: &str| root.path().join(name);
        for name in ["1.txt", "2.txt", "3.txt"] {
            fs::write(at(name), "same words").unwrap();
        }
        let group = find(root.path()).groups.remove(0);
        let clean = |chosen: [bool; 3]| {
            super::clean(&[(group.clone(), chosen.to_vec())], &AtomicBool::new(false), |_| {}, remove)
        };
        // Choosing every copy removes nothing.
        let (gone, _, problems) = clean([true; 3]);
        assert_eq!((gone.len(), problems.len()), (0, 3));
        // The copy that should stay was edited after the search.
        fs::write(at("1.txt"), "different!").unwrap();
        assert_eq!(clean([false, true, true]).0.len(), 0);
        let (gone, freed, problems) = clean([true, false, true]);
        assert_eq!((gone, freed, problems.len()), (vec![at("3.txt")], 10, 1));
        assert!(at("1.txt").exists() && at("2.txt").exists());
    }
}
