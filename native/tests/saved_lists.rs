#![cfg(windows)]
//! The list of a folder is saved, shown at the next start, and then checked against the disk.

use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use velocity_core::{index_provider::SearchQuery, IndexProvider};
use velocity_native::{FolderProvider, RootState};

struct Place(PathBuf);

impl Place {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("velocity-saved-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(path.join("files")).unwrap();
        Self(path)
    }

    fn files(&self) -> PathBuf {
        self.0.join("files")
    }

    fn write(&self, name: &str) {
        let path = self.files().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, name).unwrap();
    }

    fn provider(&self, exclusions: &[&str]) -> FolderProvider {
        let exclusions: Vec<_> = exclusions.iter().map(|pattern| pattern.to_string()).collect();
        FolderProvider::new(vec![self.files()], &exclusions).unwrap().with_saved_lists(self.0.join("lists"))
    }

    fn lists(&self) -> Vec<PathBuf> {
        fs::read_dir(self.0.join("lists")).into_iter().flatten().flatten().map(|entry| entry.path()).collect()
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

async fn all(provider: &FolderProvider, folder: &Path) -> BTreeSet<String> {
    let query = SearchQuery {
        scope: None, text: String::new(), roots: Vec::new(), rank: Default::default(), only: None, close: 0,
        inside: false, kind: Default::default(), offset: 0, max_results: 5000,
    };
    provider.search(query).await.unwrap().results.into_iter()
        .map(|row| format!("{} {:?} {:?}", row.path.strip_prefix(folder).unwrap().display(), row.size, row.modified)).collect()
}

/// Start, and return what can be searched first and what can be searched in the end.
async fn start(place: &Place, exclusions: &[&str]) -> (BTreeSet<String>, BTreeSet<String>, FolderProvider) {
    let provider = Arc::new(place.provider(exclusions));
    let scan = tokio::spawn({
        let provider = provider.clone();
        async move { provider.initialize().await.unwrap() }
    });
    while !provider.status().searchable {
        tokio::time::sleep(Duration::from_micros(50)).await;
    }
    let first = all(&provider, &place.files()).await;
    scan.await.unwrap();
    let last = all(&provider, &place.files()).await;
    assert!(!provider.status().scanning && provider.status().roots[0].state == RootState::Ready);
    (first, last, Arc::into_inner(provider).unwrap())
}

#[tokio::test(flavor = "multi_thread")]
async fn the_next_start_shows_the_saved_list_and_then_the_truth() {
    let place = Place::new("next-start");
    // Enough folders that the scan takes longer than the first search.
    for folder in 0..150 {
        for file in 0..12 {
            place.write(&format!("Folder {folder}/Ärger {file}.txt"));
        }
    }
    // Windows may list a new folder with a slightly older date until somebody has opened it.
    start(&place, &[]).await;
    let (_, saved, _) = start(&place, &[]).await;
    assert_eq!((saved.len(), place.lists().len()), (150 * 13, 1));

    // Nothing changed: the same files, dates and sizes from the first moment on.
    let (first, last, _) = start(&place, &[]).await;
    assert_eq!((&first, &last), (&saved, &saved));

    // Changes made while Velocity was closed are found, and saved for the time after.
    place.write("New folder/new.txt");
    fs::remove_dir_all(place.files().join("Folder 3")).unwrap();
    fs::write(place.files().join("Folder 4/Ärger 1.txt"), "much longer than before").unwrap();
    let (first, changed, _) = start(&place, &[]).await;
    assert!(first == saved || first == changed);
    assert_eq!(changed.len(), 149 * 13 + 2);
    assert!(changed.iter().any(|row| row.starts_with(r"Folder 4\Ärger 1.txt Some(23)")));
    assert_eq!(start(&place, &[]).await.0, changed);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_list_that_does_not_fit_or_is_damaged_is_not_used() {
    let place = Place::new("damaged");
    place.write("keep.txt");
    place.write("private/secret.txt");
    start(&place, &[]).await;

    // Files that are excluded now must not show up from the old list.
    let (first, last, _) = start(&place, &["**/private/**"]).await;
    assert_eq!((first.len(), last.len()), (1, 1));

    let file = place.lists().pop().unwrap();
    let good = fs::read(&file).unwrap();
    for at in (0..good.len()).step_by(7) {
        let mut bad = good.clone();
        bad[at] ^= 0x41;
        fs::write(&file, &bad).unwrap();
        assert_eq!(start(&place, &["**/private/**"]).await.0, last, "damage at {at}");
    }
    for length in [0, 7, 40, good.len() - 1] {
        fs::write(&file, &good[..length]).unwrap();
        assert_eq!(start(&place, &["**/private/**"]).await.0, last, "cut at {length}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn removing_a_folder_deletes_its_list_and_a_missing_one_shows_nothing() {
    let place = Place::new("removed");
    place.write("keep.txt");
    let (_, _, provider) = start(&place, &[]).await;
    assert_eq!(place.lists().len(), 1);

    let away = place.0.join("moved away");
    fs::rename(place.files(), &away).unwrap();
    let missing = place.provider(&[]);
    missing.initialize().await.unwrap();
    assert_eq!((missing.status().searchable, missing.status().roots[0].state), (false, RootState::Unavailable));
    fs::rename(&away, place.files()).unwrap();

    provider.replace_roots(vec![place.0.clone()]).await.unwrap();
    assert!(place.lists().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_scan_that_is_interrupted_at_the_start_is_done_again() {
    let place = Place::new("interrupted");
    for folder in 0..150 {
        place.write(&format!("{folder}/file.txt"));
    }
    start(&place, &[]).await;
    place.write("later.txt");
    let other = place.0.join("other");
    fs::create_dir(&other).unwrap();
    let provider = Arc::new(FolderProvider::new(vec![place.files(), other.clone()], &[]).unwrap().with_saved_lists(place.0.join("lists")));
    let monitor = provider.start_monitor();
    while !provider.status().searchable {
        tokio::time::sleep(Duration::from_micros(50)).await;
    }
    provider.set_root_paused(&other, true).unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while !all(&provider, &place.files()).await.iter().any(|row| row.starts_with("later.txt")) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.expect("the folder is scanned again");
    provider.shutdown().await.unwrap();
    monitor.await.unwrap();
}
