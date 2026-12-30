//! Times how long whole drives take until they can be searched, and what watching them costs afterwards.
//! Prints counts and times, never names. `drive_bench <all|usual> <seconds to watch> <drive>...`

use std::{path::PathBuf, sync::Arc, time::{Duration, Instant}};

use velocity_core::{index_provider::SearchQuery, IndexProvider};
use velocity_native::{AutomaticScope, FolderProvider};

#[tokio::main]
async fn main() {
    let mut args = std::env::args_os().skip(1);
    let usual = args.next().is_some_and(|which| which == "usual");
    let seconds = args.next().and_then(|seconds| seconds.to_str()?.parse().ok()).unwrap_or(30);
    let excluded = if usual { velocity_core::Config::default().excludes.patterns } else { vec!["**/$Recycle.Bin/**".into()] };
    let drives: Vec<_> = args.map(PathBuf::from).collect();
    let mut provider = FolderProvider::new(drives.clone(), &excluded).unwrap();
    if usual {
        provider = provider.with_automatic_scope(&AutomaticScope { drives, ..Default::default() });
    }
    let provider = Arc::new(provider);
    let started = Instant::now();
    let watch = provider.start_monitor();
    while { let status = provider.status(); !status.searchable || status.scanning } {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    let status = provider.status();
    println!("{} entries after {} ms", status.indexed_entries, started.elapsed().as_millis());
    for root in &status.roots {
        println!("{:?}, {} entries, {} skipped", root.state, root.entries, root.skipped);
    }
    for text in ["a", "report", "zq xv"] {
        let started = Instant::now();
        let found = provider.search(SearchQuery::new(text, 1000)).await.unwrap();
        println!("search of {} letters: {} of {:?} in {} ms", text.len(), found.results.len(), found.total_count, started.elapsed().as_millis());
    }
    println!("watching");
    let (mut seen, mut scanning, mut published) = (status.revision, 0, 0);
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(seconds) {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let status = provider.status();
        scanning += u32::from(status.scanning);
        published += u32::from(status.revision != seen);
        seen = status.revision;
    }
    println!("watched {seconds} s: {published} updates, scanning for {} ms", scanning * 100);
    watch.abort();
}
