use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use anyhow::{ensure, Context, Result};

use crate::file_jobs::{self, Identity};

const MAX_FILE: u64 = 512 * 1024;
const MAX_INDEX: usize = 32 * 1024 * 1024;
pub(super) const MAX_HITS: usize = 100;

pub(super) struct Scan {
    pub files: Vec<PathBuf>,
    pub partial: bool,
    pub skipped: usize,
}

pub(super) fn walk(root: &Path, limit: usize, cancel: &AtomicBool) -> Result<Scan> {
    let _scope = file_jobs::pin_folders(root)?;
    let mut pending = vec![(root.to_owned(), 0)];
    let mut scan = Scan {
        files: Vec::new(),
        partial: false,
        skipped: 0,
    };
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut visited = 0;
    'scan: while let Some((folder, depth)) = pending.pop() {
        let Ok(_folder) = file_jobs::pin_folders(&folder) else {
            scan.skipped += 1;
            continue;
        };
        let Ok(list) = fs::read_dir(&folder) else {
            scan.skipped += 1;
            continue;
        };
        for item in list {
            ensure!(!cancel.load(Ordering::Acquire), "Canceled");
            visited += 1;
            if visited > 50_000 || scan.files.len() == limit || Instant::now() >= deadline {
                scan.partial = true;
                break 'scan;
            }
            let Ok(item) = item else {
                scan.skipped += 1;
                continue;
            };
            let Ok(kind) = item.file_type() else {
                scan.skipped += 1;
                continue;
            };
            if kind.is_dir() && depth < 24 {
                pending.push((item.path(), depth + 1));
            } else if kind.is_file() {
                scan.files.push(item.path());
            } else {
                scan.skipped += 1;
            }
        }
    }
    scan.files.sort_unstable();
    Ok(scan)
}

pub(super) fn verified_identity(path: &Path) -> Result<Identity> {
    let _ancestors = file_jobs::pin_folders(path.parent().context("No parent folder")?)?;
    file_jobs::file_identity(path)
}

pub(super) fn visible_text(value: &str, limit: usize) -> String {
    value
        .chars()
        .take(limit)
        .map(|ch| {
            if ch == '\t' {
                ' '
            } else if ch.is_control()
                || matches!(ch, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
            {
                '�'
            } else {
                ch
            }
        })
        .collect()
}

#[derive(Debug)]
pub(super) struct Doc {
    pub path: PathBuf,
    pub identity: Identity,
    pub lines: Vec<String>,
}

#[derive(Clone)]
pub(super) struct Hit {
    pub path: PathBuf,
    pub identity: Identity,
    pub line: usize,
    pub excerpt: String,
}

pub(super) struct Index {
    pub docs: Vec<Doc>,
    pub bytes: usize,
    pub elapsed: Duration,
    pub partial: bool,
    pub skipped: usize,
}

pub(super) fn text_file(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ["txt", "md", "markdown"]
                .iter()
                .any(|kind| ext.eq_ignore_ascii_case(kind))
        })
}

