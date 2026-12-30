mod changes;
mod folder;
mod indexing_priority;
mod inside;
mod loose;
mod monitor;
mod names;
#[cfg(windows)]
pub mod ntfs;
mod path_key;
mod query;
mod ranked;
#[cfg(windows)]
mod saved;
mod scope;
mod suggestions;
mod walk;
#[cfg(windows)]
mod windows;

#[cfg(windows)]
pub fn local_volume(path: &std::path::Path) -> Option<Volume> {
    windows::volume(path)
}

/// Stops watching these drives, so that Windows can eject them. An empty list lets everything be watched again.
#[cfg(windows)]
pub fn let_go_of(drives: Vec<std::path::PathBuf>) {
    windows::let_go_of(drives);
}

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
        Ranking, SearchCompletion, SearchPageCallback, SearchQuery, SearchResult, SearchResults,
    },
    VelocityError, VelocityResult,
};

use folder::Exclusions;
pub use inside::{Inside, InsideFile, Listing};
pub use scope::AutomaticScope;
use names::Names;
use monitor::Pending;
use query::Term;

#[derive(Debug)]
struct Entry {
    parent: Arc<Path>,
    name: OsString,
    /// The lowercase name. `None` when the name is already lowercase.
    lowercase: Option<Box<str>>,
    path_key: path_key::PathKey,
    is_directory: bool,
    /// Kept up to date in place, so a file that is written to does not need a new snapshot.
    modified: AtomicU64,
    size: AtomicU64,
}

/// A size and a date that came with a folder listing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Metadata {
    modified: u64,
    size: u64,
}

/// 100 nanosecond steps since 1601, which is how Windows stores times. Zero means unknown.
const UNIX_EPOCH_TICKS: i64 = 116_444_736_000_000_000;

fn index_time(unix_seconds: i64) -> u64 {
    unix_seconds.saturating_mul(10_000_000).saturating_add(UNIX_EPOCH_TICKS).max(1) as u64
}

impl From<&std::fs::Metadata> for Metadata {
    fn from(metadata: &std::fs::Metadata) -> Self {
        #[cfg(windows)]
        let modified = std::os::windows::fs::MetadataExt::last_write_time(metadata);
        #[cfg(not(windows))]
        let modified = metadata.modified().ok().and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |time| index_time(time.as_secs() as i64) + u64::from(time.subsec_nanos() / 100));
        Self { modified, size: if metadata.is_dir() { 0 } else { metadata.len() } }
    }
}

impl PartialEq for Entry {
    fn eq(&self, other: &Self) -> bool {
        self.parent == other.parent && self.name == other.name && self.is_directory == other.is_directory
    }
}

impl Eq for Entry {}

impl Entry {
    fn name_key(&self) -> &str {
        self.lowercase.as_deref().or_else(|| self.name.to_str()).unwrap_or_default()
    }

    fn modified(&self) -> u64 {
        self.modified.load(Ordering::Relaxed)
    }

    fn size(&self) -> u64 {
        self.size.load(Ordering::Relaxed)
    }

    /// Returns whether anything changed.
    fn update(&self, metadata: Metadata) -> bool {
        let modified = self.modified.swap(metadata.modified, Ordering::Relaxed);
        let size = self.size.swap(metadata.size, Ordering::Relaxed);
        (Metadata { modified, size }) != metadata
    }

    fn metadata(&self) -> Metadata {
        Metadata { modified: self.modified(), size: self.size() }
    }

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
            size: (!self.is_directory && self.modified() != 0).then(|| self.size()),
            modified: u64::try_from(self.modified() as i64 - UNIX_EPOCH_TICKS).ok().map(|ticks| ticks / 10_000_000),
            extension,
            is_directory: self.is_directory,
            archive: None,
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
    /// Moves when a file's date or size changes without a new snapshot.
    pub metadata_revision: u64,
    pub scanning: bool,
    pub paused: bool,
    pub searchable: bool,
    pub background_delayed: bool,
    pub indexed_entries: usize,
    pub roots: Vec<RootCoverage>,
}

