use std::{
    collections::{BTreeMap, HashMap},
    io::Read,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};

use super::content::{verified_identity, walk};
use crate::file_jobs::{self, Identity};

const MAX_READ: u64 = 512 * 1024 * 1024;

pub(super) struct Entry {
    pub path: PathBuf,
    pub identity: Identity,
    pub alias: bool,
}
pub(super) struct Group {
    pub files: Vec<Entry>,
    pub copies: usize,
    pub size: u64,
}
pub(super) struct Report {
    pub groups: Vec<Group>,
    pub read: u64,
    pub skipped: usize,
    pub partial: bool,
}

pub(super) fn review(root: &Path, query: &str, cancel: &AtomicBool) -> Result<Report> {
    let scan = walk(root, 12_000, cancel)?;
    let mut sizes = BTreeMap::<u64, Vec<(PathBuf, Identity)>>::new();
    let mut skipped = scan.skipped;
    let mut partial = scan.partial;
    let deadline = Instant::now() + Duration::from_secs(20);
    for path in scan.files {
        ensure!(!cancel.load(Ordering::Acquire), "Canceled");
        if Instant::now() >= deadline {
            partial = true;
            break;
        }
        match verified_identity(&path) {
            Ok(identity) => sizes
                .entry(identity.size())
                .or_default()
                .push((path, identity)),
            Err(_) => skipped += 1,
        }
    }
    let mut result = Report {
        groups: Vec::new(),
        read: 0,
        skipped,
        partial,
    };
    let query = query.to_lowercase();
    for (size, items) in sizes.into_iter().filter(|(_, items)| items.len() > 1) {
        if Instant::now() >= deadline {
            result.partial = true;
            break;
        }
        let mut physical = BTreeMap::<_, Vec<(PathBuf, Identity)>>::new();
        for (path, fingerprint) in items {
            physical
                .entry(fingerprint.object_key())
                .or_default()
                .push((path, fingerprint));
        }
        let mut hashes = HashMap::<[u8; 32], Vec<Vec<(PathBuf, Identity)>>>::new();
        if physical.len() == 1 {
            hashes.insert([0u8; 32], physical.into_values().collect());
        } else {
            for aliases in physical.into_values() {
                ensure!(!cancel.load(Ordering::Acquire), "Canceled");
                if size > MAX_READ.saturating_sub(result.read) || Instant::now() >= deadline {
                    result.partial = true;
                    continue;
                }
                let (path, id) = &aliases[0];
                match digest(path, *id, &mut result.read, cancel, deadline) {
                    Ok(hash) => hashes.entry(hash).or_default().push(aliases),
                    Err(_) => {
                        result.skipped += 1;
                    }
                }
            }
        }
        for copies in hashes.into_values() {
            let mut count = 0;
            let mut files = Vec::new();
            for aliases in copies {
                let mut first = true;
                for (path, identity) in aliases {
                    if verified_identity(&path).ok() != Some(identity) {
                        continue;
                    }
                    files.push(Entry {
                        path,
                        identity,
                        alias: !first,
                    });
                    count += usize::from(first);
                    first = false;
                }
            }
            if files.len() > 1
                && files.iter().any(|file| {
                    file.path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_lowercase()
                        .contains(&query)
                })
            {
                result.groups.push(Group {
                    files,
                    copies: count,
                    size,
                });
            }
        }
    }
    result.groups.sort_by(|a, b| {
        b.size
            .cmp(&a.size)
            .then_with(|| a.files[0].path.cmp(&b.files[0].path))
    });
    Ok(result)
}

fn digest(
    path: &Path,
    expected: Identity,
    bytes: &mut u64,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<[u8; 32]> {
    let _ancestors = file_jobs::pin_folders(path.parent().context("No parent folder")?)?;
    let mut file = file_jobs::source_file(path)?;
    ensure!(Identity::read(&file)? == expected, "File changed");
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        ensure!(
            !cancel.load(Ordering::Acquire) && Instant::now() < deadline,
            "Canceled or timed out"
        );
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        *bytes += count as u64;
        digest.update(&buffer[..count]);
    }
    Ok(digest.finalize().into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn reads_candidates_once_and_distinguishes_equal_lengths_and_hard_links() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.txt");
        fs::write(&a, b"alpha").unwrap();
        fs::hard_link(&a, dir.path().join("alias.txt")).unwrap();
        fs::write(dir.path().join("copy.txt"), b"alpha").unwrap();
        fs::write(dir.path().join("other.txt"), b"omega").unwrap();
        let result = review(dir.path(), "", &AtomicBool::new(false)).unwrap();
        assert_eq!(result.groups.len(), 1);
        assert_eq!(result.groups[0].files.len(), 3);
        assert_eq!(result.groups[0].copies, 2);
        assert_eq!(
            result.groups[0]
                .files
                .iter()
                .filter(|entry| entry.alias)
                .count(),
            1
        );
        assert_eq!(result.read, 15);
    }
}
