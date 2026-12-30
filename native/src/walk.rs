//! Lists a folder and everything below it with several threads.

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc::{self, RecvTimeoutError},
        Arc, Condvar, Mutex,
    },
    thread,
    time::Duration,
};

use crate::{
    folder::{self, Exclusions},
    indexing_priority::Background,
    Entry, Metadata,
};

/// How often the number of files found so far is reported.
const REPORT: Duration = Duration::from_millis(100);

/// How much of the PC a scan may use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pace {
    /// Somebody waits for the result.
    Fast,
    /// Files changed while the index stays usable.
    Quiet,
    /// The user chose low-impact indexing.
    Low,
}

impl Pace {
    fn threads(self) -> usize {
        let cores = thread::available_parallelism().map_or(1, usize::from);
        match self {
            Self::Fast => cores.clamp(1, 8),
            Self::Quiet => (cores / 4).clamp(1, 2),
            Self::Low => 1,
        }
    }
}

/// Places that were left out, with the first few in path order as examples.
#[derive(Default)]
pub(crate) struct Skips {
    pub(crate) count: u64,
    pub(crate) examples: Vec<(PathBuf, String)>,
}

impl Skips {
    /// Threads finish in any order, so the examples have to be chosen by path to stay the same.
    pub(crate) const EXAMPLES: usize = 8;

    fn add(&mut self, path: &Path, reason: &str) {
        tracing::debug!(path = %path.display(), reason, "Skipped index location");
        self.count += 1;
        self.keep(path.to_owned(), reason.to_owned());
    }

    fn keep(&mut self, path: PathBuf, reason: String) {
        let at = self.examples.partition_point(|(known, _)| *known < path);
        if at < Self::EXAMPLES {
            self.examples.insert(at, (path, reason));
            self.examples.truncate(Self::EXAMPLES);
        }
    }

    fn join(&mut self, other: Self) {
        self.count += other.count;
        for (path, reason) in other.examples {
            self.keep(path, reason);
        }
    }
}

#[derive(Default)]
struct Part {
    entries: Vec<Arc<Entry>>,
    skips: Skips,
}

/// A folder to list, and its own entry. The entry only counts once the folder can be listed.
struct Folder {
    path: PathBuf,
    entry: Option<Arc<Entry>>,
}

#[derive(Default)]
struct Queue {
    folders: Vec<Folder>,
    busy: usize,
}

struct Walk<'a, C> {
    queue: Mutex<Queue>,
    more: Condvar,
    found: AtomicU64,
    exclusions: &'a Exclusions,
    cancelled: &'a C,
    previous: &'a [Arc<Entry>],
}

/// Ends the turn of a thread also when it panics, so that the others do not wait for it.
struct Turn<'a>(&'a Mutex<Queue>, &'a Condvar);

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        let mut queue = self.0.lock().unwrap_or_else(|error| error.into_inner());
        queue.busy -= 1;
        if queue.busy == 0 && queue.folders.is_empty() {
            self.1.notify_all();
        }
    }
}