#[derive(Default)]
struct State {
    status: NativeStatus,
    entries: Arc<Vec<Arc<Entry>>>,
    names: Option<Arc<Names>>,
    /// Files inside archives. Only searches that ask for them look here.
    inside: Arc<Inside>,
    by_root: Vec<Arc<Vec<Arc<Entry>>>>,
    published_roots: Vec<RootCoverage>,
    last_updated: Option<u64>,
}

pub struct FolderProvider {
    exclusions: RwLock<Arc<Exclusions>>,
    state: Arc<RwLock<State>>,
    stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    pause_epoch: Arc<AtomicU64>,
    rebuild: Arc<tokio::sync::Mutex<()>>,
    low_impact: AtomicBool,
    stopped: tokio::sync::Notify,
    ntfs_batch_bytes: Option<usize>,
    #[cfg(windows)]
    snapshot_cache: Option<Arc<ntfs::disk::Cache>>,
    #[cfg(windows)]
    preferred_startup_path: Option<PathBuf>,
    #[cfg(windows)]
    lists: Option<Arc<saved::Lists>>,
}

impl FolderProvider {
    pub fn allows_quick_path(&self, path: &Path, is_directory: bool) -> bool {
        let exclusions = self.exclusions();
        let state = self.state.read().unwrap();
        state.status.roots.iter().any(|root| {
            root.state == RootState::Ready && path.starts_with(&root.root)
                && !path.ancestors().take_while(|ancestor| ancestor.starts_with(&root.root))
                    .any(|ancestor| exclusions.matches(ancestor, ancestor != path || is_directory))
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
            exclusions: RwLock::new(Arc::new(exclusions)),
            state: Arc::new(RwLock::new(state)),
            stop: Arc::default(),
            paused: Arc::default(),
            pause_epoch: Arc::default(),
            rebuild: Arc::default(),
            low_impact: AtomicBool::new(false),
            stopped: tokio::sync::Notify::new(),
            ntfs_batch_bytes: None,
            #[cfg(windows)]
            snapshot_cache: None,
            #[cfg(windows)]
            preferred_startup_path: None,
            #[cfg(windows)]
            lists: None,
        })
    }

    fn exclusions(&self) -> Arc<Exclusions> {
        self.exclusions.read().unwrap().clone()
    }

    /// Search whole drives, except for what this scope leaves out of them.
    pub fn with_automatic_scope(self, scope: &AutomaticScope) -> Self {
        self.set_automatic_scope(scope);
        self
    }

    fn set_automatic_scope(&self, scope: &AutomaticScope) {
        let mut exclusions = self.exclusions.write().unwrap();
        let next = exclusions.with_rules(scope::Rules::new(scope));
        *exclusions = Arc::new(next);
    }

