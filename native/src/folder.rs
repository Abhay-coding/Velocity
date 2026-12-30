use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    fs::{self, Metadata},
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

use glob::{MatchOptions, Pattern};

use crate::{scope::Rules, Entry, Metadata as EntryMetadata, RootCoverage, RootState};

#[derive(Clone)]
pub(crate) struct Exclusions {
    patterns: Vec<Pattern>,
    /// Names from patterns like `**/node_modules/**`. Comparing a name is far quicker than a pattern.
    folders: Vec<String>,
    /// The patterns that need real matching.
    others: Vec<Pattern>,
    #[cfg(windows)]
    cache_directory: Option<String>,
    rules: Rules,
}

impl Exclusions {
    pub(crate) fn new(patterns: &[String]) -> Result<Self, glob::PatternError> {
        patterns
            .iter()
            .map(|pattern| Pattern::new(&pattern.replace('\\', "/")))
            .collect::<Result<Vec<_>, _>>()
            .map(|patterns| {
                let (folders, others) = patterns.iter().partition::<Vec<_>, _>(|pattern| folder_name(pattern).is_some());
                let folders = folders.into_iter().filter_map(folder_name).map(str::to_owned).collect();
                let others = others.into_iter().cloned().collect();
                Self {
                    patterns,
                    folders,
                    others,
                    #[cfg(windows)]
                    cache_directory: None,
                    rules: Rules::default(),
                }
            })
    }

    pub(crate) fn with_rules(&self, rules: Rules) -> Self {
        Self { rules, ..self.clone() }
    }

    pub(crate) fn rules(&self) -> &Rules {
        &self.rules
    }

    #[cfg(windows)]
    pub(crate) fn exclude_cache(&mut self, directory: &Path) {
        self.cache_directory = Some(cache_path_key(directory));
    }

    #[cfg(windows)]
    pub(crate) fn scope(&self) -> (Vec<String>, Option<String>) {
        let patterns = self
            .patterns
            .iter()
            .map(|pattern| pattern.as_str().to_owned())
            .chain(self.rules.describe())
            .collect();
        (patterns, self.cache_directory.clone())
    }

    /// `matches` for something in a folder that is not excluded itself. The path is only made when needed.
    pub(crate) fn matches_child(&self, name: &std::ffi::OsStr, is_directory: bool, path: impl FnOnce() -> PathBuf) -> bool {
        #[cfg(windows)]
        let simple = self.others.is_empty() && self.cache_directory.is_none();
        #[cfg(not(windows))]
        let simple = self.others.is_empty();
        if simple {
            let named = is_directory && self.folders.iter().any(|folder| name.eq_ignore_ascii_case(folder));
            if is_directory && !self.rules.is_empty() && (named || self.rules.concerns(&name.to_string_lossy())) {
                return self.matches(&path(), true);
            }
            return named || velocity_temporary(name.as_encoded_bytes(), is_directory);
        }
        self.matches(&path(), is_directory)
    }

    pub(crate) fn matches(&self, path: &Path, is_directory: bool) -> bool {
        #[cfg(windows)]
        if let Some(cache) = &self.cache_directory {
            let key = cache_path_key(path);
            if key == *cache
                || key
                    .strip_prefix(cache)
                    .is_some_and(|suffix| suffix.starts_with('/'))
            {
                return true;
            }
        }
        let text = path.to_string_lossy();
        let mut parts = text.split(['/', '\\']);
        // The last part is only a folder when the path is one.
        if !is_directory && parts.next_back().is_some_and(|name| velocity_temporary(name.as_bytes(), false)) {
            return true;
        }
        let named = |part: &str| self.folders.iter().any(|folder| part.eq_ignore_ascii_case(folder));
        let by_name = self.rules.is_empty();
        if parts.any(|part| velocity_temporary(part.as_bytes(), true) || by_name && named(part)) {
            return true;
        }
        if !by_name && self.rules.excludes(path, is_directory, named) {
            return true;
        }
        if self.others.is_empty() {
            return false;
        }
        let normalized = text.replace('\\', "/");
        let options = MatchOptions {
            case_sensitive: false,
            require_literal_separator: true,
            require_literal_leading_dot: false,
        };
        self.others.iter().any(|pattern| {
            pattern.matches_with(&normalized, options)
                || (is_directory && pattern.matches_with(&format!("{normalized}/"), options))
        })
    }

    fn excludes_root(&self, path: &Path) -> bool {
        path.ancestors()
            .any(|ancestor| self.matches(ancestor, true))
    }
}

