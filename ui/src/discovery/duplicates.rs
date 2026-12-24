use std::{
    collections::{BTreeMap, HashMap},
    io::Read,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};

use super::content::{verified_identity, walk};
use crate::{
    archives::{index, unpack::Switches},
    file_jobs::{self, Identity},
};

const MAX_READ: u64 = 512 * 1024 * 1024;

pub(super) struct Entry {
    pub path: PathBuf,
    pub identity: Identity,
    pub alias: bool,
}
pub(super) struct Group {
    pub files: Vec<Entry>,
    /// Files in archives with the same size and checksum.
    pub archived: Vec<Archived>,
    pub copies: usize,
    pub size: u64,
}
#[derive(Clone)]
pub(super) struct Archived {
    pub archive: PathBuf,
    pub identity: Identity,
    pub name: String,
}
pub(super) struct Report {
    pub archives: usize,
    pub groups: Vec<Group>,
    pub read: u64,
    pub skipped: usize,
    pub partial: bool,
}

pub(super) fn review(root: &Path, query: &str, cancel: &Arc<AtomicBool>) -> Result<Report> {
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
    let (mut twins, mut archives, mut unpacked) = (HashMap::<u64, Vec<(u32, Archived)>>::new(), 0, 0);
    let candidates: Vec<_> = sizes.values().flatten().filter(|(path, _)| index::searched(path)).cloned().collect();
    for (archive, identity) in candidates {
        ensure!(!cancel.load(Ordering::Acquire), "Canceled");
        // One slow archive must not use up the time for all.
        let until = deadline.min(Instant::now() + Duration::from_secs(5));
        if Instant::now() >= deadline {
            partial = true;
            break;
        }
        let switches = Switches { cancel: cancel.clone(), until: Some(until), ..Switches::default() };
        let Ok(mut found) = index::twins(&archive, |size| sizes.contains_key(&size), &switches) else {
            skipped += 1;
            continue;
        };
        archives += 1;
        let unknown: Vec<_> = found.iter().filter(|twin| twin.crc.is_none()).collect();
        let bytes: u64 = unknown.iter().map(|twin| twin.size).sum();
        if bytes > MAX_READ - unpacked {
            partial = true;
        } else if !unknown.is_empty() {
            unpacked += bytes;
            let names: Vec<_> = unknown.iter().map(|twin| twin.name.clone()).collect();
            match index::checksums(&archive, &names, bytes, &switches) {
                Ok(sums) => found.iter_mut().for_each(|twin| twin.crc = twin.crc.or(sums.get(&twin.name).copied())),
                Err(_) => partial = true,
            }
        }
        for twin in found {
            let Some(crc) = twin.crc else { continue };
            twins.entry(twin.size).or_default().push((crc, Archived { archive: archive.clone(), identity, name: twin.name }));
        }
    }
    let mut result = Report {
        archives,
        groups: Vec::new(),
        read: unpacked,
        skipped,
        partial,
    };
    let query = query.to_lowercase();
    for (size, items) in sizes.into_iter().collect::<Vec<_>>() {
        let twins = twins.remove(&size).unwrap_or_default();
        if items.len() < 2 && twins.is_empty() {
            continue;
        }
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
        let mut hashes = HashMap::<([u8; 32], u32), Vec<Vec<(PathBuf, Identity)>>>::new();
        if physical.len() == 1 && twins.is_empty() {
            hashes.insert(Default::default(), physical.into_values().collect());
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
        for ((_, crc), copies) in hashes {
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
            let archived: Vec<_> = twins.iter().filter(|(sum, _)| *sum == crc).map(|(_, twin)| twin.clone()).collect();
            let named = |name: &str| name.to_lowercase().contains(&query);
            if !files.is_empty()
                && files.len() + archived.len() > 1
                && (files.iter().any(|file| named(&file.path.file_name().unwrap_or_default().to_string_lossy()))
                    || archived.iter().any(|twin| named(twin.name.rsplit('/').next().unwrap_or_default())))
            {
                result.groups.push(Group {
                    files,
                    archived,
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
) -> Result<([u8; 32], u32)> {
    let _ancestors = file_jobs::pin_folders(path.parent().context("No parent folder")?)?;
    let mut file = file_jobs::source_file(path)?;
    ensure!(Identity::read(&file)? == expected, "File changed");
    let (mut digest, mut sum) = (Sha256::new(), crc32fast::Hasher::new());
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
        sum.update(&buffer[..count]);
    }
    Ok((digest.finalize().into(), sum.finalize()))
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
        let result = review(dir.path(), "", &Arc::default()).unwrap();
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

    #[test]
    fn finds_files_that_are_also_in_an_archive() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("beach.txt"), b"sand").unwrap();
        fs::write(dir.path().join("other.txt"), b"rock").unwrap();
        let mut zip = zip::ZipWriter::new(fs::File::create(dir.path().join("trip.zip")).unwrap());
        for (name, data) in [("2024/shore.txt", "sand"), ("only here.txt", "sands"), ("tree.txt", "wood")] {
            zip.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            std::io::Write::write_all(&mut zip, data.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        // A TAR has no checksums, so the file is unpacked to compare it.
        let mut header = [0u8; 512];
        header[..9].copy_from_slice(b"beach.txt");
        header[100..108].copy_from_slice(b"0000644\0");
        header[124..136].copy_from_slice(b"00000000004\0");
        header[136..148].copy_from_slice(b"00000000000\0");
        header[148..156].fill(b' ');
        header[156] = b'0';
        header[257..265].copy_from_slice(b"ustar\x0000");
        let sum: u32 = header.iter().map(|&byte| u32::from(byte)).sum();
        header[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        let mut tar = header.to_vec();
        tar.extend(b"sand");
        tar.resize(512 * 4, 0);
        fs::write(dir.path().join("old.tar"), tar).unwrap();
        let result = review(dir.path(), "", &Arc::default()).unwrap();
        assert_eq!((result.groups.len(), result.archives, result.partial, result.skipped), (1, 2, false, 0));
        let group = &result.groups[0];
        assert_eq!((group.files.len(), group.copies), (1, 1));
        let mut archived: Vec<_> = group.archived.iter().map(|twin| twin.name.as_str()).collect();
        archived.sort_unstable();
        assert_eq!(archived, ["2024/shore.txt", "beach.txt"]);
        assert_eq!(review(dir.path(), "shore", &Arc::default()).unwrap().groups.len(), 1);
        assert!(review(dir.path(), "tree", &Arc::default()).unwrap().groups.is_empty());
    }
}