    /// Whether the drive was added without being asked for.
    fn is_automatic(&self, root: &Path) -> bool {
        self.exclusions().rules().is_drive(root)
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
            Arc::make_mut(self.exclusions.get_mut().unwrap()).exclude_cache(&directory);
            self.snapshot_cache = Some(Arc::new(ntfs::disk::Cache::new(directory)));
        }
        self
    }

    /// Save the list of each folder in a private per-user directory, and show it at the
    /// next start until the folder was scanned again.
    #[cfg(windows)]
    pub fn with_saved_lists(mut self, directory: PathBuf) -> Self {
        self.lists = Some(Arc::new(saved::Lists::new(directory)));
        self
    }

    /// Save the lists that changed since they were last written.
    #[cfg(windows)]
    async fn save_lists(&self) {
        let Some(lists) = self.lists.clone() else { return };
        let guard = self.rebuild.clone().lock_owned().await;
        let (state, exclusions) = (self.state.clone(), self.exclusions());
        let _ = tokio::task::spawn_blocking(move || {
            let _guard = guard;
            let _priority = indexing_priority::Background::enter(true);
            let folders: Vec<_> = {
                let state = state.read().unwrap();
                state.published_roots.iter().cloned().zip(state.by_root.iter().cloned()).collect()
            };
            for (coverage, entries) in folders {
                if coverage.state == RootState::Ready && coverage.ntfs.is_none() && !lists.holds(&coverage.root, &entries) {
                    lists.save(&coverage, &entries, &exclusions);
                }
            }
        }).await;
    }

    /// Use an existing local recent path only to order whole-volume cache
    /// validation. It never adds a root or bypasses a scope check.
    #[cfg(windows)]
    pub fn with_preferred_startup_path(mut self, path: Option<PathBuf>) -> Self {
        self.preferred_startup_path = path.filter(|path| path.is_absolute());
        self
    }

    pub fn with_low_impact(self, enabled: bool) -> Self {
        self.set_low_impact(enabled);
        self
    }

    pub fn set_low_impact(&self, enabled: bool) {
        self.low_impact.store(enabled, Ordering::Release);
    }

    pub fn low_impact(&self) -> bool {
        self.low_impact.load(Ordering::Acquire)
    }

    pub fn status(&self) -> NativeStatus {
        self.state.read().unwrap().status.clone()
    }

    /// Indexed files with one of `extensions` inside `folders`, with their date and size.
    pub fn files_in(&self, folders: &[PathBuf], extensions: &[&str]) -> Vec<(PathBuf, u64, u64)> {
        let Ok(scope) = Term::scopes(folders.iter().map(PathBuf::as_path)) else { return Vec::new() };
        let kind = Term::Extension(extensions.iter().map(|extension| (*extension).to_owned()).collect());
        let entries = self.state.read().unwrap().entries.clone();
        entries.iter().filter(|entry| kind.matches(entry, entry.name_key()) && scope.matches(entry, entry.name_key()))
            .map(|entry| (entry.parent.join(&entry.name), entry.modified(), entry.size())).collect()
    }

    pub fn inside(&self) -> Arc<Inside> {
        self.state.read().unwrap().inside.clone()
    }

    /// Replaces the files inside archives that can be found.
    pub fn set_inside(&self, inside: Arc<Inside>) {
        let mut state = self.state.write().unwrap();
        state.status.revision = state.status.revision.wrapping_add(1);
        let old = std::mem::replace(&mut state.inside, inside);
        drop(state);
        drop(old);
    }

    /// Words that finish `prefix`, most common first, and folders whose name starts with it.
    pub fn complete(&self, prefix: &str, limit: usize) -> (Vec<String>, Vec<String>) {
        /// Names looked at. Everything with the prefix sits together, so this is enough to rank words.
        const LOOK: usize = 4096;
        let prefix = prefix.to_lowercase();
        if prefix.chars().count() < 2 {
            return Default::default();
        }
        let entries = self.state.read().unwrap().entries.clone();
        let start = entries.partition_point(|entry| entry.name_key() < prefix.as_str());
        let mut words = std::collections::HashMap::<&str, usize>::new();
        let mut folders = Vec::new();
        for entry in entries[start..].iter().take(LOOK).take_while(|entry| entry.name_key().starts_with(&prefix)) {
            let name = entry.name_key();
            let end = name[prefix.len()..].find(|ch: char| !ch.is_alphanumeric()).map_or(name.len(), |end| prefix.len() + end);
            if end > prefix.len() {
                *words.entry(&name[..end]).or_default() += 1;
            }
            if entry.is_directory && folders.len() < limit {
                let name = entry.name.to_string_lossy().into_owned();
                if !folders.contains(&name) { folders.push(name); }
            }
        }
        let mut words: Vec<_> = words.into_iter().collect();
        words.sort_unstable_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(right.0)));
        (words.into_iter().take(limit).map(|(word, _)| word.to_owned()).collect(), folders)
    }

    /// Replace the configured scope between monitor runs, retaining readable snapshots.
    pub async fn replace_roots(&self, roots: Vec<PathBuf>) -> VelocityResult<()> {
        self.replace_scope(roots, None).await
    }

    /// Replace the roots and what is left out of the drives among them. The next monitor run
    /// applies the scope. Until then searches use the previous list.
    pub async fn replace_scope(&self, roots: Vec<PathBuf>, scope: Option<&AutomaticScope>) -> VelocityResult<()> {
        let roots = Self::normalize_roots(roots)?;
        self.pause_epoch.fetch_add(1, Ordering::AcqRel);
        let _rebuild = self.rebuild.lock().await;
        if let Some(scope) = scope {
            self.set_automatic_scope(scope);
        }
        #[cfg(windows)]
        if let Some(lists) = &self.lists {
            self.roots().iter().filter(|known| !roots.contains(known)).for_each(|removed| lists.remove(removed));
        }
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
        publish(&self.state, coverage, entries, true, true, false, || false, Instant::now());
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
            self.rebuild_roots(Some(pending), false, false).await?;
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
            self.rebuild_roots(Some(pending), false, false).await?;
        }
        Ok(())
    }

    pub fn start_monitor(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        tokio::spawn(monitor::monitor(self.clone()))
    }

    /// Read the date and size of files that were written to. Returns whether any changed.
    async fn refresh_metadata(&self, paths: Vec<PathBuf>) -> bool {
        let guard = self.rebuild.clone().lock_owned().await;
        let state = self.state.clone();
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            let entries = state.read().unwrap().entries.clone();
            let mut changed = false;
            for path in paths {
                let Some(entry) = position(&entries, &path).map(|index| &entries[index]) else { continue };
                if let Ok(metadata) = std::fs::symlink_metadata(&path) {
                    if metadata.is_dir() == entry.is_directory {
                        changed |= entry.update(Metadata::from(&metadata));
                    }
                }
            }
            if changed {
                let mut state = state.write().unwrap();
                state.status.metadata_revision = state.status.metadata_revision.wrapping_add(1);
            }
            changed
        }).await.unwrap_or(false)
    }

    async fn rebuild_roots(
        &self,
        dirty: Option<Vec<Pending>>,
        #[cfg_attr(not(windows), allow(unused_variables))] startup: bool,
        background: bool,
    ) -> VelocityResult<()> {
        let guard = self.rebuild.clone().lock_owned().await;
        if self.stop.load(Ordering::Acquire) || self.paused.load(Ordering::Acquire) {
            return Ok(());
        }
        let (roots, exclusions, state, stop, epoch) = (
            self.roots(),
            self.exclusions(),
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
        #[cfg(windows)]
        let preferred_startup_path = self.preferred_startup_path.clone();
        #[cfg(windows)]
        let lists = self.lists.clone();
        let low_priority = self.low_impact() && background;
        let pace = match (self.low_impact(), background) {
            (true, true) => walk::Pace::Low,
            (false, false) => walk::Pace::Fast,
            _ => walk::Pace::Quiet,
        };
        tokio::task::spawn_blocking(move || {
            let _priority = indexing_priority::Background::enter(low_priority);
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
            let mut metadata_changed = false;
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
                    for index in startup_restore_order(&roots, preferred_startup_path.as_deref()) {
                        let root = &roots[index];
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
                                if restored_indices.len() == 1 && !cancelled() {
                                    publish(&state, coverage.clone(), by_root.clone(), true, true, false, cancelled, started);
                                }
                            }
                            Ok(None) => {}
                            Err(error) => debug!(root = %root.display(), %error, "Could not restore NTFS snapshot"),
                        }
                    }
                }
                if restored_indices.len() > 1 && !cancelled() {
                    publish(&state, coverage.clone(), by_root.clone(), true, true, false, cancelled, started);
                }
            }
            // Folders that show their saved list until they are scanned again.
            let mut listed = HashSet::new();
            #[cfg(windows)]
            let mut outdated = HashSet::new();
            #[cfg(windows)]
            if let (true, Some(lists)) = (startup, &lists) {
                for (index, root) in roots.iter().enumerate() {
                    if coverage[index].state != RootState::Scanning || coverage[index].paused || cancelled() {
                        continue;
                    }
                    if let Some((known, entries)) = lists.load(root, &exclusions) {
                        (coverage[index], by_root[index]) = (known, entries);
                        listed.insert(index);
                    }
                }
                if !listed.is_empty() && !cancelled() {
                    publish(&state, coverage.clone(), by_root.clone(), true, true, true, cancelled, started);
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
                                        // A file that was deleted and created again is a new entry
                                        // with an old name. Later updates must reach that new entry.
                                        if by_root[index].len() != found.len()
                                            || !by_root[index].iter().zip(&found).all(|(old, new)| Arc::ptr_eq(old, new))
                                        {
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
                        if folder_source && exclusions.rules().is_drive(root) && coverage[index].state == RootState::Ready {
                            let found = changes::apply(root, &exclusions, &by_root[index], paths, pace, &cancelled);
                            if cancelled() { break; }
                            if let Some(found) = found {
                                if let Some(path) = &coverage[index].canonical { visited.insert(path.clone()); }
                                if let changes::Outcome::Changed(found) = found {
                                    debug!(root = %root.display(), paths = paths.len(), "Updated changed folders in the drive list");
                                    coverage[index].entries = found.len() as u64;
                                    coverage[index].last_successful_update = now_unix();
                                    by_root[index] = Arc::new(found);
                                    changed = true;
                                }
                                continue;
                            }
                        }
                        let independent = roots.len() == 1 || roots.iter().enumerate().all(|(other_index, other)| {
                            index == other_index || (!root.starts_with(other) && !other.starts_with(root)
                                && coverage[other_index].state != RootState::Skipped)
                        });
                        if folder_source && independent && coverage[index].state == RootState::Ready && folder::untouched_skips(&coverage[index], paths) {
                            if let Some(found) = folder::reconcile_files(root, &exclusions, &by_root[index], paths, cancelled) {
                                if let Some(path) = &coverage[index].canonical { visited.insert(path.clone()); }
                                coverage[index].entries = found.len() as u64;
                                coverage[index].last_successful_update = now_unix();
                                if !adopt_metadata(&by_root[index], &found, &mut metadata_changed) {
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
                    &by_root[index],
                    &mut found,
                    ntfs_batch_bytes,
                    pace,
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
                let new_entries = coverage[index].ntfs.is_some();
                #[cfg(not(windows))]
                let new_entries = false;
                // An NTFS snapshot keeps its own entries, so searches have to use the same ones.
                let mut dates_changed = false;
                let replaced = new_entries || !adopt_metadata(&by_root[index], &found, &mut dates_changed);
                metadata_changed |= dates_changed;
                if replaced {
                    by_root[index] = Arc::new(found);
                    changed = true;
                }
                #[cfg(windows)]
                if let Some(lists) = lists.as_ref().filter(|_| dirty.is_none()) {
                    let folder_source = coverage[index].state == RootState::Ready && !new_entries;
                    if folder_source && (dates_changed || !lists.holds(root, &by_root[index])) {
                        outdated.insert(index);
                    }
                }
                // A saved list is shown already, and the rest follows at the end.
                if startup && index + 1 < roots.len() && coverage[index].state == RootState::Ready && !listed.contains(&index) {
                    let published = changed;
                    publish(&state, coverage.clone(), by_root.clone(), published, false, !listed.is_empty(), cancelled, started);
                    changed = false;
                }
            }
            #[cfg(windows)]
            let cache_writes = snapshot_cache.as_ref().map(|_| {
                save.into_iter().map(|index| coverage[index].clone()).collect::<Vec<_>>()
            });
            #[cfg(windows)]
            let outdated: Vec<_> = outdated.into_iter().map(|index| (coverage[index].clone(), by_root[index].clone())).collect();
            publish(&state, coverage, by_root, changed, dirty.is_none(), false, cancelled, started);
            if metadata_changed {
                let mut state = state.write().unwrap();
                state.status.metadata_revision = state.status.metadata_revision.wrapping_add(1);
            }
            #[cfg(windows)]
            if let Some(lists) = lists.filter(|_| !cancelled()) {
                outdated.iter().for_each(|(coverage, entries)| lists.save(coverage, entries, &exclusions));
            }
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

#[cfg(windows)]
fn startup_restore_order(roots: &[PathBuf], preferred_path: Option<&Path>) -> Vec<usize> {
    let mut order: Vec<_> = (0..roots.len()).collect();
    if let Some(path) = preferred_path.map(folder::path_key) {
        if let Some(index) = roots.iter().position(|root| {
            root.has_root() && root.parent().is_none() && path.starts_with(&folder::path_key(root))
        }) {
            order[..=index].rotate_right(1);
        }
    }
    order
}

#[cfg(all(test, windows))]
#[test]
fn recent_paths_prioritize_only_configured_whole_volumes() {
    let roots = [PathBuf::from(r"C:\"), PathBuf::from(r"D:\"), PathBuf::from(r"D:\work")];
    assert_eq!(startup_restore_order(&roots, Some(Path::new(r"d:\work\report.txt"))), [1, 0, 2]);
    assert_eq!(startup_restore_order(&roots, Some(Path::new(r"E:\report.txt"))), [0, 1, 2]);
    assert_eq!(startup_restore_order(&roots[2..], Some(Path::new(r"D:\work\report.txt"))), [0]);
}

/// When both lists hold the same files, move the fresh dates and sizes into the
/// published entries and return true.
fn adopt_metadata(published: &[Arc<Entry>], found: &[Arc<Entry>], changed: &mut bool) -> bool {
    if published != found {
        return false;
    }
    for (entry, fresh) in published.iter().zip(found) {
        if !Arc::ptr_eq(entry, fresh) {
            *changed |= entry.update(fresh.metadata());
        }
    }
    true
}

/// The positions that a search is limited to, and the ones among them that follow the others.
type Chosen = (Option<Vec<usize>>, std::collections::HashMap<usize, u64>);

fn chosen(query: &SearchQuery, position: impl Fn(&Path) -> Option<usize>) -> Chosen {
    let Some(paths) = &query.only else { return Chosen::default() };
    let after = paths[paths.len().saturating_sub(query.close)..].iter().enumerate()
        .filter_map(|(place, path)| Some((position(path)?, place as u64))).collect();
    let mut only: Vec<_> = paths.iter().filter_map(|path| position(path)).collect();
    only.sort_unstable();
    only.dedup();
    (Some(only), after)
}

/// Find a path in a sorted snapshot.
fn position(entries: &[Arc<Entry>], path: &Path) -> Option<usize> {
    let wanted = folder::make_entry(&Arc::from(path.parent()?), path.file_name()?.to_owned(), false, Metadata::default());
    let order = |entry: &Entry| {
        entry.name_key().cmp(wanted.name_key())
            .then_with(|| entry.path_key.compare(entry.name_key(), &wanted.path_key, wanted.name_key()))
    };
    let index = entries.partition_point(|entry| order(entry).is_lt());
    entries.get(index).is_some_and(|entry| order(entry).is_eq()).then_some(index)
}

fn now_unix() -> Option<u64> {
    SystemTime::now().duration_since(UNIX_EPOCH).ok().map(|time| time.as_secs())
}

#[allow(clippy::too_many_arguments)]
fn publish(
    state: &RwLock<State>,
    coverage: Vec<RootCoverage>,
    by_root: Vec<Arc<Vec<Arc<Entry>>>>,
    changed: bool,
    force_revision: bool,
    more_to_scan: bool,
    cancelled: impl Fn() -> bool,
    started: Instant,
) {
    let merge_started = Instant::now();
    let merged = (changed && !cancelled()).then(|| {
        let mut populated = by_root.iter().filter(|entries| !entries.is_empty());
        match (populated.next(), populated.next()) {
            (None, _) => return Arc::default(),
            (Some(entries), None) => return entries.clone(),
            _ => {}
        }
        let mut entries: Vec<_> = by_root
            .iter()
            .flat_map(|entries| entries.iter().cloned())
            .collect();
        // Every folder is in order already, and this sort makes use of that.
        entries.sort_by(compare_entries);
        entries.dedup();
        Arc::new(entries)
    });
    let merged = merged.map(|entries: Arc<Vec<Arc<Entry>>>| {
        let (old_entries, old_names) = {
            let state = state.read().unwrap();
            (state.entries.clone(), state.names.clone())
        };
        let previous = old_names.as_deref().map(|names| (names, old_entries.as_slice()));
        let names = Names::build(&entries, previous).map(Arc::new);
        (entries, names)
    });
    let merge_us = merge_started.elapsed().as_micros();
    let publish_started = Instant::now();
    let mut state = state.write().unwrap();
    let scanning = more_to_scan || coverage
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
    let searchable = coverage.iter().any(|root| root.state == RootState::Ready);
    if searchable && !state.status.searchable {
        info!(elapsed_us = started.elapsed().as_micros(), "First searchable root published");
    }
    state.status.searchable = searchable;
    state.published_roots = coverage;
    let previous_snapshots = merged.map(|(entries, names)| {
        (
            std::mem::replace(&mut state.by_root, by_root),
            std::mem::replace(&mut state.entries, entries),
            std::mem::replace(&mut state.names, names),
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
    let publish_us = publish_started.elapsed().as_micros();
    let reclaim_started = Instant::now();
    drop(previous_snapshots);
    if changed {
        debug!(merge_us, publish_us, reclaim_us = reclaim_started.elapsed().as_micros(), "Measured index publication");
    }
}

fn compare_entries(a: &Arc<Entry>, b: &Arc<Entry>) -> std::cmp::Ordering {
    a.name_key()
        .cmp(b.name_key())
        .then_with(|| a.path_key.compare(a.name_key(), &b.path_key, b.name_key()))
        .then_with(|| a.parent.cmp(&b.parent))
        .then_with(|| a.name.cmp(&b.name))
}

#[cfg(windows)]
async fn search_events(state: &RwLock<State>, query: SearchQuery, event: EventQuery) -> VelocityResult<SearchResults> {
    let started = Instant::now();
    let scope = query.scope.as_deref().map(Term::scope).transpose()?;
    let roots = (!query.roots.is_empty()).then(|| Term::scopes(query.roots.iter().map(PathBuf::as_path))).transpose()?;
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
                    .into_iter().filter(|(entry, _)| scope.as_ref().is_none_or(|term| term.matches(entry, entry.name_key()))
                        && roots.as_ref().is_none_or(|term| term.matches(entry, entry.name_key()))));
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

impl FolderProvider {
    async fn find(
        &self,
        query: SearchQuery,
        first_page: Option<SearchPageCallback>,
    ) -> VelocityResult<SearchCompletion> {
        #[cfg(windows)]
        if let Some(event) = EventQuery::parse(&query.text)? {
            return search_events(&self.state, query, event).await.map(SearchCompletion::Page);
        }
        #[cfg(not(windows))]
        EventQuery::reject_if_unsupported(&query.text)?;
        let started = Instant::now();
        let mut terms = Term::parse(&query.text)?;
        if query.only.is_none() && Term::wants_content(&query.text) {
            return Err(VelocityError::InvalidQuery(
                "Turn on content search under Filters to look inside files.".into(),
            ));
        }
        let rank = Term::ranking(&query.text).unwrap_or(query.rank);
        if let Some(scope) = query.scope.as_deref() {
            terms.insert(0, Term::scope(scope)?);
        }
        if !query.roots.is_empty() {
            terms.insert(0, Term::scopes(query.roots.iter().map(PathBuf::as_path))?);
        }
        if let Some(directory) = query.kind.directory() {
            if terms.iter().any(|term| match term {
                Term::Kind { directory: typed } => *typed != directory,
                Term::Extension(_) | Term::Size(_) => directory,
                Term::Type { extensions, folders } => if directory { !folders } else { extensions.is_empty() },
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
        let (entries, names, inside, revision) = {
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
            (Arc::clone(&state.entries), state.names.clone(), state.inside.clone(), state.status.revision)
        };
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
        let renamed: std::collections::HashMap<_, _> = previous_names.into_iter().collect();
        let (only, after) = chosen(&query, |path| position(&entries, path));
        // Archives are searched first. Most searches find nothing there and go on as if they were not.
        let nothing_renamed = std::collections::HashMap::new();
        let held = if query.inside && !inside.is_empty() && query.kind.directory() != Some(true) {
            let (only, after) = chosen(&query, |path| inside.position(path));
            let limit = if query.max_results == 0 { 0 } else { query.offset.saturating_add(query.max_results) };
            let scan = ranked::Scan { list: &*inside, terms: &terms, rank, offset: 0, limit, only, after, renamed: &nothing_renamed };
            Some(scan.run(|_| {}).await).filter(|page| page.total > 0)
        } else {
            None
        };
        let result = |index: usize| {
            let mut result = entries[index].result();
            result.previous_name = renamed.get(&index).cloned();
            result
        };
        let mut first_page = first_page.filter(|_| query.offset == 0 && query.max_results > 0);
        let mut delivered = false;
        let scan = ranked::Scan {
            list: &ranked::Listed { entries: &entries, names: names.as_deref().filter(|names| names.len() == entries.len()) },
            terms: &terms,
            rank,
            offset: if held.is_some() { 0 } else { query.offset },
            limit: match held {
                Some(_) if query.max_results > 0 => query.offset.saturating_add(query.max_results),
                _ => query.max_results,
            },
            only,
            after,
            renamed: &renamed,
        };
        let results = |rows: &[usize], keys: &[(u64, u64)]| -> Vec<SearchResult> {
            let Some(held) = &held else { return rows.iter().map(|&index| result(index)).collect() };
            let mut left = rows.iter().enumerate().peekable();
            let mut right = held.rows.iter().enumerate().peekable();
            let next = std::iter::from_fn(|| {
                let take_left = match (left.peek(), right.peek()) {
                    (Some(&(a, &listed)), Some(&(b, &packed))) => {
                        let entry = &entries[listed];
                        keys.get(a).cmp(&held.keys.get(b)).then_with(|| {
                            let directory = entry.path_key.directory_and_name(entry.name_key()).0;
                            inside::order(entry.name_key(), directory, inside.name_key(packed), inside.directory(packed))
                        }).is_le()
                    }
                    (left, _) => left.is_some(),
                };
                if take_left { left.next().map(|(_, &index)| (true, index)) } else { right.next().map(|(_, &index)| (false, index)) }
            });
            next.skip(query.offset).take(query.max_results)
                .map(|(listed, index)| if listed { result(index) } else { inside.result(index) }).collect()
        };
        let uses_metadata = rank != Ranking::Name || terms.iter().any(Term::uses_metadata);
        let found = scan.run(|rows| {
            if let Some(deliver) = first_page.take().filter(|_| !uses_metadata) {
                deliver(SearchResults {
                    results: results(rows, &[]),
                    snapshot_revision: Some(revision),
                    total_count: None,
                    query_time_ms: started.elapsed().as_millis() as u64,
                    partial: true,
                    observed: Vec::new(),
                });
                delivered = true;
            }
        }).await;
        let total_count = found.total + held.as_ref().map_or(0, |held| held.total);
        // Pages only belong together while no match changed its date or size.
        let revision = if uses_metadata { revision ^ found.fingerprint.rotate_left(17) ^ held.as_ref().map_or(0, |held| held.fingerprint.rotate_left(31)) } else { revision };
        let mut page: Vec<_> = if delivered { Vec::new() } else { results(&found.rows, &found.keys) };
        if total_count == 0 && query.offset == 0 && query.max_results > 0 && query.only.is_none() {
            let names = names.as_deref().filter(|names| names.len() == entries.len());
            page = suggestions::find(&terms, &entries, names, query.max_results).await;
            if page.is_empty() {
                page = loose::find(&terms, &entries, names, query.max_results.min(5)).await;
            }
        }
        debug!(
            matched = total_count,
            page = if delivered { query.max_results } else { page.len() },
            elapsed_us = started.elapsed().as_micros(),
            checked_previous_names = !renamed.is_empty(),
            "Native search count ready"
        );
        if delivered {
            return Ok(SearchCompletion::Count { revision, total: total_count });
        }
        Ok(SearchCompletion::Page(SearchResults {
            partial: query.offset.saturating_add(page.len()) < total_count,
            results: page,
            snapshot_revision: Some(revision),
            total_count: Some(total_count),
            query_time_ms: started.elapsed().as_millis() as u64,
            observed: Vec::new(),
        }))
    }
}

#[async_trait]
impl IndexProvider for FolderProvider {
    async fn initialize(&self) -> VelocityResult<()> {
        self.rebuild_roots(None, true, false).await
    }

    async fn search(&self, query: SearchQuery) -> VelocityResult<SearchResults> {
        match self.find(query, None).await? {
            SearchCompletion::Page(page) => Ok(page),
            SearchCompletion::Count { .. } => unreachable!("no first-page callback"),
        }
    }

    async fn search_progressive(
        &self,
        query: SearchQuery,
        first_page: SearchPageCallback,
    ) -> VelocityResult<SearchCompletion> {
        self.find(query, Some(first_page)).await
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
            total_size: state.entries.iter().map(|entry| entry.size()).sum(),
            index_size_bytes: None,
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
                estimated_total: None,
                current_path: None,
            }),
        })
    }

    async fn reindex(&self) -> VelocityResult<()> {
        self.rebuild_roots(None, false, false).await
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
