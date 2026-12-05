mod folder;
mod monitor;
mod modified;
#[cfg(windows)]
pub mod ntfs;
mod query;
mod suggestions;
#[cfg(windows)]
mod windows;

use std::{
    collections::HashSet,
    ffi::OsString,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, RwLock,
    },
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use tracing::{debug, info};
use velocity_core::{
    index_provider::{
        async_trait, EventQuery, IndexProvider, IndexStats, IndexingProgress, ProviderCapabilities,
        SearchQuery, SearchResult, SearchResults,
    },
    VelocityError, VelocityResult,
};

use folder::Exclusions;
use monitor::Pending;
use query::Term;

#[derive(Debug, PartialEq, Eq)]
struct Entry {
    parent: Arc<Path>,
    name: OsString,
    name_key: String,
    path_key: String,
    is_directory: bool,
}

impl Entry {
    fn result(&self) -> SearchResult {
        let path = self.parent.join(&self.name);
        let extension = (!self.is_directory)
            .then(|| Path::new(&self.name).extension())
            .flatten()
            .map(|ext| ext.to_string_lossy().to_lowercase());
        SearchResult {
            name: self.name.to_string_lossy().into_owned(),
            previous_name: None,
            event: None,
            suggested_name: Vec::new(),
            path,
            size: None,
            modified: None,
            extension,
            is_directory: self.is_directory,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RootState {
    Scanning,
    Ready,
    AccessDenied,
    Unavailable,
    Skipped,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RootCoverage {
    pub root: PathBuf,
    pub state: RootState,
    pub entries: u64,
    pub paused: bool,
    pub last_successful_update: Option<u64>,
    pub skipped: u64,
    pub examples: Vec<(PathBuf, String)>,
    pub detail: Option<String>,
    pub volume: Option<Volume>,
    #[cfg(windows)]
    pub ntfs: Option<Arc<ntfs::ScopedSnapshot>>,
    #[cfg(windows)]
    pub ntfs_restored: bool,
    canonical: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Volume {
    pub mount: PathBuf,
    pub filesystem: String,
    pub identity: Option<String>,
    pub serial: u32,
}

impl RootCoverage {
    fn new(root: PathBuf, state: RootState) -> Self {
        Self {
            root,
            state,
            entries: 0,
            paused: false,
            last_successful_update: None,
            skipped: 0,
            examples: Vec::new(),
            detail: None,
            volume: None,
            #[cfg(windows)]
            ntfs: None,
            #[cfg(windows)]
            ntfs_restored: false,
            canonical: None,
        }
    }

    fn skip(&mut self, path: &Path, reason: &str) {
        self.skipped += 1;
        if self.examples.len() < 8 {
            self.examples.push((path.to_path_buf(), reason.into()));
        }
        debug!(path = %path.display(), reason, "Skipped index location");
    }

    fn same_coverage(&self, other: &Self) -> bool {
        if self.last_successful_update != other.last_successful_update {
            return Self { last_successful_update: other.last_successful_update, ..self.clone() }.same_coverage(other);
        }
        #[cfg(windows)]
        if let (Some(current), Some(previous)) = (&self.ntfs, &other.ntfs) {
            if !current.same_projection(previous) || current.previous_names != previous.previous_names
                || current.activity != previous.activity
            {
                return false;
            }
            // The checkpoint can advance even when the searchable projection
            // is unchanged. Avoid refreshing the UI for that alone.
            return Self {
                ntfs: other.ntfs.clone(),
                ..self.clone()
            } == *other;
        }
        self == other
    }
}

#[derive(Clone, Debug, Default)]
pub struct NativeStatus {
    pub revision: u64,
    pub scanning: bool,
    pub paused: bool,
    pub searchable: bool,
    pub indexed_entries: usize,
    pub roots: Vec<RootCoverage>,
}

#[derive(Default)]
struct State {
    status: NativeStatus,
    entries: Arc<Vec<Arc<Entry>>>,
    by_root: Vec<Arc<Vec<Arc<Entry>>>>,
    published_roots: Vec<RootCoverage>,
    last_updated: Option<u64>,
}

pub struct FolderProvider {
    exclusions: Arc<Exclusions>,
    state: Arc<RwLock<State>>,
    stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    pause_epoch: Arc<AtomicU64>,
    rebuild: Arc<tokio::sync::Mutex<()>>,
    stopped: tokio::sync::Notify,
    ntfs_batch_bytes: Option<usize>,
    #[cfg(windows)]
    snapshot_cache: Option<Arc<ntfs::disk::Cache>>,
}

impl FolderProvider {
    pub fn allows_quick_path(&self, path: &Path, is_directory: bool) -> bool {
        let state = self.state.read().unwrap();
        state.status.roots.iter().any(|root| {
            root.state == RootState::Ready && path.starts_with(&root.root)
                && !path.ancestors().take_while(|ancestor| ancestor.starts_with(&root.root))
                    .any(|ancestor| self.exclusions.matches(ancestor, ancestor != path || is_directory))
        })
    }
    fn normalize_roots(mut roots: Vec<PathBuf>) -> VelocityResult<Vec<PathBuf>> {
        if roots.iter().any(|path| !path.is_absolute()) {
            return Err(VelocityError::Config(
                "Search roots must be absolute paths".into(),
            ));
        }
        roots.sort_unstable_by(|a, b| {
            let remote = |path: &Path| matches!(path.components().next(),
                Some(std::path::Component::Prefix(prefix))
                    if matches!(prefix.kind(), std::path::Prefix::UNC(..) | std::path::Prefix::VerbatimUNC(..)));
            remote(a).cmp(&remote(b)).then_with(|| a.components()
                .count()
                .cmp(&b.components().count())
                .then_with(|| a.cmp(b)))
        });
        roots.dedup();
        Ok(roots)
    }

    pub fn new(roots: Vec<PathBuf>, exclusions: &[String]) -> VelocityResult<Self> {
        let roots = Self::normalize_roots(roots)?;
        let exclusions =
            Exclusions::new(exclusions).map_err(|err| VelocityError::Config(err.to_string()))?;
        let coverage: Vec<_> = roots
            .iter()
            .map(|root| RootCoverage::new(root.clone(), RootState::Scanning))
            .collect();
        let state = State {
            status: NativeStatus {
                roots: coverage.clone(),
                ..NativeStatus::default()
            },
            published_roots: coverage,
            by_root: vec![Arc::default(); roots.len()],
            ..State::default()
        };
        Ok(Self {
            exclusions: Arc::new(exclusions),
            state: Arc::new(RwLock::new(state)),
            stop: Arc::default(),
            paused: Arc::default(),
            pause_epoch: Arc::default(),
            rebuild: Arc::default(),
            stopped: tokio::sync::Notify::new(),
            ntfs_batch_bytes: None,
            #[cfg(windows)]
            snapshot_cache: None,
        })
    }

    /// Request NTFS snapshots for configured volume roots. Folder indexing
    /// remains available when the current Windows token cannot open a volume.
    #[cfg(windows)]
    pub fn with_ntfs_snapshots(mut self, batch_bytes: usize) -> Self {
        self.ntfs_batch_bytes = Some(batch_bytes);
        self
    }

    /// Save and restore NTFS snapshots in a private per-user directory.
    #[cfg(windows)]
    pub fn with_snapshot_cache(mut self, directory: PathBuf) -> Self {
        if directory.is_absolute() && directory.parent().is_some() {
            Arc::make_mut(&mut self.exclusions).exclude_cache(&directory);
            self.snapshot_cache = Some(Arc::new(ntfs::disk::Cache::new(directory)));
        }
        self
    }

    pub fn status(&self) -> NativeStatus {
        self.state.read().unwrap().status.clone()
    }

    /// Replace the configured scope between monitor runs, retaining readable snapshots.
    pub async fn replace_roots(&self, roots: Vec<PathBuf>) -> VelocityResult<()> {
        let roots = Self::normalize_roots(roots)?;
        self.pause_epoch.fetch_add(1, Ordering::AcqRel);
        let _rebuild = self.rebuild.lock().await;
        let (coverage, entries) = {
            let state = self.state.read().unwrap();
            roots.into_iter().map(|root| {
                if let Some(index) = state.published_roots.iter().position(|known| known.root == root) {
                    (state.published_roots[index].clone(), state.by_root[index].clone())
                } else {
                    (RootCoverage::new(root, RootState::Scanning), Arc::default())
                }
            }).unzip()
        };
        publish(&self.state, coverage, entries, true, true, || false, Instant::now());
        Ok(())
    }

    fn roots(&self) -> Vec<PathBuf> {
        self.state.read().unwrap().published_roots.iter().map(|root| root.root.clone()).collect()
    }

    fn root_paused(&self, path: &Path) -> bool {
        self.state.read().unwrap().published_roots.iter().any(|root| root.root == path && root.paused)
    }

    /// Hold this root's last published state without stopping searches or other roots.
    pub fn set_root_paused(&self, path: &Path, paused: bool) -> VelocityResult<()> {
        let mut state = self.state.write().unwrap();
        let Some(index) = state.published_roots.iter().position(|root| root.root == path) else {
            return Err(VelocityError::Config("This search folder is no longer configured".into()));
        };
        if state.published_roots[index].paused != paused {
            self.pause_epoch.fetch_add(1, Ordering::AcqRel);
            state.published_roots[index].paused = paused;
            state.status.roots[index].paused = paused;
            #[cfg(windows)]
            if let Some(snapshot) = state.published_roots[index].ntfs.as_mut() {
                let current = Arc::make_mut(snapshot);
                current.previous_names = Default::default();
                current.activity.restart();
                state.status.roots[index].ntfs = state.published_roots[index].ntfs.clone();
                state.status.revision = state.status.revision.wrapping_add(1);
            }
        }
        Ok(())
    }

    pub async fn retry_root(&self, path: &Path) -> VelocityResult<()> {
        let pending = self.state.read().unwrap().published_roots.iter().map(|root| {
            if root.root == path && !root.paused { Pending::Scan } else { Pending::Clean }
        }).collect::<Vec<_>>();
        if pending.iter().any(|root| matches!(root, Pending::Scan)) {
            self.rebuild_roots(Some(pending), false).await?;
        }
        Ok(())
    }

    /// Recheck unavailable roots and their overlapping scope.
    pub async fn retry_unavailable(&self) -> VelocityResult<()> {
        let pending = self
            .state
            .read()
            .unwrap()
            .published_roots
            .iter()
            .map(|root| match root.state {
                _ if root.paused => Pending::Clean,
                RootState::AccessDenied | RootState::Unavailable => Pending::Scan,
                _ => Pending::Clean,
            })
            .collect::<Vec<_>>();
        if pending.iter().any(|root| matches!(root, Pending::Scan)) {
            self.rebuild_roots(Some(pending), false).await?;
        }
        Ok(())
    }

    pub fn start_monitor(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        tokio::spawn(monitor::monitor(self.clone()))
    }

    async fn rebuild_roots(
        &self,
        dirty: Option<Vec<Pending>>,
        #[cfg_attr(not(windows), allow(unused_variables))] startup: bool,
    ) -> VelocityResult<()> {
        let guard = self.rebuild.clone().lock_owned().await;
        if self.stop.load(Ordering::Acquire) || self.paused.load(Ordering::Acquire) {
            return Ok(());
        }
        let (roots, exclusions, state, stop, epoch) = (
            self.roots(),
            self.exclusions.clone(),
            self.state.clone(),
            self.stop.clone(),
            self.pause_epoch.clone(),
        );
        if dirty.as_ref().is_some_and(|dirty| dirty.len() != roots.len()) {
            return Ok(());
        }
        let starting_epoch = epoch.load(Ordering::Acquire);
        let ntfs_batch_bytes = self.ntfs_batch_bytes;
        #[cfg(windows)]
        let snapshot_cache = self.snapshot_cache.clone();
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            let cancelled =
                || stop.load(Ordering::Acquire) || epoch.load(Ordering::Acquire) != starting_epoch;
            let started = Instant::now();
            let (mut coverage, mut by_root) = {
                let state = state.read().unwrap();
                (state.published_roots.clone(), state.by_root.clone())
            };
            let mut visited = HashSet::new();
            let mut changed = false;
            #[cfg(windows)]
            let mut failed_journal_roots = Vec::<&Path>::new();
            #[cfg(windows)]
            let mut save = HashSet::new();
            #[cfg(windows)]
            let mut restored_indices = HashSet::new();
            #[cfg(windows)]
            if let (true, Some(cache), Some(batch_bytes)) = (startup, snapshot_cache.as_deref(), ntfs_batch_bytes) {
                let mut restored = HashSet::new();
                if coverage.iter().all(|root| root.state == RootState::Scanning) {
                    for (index, root) in roots.iter().enumerate() {
                        if cancelled() { break; }
                        if coverage[index].paused { continue; }
                        match ntfs::disk::restore(&cache.directory, root, &exclusions, batch_bytes, &restored, cancelled) {
                            Ok(Some((mut projected, needs_save))) => {
                                projected.last_successful_update = now_unix();
                                let found: Vec<_> = projected.ntfs.as_ref().unwrap().entries().collect();
                                by_root[index] = Arc::new(found);
                                restored.extend(projected.canonical.iter().cloned());
                                coverage[index] = projected;
                                restored_indices.insert(index);
                                if needs_save { save.insert(index); }
                            }
                            Ok(None) => {}
                            Err(error) => debug!(root = %root.display(), %error, "Could not restore NTFS snapshot"),
                        }
                    }
                }
                if !restored.is_empty() && !cancelled() {
                    // A valid volume is searchable before we enumerate any
                    // other volume whose snapshot could not be restored.
                    publish(&state, coverage.clone(), by_root.clone(), true, true, cancelled, started);
                }
            }
            for (index, root) in roots.iter().enumerate() {
                if cancelled() {
                    break;
                }
                if coverage[index].paused {
                    visited.extend(coverage[index].canonical.iter().cloned());
                    continue;
                }
                #[cfg(windows)]
                if restored_indices.contains(&index) {
                    visited.extend(coverage[index].canonical.iter().cloned());
                    continue;
                }
                if let Some(dirty) = &dirty {
                    // Rescan descendants of changed roots in case a formerly
                    // redundant root now provides independent coverage.
                    let affected = roots.iter().zip(dirty).any(|(other, dirty)| {
                        #[cfg(windows)]
                        if matches!(dirty, Pending::Journal) {
                            return root == other;
                        }
                        !matches!(dirty, Pending::Clean) && (root.starts_with(other) || other.starts_with(root))
                    });
                    #[cfg(windows)]
                    let affected = affected || failed_journal_roots.iter().any(|parent| root.starts_with(parent));
                    if !affected {
                        if let Some(path) = &coverage[index].canonical {
                            visited.insert(path.clone());
                        }
                        continue;
                    }
                    #[cfg(windows)]
                    if let (Some(batch_bytes), Some(snapshot)) = (ntfs_batch_bytes, &coverage[index].ntfs) {
                        match ntfs::tail(snapshot, &coverage[index], &exclusions, batch_bytes, cancelled) {
                            Ok(updated) => {
                                let observation_gap = matches!(&dirty[index], Pending::Scan);
                                if let Some((mut next, mut projected)) = updated {
                                    if observation_gap {
                                        next.previous_names = Default::default();
                                        next.activity.restart();
                                    }
                                    if !next.same_projection(snapshot) {
                                        save.insert(index);
                                        let found: Vec<_> = next.entries().collect();
                                        if *by_root[index] != found {
                                            by_root[index] = Arc::new(found);
                                            changed = true;
                                        }
                                    }
                                    projected.ntfs = Some(Arc::new(next));
                                    projected.last_successful_update = now_unix();
                                    coverage[index] = projected;
                                } else if observation_gap {
                                    let snapshot = Arc::make_mut(coverage[index].ntfs.as_mut().unwrap());
                                    snapshot.previous_names = Default::default();
                                    snapshot.activity.restart();
                                }
                                if let Some(path) = &coverage[index].canonical {
                                    visited.insert(path.clone());
                                }
                                continue;
                            }
                            Err(_) if cancelled() => break,
                            Err(error) => {
                                failed_journal_roots.push(root);
                                debug!(root = %root.display(), %error, "Rebuilding after NTFS journal read failed");
                            }
                        }
                    }
                    if let Pending::Paths(paths) = &dirty[index] {
                        #[cfg(windows)]
                        let folder_source = coverage[index].ntfs.is_none();
                        #[cfg(not(windows))]
                        let folder_source = true;
                        let independent = roots.len() == 1 || roots.iter().enumerate().all(|(other_index, other)| {
                            index == other_index || (!root.starts_with(other) && !other.starts_with(root)
                                && coverage[other_index].state != RootState::Skipped)
                        });
                        if folder_source && independent && coverage[index].state == RootState::Ready && folder::untouched_skips(&coverage[index], paths) {
                            if let Some(found) = folder::reconcile_files(root, &exclusions, &by_root[index], paths, cancelled) {
                                if let Some(path) = &coverage[index].canonical { visited.insert(path.clone()); }
                                coverage[index].entries = found.len() as u64;
                                coverage[index].last_successful_update = now_unix();
                                if *by_root[index] != found {
                                    debug!(root = %root.display(), paths = paths.len(), "Updated changed files in the folder snapshot");
                                    by_root[index] = Arc::new(found);
                                    changed = true;
                                }
                                continue;
                            }
                        }
                    }
                }
                {
                    let mut state = state.write().unwrap();
                    if cancelled() { break; }
                    state.status.scanning = true;
                    state.status.roots[index] = RootCoverage::new(root.clone(), RootState::Scanning);
                    state.status.roots[index].last_successful_update = coverage[index].last_successful_update;
                }
                let mut found = Vec::new();
                let previous_update = coverage[index].last_successful_update;
                coverage[index] = folder::scan(
                    root.clone(),
                    &exclusions,
                    &mut visited,
                    &mut found,
                    ntfs_batch_bytes,
                    cancelled,
                    |count| {
                        state.write().unwrap().status.roots[index].entries = count;
                    },
                );
                if cancelled() {
                    break;
                }
                coverage[index].last_successful_update = if coverage[index].state == RootState::Ready {
                    now_unix()
                } else {
                    previous_update
                };
                #[cfg(windows)]
                if coverage[index].ntfs.is_some() { save.insert(index); }
                #[cfg(windows)]
                let already_sorted = coverage[index].ntfs.is_some();
                #[cfg(not(windows))]
                let already_sorted = false;
                if !already_sorted { found.sort_unstable_by(compare_entries); }
                if *by_root[index] != found {
                    by_root[index] = Arc::new(found);
                    changed = true;
                }
                if startup && index + 1 < roots.len() && coverage[index].state == RootState::Ready {
                    let published = changed;
                    publish(&state, coverage.clone(), by_root.clone(), published, false, cancelled, started);
                    changed = false;
                }
            }
            #[cfg(windows)]
            let cache_writes = snapshot_cache.as_ref().map(|_| {
                save.into_iter().map(|index| coverage[index].clone()).collect::<Vec<_>>()
            });
            publish(&state, coverage, by_root, changed, dirty.is_none(), cancelled, started);
            #[cfg(windows)]
            if !cancelled() {
                if let (Some(cache), Some(roots)) = (snapshot_cache, cache_writes) {
                    if dirty.is_some() {
                        cache.schedule(roots, exclusions);
                    } else {
                        cache.save_now(roots, &exclusions);
                    }
                }
            }
        })
        .await
        .map_err(|err| VelocityError::IndexProvider(err.to_string()))
    }
}

fn now_unix() -> Option<u64> {
    SystemTime::now().duration_since(UNIX_EPOCH).ok().map(|time| time.as_secs())
}

fn publish(
    state: &RwLock<State>,
    coverage: Vec<RootCoverage>,
    by_root: Vec<Arc<Vec<Arc<Entry>>>>,
    changed: bool,
    force_revision: bool,
    cancelled: impl Fn() -> bool,
    started: Instant,
) {
    let merged = (changed && !cancelled()).then(|| {
        if let [entries] = by_root.as_slice() {
            return entries.clone();
        }
        let mut entries: Vec<_> = by_root
            .iter()
            .flat_map(|entries| entries.iter().cloned())
            .collect();
        entries.sort_unstable_by(compare_entries);
        entries.dedup();
        Arc::new(entries)
    });
    let mut state = state.write().unwrap();
    let scanning = coverage
        .iter()
        .any(|root| !root.paused && root.state == RootState::Scanning);
    state.status.scanning = scanning && !cancelled();
    if cancelled() {
        state.status.roots = state.published_roots.clone();
        return;
    }
    let coverage_changed = state
        .published_roots
        .iter()
        .zip(&coverage)
        .any(|(previous, next)| !previous.same_coverage(next));
    state.status.roots = coverage.clone();
    state.status.searchable = coverage.iter().any(|root| root.state == RootState::Ready);
    state.published_roots = coverage;
    let previous_snapshots = merged.map(|entries| {
        (
            std::mem::replace(&mut state.by_root, by_root),
            std::mem::replace(&mut state.entries, entries),
        )
    });
    state.status.indexed_entries = state.entries.len();
    if force_revision || changed || coverage_changed {
        info!(
            entries = state.entries.len(),
            elapsed_ms = started.elapsed().as_millis(),
            "Published search snapshot"
        );
        state.last_updated = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .map(|value| value.as_secs());
        state.status.revision = state.status.revision.wrapping_add(1);
    }
    drop(state);
    drop(previous_snapshots);
}

fn compare_entries(a: &Arc<Entry>, b: &Arc<Entry>) -> std::cmp::Ordering {
    a.name_key
        .cmp(&b.name_key)
        .then_with(|| a.path_key.cmp(&b.path_key))
        .then_with(|| a.parent.cmp(&b.parent))
        .then_with(|| a.name.cmp(&b.name))
}

#[cfg(windows)]
async fn search_events(state: &RwLock<State>, query: SearchQuery, event: EventQuery) -> VelocityResult<SearchResults> {
    let started = Instant::now();
    let scope = query.scope.as_deref().map(Term::scope).transpose()?;
    let (revision, sources) = {
        let state = state.read().unwrap();
        let sources = state.published_roots.iter().filter_map(|root| {
            let snapshot = root.ntfs.as_ref()?;
            (root.state == RootState::Ready && !state.status.paused && !root.paused)
                .then(|| (root.root.clone(), snapshot.clone()))
        }).collect::<Vec<_>>();
        (state.status.revision, sources)
    };
    if sources.is_empty() {
        return Err(VelocityError::InvalidQuery(
            "Event search requires an active NTFS journal on a whole local drive.".into(),
        ));
    }
    tokio::task::spawn_blocking(move || {
        let mut matches = Vec::new();
        let mut observed = Vec::new();
        for (root, snapshot) in sources {
            observed.push(snapshot.activity.observation(&root));
            if query.kind.directory() != Some(true) {
                matches.extend(snapshot.activity.matches(&root, snapshot.checkpoint.volume_serial, &event)
                    .into_iter().filter(|(entry, _)| scope.as_ref().is_none_or(|term| term.matches(&entry.name_key, &entry.path_key, false))));
            }
        }
        matches.sort_by(|(left, _), (right, _)| compare_entries(left, right));
        matches.dedup_by(|(left, _), (right, _)| left == right);
        let total = matches.len();
        let results: Vec<_> = matches.into_iter().skip(query.offset).take(query.max_results)
            .map(|(entry, event)| {
                let mut result = entry.result();
                result.event = Some(event);
                result
            }).collect();
        SearchResults {
            partial: query.offset.saturating_add(results.len()) < total,
            results,
            snapshot_revision: Some(revision),
            total_count: Some(total),
            query_time_ms: started.elapsed().as_millis() as u64,
            observed,
        }
    }).await.map_err(|error| VelocityError::IndexProvider(error.to_string()))
}

#[async_trait]
impl IndexProvider for FolderProvider {
    async fn initialize(&self) -> VelocityResult<()> {
        self.rebuild_roots(None, true).await
    }

    async fn search(&self, query: SearchQuery) -> VelocityResult<SearchResults> {
        #[cfg(windows)]
        if let Some(event) = EventQuery::parse(&query.text)? {
            return search_events(&self.state, query, event).await;
        }
        #[cfg(not(windows))]
        EventQuery::reject_if_unsupported(&query.text)?;
        let started = Instant::now();
        let mut terms = Term::parse(&query.text)?;
        if let Some(scope) = query.scope.as_deref() {
            terms.insert(0, Term::scope(scope)?);
        }
        if let Some(directory) = query.kind.directory() {
            if terms.iter().any(|term| match term {
                Term::Kind { directory: typed } => *typed != directory,
                Term::Extension(_) => directory,
                _ => false,
            }) {
                let filter = if directory { "Folders" } else { "Files" };
                return Err(VelocityError::InvalidQuery(format!(
                    "The {filter} filter conflicts with this search. Select All or edit the query."
                )));
            }
            terms.insert(0, Term::Kind { directory });
        }
        #[cfg(windows)]
        let sources;
        let (entries, revision) = {
            let state = self.state.read().unwrap();
            if !state.status.searchable {
                return Err(VelocityError::IndexProvider(if state.status.scanning {
                    "Scanning folders. Results will appear when a snapshot is ready.".into()
                } else {
                    "No readable search root is available.".into()
                }));
            }
            #[cfg(windows)]
            {
                sources = state.published_roots.iter().filter_map(|root| {
                    let snapshot = root.ntfs.as_ref()?;
                    (!state.status.paused && !root.paused && !snapshot.previous_names.is_empty())
                        .then(|| (root.root.clone(), Arc::clone(snapshot)))
                }).collect::<Vec<_>>();
            }
            (Arc::clone(&state.entries), state.status.revision)
        };
        let dates = terms.iter().filter_map(|term| match term {
            Term::Modified(dates) => Some(*dates),
            _ => None,
        }).collect::<Vec<_>>();
        if !dates.is_empty() {
            return modified::search(&terms, &dates, &entries, revision, &query, started).await;
        }
        #[cfg(windows)]
        let (terms, previous_names) = if sources.is_empty() {
            (terms, Vec::new())
        } else {
            let current_entries = entries.clone();
            tokio::task::spawn_blocking(move || {
                let mut matches = Vec::new();
                for (root, snapshot) in sources {
                    matches.extend(snapshot.previous_names.matches(&root, snapshot.checkpoint.volume_serial, &terms)
                        .into_iter().filter_map(|(entry, name)| {
                            let index = current_entries.binary_search_by(|candidate| compare_entries(candidate, &entry)).ok()?;
                            Some((index, name))
                        }));
                }
                matches.sort_by_key(|(index, _)| *index);
                matches.dedup_by_key(|(index, _)| *index);
                (terms, matches)
            }).await.map_err(|error| VelocityError::IndexProvider(error.to_string()))?
        };
        #[cfg(not(windows))]
        let previous_names: Vec<(usize, String)> = Vec::new();
        let found_previous_names = !previous_names.is_empty();
        let mut previous_names = previous_names.into_iter().peekable();
        let mut total_count = 0;
        let mut page = Vec::new();
        for (chunk_index, chunk) in entries.chunks(4096).enumerate() {
            for (index, entry) in chunk.iter().enumerate() {
                let previous_name = previous_names.next_if(|(position, _)| *position == chunk_index * 4096 + index);
                if previous_name.is_none() && !terms
                    .iter()
                    .all(|term| term.matches(&entry.name_key, &entry.path_key, entry.is_directory))
                {
                    continue;
                }
                if total_count >= query.offset && page.len() < query.max_results {
                    let mut result = entry.result();
                    result.previous_name = previous_name.map(|(_, name)| name);
                    page.push(result);
                }
                total_count += 1;
            }
            // Cooperate with task cancellation without blocking other async work.
            tokio::task::yield_now().await;
        }
        if total_count == 0 && query.offset == 0 && query.max_results > 0 {
            page = suggestions::find(&terms, &entries, query.max_results).await;
        }
        debug!(
            matched = total_count,
            page = page.len(),
            elapsed_us = started.elapsed().as_micros(),
            checked_previous_names = found_previous_names,
            "Native first page ready"
        );
        Ok(SearchResults {
            partial: query.offset.saturating_add(page.len()) < total_count,
            results: page,
            snapshot_revision: Some(revision),
            total_count: Some(total_count),
            query_time_ms: started.elapsed().as_millis() as u64,
            observed: Vec::new(),
        })
    }

    async fn stats(&self) -> VelocityResult<IndexStats> {
        let state = self.state.read().unwrap();
        let current = state
            .status
            .roots
            .iter()
            .find(|root| root.state == RootState::Scanning);
        Ok(IndexStats {
            total_files: state
                .entries
                .iter()
                .filter(|entry| !entry.is_directory)
                .count() as u64,
            total_size: 0,
            index_size_bytes: 0,
            last_updated: state.last_updated,
            drives_indexed: state
                .status
                .roots
                .iter()
                .filter(|root| root.state == RootState::Ready)
                .map(|root| root.root.display().to_string())
                .collect(),
            is_indexing: state.status.scanning,
            indexing_progress: current.map(|root| IndexingProgress {
                current_drive: root.root.display().to_string(),
                files_processed: root.entries,
                estimated_total: 0,
                current_path: None,
            }),
        })
    }

    async fn reindex(&self) -> VelocityResult<()> {
        self.rebuild_roots(None, false).await
    }

    async fn pause_indexing(&self) -> VelocityResult<()> {
        self.paused.store(true, Ordering::Release);
        self.pause_epoch.fetch_add(1, Ordering::AcqRel);
        let mut state = self.state.write().unwrap();
        state.status.paused = true;
        state.status.revision = state.status.revision.wrapping_add(1);
        Ok(())
    }

    async fn resume_indexing(&self) -> VelocityResult<()> {
        self.paused.store(false, Ordering::Release);
        self.state.write().unwrap().status.paused = false;
        self.reindex().await
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            name: "Native folder search".into(),
            supports_realtime: true,
            supports_operators: true,
            supports_content_search: false,
            supports_preview: false,
            requires_admin: false,
            version: env!("CARGO_PKG_VERSION").into(),
        }
    }

    async fn shutdown(&self) -> VelocityResult<()> {
        self.stop.store(true, Ordering::Release);
        #[cfg(windows)]
        if let Some(cache) = &self.snapshot_cache {
            cache.cancel_pending();
        }
        self.stopped.notify_one();
        Ok(())
    }
}
