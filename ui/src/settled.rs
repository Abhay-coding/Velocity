//! Keeps the list of search results right after Velocity renamed or deleted files, until the index knows as well.
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

use velocity_core::index_provider::{NameSpan, SearchResults};

use crate::{archive_label, file_icon_category, locations, SearchState};

/// An old path and the new one, or none when the item is gone.
pub(crate) type Change = (PathBuf, Option<PathBuf>);

enum Fate {
    Same,
    Gone,
    Now(PathBuf),
}

struct Changes<'a>(HashMap<&'a Path, Option<&'a Path>>);

impl<'a> Changes<'a> {
    fn new(changes: &'a [Change]) -> Self {
        Self(changes.iter().map(|(old, new)| (old.as_path(), new.as_deref())).collect())
    }

    /// What is in a renamed or deleted folder, or in such an archive, goes with it.
    fn fate(&self, path: &Path) -> Fate {
        for above in path.ancestors() {
            match self.0.get(above) {
                Some(Some(new)) if above == path => return Fate::Now(new.to_path_buf()),
                Some(Some(new)) => return path.strip_prefix(above).map_or(Fate::Same, |rest| Fate::Now(new.join(rest))),
                Some(None) => return Fate::Gone,
                None => {}
            }
        }
        Fate::Same
    }
}

