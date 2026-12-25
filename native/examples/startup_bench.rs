//! Times how long a folder takes until it can be searched. Prints counts and times, never names.
//! `startup_bench <folder> [runs] [folder for saved lists]`

use std::{path::PathBuf, sync::Arc, time::{Duration, Instant}};

use velocity_core::IndexProvider;
use velocity_native::FolderProvider;

#[tokio::main]
async fn main() {
    let mut args = std::env::args_os().skip(1);
    let root = PathBuf::from(args.next().expect("supply a folder"));
    let runs = args.next().and_then(|runs| runs.to_str()?.parse().ok()).unwrap_or(3);
    let excluded = velocity_core::Config::default().excludes.patterns;
    let lists = args.next().map(PathBuf::from);
    for run in 1..=runs {
        let mut provider = FolderProvider::new(vec![root.clone()], &excluded).unwrap();
        if let Some(lists) = &lists {
            provider = provider.with_saved_lists(lists.clone());
        }
        let provider = Arc::new(provider);
        let started = Instant::now();
        let scan = tokio::spawn({
            let provider = provider.clone();
            async move { provider.initialize().await.unwrap() }
        });
        while !provider.status().searchable {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let searchable = started.elapsed().as_millis();
        while provider.status().scanning {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let checked = started.elapsed().as_millis();
        scan.await.unwrap();
        let status = provider.status();
        println!(
            "run {run}: {} entries, {} skipped, searchable after {searchable} ms, checked after {checked} ms, saved after {} ms",
            status.indexed_entries, status.roots[0].skipped, started.elapsed().as_millis()
        );
    }
}