impl<C: Fn() -> bool + Sync> Walk<'_, C> {
    fn next(&self) -> Option<(Folder, Turn<'_>)> {
        let mut queue = self.queue.lock().unwrap();
        loop {
            if (self.cancelled)() {
                return None;
            }
            if let Some(folder) = queue.folders.pop() {
                queue.busy += 1;
                return Some((folder, Turn(&self.queue, &self.more)));
            }
            if queue.busy == 0 {
                return None;
            }
            queue = self.more.wait_timeout(queue, REPORT).unwrap().0;
        }
    }

    fn work(&self) -> Part {
        let mut part = Part::default();
        while let Some((folder, _turn)) = self.next() {
            let below = self.list(folder, &mut part);
            if !below.is_empty() {
                let several = below.len() > 1;
                self.queue.lock().unwrap().folders.extend(below);
                if several { self.more.notify_all() } else { self.more.notify_one() }
            }
        }
        // Sorted parts are quick to merge.
        part.entries.sort_unstable_by(crate::compare_entries);
        part
    }

    fn list(&self, folder: Folder, part: &mut Part) -> Vec<Folder> {
        let children = match fs::read_dir(&folder.path) {
            Ok(children) => children,
            Err(error) => {
                part.skips.add(&folder.path, &error.to_string());
                return Vec::new();
            }
        };
        let before = part.entries.len();
        part.entries.extend(folder.entry);
        let parent = Arc::<Path>::from(folder.path);
        let key = folder::normalized_parent_key(&parent);
        let mut below = Vec::new();
        let on_the_way = self.exclusions.rules().leads_to_kept(&parent);
        for child in children {
            if (self.cancelled)() {
                return Vec::new();
            }
            if let Err((path, reason)) = self.child(child, &parent, &key, on_the_way, part, &mut below) {
                part.skips.add(&path, &reason);
            }
        }
        self.found.fetch_add((part.entries.len() - before) as u64, Ordering::Relaxed);
        below
    }

    fn child(
        &self,
        child: io::Result<fs::DirEntry>,
        parent: &Arc<Path>,
        key: &Arc<str>,
        on_the_way: bool,
        part: &mut Part,
        below: &mut Vec<Folder>,
    ) -> Result<(), (PathBuf, String)> {
        let child = child.map_err(|error| (parent.to_path_buf(), error.to_string()))?;
        let kind = child.file_type().map_err(|error| (child.path(), error.to_string()))?;
        // Windows already returned these with the listing, so this reads nothing from the disk.
        let metadata = child.metadata();
        let directory = kind.is_dir();
        let excluded = if on_the_way {
            self.exclusions.matches(&child.path(), directory)
        } else {
            self.exclusions.matches_child(&child.file_name(), directory, || child.path())
        };
        if excluded {
            return Err((child.path(), "excluded".into()));
        }
        // Windows reports junctions as symlinks. Other folders can lead out of the scope as well.
        // Only a folder whose listing says so is opened to look closer.
        let leads_away = || {
            metadata.as_ref().map_or(true, folder::is_reparse_point)
                && fs::symlink_metadata(child.path()).map_or(true, |metadata| folder::is_reparse_point(&metadata))
        };
        if kind.is_symlink() || (directory && leads_away()) {
            return Err((child.path(), "reparse point or unreadable directory".into()));
        }
        let details = metadata.as_ref().map_or_else(|_| Metadata::default(), Metadata::from);
        let entry = folder::entry_with_parent_key(parent, Some(key), child.file_name(), directory, details);
        let entry = reuse_entry(self.previous, entry, details);
        if directory {
            below.push(Folder { path: child.path(), entry: Some(entry) });
        } else {
            part.entries.push(entry);
        }
        Ok(())
    }
}

// Compare exact names and types in addition to the normalized sort key.
fn reuse_entry(previous: &[Arc<Entry>], fresh: Arc<Entry>, metadata: Metadata) -> Arc<Entry> {
    if let Ok(index) = previous.binary_search_by(|entry| crate::compare_entries(entry, &fresh)) {
        let known = &previous[index];
        if **known == *fresh && known.metadata() == metadata {
            return known.clone();
        }
    }
    fresh
}

/// The entry of `folder` and of everything below it, or nothing when it cannot be listed.
pub(crate) fn walk_folder<C: Fn() -> bool + Sync>(
    entry: Arc<Entry>,
    exclusions: &Exclusions,
    pace: Pace,
    cancelled: &C,
) -> Vec<Arc<Entry>> {
    let folder = Folder { path: entry.parent.join(&entry.name), entry: Some(entry) };
    run(folder, exclusions, pace, &[], cancelled, |_| {}).0
}

/// Everything below `root` in index order.
pub(crate) fn walk<C: Fn() -> bool + Sync>(
    root: &Path,
    exclusions: &Exclusions,
    pace: Pace,
    previous: &[Arc<Entry>],
    cancelled: &C,
    progress: impl FnMut(u64),
) -> (Vec<Arc<Entry>>, Skips) {
    run(Folder { path: root.to_owned(), entry: None }, exclusions, pace, previous, cancelled, progress)
}

fn run<C: Fn() -> bool + Sync>(
    first: Folder,
    exclusions: &Exclusions,
    pace: Pace,
    previous: &[Arc<Entry>],
    cancelled: &C,
    mut progress: impl FnMut(u64),
) -> (Vec<Arc<Entry>>, Skips) {
    let walk = Walk {
        queue: Mutex::new(Queue { folders: vec![first], busy: 0 }),
        more: Condvar::new(),
        found: AtomicU64::new(0),
        exclusions,
        previous,
        cancelled,
    };
    let work = || {
        let _priority = Background::enter(pace == Pace::Low);
        walk.work()
    };
    let mut parts = thread::scope(|scope| {
        let (done, finished) = mpsc::channel::<()>();
        let threads: Vec<_> = (0..pace.threads())
            .map_while(|_| {
                let done = done.clone();
                thread::Builder::new()
                    .name("velocity-folder-scan".into())
                    .spawn_scoped(scope, || {
                        let _done = done;
                        work()
                    })
                    .ok()
            })
            .collect();
        drop(done);
        if threads.is_empty() {
            return vec![work()];
        }
        while finished.recv_timeout(REPORT) == Err(RecvTimeoutError::Timeout) {
            progress(walk.found.load(Ordering::Relaxed));
        }
        threads.into_iter().map(|part| part.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))).collect()
    });
    let mut skips = Skips::default();
    parts.iter_mut().for_each(|part| skips.join(std::mem::take(&mut part.skips)));
    (merge(parts.into_iter().map(|part| part.entries).collect(), pace), skips)
}