fn name_of(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

impl SearchState {
    /// The marked results in the order they were marked, or else the one at the cursor.
    pub(crate) fn chosen(&self, cursor: Option<&Path>) -> Vec<PathBuf> {
        if self.marks.count() == 0 {
            return cursor.map(Path::to_path_buf).into_iter().collect();
        }
        let few = self.marks.count() < self.paths.len() / 4;
        let shown: HashSet<_> = self.paths.iter().map(PathBuf::as_path).filter(|path| !few || self.marks.contains(path)).collect();
        self.marks.paths(|path| shown.contains(path), cursor)
    }

    /// A result that is no longer listed must not stay chosen out of sight.
    pub(crate) fn keep_shown_marks(&mut self) {
        if self.marks.count() > 0 {
            let shown: HashSet<_> = self.paths.iter().map(PathBuf::as_path).collect();
            self.marks.retain(|path| shown.contains(path));
        }
    }

    /// Applies finished changes to the list. Returns where the selection is now, or nothing when no row changed.
    pub(crate) fn settle(&mut self, changes: &[Change], selected: Option<usize>) -> Option<Option<usize>> {
        let known = Changes::new(changes);
        let fates: Vec<_> = self.paths.iter().map(|path| known.fate(path)).collect();
        if fates.iter().all(|fate| matches!(fate, Fate::Same)) {
            return None;
        }
        let suggestions = !self.highlights.is_empty();
        let mut highlights = std::mem::take(&mut self.highlights).into_iter();
        let rows = std::mem::take(&mut self.page).into_iter().zip(std::mem::take(&mut self.paths));
        let mut now = selected;
        for (index, ((mut row, path), fate)) in rows.zip(fates).enumerate() {
            let mut spans = if suggestions { highlights.next() } else { None };
            let path = match fate {
                Fate::Same => path,
                Fate::Gone => {
                    self.archives.remove(&path);
                    self.removed += 1;
                    self.total = self.total.map(|total| total.saturating_sub(1));
                    if selected.is_some_and(|at| index < at) {
                        now = now.map(|at| at - 1);
                    }
                    continue;
                }
                Fate::Now(new) => {
                    let mut name = name_of(&new);
                    if let Some(archive) = self.archives.remove(&path) {
                        let archive = match known.fate(&archive) { Fate::Now(new) => new, _ => archive };
                        name = archive_label(&archive) + &name;
                        self.archives.insert(new.clone(), archive);
                    }
                    if row.name != name.as_str() {
                        // The highlights belong to the old name.
                        spans = spans.map(|_| vec![NameSpan { text: name.clone(), matched: false }]);
                        row.name = name.into();
                    }
                    row.category = file_icon_category(&new).into();
                    row.path = new.to_string_lossy().as_ref().into();
                    new
                }
            };
            row.id = self.page.len() as i32;
            row.location = path.parent().unwrap_or(&path).to_string_lossy().as_ref().into();
            row.place = Default::default();
            self.page.push(row);
            self.paths.push(path);
            self.highlights.extend(spans);
        }
        locations::label_locations(&mut self.page, &self.paths);
        self.marks.follow(|path| match known.fate(path) {
            Fate::Same => Some(path.to_path_buf()),
            Fate::Gone => None,
            Fate::Now(new) => Some(new),
        });
        Some(now.filter(|_| !self.paths.is_empty()).map(|at| at.min(self.paths.len() - 1)))
    }

    /// Brings an answer up to date that may be older than the last renames and deletes.
    /// Returns the places of the rows that left it.
    pub(crate) fn catch_up(&self, results: &mut SearchResults) -> Vec<usize> {
        let mut gone = Vec::new();
        if self.settled.is_empty() {
            return gone;
        }
        let batches: Vec<_> = self.settled.iter().map(|batch| Changes::new(batch)).collect();
        let mut place = 0;
        results.results.retain_mut(|row| {
            place += 1;
            for known in &batches {
                let new = match known.fate(&row.path) {
                    Fate::Same => continue,
                    Fate::Gone => {
                        gone.push(place - 1);
                        return false;
                    }
                    Fate::Now(new) => new,
                };
                let name = name_of(&new);
                if name != row.name && !row.suggested_name.is_empty() {
                    row.suggested_name = vec![NameSpan { text: name.clone(), matched: false }];
                }
                if let Some(archive) = &mut row.archive {
                    if let Fate::Now(new) = known.fate(archive) { *archive = new; }
                }
                (row.name, row.path) = (name, new);
            }
            true
        });
        results.total_count = results.total_count.map(|total| total.saturating_sub(gone.len()));
        gone
    }
}

/// How many of the rows that left a page stood before the end of its first `kept` rows.
pub(crate) fn before(gone: &[usize], kept: usize) -> usize {
    gone.iter().enumerate().take_while(|(count, place)| **place < kept + count).count()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::SearchResultItem;
    use velocity_core::SearchResult;

    fn state(paths: &[&str]) -> SearchState {
        let mut state = SearchState { total: Some(paths.len() + 10), ..Default::default() };
        for (id, path) in paths.iter().enumerate() {
            let path = PathBuf::from(path);
            state.page.push(SearchResultItem {
                id: id as i32,
                name: name_of(&path).into(),
                path: path.to_string_lossy().as_ref().into(),
                ..Default::default()
            });
            state.paths.push(path);
        }
        state
    }

    fn listed(state: &SearchState) -> Vec<String> {
        assert!(state.page.iter().zip(&state.paths).enumerate().all(|(id, (row, path))| {
            row.id == id as i32 && Path::new(row.path.as_str()) == path && row.name.ends_with(&name_of(path))
        }));
        assert_eq!(state.page.len(), state.paths.len());
        state.paths.iter().map(|path| path.display().to_string()).collect()
    }

    fn change(old: &str, new: Option<&str>) -> Change {
        (old.into(), new.map(PathBuf::from))
    }

    #[test]
    fn a_folder_takes_what_is_in_it_along() {
        let mut state = state(&[r"C:\a", r"C:\a\one.txt", r"C:\ab\two.txt", r"C:\a\deep\three.txt", r"C:\z.txt"]);
        for at in [3, 2, 1] {
            let path = state.paths[at].clone();
            state.marks.insert(&path);
        }
        assert_eq!(state.settle(&[change(r"C:\a", Some(r"C:\b"))], Some(3)), Some(Some(3)));
        assert_eq!(listed(&state), [r"C:\b", r"C:\b\one.txt", r"C:\ab\two.txt", r"C:\b\deep\three.txt", r"C:\z.txt"]);
        // The marks keep their order, which numbers files when they are renamed together.
        let marked = |state: &SearchState| state.chosen(None).iter().map(|path| path.display().to_string()).collect::<Vec<_>>();
        assert_eq!(marked(&state), [r"C:\b\deep\three.txt", r"C:\ab\two.txt", r"C:\b\one.txt"]);
        assert_eq!((state.total, state.removed), (Some(15), 0));
        assert_eq!(state.page[1].location, r"C:\b");

        assert_eq!(state.settle(&[change(r"C:\b", None)], Some(4)), Some(Some(1)));
        assert_eq!(listed(&state), [r"C:\ab\two.txt", r"C:\z.txt"]);
        assert_eq!(marked(&state), [r"C:\ab\two.txt"]);
        assert_eq!((state.total, state.removed), (Some(12), 3));
        assert_eq!(state.settle(&[change(r"C:\else", None)], Some(1)), None);
        assert_eq!(state.settle(&[change(r"C:\z.txt", None)], Some(1)), Some(Some(0)));
        assert_eq!(state.settle(&[change(r"C:\ab\two.txt", None)], Some(0)), Some(None));
    }

    #[test]
    fn names_in_archives_and_highlights_follow_a_rename() {
        let mut state = state(&[r"C:\trip.zip", r"C:\trip.zip\day.jpg", r"C:\other.txt"]);
        state.archives.insert(r"C:\trip.zip\day.jpg".into(), r"C:\trip.zip".into());
        state.page[1].name = "trip.zip › day.jpg".into();
        let span = |text: &str| vec![NameSpan { text: text.into(), matched: true }];
        state.highlights = vec![span("trip.zip"), span("day.jpg"), span("other.txt")];
        state.settle(&[change(r"C:\trip.zip", Some(r"C:\tour.zip"))], None).unwrap();
        assert_eq!(listed(&state), [r"C:\tour.zip", r"C:\tour.zip\day.jpg", r"C:\other.txt"]);
        assert_eq!(state.page[1].name, "tour.zip › day.jpg");
        assert_eq!(state.archives[Path::new(r"C:\tour.zip\day.jpg")], Path::new(r"C:\tour.zip"));
        let shown: Vec<_> = state.highlights.iter().map(|spans| (spans[0].text.as_str(), spans[0].matched)).collect();
        assert_eq!(shown, [("tour.zip", false), ("tour.zip › day.jpg", false), ("other.txt", true)]);
        state.settle(&[change(r"C:\tour.zip", None)], None).unwrap();
        assert!(state.archives.is_empty() && state.highlights.len() == 1);
    }

    pub(crate) fn found(paths: &[&str]) -> SearchResults {
        SearchResults {
            results: paths.iter().map(|path| SearchResult {
                name: name_of(Path::new(path)),
                previous_name: None,
                event: None,
                suggested_name: Vec::new(),
                path: path.into(),
                size: None,
                modified: None,
                extension: None,
                is_directory: false,
                archive: None,
            }).collect(),
            snapshot_revision: Some(1),
            total_count: Some(20),
            query_time_ms: 0,
            partial: true,
            observed: Vec::new(),
        }
    }

    #[test]
    fn an_older_answer_cannot_bring_back_what_changed() {
        let settled = vec![vec![change(r"C:\a", Some(r"C:\b")), change(r"C:\2", None)], vec![change(r"C:\b", Some(r"C:\c")), change(r"C:\4", None)]];
        let state = SearchState { settled, ..Default::default() };
        let mut page = found(&[r"C:\a", r"C:\2", r"C:\3", r"C:\4", r"C:\a\x", r"C:\6"]);
        let gone = state.catch_up(&mut page);
        assert_eq!(gone, [1, 3]);
        assert_eq!(page.total_count, Some(18));
        let left: Vec<_> = page.results.iter().map(|row| (row.name.as_str(), row.path.to_str().unwrap())).collect();
        assert_eq!(left, [("c", r"C:\c"), ("3", r"C:\3"), ("x", r"C:\c\x"), ("6", r"C:\6")]);
        // Only rows that stood before the end of the kept ones move the next page.
        assert_eq!([0, 1, 2, 3, 4].map(|kept| before(&gone, kept)), [0, 0, 1, 2, 2]);
    }

    /// Deleting rows and then asking for the next page gives every file exactly once.
    #[test]
    fn pages_stay_complete_after_deletes() {
        let all: Vec<_> = (0..40).map(|at| format!(r"C:\file {at:02}")).collect();
        let page = |from: usize| all[from.min(40)..(from + 10).min(40)].iter().map(String::as_str).collect::<Vec<_>>();
        for deleted in [vec![], vec![0], vec![9], vec![2, 3, 9], (0..10).collect()] {
            let mut state = state(&page(0));
            let mut gone: Vec<_> = deleted.iter().map(|&at: &usize| change(&all[at], None)).collect();
            state.settle(&gone, None);
            // The next page is on its way when one more file goes.
            let offset = state.page.len() + state.removed;
            assert_eq!(offset, 10);
            let late = [change(&all[8], None), change(&all[14], None)];
            state.settled.push(late.to_vec());
            state.settle(&late, None);
            gone.extend(late);
            let mut next = found(&page(offset));
            let removed = state.catch_up(&mut next);
            state.paths.extend(next.results.into_iter().map(|row| row.path));
            state.removed += removed.len();
            assert_eq!(state.paths.len() + state.removed, 20);
            let expected: Vec<_> = all[..20].iter().map(PathBuf::from).filter(|path| gone.iter().all(|(old, _)| old != path)).collect();
            assert_eq!(state.paths, expected);
        }
    }

    #[test]
    #[ignore = "measures the time of actions on results, run it alone with --release"]
    fn result_selection_speed() {
        use std::time::Instant;
        let time = |mut act: Box<dyn FnMut() + '_>, rounds: usize| {
            let mut times: Vec<_> = (0..rounds).map(|_| { let started = Instant::now(); act(); started.elapsed() }).collect();
            times.sort_unstable();
            times[rounds / 2].as_secs_f64() * 1e6
        };
        for count in [1, 100, 1000, 10_000, 50_000] {
            let paths: Vec<_> = (0..count).map(|at| format!(r"C:\Users\Someone\Documents\Folder {}\Report {at:05}.docx", at % 97)).collect();
            let mut state = state(&paths.iter().map(String::as_str).collect::<Vec<_>>());
            let one = state.chosen(Some(&state.paths[count - 1].clone())).len();
            assert_eq!(one, 1);
            state.marks = state.paths.clone().into();
            // How it was done before: every marked path looked through all rows. For 50,000 that takes minutes.
            let before = |act: Box<dyn FnMut() + '_>| if count > 10_000 { f64::NAN } else { time(act, 1) };
            let old = before(Box::new(|| {
                let found = state.marks.paths(|path| state.paths.iter().any(|item| item == path), None);
                assert_eq!(found.len(), count);
            }));
            let new = time(Box::new(|| assert_eq!(state.chosen(None).len(), count)), 5);
            assert_eq!(state.chosen(None), state.paths);
            let mut marks = state.marks.clone();
            let old_keep = before(Box::new(|| marks.retain(|path| state.paths.iter().any(|item| item == path))));
            let new_keep = time(Box::new(|| state.keep_shown_marks()), 5);
            let half: Vec<Change> = state.paths.iter().step_by(2).map(|path| (path.clone(), None)).collect();
            let started = Instant::now();
            state.settle(&half, Some(0)).unwrap();
            let settle = started.elapsed().as_secs_f64() * 1e6;
            assert_eq!(state.paths.len(), count / 2);
            println!("results,{count},chosen_before={old:.1}us,chosen={new:.1}us,refresh_before={old_keep:.1}us,refresh={new_keep:.1}us,delete_half={settle:.1}us");
        }
    }
}
