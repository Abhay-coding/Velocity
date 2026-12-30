#[cfg(windows)]
use std::io;
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use tokio::sync::{oneshot, Notify};
use tracing::{debug, warn};

use crate::{changes, folder::Exclusions, scope, FolderProvider, IndexProvider as _};

#[derive(Default)]
pub(crate) enum Pending {
    #[default]
    Clean,
    Paths(HashSet<PathBuf>),
    Scan,
    #[cfg(windows)]
    Journal,
}

#[cfg(windows)]
pub(crate) enum Notice {
    Registered,
    Paths(HashSet<PathBuf>),
    Scan(&'static str),
}

struct Signals {
    provider: Arc<FolderProvider>,
    changed: Notify,
    dirty: Vec<Mutex<Pending>>,
    written: Notify,
    contents: Vec<Mutex<Written>>,
    /// Whole drives that were added without being asked for, with their rules.
    drives: Vec<Option<(PathBuf, Arc<Exclusions>)>>,
    stop: AtomicBool,
}

/// Files that were written to since the last update.
#[derive(Default)]
struct Written {
    paths: HashSet<PathBuf>,
    /// Windows dropped some notices, or there were too many to keep.
    missed: bool,
}

const MAX_WRITTEN: usize = 4096;
/// Collect writes for this long. A download reports hundreds each second.
const WRITE_DELAY: Duration = Duration::from_millis(400);
/// A busy drive can drop notices all day, so limit how often that causes a full walk.
const MISSED_DELAY: Duration = Duration::from_secs(300);
/// Saved lists only have to be good enough for the first moments of the next start.
#[cfg(windows)]
const SAVE_LISTS: Duration = Duration::from_secs(20 * 60);

/// Something on a drive changes all day. After an update, its next one waits this many times
/// as long as the update took, so that following a drive never keeps the processor busy.
const REST: u32 = 20;
const LONGEST_REST: Duration = Duration::from_secs(300);

impl Signals {
    /// Drops what happens in folders that a drive leaves out. Programs write there all the time.
    fn concerning(&self, index: usize, mut paths: HashSet<PathBuf>) -> HashSet<PathBuf> {
        if let Some((root, exclusions)) = &self.drives[index] {
            paths.retain(|path| {
                path.file_name().is_some_and(|name| name.eq_ignore_ascii_case(scope::BUILD_MARK))
                    || !exclusions.matches(&root.join(path), false)
            });
        }
        paths
    }

    fn flag(&self, index: usize, root: &Path, reason: &str) {
        debug!(root = %root.display(), reason, "Folder needs reconciliation");
        *self.dirty[index].lock().unwrap() = Pending::Scan;
        self.changed.notify_one();
    }

    #[cfg(windows)]
    fn wrote(&self, index: usize, paths: Option<HashSet<PathBuf>>) {
        let paths = paths.map(|paths| self.concerning(index, paths));
        if paths.as_ref().is_some_and(HashSet::is_empty) {
            return;
        }
        let mut written = self.contents[index].lock().unwrap();
        match paths {
            Some(paths) if written.paths.len() + paths.len() <= MAX_WRITTEN => written.paths.extend(paths),
            _ => written.missed = true,
        }
        self.written.notify_one();
    }

    #[cfg(windows)]
    fn paths(&self, index: usize, paths: HashSet<PathBuf>) {
        let paths = self.concerning(index, paths);
        if paths.is_empty() {
            return;
        }
        let most = if self.drives[index].is_some() { changes::MOST } else { 32 };
        let mut pending = self.dirty[index].lock().unwrap();
        match &mut *pending {
            Pending::Clean => *pending = Pending::Paths(paths),
            Pending::Paths(previous) => previous.extend(paths),
            Pending::Scan | Pending::Journal => return,
        }
        if matches!(&*pending, Pending::Paths(paths) if paths.len() > most) {
            *pending = Pending::Scan;
        }
        self.changed.notify_one();
    }
}

struct StopOnDrop(Arc<Signals>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.stop.store(true, Ordering::Release);
        self.0.provider.state.write().unwrap().status.background_delayed = false;
    }
}

pub(crate) async fn monitor(provider: Arc<FolderProvider>) {
    monitor_with(
        provider,
        #[cfg(windows)]
        Arc::new(crate::windows::watch),
    )
    .await;
}