/// Joins sorted lists. Each thread merges its own range of names.
fn merge(mut lists: Vec<Vec<Arc<Entry>>>, pace: Pace) -> Vec<Arc<Entry>> {
    const WORTH_IT: usize = 20_000;
    let total: usize = lists.iter().map(Vec::len).sum();
    let threads = if total < WORTH_IT { 1 } else { pace.threads() };
    let longest = lists.iter().max_by_key(|list| list.len()).cloned().unwrap_or_default();
    // Taken from the end, so that each list only has to be cut.
    let mut ranges: Vec<_> = (1..threads)
        .rev()
        .map(|thread| {
            let first = &longest[longest.len() * thread / threads];
            lists.iter_mut().map(|list| list.split_off(list.partition_point(|entry| crate::compare_entries(entry, first).is_lt()))).collect()
        })
        .collect();
    ranges.push(lists);
    let join = |lists: Vec<Vec<Arc<Entry>>>| {
        let mut range = lists.concat();
        // This sort finds the parts that are in order and only merges them.
        range.sort_by(crate::compare_entries);
        range
    };
    let ranges: Vec<_> = thread::scope(|scope| {
        let first = ranges.pop().unwrap_or_default();
        let threads: Vec<_> = ranges.into_iter().rev().map(|range| scope.spawn(|| {
            let _priority = Background::enter(pace == Pace::Low);
            join(range)
        })).collect();
        std::iter::once(join(first))
            .chain(threads.into_iter().map(|range| range.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))))
            .collect()
    });
    let mut entries = Vec::with_capacity(total);
    ranges.into_iter().for_each(|mut range| entries.append(&mut range));
    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verification_reuses_only_exact_unchanged_entries() {
        let parent: Arc<Path> = Arc::from(Path::new("fixture"));
        let make = |name: &str, dir, metadata| folder::make_entry(&parent, name.into(), dir, metadata);
        let original = make("Report.txt", false, Metadata::default());
        let previous = std::slice::from_ref(&original);
        let same = reuse_entry(previous, make("Report.txt", false, Metadata::default()), Metadata::default());
        assert!(Arc::ptr_eq(&same, &original));
        let changed = Metadata { size: 20, modified: 10 };
        let edited = reuse_entry(previous, make("Report.txt", false, changed), changed);
        assert_eq!(edited.metadata(), changed);
        assert_eq!(original.metadata(), Metadata::default());
        for fresh in [make("report.txt", false, Metadata::default()), make("Report.txt", true, Metadata::default())] {
            assert!(Arc::ptr_eq(&fresh, &reuse_entry(previous, fresh.clone(), Metadata::default())));
        }
    }

    #[test]
    fn merged_lists_are_in_the_order_of_one_sort() {
        let folders: Vec<_> = (0..40).map(|at| Arc::<Path>::from(Path::new("C:/").join("deep/".repeat(at % 7)).join(at.to_string()))).collect();
        let mut seed = 7_u64;
        let mut random = |below: usize| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) as usize % below
        };
        for (count, parts) in [(0, 3), (5, 8), (30_000, 1), (45_000, 8)] {
            let mut lists = vec![Vec::new(); parts];
            for at in 0..count {
                // Many files share a name, and one part is much longer than the others.
                let name = if at % 3 == 0 { "index.js".into() } else { format!("{at}.txt") };
                let list = random(parts + 3).min(parts - 1);
                lists[list].push(folder::make_entry(&folders[random(folders.len())], name.into(), false, Metadata::default()));
            }
            let mut expected = lists.concat();
            expected.sort_by(crate::compare_entries);
            lists.iter_mut().for_each(|list| list.sort_by(crate::compare_entries));
            assert!(merge(lists, Pace::Fast) == expected);
        }
    }
}