/// What Velocity makes while it copies, packs or opens something. It is gone soon and would only confuse a search.
fn velocity_temporary(name: &[u8], is_directory: bool) -> bool {
    if let Some(rest) = name.strip_prefix(b".velocity-") {
        return ["copy-", "extract-", "undo-", "zip-", "archive-", "rename-"].iter().any(|kind| rest.starts_with(kind.as_bytes()));
    }
    // A folder of the user may start the same way, but does not end in six random characters.
    is_directory
        && name
            .strip_prefix(b"velocity-open-")
            .or_else(|| name.strip_prefix(b"velocity-drop-"))
            .is_some_and(|end| end.len() == 6 && end.iter().all(u8::is_ascii_alphanumeric) && end.iter().any(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit()))
}

/// The name in `**/name/**` when it has no wildcard.
fn folder_name(pattern: &Pattern) -> Option<&str> {
    let name = pattern.as_str().strip_prefix("**/")?.strip_suffix("/**")?;
    (!name.is_empty() && !name.contains(['*', '?', '[', ']', '/'])).then_some(name)
}

#[cfg(windows)]
fn cache_path_key(path: &Path) -> String {
    let key = path_key(path);
    if let Some(unc) = key.strip_prefix("//?/unc/") {
        return format!("//{}", unc.trim_end_matches('/'));
    }
    key.strip_prefix("//?/")
        .unwrap_or(&key)
        .trim_end_matches('/')
        .into()
}

#[cfg(windows)]
pub(crate) fn is_reparse_point(metadata: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    metadata.file_attributes() & 0x400 != 0
}

#[cfg(not(windows))]
pub(crate) fn is_reparse_point(metadata: &Metadata) -> bool {
    metadata.file_type().is_symlink()
}

pub(crate) fn make_entry(parent: &Arc<Path>, name: OsString, is_directory: bool, metadata: EntryMetadata) -> Arc<Entry> {
    entry_with_parent_key(parent, None, name, is_directory, metadata)
}

pub(crate) fn entry_with_parent_key(
    parent: &Arc<Path>,
    normalized_parent: Option<&Arc<str>>,
    mut name: OsString,
    is_directory: bool,
    metadata: EntryMetadata,
) -> Arc<Entry> {
    let name_key = name.to_string_lossy().to_lowercase();
    name.shrink_to_fit();
    let path_key = normalized_parent
        .filter(|_| !name_key.contains('\\'))
        .map_or_else(
            || crate::path_key::PathKey::Full(path_key(&parent.join(&name)).into()),
            |prefix| crate::path_key::PathKey::Shared(prefix.clone()),
        );
    Arc::new(Entry {
        parent: parent.clone(),
        lowercase: (name.to_str() != Some(&name_key)).then(|| name_key.into()),
        name,
        path_key,
        is_directory,
        modified: metadata.modified.into(),
        size: metadata.size.into(),
    })
}

pub(crate) fn normalized_parent_key(parent: &Path) -> Arc<str> {
    let mut key = path_key(parent);
    if !key.ends_with('/') {
        key.push('/');
    }
    key.into()
}

pub(crate) fn path_key(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/").to_lowercase()
}

pub(crate) fn untouched_skips(coverage: &RootCoverage, paths: &HashSet<PathBuf>) -> bool {
    if coverage.skipped != coverage.examples.len() as u64 {
        return false;
    }
    coverage.examples.iter().all(|(skipped, _)| {
        let skipped = path_key(skipped);
        paths.iter().all(|path| {
            let changed = path_key(&coverage.root.join(path));
            skipped != changed
                && !skipped
                    .strip_prefix(&changed)
                    .is_some_and(|suffix| suffix.starts_with('/'))
                && !changed
                    .strip_prefix(&skipped)
                    .is_some_and(|suffix| suffix.starts_with('/'))
        })
    })
}

