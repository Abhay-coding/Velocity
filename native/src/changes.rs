//! Brings the list of a whole drive up to date by reading only the folders that changed.

use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::{
    compare_entries,
    folder::{self, Exclusions},
    scope::{folder_key, BUILD_MARK},
    walk::{self, Pace},
    Entry, Metadata,
};

pub(crate) enum Outcome {
    Unchanged,
    Changed(Vec<Arc<Entry>>),
}

/// Beyond this many places, a full scan is quicker.
pub(crate) const MOST: usize = 4096;

#[derive(Clone, Copy, PartialEq)]
enum Place {
    Folder,
    File,
    Gone,
}

fn look(path: &Path) -> Place {
    match fs::symlink_metadata(path) {
        Ok(metadata) if folder::is_reparse_point(&metadata) => Place::Gone,
        Ok(metadata) if metadata.is_dir() => Place::Folder,
        Ok(_) => Place::File,
        Err(_) => Place::Gone,
    }
}

/// `paths` are relative to `root`. `None` means that only a full scan can tell what is there.
pub(crate) fn apply(
    root: &Path,
    exclusions: &Exclusions,
    previous: &[Arc<Entry>],
    paths: &HashSet<PathBuf>,
    pace: Pace,
    cancelled: &(impl Fn() -> bool + Sync),
) -> Option<Outcome> {
    if paths.len() > MOST {
        return None;
    }
    // The folder of a build mark just became one that is left out, or stopped being one.
    let mut paths: Vec<_> = paths.iter().map(|path| {
        let marked = path.file_name().is_some_and(|name| name.eq_ignore_ascii_case(BUILD_MARK));
        root.join(path.parent().filter(|parent| marked && *parent != Path::new("")).unwrap_or(path))
    }).collect();
    paths.sort_unstable();
    paths.dedup();
    let mut folders = HashMap::new();
    let mut listings = HashMap::new();
    let mut files = HashSet::new();
    let mut trees = HashSet::new();
    let mut fresh = Vec::new();
    for path in paths {
        if cancelled() {
            return None;
        }
        // A folder on the way may be gone as well, or lead somewhere else now.
        let above: Vec<_> = path.ancestors().skip(1).take_while(|above| *above != root && above.starts_with(root)).collect();
        let lost = above.into_iter().rev().find(|above| {
            *folders.entry(above.to_path_buf()).or_insert_with(|| look(above)) != Place::Folder
        });
        let changed = lost.unwrap_or(&path);
        let key = folder_key(changed);
        if ancestors(&key).any(|above| trees.contains(above)) {
            continue;
        }
        let place = look(changed);
        let known = crate::position(previous, changed).map(|index| &previous[index]);
        let excluded = exclusions.matches(changed, place != Place::File);
        if place == Place::Gone || excluded {
            match known {
                Some(entry) if entry.is_directory => { trees.insert(key); }
                Some(_) => { files.insert(key); }
                None => {}
            }
            continue;
        }
        let entry = read_entry(changed, place == Place::Folder, &mut listings)?;
        if place == Place::File {
            if known.is_some_and(|known| **known == *entry) {
                continue;
            }
            if known.is_some_and(|known| known.is_directory) { trees.insert(key); } else { files.insert(key); }
            fresh.push(entry);
        } else {
            fresh.extend(walk::walk_folder(entry, exclusions, pace, cancelled));
            trees.insert(key);
        }
    }
    if cancelled() {
        return None;
    }
    if files.is_empty() && trees.is_empty() {
        return Some(Outcome::Unchanged);
    }
    let mut updated = Vec::with_capacity(previous.len() + fresh.len());
    // Many files share one folder, and its text then has one address.
    let mut inside = HashMap::<*const u8, bool>::new();
    let mut own = String::new();
    for (index, entry) in previous.iter().enumerate() {
        if index.is_multiple_of(4096) && cancelled() {
            return None;
        }
        let (parent, name) = entry.path_key.directory_and_name(entry.name_key());
        let below = || ancestors(parent).any(|above| trees.contains(above));
        if !trees.is_empty() && match &entry.path_key {
            crate::path_key::PathKey::Shared(shared) => *inside.entry(shared.as_ptr()).or_insert_with(below),
            crate::path_key::PathKey::Full(_) => below(),
        } {
            continue;
        }
        own.clear();
        own.extend([parent, name, "/"]);
        if !(files.contains(&own) || trees.contains(&own)) {
            updated.push(entry.clone());
        }
    }
    updated.append(&mut fresh);
    // Nearly everything is in order, and this sort makes use of that.
    updated.sort_by(compare_entries);
    updated.dedup();
    if updated == previous {
        return Some(Outcome::Unchanged);
    }
    Some(Outcome::Changed(updated))
}

/// `d:/a/b/` gives `d:/`, `d:/a/` and `d:/a/b/`.
fn ancestors(folder: &str) -> impl Iterator<Item = &str> {
    folder.match_indices('/').map(|(index, _)| &folder[..=index])
}