#[cfg(windows)]
type Watch = dyn Fn(&Path, &AtomicBool, &mut dyn FnMut(Notice)) -> io::Result<()> + Send + Sync;

async fn monitor_with(provider: Arc<FolderProvider>, #[cfg(windows)] watcher: Arc<Watch>) {
    let roots = provider.roots();
    if roots.is_empty() {
        return;
    }
    let signals = Arc::new(Signals {
        provider: provider.clone(),
        changed: Notify::new(),
        dirty: roots.iter().map(|_| Mutex::default()).collect(),
        written: Notify::new(),
        contents: roots.iter().map(|_| Mutex::default()).collect(),
        drives: roots.iter().map(|root| provider.is_automatic(root).then(|| (root.clone(), provider.exclusions()))).collect(),
        stop: AtomicBool::new(false),
    });
    let _stop = StopOnDrop(signals.clone());
    let mut started = Vec::new();
    let mut polling = Vec::new();
    for (index, root) in roots.into_iter().enumerate() {
        #[cfg(windows)]
        {
            let (root, signals) = (root.clone(), signals.clone());
            let _ = std::thread::Builder::new().name("velocity-content-watch".into())
                .spawn(move || watch_contents(&root, index, &signals));
        }
        let (ready, signal) = oneshot::channel();
        let signals = signals.clone();
        #[cfg(windows)]
        let watcher = if signals.drives[index].is_some() {
            Arc::new(crate::windows::watch_drive) as Arc<Watch>
        } else {
            watcher.clone()
        };
        match std::thread::Builder::new()
            .name("velocity-folder-watch".into())
            .spawn(move || {
                watch(
                    root,
                    index,
                    signals,
                    ready,
                    #[cfg(windows)]
                    watcher.as_ref(),
                )
            }) {
            Ok(_) => started.push(signal),
            Err(error) => {
                warn!(%error, "Could not start a folder watcher. Polling this root");
                polling.push(index);
            }
        }
    }
    // Start the watches before scanning. Changes that arrive during the walk
    // remain dirty and trigger another reconciliation after publication.
    let _ = tokio::time::timeout(Duration::from_millis(250), async {
        for signal in started {
            let _ = signal.await;
        }
    }).await;
    let epoch = provider.pause_epoch.load(Ordering::Acquire);
    if let Err(error) = provider.initialize().await {
        warn!(%error, "Could not initialize the folder index");
    }
    // Pausing one folder ends the scan of all. The others still need theirs.
    if provider.pause_epoch.load(Ordering::Acquire) != epoch {
        for (index, root) in provider.roots().iter().enumerate().take(signals.dirty.len()) {
            if !provider.root_paused(root) {
                signals.flag(index, root, "first scan interrupted");
            }
        }
    }
    let mut journal_tick = tokio::time::interval(Duration::from_millis(250));
    journal_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut fallback_tick = tokio::time::interval(Duration::from_secs(2));
    fallback_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    #[cfg(windows)]
    let mut lists_due = tokio::time::Instant::now() + SAVE_LISTS;
    let mut writes_due = None;
    let mut walk_due = None;
    let mut last_walk = None::<tokio::time::Instant>;
    let mut rested = tokio::time::Instant::now();
    let mut waiting = false;
    loop {
        if provider.stop.load(Ordering::Acquire) {
            break;
        }
        let now = tokio::time::Instant::now();
        #[cfg(windows)]
        if now >= lists_due {
            provider.save_lists().await;
            lists_due = now + SAVE_LISTS;
        }
        tokio::select! {
            _ = provider.stopped.notified() => break,
            _ = signals.changed.notified() => {
                let delay = if provider.low_impact() { 500 } else { 80 };
                if provider.low_impact() && !provider.paused.load(Ordering::Acquire) {
                    provider.state.write().unwrap().status.background_delayed = true;
                }
                tokio::select! {
                    _ = provider.stopped.notified() => break,
                    _ = tokio::time::sleep(Duration::from_millis(delay)) => {}
                }
            },
            _ = signals.written.notified(), if writes_due.is_none() => {
                writes_due = Some(now + WRITE_DELAY);
                continue;
            },
            _ = tokio::time::sleep_until(writes_due.unwrap_or(now)), if writes_due.is_some() => {
                writes_due = None;
                let mut paths = Vec::new();
                for (written, root) in signals.contents.iter().zip(provider.roots()) {
                    let mut written = written.lock().unwrap();
                    paths.extend(std::mem::take(&mut written.paths).into_iter().map(|path| root.join(path)));
                    if written.missed && walk_due.is_none() {
                        walk_due = Some(last_walk.map_or(now, |last| last + MISSED_DELAY).max(now));
                    }
                }
                provider.refresh_metadata(paths).await;
                continue;
            },
            _ = tokio::time::sleep_until(walk_due.unwrap_or(now)), if walk_due.is_some() => {
                walk_due = None;
                last_walk = Some(now);
                for (index, (written, root)) in signals.contents.iter().zip(provider.roots()).enumerate() {
                    if std::mem::take(&mut written.lock().unwrap().missed) {
                        signals.flag(index, &root, "missed some file writes");
                    }
                }
                continue;
            },
            _ = tokio::time::sleep_until(rested), if waiting => {},
            _ = journal_tick.tick(), if cfg!(windows) && provider.ntfs_batch_bytes.is_some() => {},
            _ = fallback_tick.tick(), if !polling.is_empty() => {
                for &index in &polling {
                    *signals.dirty[index].lock().unwrap() = Pending::Scan;
                }
            },
        }
        let status = provider.status();
        let resting = tokio::time::Instant::now() < rested;
        waiting = false;
        let mut dirty: Vec<_> = signals
            .dirty
            .iter()
            .zip(&status.roots)
            .zip(&signals.drives)
            .map(|((dirty, root), drive)| {
                if resting && drive.is_some() {
                    waiting |= !matches!(*dirty.lock().unwrap(), Pending::Clean);
                    return Pending::Clean;
                }
                let pending = std::mem::take(&mut *dirty.lock().unwrap());
                if root.paused { Pending::Clean } else { pending }
            })
            .collect();
        #[cfg(windows)]
        if provider.ntfs_batch_bytes.is_some() {
            for (pending, root) in dirty.iter_mut().zip(&status.roots) {
                if !root.paused && root.ntfs.is_some() && matches!(pending, Pending::Clean) {
                    *pending = Pending::Journal;
                }
            }
        }
        if dirty.iter().any(|dirty| !matches!(dirty, Pending::Clean)) {
            let epoch = provider.pause_epoch.load(Ordering::Acquire);
            let affected = dirty.iter().enumerate().filter_map(|(index, pending)| {
                (!matches!(pending, Pending::Clean)).then_some(index)
            }).collect::<Vec<_>>();
            let drive = affected.iter().any(|&index| signals.drives[index].is_some());
            let started = tokio::time::Instant::now();
            if let Err(error) = provider.rebuild_roots(Some(dirty), false, true).await {
                warn!(%error, "Could not reconcile changed folders");
            }
            if drive {
                rested = tokio::time::Instant::now() + (started.elapsed() * REST).min(LONGEST_REST);
            }
            if provider.pause_epoch.load(Ordering::Acquire) != epoch {
                for index in affected {
                    let root = &status.roots[index].root;
                    if !provider.root_paused(root) {
                        signals.flag(index, root, "index operation interrupted");
                    }
                }
            }
        }
        if status.background_delayed {
            provider.state.write().unwrap().status.background_delayed = false;
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::{RootState, SearchQuery};
    use std::{
        collections::BTreeSet,
        fs,
        time::{SystemTime, UNIX_EPOCH},
    };

    #[tokio::test]
    async fn overflow_during_creates_moves_and_deletes_converges_to_manifest() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("velocity-overflow-{}-{stamp}", std::process::id()));
        let old = root.join("original-directory");
        fs::create_dir_all(&old).unwrap();
        let keep = "long-descendant-filename.txt";
        fs::write(old.join(keep), "original").unwrap();
        let obsolete = root.join("obsolete-file-before-burst.txt");
        fs::write(&obsolete, "delete me").unwrap();

        let provider = Arc::new(FolderProvider::new(vec![root.clone()], &[]).unwrap());
        let overflow = Arc::new(AtomicBool::new(false));
        let observed = overflow.clone();
        let monitor = tokio::spawn(monitor_with(
            provider.clone(),
            Arc::new(move |root, stop, signal| {
                crate::windows::watch_with_buffer(root, stop, &mut [0; 4], &mut |notice| {
                    if matches!(notice, Notice::Scan("notification buffer overflow")) {
                        observed.store(true, Ordering::Release);
                    }
                    signal(notice);
                })
            }),
        ));
        let compare = async {
            while provider.status().roots[0].state != RootState::Ready {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let new = root.join("renamed-directory-after-burst");
            let incoming = root.join("new-file-after-overflow.txt");
            for index in 0..32 {
                fs::write(
                    root.join(format!("file-created-during-overflow-{index:02}.txt")),
                    "burst",
                )
                .unwrap();
            }
            fs::rename(&old, &new).unwrap();
            fs::remove_file(&obsolete).unwrap();
            fs::rename(root.join("file-created-during-overflow-00.txt"), &incoming).unwrap();
            fs::remove_file(root.join("file-created-during-overflow-01.txt")).unwrap();
            let mut manifest = BTreeSet::from([
                (new.clone(), true),
                (new.join(keep), false),
                (incoming, false),
            ]);
            manifest.extend((2..32).map(|index| {
                (
                    root.join(format!("file-created-during-overflow-{index:02}.txt")),
                    false,
                )
            }));
            loop {
                let page = provider
                    .search(SearchQuery {
                        scope: None,
                        text: String::new(),
                        roots: Vec::new(),
                        rank: Default::default(),
                        only: None,
                        close: 0,
                        inside: false,
                        kind: Default::default(),
                        offset: 0,
                        max_results: 100,
                    })
                    .await
                    .unwrap();
                let actual = page
                    .results
                    .into_iter()
                    .map(|row| (row.path, row.is_directory))
                    .collect();
                if overflow.load(Ordering::Acquire) && manifest == actual {
                    assert_eq!(page.total_count, Some(manifest.len()));
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        let result = tokio::time::timeout(Duration::from_secs(10), compare).await;
        provider.shutdown().await.unwrap();
        monitor.await.unwrap();
        fs::remove_dir_all(root).unwrap();
        result.expect("the real notification overflow must trigger a matching snapshot");
    }
}

fn watch(
    root: PathBuf,
    index: usize,
    signals: Arc<Signals>,
    ready: oneshot::Sender<()>,
    #[cfg(windows)] watcher: &Watch,
) {
    let mut ready = Some(ready);
    let mut reopen = false;
    while !signals.stop.load(Ordering::Acquire) {
        if signals.provider.root_paused(&root) {
            if let Some(ready) = ready.take() { let _ = ready.send(()); }
            std::thread::sleep(Duration::from_millis(250));
            reopen = true;
            continue;
        }
        #[cfg(windows)]
        let result = {
            let mut registered = false;
            watcher(&root, &signals.stop, &mut |notice| {
                let registered_late = ready.take().is_some_and(|ready| ready.send(()).is_err());
                if !registered && (reopen || registered_late) {
                    if !signals.provider.root_paused(&root) {
                        signals.flag(index, &root, "watch registered after the initial scan started");
                    }
                }
                registered = true;
                if signals.provider.root_paused(&root) { return; }
                match notice {
                    Notice::Registered => {}
                    Notice::Paths(paths) => signals.paths(index, paths),
                    Notice::Scan(reason) => signals.flag(index, &root, reason),
                }
            })
        };
        #[cfg(not(windows))]
        let result = Err::<(), _>(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "native folder notifications require Windows",
        ));
        if signals.stop.load(Ordering::Acquire) {
            break;
        }
        if let Err(error) = result {
            if let Some(ready) = ready.take() {
                let _ = ready.send(());
            }
            if !reopen {
                debug!(root = %root.display(), %error, "Folder watch unavailable. Polling for reconciliation");
            }
            signals.flag(index, &root, "watch unavailable");
        }
        reopen = true;
        // Do not spin when a share is offline or notifications are unsupported.
        std::thread::sleep(Duration::from_secs(2));
    }
}

#[cfg(windows)]
fn watch_contents(root: &Path, index: usize, signals: &Signals) {
    let mut reopened = false;
    while !signals.stop.load(Ordering::Acquire) {
        // The other watch reports a missing folder and scans it when it is back.
        let _ = crate::windows::watch_contents(root, &signals.stop, &mut |notice| match notice {
            Notice::Registered => {
                if std::mem::take(&mut reopened) {
                    signals.wrote(index, None);
                }
            }
            Notice::Paths(paths) => signals.wrote(index, Some(paths)),
            Notice::Scan(_) => signals.wrote(index, None),
        });
        reopened = true;
        for _ in 0..10 {
            if signals.stop.load(Ordering::Acquire) {
                return;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}
