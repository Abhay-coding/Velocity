use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};

use super::zip_reader::{self, Archive, Member};

const MAX_ARCHIVES: usize = 512;
const MAX_CACHE: usize = 12 * 1024 * 1024;
const MAX_RESULTS: usize = 250;

#[derive(Clone, Default, Deserialize, Serialize)]
pub(super) struct Projects {
    pub folders: Vec<PathBuf>,
}

impl Projects {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        match fs::read_to_string(path) {
            Ok(text) => Ok(toml::from_str(&text)?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error.into()),
        }
    }
}

pub(super) struct Hit {
    pub archive: Arc<Archive>,
    pub member: Member,
}

#[derive(Default)]
pub(super) struct Index {
    archives: HashMap<PathBuf, Arc<Archive>>,
}

impl Index {
    pub fn clear(&mut self) {
        self.archives.clear();
    }

    pub fn search(
        &mut self,
        root: &Path,
        query: &str,
        cancel: &AtomicBool,
    ) -> anyhow::Result<(Vec<Hit>, String)> {
        let metadata = root.symlink_metadata()?;
        anyhow::ensure!(
            metadata.is_dir() && zip_reader::available(&metadata),
            "Project folder unavailable"
        );
        let mut pending = vec![(root.to_owned(), 0)];
        let deadline = Instant::now() + Duration::from_secs(8);
        let mut next = HashMap::new();
        let mut skipped = 0;
        let mut entries = 0;
        let mut seen = 0;
        let mut bytes = 0;
        let mut partial = false;
        'scan: while let Some((folder, depth)) = pending.pop() {
            let listing = match fs::read_dir(&folder) {
                Ok(listing) => listing,
                Err(_) => {
                    skipped += 1;
                    continue;
                }
            };
            for entry in listing {
                if cancel.load(Ordering::Relaxed) {
                    anyhow::bail!("Canceled");
                }
                entries += 1;
                if entries > 75_000 || Instant::now() >= deadline || seen >= MAX_ARCHIVES {
                    partial = true;
                    break 'scan;
                }
                let Ok(entry) = entry else {
                    skipped += 1;
                    continue;
                };
                let Ok(kind) = entry.file_type() else {
                    skipped += 1;
                    continue;
                };
                let path = entry.path();
                if kind.is_dir() {
                    if depth < 24
                        && path
                            .symlink_metadata()
                            .is_ok_and(|m| zip_reader::available(&m))
                    {
                        pending.push((path, depth + 1));
                    }
                    continue;
                }
                if !kind.is_file() || !zip_reader::is_zip(&path) {
                    continue;
                }
                seen += 1;
                let Some(stamp) = zip_reader::stamp(&path) else {
                    skipped += 1;
                    continue;
                };
                let archive = match self
                    .archives
                    .get(&path)
                    .filter(|archive| archive.stamp == stamp)
                {
                    Some(archive) => archive.clone(),
                    None => match zip_reader::list(path.clone(), cancel) {
                        Ok(archive) if !archive.duplicates => Arc::new(archive),
                        _ => {
                            skipped += 1;
                            continue;
                        }
                    },
                };
                bytes += archive.members.capacity() * std::mem::size_of::<Member>()
                    + archive
                        .members
                        .iter()
                        .map(|member| member.name.capacity())
                        .sum::<usize>();
                if bytes > MAX_CACHE {
                    partial = true;
                    bytes -= archive.members.capacity() * std::mem::size_of::<Member>()
                        + archive
                            .members
                            .iter()
                            .map(|member| member.name.capacity())
                            .sum::<usize>();
                    break 'scan;
                }
                next.insert(path, archive);
            }
        }
        self.archives = next;
        let mut archives = self.archives.values().collect::<Vec<_>>();
        archives.sort_unstable_by(|a, b| a.path.cmp(&b.path));
        let terms = query
            .split_whitespace()
            .map(str::to_lowercase)
            .collect::<Vec<_>>();
        let mut hits = Vec::new();
        let mut members = 0;
        let mut total = 0;
        for archive in archives {
            for member in archive.members.iter().filter(|member| !member.folder) {
                members += 1;
                let name = member.name.to_lowercase();
                if terms.iter().all(|term| name.contains(term)) {
                    total += 1;
                    if hits.len() < MAX_RESULTS {
                        hits.push(Hit {
                            archive: archive.clone(),
                            member: member.clone(),
                        });
                    }
                }
            }
        }
        let status = format!(
            "{} of {total} matches · {members} members in {} ZIPs · {} member data{}{}",
            hits.len(),
            self.archives.len(),
            crate::format_bytes(bytes as u64),
            if skipped > 0 {
                format!(" · {skipped} unavailable or unreadable")
            } else {
                String::new()
            },
            if partial {
                " · Scan limit reached"
            } else {
                ""
            }
        );
        Ok((hits, status))
    }
}