type Names = HashMap<String, OsString>;

/// Takes the name from the folder, because a notice may spell it differently.
fn read_entry(path: &Path, directory: bool, listings: &mut HashMap<PathBuf, Names>) -> Option<Arc<Entry>> {
    let parent = path.parent()?;
    if !listings.contains_key(parent) {
        let names = fs::read_dir(parent).and_then(|items| items.map(|item| {
            let name = item?.file_name();
            Ok((name.to_string_lossy().to_lowercase(), name))
        }).collect::<io::Result<Names>>()).ok()?;
        listings.insert(parent.to_owned(), names);
    }
    let name = listings[parent].get(&path.file_name()?.to_string_lossy().to_lowercase())?.clone();
    let metadata = fs::symlink_metadata(path).ok()?;
    let key = folder::normalized_parent_key(parent);
    Some(folder::entry_with_parent_key(&Arc::from(parent), Some(&key), name, directory, Metadata::from(&metadata)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scope::{AutomaticScope, Rules};

    struct Drive {
        temp: tempfile::TempDir,
        exclusions: Exclusions,
        list: Vec<Arc<Entry>>,
    }

    impl Drive {
        fn new(files: &[&str]) -> Self {
            let temp = tempfile::tempdir().unwrap();
            let scope = AutomaticScope { drives: vec![temp.path().into()], ..Default::default() };
            let exclusions = Exclusions::new(&["**/node_modules/**".into()]).unwrap().with_rules(Rules::new(&scope));
            let mut drive = Self { temp, exclusions, list: Vec::new() };
            files.iter().for_each(|file| drive.write(file));
            drive.list = drive.scan();
            drive
        }

        fn path(&self, path: &str) -> PathBuf {
            self.temp.path().join(path)
        }

        fn write(&self, file: &str) {
            fs::create_dir_all(self.path(file).parent().unwrap()).unwrap();
            fs::write(self.path(file), file).unwrap();
        }

        fn scan(&self) -> Vec<Arc<Entry>> {
            walk::walk(self.temp.path(), &self.exclusions, Pace::Quiet, &[], &|| false, |_| {}).0
        }

        /// Applies the notices and compares the list with a full scan.
        #[track_caller]
        fn check(&mut self, paths: &[&str]) -> bool {
            let paths = paths.iter().map(PathBuf::from).collect();
            let outcome = apply(self.temp.path(), &self.exclusions, &self.list, &paths, Pace::Quiet, &|| false).unwrap();
            let changed = matches!(outcome, Outcome::Changed(_));
            if let Outcome::Changed(list) = outcome {
                self.list = list;
            }
            assert_eq!(self.list, self.scan());
            changed
        }
    }

    #[test]
    fn folders_and_files_follow_every_kind_of_change() {
        let mut drive = Drive::new(&["a/one.txt", "a/deep/two.txt", "ab/three.txt", "b/four.txt"]);
        drive.write("a/five.txt");
        drive.write("new/deep/six.txt");
        assert!(drive.check(&["a/five.txt", "new", "new/deep", "new/deep/six.txt"]));
        fs::rename(drive.path("a"), drive.path("Moved")).unwrap();
        // The second notice still names the old folder.
        assert!(drive.check(&["a", "Moved", "a/deep/two.txt"]));
        fs::remove_dir_all(drive.path("Moved")).unwrap();
        assert!(drive.check(&["Moved/deep/two.txt"]));
        fs::rename(drive.path("b/four.txt"), drive.path("b/FOUR.txt")).unwrap();
        assert!(drive.check(&["b/four.txt", "b/FOUR.txt"]));
        fs::remove_file(drive.path("ab/three.txt")).unwrap();
        fs::create_dir(drive.path("ab/three.txt")).unwrap();
        assert!(drive.check(&["ab/three.txt"]));
        assert!(!drive.check(&["b/FOUR.txt", "was/here/for/a/moment.tmp"]));
    }

    #[test]
    fn left_out_folders_stay_out_and_marked_ones_leave() {
        let mut drive = Drive::new(&["app/src/main.rs", "app/target/debug/app.exe"]);
        drive.write("app/node_modules/x/index.js");
        drive.write("app/.venv/lib.py");
        assert!(!drive.check(&["app/node_modules", "app/node_modules/x/index.js", "app/.venv", "app/.venv/lib.py"]));
        drive.write("app/target/CACHEDIR.TAG");
        assert!(drive.check(&["app/target/CACHEDIR.TAG"]));
        assert_eq!(drive.list.len(), 3);
        fs::rename(drive.path("app/src"), drive.path("app/.src")).unwrap();
        assert!(drive.check(&["app/src", "app/.src"]));
        fs::rename(drive.path("app/.src"), drive.path("app/src")).unwrap();
        assert!(drive.check(&["app/src", "app/.src"]));
    }
}