fn decode(bytes: Vec<u8>) -> Option<String> {
    let text = if let Some(body) = bytes
        .strip_prefix(&[0xFF, 0xFE])
        .or_else(|| bytes.strip_prefix(&[0xFE, 0xFF]))
    {
        if body.len() % 2 != 0 {
            return None;
        }
        let little = bytes[0] == 0xFF;
        let code = body
            .chunks_exact(2)
            .map(|unit| {
                if little {
                    u16::from_le_bytes([unit[0], unit[1]])
                } else {
                    u16::from_be_bytes([unit[0], unit[1]])
                }
            })
            .collect::<Vec<_>>();
        String::from_utf16(&code).ok()?
    } else {
        let mut text = String::from_utf8(bytes).ok()?;
        if text.starts_with('\u{FEFF}') {
            text.drain(..3);
        }
        text
    };
    (!text
        .chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t')))
    .then_some(text)
}

fn read_doc(path: PathBuf) -> Result<Doc> {
    let _parents = file_jobs::pin_folders(path.parent().context("File has no parent")?)?;
    let file = file_jobs::source_file(&path)?;
    let identity = Identity::read(&file)?;
    ensure!(
        file.metadata()?.len() <= MAX_FILE,
        "Text file is larger than the 512 KiB limit"
    );
    let mut bytes = Vec::new();
    file.take(MAX_FILE + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_FILE,
        "Text file is larger than the 512 KiB limit"
    );
    let text = decode(bytes).context("Unsupported text encoding")?;
    Ok(Doc {
        path,
        identity,
        lines: text.lines().map(ToOwned::to_owned).collect(),
    })
}

impl Index {
    pub fn build(root: &Path, cancel: &AtomicBool) -> Result<Self> {
        let started = Instant::now();
        let scan = walk(root, 12_000, cancel)?;
        let mut result = Self {
            docs: Vec::new(),
            bytes: 0,
            elapsed: Duration::ZERO,
            partial: scan.partial,
            skipped: scan.skipped,
        };
        for path in scan.files.into_iter().filter(|path| text_file(path)) {
            ensure!(!cancel.load(Ordering::Acquire), "Canceled");
            if started.elapsed() >= Duration::from_secs(15) {
                result.partial = true;
                break;
            }
            match read_doc(path) {
                Ok(doc) => {
                    let bytes = doc
                        .lines
                        .iter()
                        .map(|line| line.capacity() + std::mem::size_of::<String>())
                        .sum::<usize>();
                    if result.bytes + bytes > MAX_INDEX {
                        result.partial = true;
                        break;
                    }
                    result.bytes += bytes;
                    result.docs.push(doc);
                }
                Err(_) => result.skipped += 1,
            }
        }
        result.elapsed = started.elapsed();
        Ok(result)
    }

    pub fn exact(&self, query: &str, cancel: &AtomicBool) -> Vec<Hit> {
        let mut hits = Vec::new();
        let query = query.trim().to_lowercase();
        if query.is_empty() {
            return hits;
        }
        for doc in &self.docs {
            if hits.len() == MAX_HITS || cancel.load(Ordering::Acquire) {
                break;
            }
            let found = doc.lines.iter().enumerate().find_map(|(line, value)| {
                let folded = value.to_lowercase();
                folded
                    .find(&query)
                    .map(|offset| (line, folded[..offset].chars().count()))
            });
            if let Some((line, offset)) = found {
                if verified_identity(&doc.path).ok() == Some(doc.identity) {
                    let raw = &doc.lines[line];
                    let context = snippet(raw, offset);
                    hits.push(Hit {
                        path: doc.path.clone(),
                        identity: doc.identity,
                        line: line + 1,
                        excerpt: context,
                    });
                }
            }
        }
        hits
    }

    pub fn status(&self) -> String {
        format!(
            "{} files · {} in memory · {} ms to index{}{}",
            self.docs.len(),
            crate::format_bytes(self.bytes as u64),
            self.elapsed.as_millis(),
            if self.partial {
                " · Partial scope"
            } else {
                ""
            },
            if self.skipped > 0 {
                format!(" · {} skipped", self.skipped)
            } else {
                String::new()
            }
        )
    }
}

fn snippet(value: &str, match_char: usize) -> String {
    let first = match_char.saturating_sub(70);
    let mut chars = value.chars().skip(first);
    let piece: String = chars.by_ref().take(340).collect();
    let suffix = if chars.next().is_some() { "…" } else { "" };
    format!(
        "{}{}{suffix}",
        if first > 0 { "…" } else { "" },
        visible_text(&piece, 340)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_unicode_phrase_and_hides_stale_or_replaced_content() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.md");
        fs::write(&path, "Heading\nMove the Montréal database tonight.\nDone").unwrap();
        fs::write(dir.path().join("ignore.bin"), "the Montréal database").unwrap();
        let cancel = AtomicBool::new(false);
        let index = Index::build(dir.path(), &cancel).unwrap();
        let hits = index.exact("THE Montréal DATABASE", &cancel);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].line, 2);
        assert!(hits[0].excerpt.contains("Montréal database"));
        fs::write(&path, "Different data and a different length").unwrap();
        assert!(index.exact("Montréal", &cancel).is_empty());
    }

    #[test]
    fn reads_utf16_and_keeps_a_match_beyond_the_first_screen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.txt");
        let text = format!("{}target phrase", "prefix ".repeat(100));
        let mut data = vec![0xFF, 0xFE];
        data.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        fs::write(path, data).unwrap();
        let cancel = AtomicBool::new(false);
        let index = Index::build(dir.path(), &cancel).unwrap();
        assert!(index.exact("target phrase", &cancel)[0]
            .excerpt
            .contains("target phrase"));
    }
}

#[cfg(test)]
mod benchmark {
    use super::*;
    use velocity_core::{index_provider::SearchQuery, IndexProvider};

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "the Phase 9 timing fixture writes 1,600 synthetic documents"]
    async fn measures_content_build_and_simultaneous_filename_queries() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("fixture");
        fs::create_dir(&root).unwrap();
        let content = "A routine project status entry updated every week.\n".repeat(55);
        for index in 0..1_600 {
            let name = format!("status-{index:04}.txt");
            let text = if index == 999 {
                format!("Relocate the Montréal database.\n{content}")
            } else {
                content.clone()
            };
            fs::write(root.join(name), text).unwrap();
        }
        let native = velocity_native::FolderProvider::new(vec![root.clone()], &[]).unwrap();
        native.initialize().await.unwrap();
        async fn samples(native: &velocity_native::FolderProvider) -> Vec<u128> {
            let mut measurements = Vec::new();
            for _ in 0..25 {
                let started = Instant::now();
                let matches = native
                    .search(SearchQuery {
                        scope: None,
                        text: "status-0999.txt".into(),
                        roots: Vec::new(),
                        rank: Default::default(),
                        only: None,
                        close: 0,
                        inside: false,
                        kind: Default::default(),
                        offset: 0,
                        max_results: 10,
                    })
                    .await
                    .unwrap();
                assert_eq!(matches.results[0].name, "status-0999.txt");
                measurements.push(started.elapsed().as_micros());
            }
            measurements.sort_unstable();
            measurements
        }
        let before = samples(&native).await;
        let (signal, started) = tokio::sync::oneshot::channel();
        let indexing = tokio::task::spawn_blocking(move || {
            signal.send(()).unwrap();
            Index::build(&root, &AtomicBool::new(false)).unwrap()
        });
        started.await.unwrap();
        let during = samples(&native).await;
        assert!(
            !indexing.is_finished(),
            "Fixture completed before the simultaneous search samples"
        );
        let index = indexing.await.unwrap();
        let started = Instant::now();
        let hits = index.exact("Montréal database", &AtomicBool::new(false));
        println!("{}; disk index 0 bytes; exact query {} µs; filename baseline median/p95 {} / {} µs; concurrent median/p95 {} / {} µs",
            index.status(), started.elapsed().as_micros(), before[12], before[23], during[12], during[23]);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].line, 1);
        assert_eq!(hits[0].path.file_name().unwrap(), "status-0999.txt");
    }
}