/// Apply small batches of ordinary file changes. Directory changes, missed
/// events and access or reparse changes go through the full scoped walk.
pub(crate) fn reconcile_files(
    root: &Path,
    exclusions: &Exclusions,
    previous: &[Arc<Entry>],
    paths: &HashSet<PathBuf>,
    cancelled: impl Fn() -> bool,
) -> Option<Vec<Arc<Entry>>> {
    let mut replacements: HashMap<String, HashMap<String, Option<Arc<Entry>>>> = HashMap::new();
    for relative in paths {
        if cancelled() {
            return None;
        }
        let path = root.join(relative);
        let parent = path.parent()?;
        for ancestor in parent
            .ancestors()
            .take_while(|ancestor| ancestor.starts_with(root))
        {
            let metadata = fs::symlink_metadata(ancestor).ok()?;
            if !metadata.is_dir()
                || is_reparse_point(&metadata)
                || exclusions.matches(ancestor, true)
            {
                return None;
            }
            fs::read_dir(ancestor).ok()?;
        }
        let replacement = match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_file() && !is_reparse_point(&metadata) => {
                if exclusions.matches(&path, false) {
                    return None;
                }
                // Read the actual entry name. This preserves case-only renames
                // and avoids publishing an alias from a notification.
                let expected = path_key(&path);
                let mut matches = fs::read_dir(parent)
                    .ok()?
                    .filter_map(Result::ok)
                    .filter(|entry| path_key(&entry.path()) == expected);
                let entry = matches.next()?;
                if matches.next().is_some() {
                    return None;
                }
                let key = normalized_parent_key(parent);
                Some(entry_with_parent_key(&Arc::from(parent), Some(&key), entry.file_name(), false, EntryMetadata::from(&metadata)))
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => None,
            _ => return None,
        };
        let normalized = path_key(&path);
        let (directory, name) = crate::path_key::split(&normalized);
        if replacements.entry(directory.to_owned()).or_default().insert(name.to_owned(), replacement).is_some() {
            return None;
        }
    }
    let mut matched = HashSet::new();
    let mut updated = Vec::with_capacity(previous.len().saturating_add(paths.len()));
    for (index, entry) in previous.iter().enumerate() {
        if index.is_multiple_of(4096) && cancelled() {
            return None;
        }
        let (directory, name) = entry.path_key.directory_and_name(entry.name_key());
        if replacements.get(directory).is_some_and(|files| files.contains_key(name)) {
            if entry.is_directory || !matched.insert((directory, name)) {
                return None;
            }
        } else {
            updated.push(entry.clone());
        }
    }
    for entry in replacements.into_values().flat_map(HashMap::into_values).flatten() {
        let position = updated
            .binary_search_by(|other| crate::compare_entries(other, &entry))
            .unwrap_or_else(|position| position);
        updated.insert(position, entry);
    }
    Some(updated)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn scan(
    root: PathBuf,
    exclusions: &Exclusions,
    visited: &mut HashSet<PathBuf>,
    previous: &[Arc<Entry>],
    entries: &mut Vec<Arc<Entry>>,
    #[cfg_attr(not(windows), allow(unused_variables))] ntfs_batch_bytes: Option<usize>,
    pace: crate::walk::Pace,
    cancelled: impl Fn() -> bool + Sync,
    mut progress: impl FnMut(u64),
) -> RootCoverage {
    let mut coverage = RootCoverage::new(root.clone(), RootState::Ready);
    match open_root(&root, exclusions, visited) {
        Ok(Some((canonical, _))) => coverage.canonical = Some(canonical),
        Ok(None) => {
            coverage.state = RootState::Skipped;
            return coverage;
        }
        Err(error) => {
            coverage.state = if error.kind() == io::ErrorKind::PermissionDenied {
                RootState::AccessDenied
            } else {
                RootState::Unavailable
            };
            coverage.detail = Some(error.to_string());
            return coverage;
        }
    }
    #[cfg(windows)]
    {
        coverage.volume = crate::windows::volume(&root);
        if let Some(batch_bytes) = ntfs_batch_bytes.filter(|_| {
            coverage.volume.as_ref().is_some_and(|volume| {
                volume
                    .mount
                    .as_os_str()
                    .eq_ignore_ascii_case(root.as_os_str())
                    && volume.filesystem.eq_ignore_ascii_case("NTFS")
            })
        }) {
            let mut projected = coverage.clone();
            let canonical = coverage.canonical.as_deref().unwrap();
            match crate::ntfs::capture(
                &root,
                canonical,
                exclusions,
                &mut projected,
                batch_bytes,
                &cancelled,
                &mut progress,
            ) {
                Ok(snapshot) => {
                    tracing::info!(root = %root.display(), entries = projected.entries, batches = snapshot.enumeration_batches,
                        aliases = snapshot.hard_link_aliases, source = "ntfs", "Built scoped NTFS snapshot");
                    entries.extend(snapshot.entries());
                    projected.ntfs = Some(Arc::new(snapshot));
                    return projected;
                }
                Err(_) if cancelled() => return coverage,
                Err(error) => {
                    tracing::debug!(root = %root.display(), %error, "Using folder indexing for NTFS root");
                    coverage.detail = Some(error.to_string());
                    progress(0);
                }
            }
        }
    }
    let (found, skips) = crate::walk::walk(&root, exclusions, pace, previous, &cancelled, &mut progress);
    coverage.entries = found.len() as u64;
    coverage.skipped = skips.count;
    coverage.examples = skips.examples;
    *entries = found;
    coverage
}

pub(crate) fn open_root(
    root: &Path,
    exclusions: &Exclusions,
    visited: &mut HashSet<PathBuf>,
) -> io::Result<Option<(PathBuf, fs::ReadDir)>> {
    if exclusions.excludes_root(root) || is_reparse_point(&fs::symlink_metadata(root)?) {
        return Ok(None);
    }
    let canonical = fs::canonicalize(root)?;
    if exclusions.excludes_root(&canonical) {
        return Ok(None);
    }
    let entries = fs::read_dir(root)?;
    if visited.iter().any(|parent| canonical.starts_with(parent)) {
        return Ok(None);
    }
    visited.insert(canonical.clone());
    Ok(Some((canonical, entries)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_names_exclude_the_same_as_their_patterns() {
        let patterns = ["**/node_modules/**", "**/.git/**", "**/Program Files (x86)/**", "**/$Recycle.Bin/**", "**/Ärger/**"].map(String::from);
        let quick = Exclusions::new(&patterns).unwrap();
        assert_eq!((quick.folders.len(), quick.others.len()), (5, 0));
        let slow = Exclusions { folders: Vec::new(), others: quick.patterns.clone(), ..quick.clone() };
        let names = ["node_modules", "NODE_Modules", ".git", ".gitignore", "x.git", "program files (X86)", "$recycle.bin", "Ärger", "ärger", "src", "a b"];
        let mut excluded = 0;
        for start in [r"C:\", r"\\server\share\", "/", r"C:\Ärger\"] {
            for one in names {
                for two in names {
                    for path in [format!("{start}{one}"), format!("{start}{one}\\{two}"), format!("{start}src/{one}/{two}")] {
                        for directory in [false, true] {
                            let path = Path::new(&path);
                            assert_eq!(quick.matches(path, directory), slow.matches(path, directory), "{} {directory}", path.display());
                            excluded += usize::from(quick.matches(path, directory));
                            if !path.parent().is_some_and(|parent| slow.excludes_root(parent)) {
                                let child = quick.matches_child(path.file_name().unwrap(), directory, || unreachable!());
                                assert_eq!(child, slow.matches(path, directory), "{} {directory}", path.display());
                            }
                        }
                    }
                }
            }
        }
        assert!(excluded > 500);
        let mixed = Exclusions::new(&["**/*.tmp".into(), "**/a?b/**".into(), "**/one/two/**".into(), "**/kept/**".into()]).unwrap();
        assert_eq!((mixed.folders.len(), mixed.others.len()), (1, 3));
        assert!(mixed.matches_child("x.TMP".as_ref(), false, || PathBuf::from(r"C:\x.TMP")));
        assert!(mixed.matches_child("two".as_ref(), true, || PathBuf::from(r"C:\one\two")));
        assert!(!mixed.matches_child("two".as_ref(), true, || PathBuf::from(r"C:\two")));
    }

    #[test]
    fn what_velocity_makes_for_a_moment_is_not_found() {
        for patterns in [vec![], vec!["**/node_modules/**".to_string()], vec!["**/*.tmp".to_string()]] {
            let exclusions = Exclusions::new(&patterns).unwrap();
            let child = |name: &str, directory| exclusions.matches_child(name.as_ref(), directory, || PathBuf::from(r"C:\a").join(name));
            assert!(exclusions.matches(Path::new(r"C:\Temp\velocity-open-aB3xYz\Harbour booking.txt"), false));
            assert!(exclusions.matches(Path::new(r"C:\Work\.velocity-copy-Ab12cd"), false));
            assert!(child("velocity-open-aB3xYz", true) && child(".velocity-extract-aB3xYz", true) && child(".velocity-zip-aB3xYz", false));
            // Files and folders with a similar name belong to the user.
            assert!(!child("velocity-open-aB3xYz", false) && !child("velocity-open-source", true) && !child("velocity-open-", true));
            assert!(!child(".velocity-notes", true) && !child("velocity-copy-1", true) && !child("velocity-open-report", true));
            assert!(!exclusions.matches(Path::new(r"C:\velocity-open-source\readme.txt"), false));
        }
    }
}
