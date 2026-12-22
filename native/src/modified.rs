use std::{
    collections::hash_map::DefaultHasher,
    fs,
    hash::{Hash, Hasher},
    sync::Arc,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use chrono::{DateTime, Local};
use velocity_core::{
    date_filter::DateRange,
    index_provider::{SearchQuery, SearchResults},
    VelocityError, VelocityResult,
};

use crate::{query::Term, Entry};

pub(crate) async fn search(
    terms: &[Term],
    ranges: &[DateRange],
    entries: &[Arc<Entry>],
    revision: u64,
    query: &SearchQuery,
    started: Instant,
) -> VelocityResult<SearchResults> {
    let ranges: Arc<[DateRange]> = Arc::from(ranges);
    let mut fingerprint = DefaultHasher::new();
    revision.hash(&mut fingerprint);
    let mut page = Vec::new();
    let mut total = 0;
    let mut pending = Vec::with_capacity(64);
    for chunk in entries.chunks(4096) {
        for entry in chunk {
            if terms
                .iter()
                .all(|term| term.matches(entry))
            {
                pending.push(entry.clone());
                if pending.len() == 64 {
                    for (entry, modified) in
                        inspect(std::mem::take(&mut pending), ranges.clone()).await?
                    {
                        record(
                            &mut page,
                            &mut total,
                            &mut fingerprint,
                            query,
                            &entry,
                            modified,
                        );
                    }
                }
            }
        }
        tokio::task::yield_now().await;
    }
    if !pending.is_empty() {
        for (entry, modified) in inspect(pending, ranges).await? {
            record(
                &mut page,
                &mut total,
                &mut fingerprint,
                query,
                &entry,
                modified,
            );
        }
    }
    if query.newest_first {
        page.sort_by_key(|item| std::cmp::Reverse(item.modified));
        page = page.into_iter().skip(query.offset).take(query.max_results).collect();
    }
    Ok(SearchResults {
        partial: query.offset.saturating_add(page.len()) < total,
        results: page,
        snapshot_revision: Some(fingerprint.finish()),
        total_count: Some(total),
        query_time_ms: started.elapsed().as_millis() as u64,
        observed: Vec::new(),
    })
}

async fn inspect(
    entries: Vec<Arc<Entry>>,
    ranges: Arc<[DateRange]>,
) -> VelocityResult<Vec<(Arc<Entry>, SystemTime)>> {
    tokio::task::spawn_blocking(move || {
        entries
            .into_iter()
            .filter_map(|entry| {
                let metadata = fs::symlink_metadata(entry.parent.join(&entry.name)).ok()?;
                if metadata.file_type().is_symlink() || metadata.is_dir() != entry.is_directory {
                    return None;
                }
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    if metadata.file_attributes() & 0x400 != 0 {
                        return None;
                    }
                }
                let time = metadata.modified().ok()?;
                let date = DateTime::<Local>::from(time).date_naive();
                ranges
                    .iter()
                    .all(|range| range.contains(date))
                    .then_some((entry, time))
            })
            .collect()
    })
    .await
    .map_err(|error| VelocityError::IndexProvider(error.to_string()))
}

fn record(
    page: &mut Vec<velocity_core::SearchResult>,
    total: &mut usize,
    fingerprint: &mut DefaultHasher,
    query: &SearchQuery,
    entry: &Entry,
    modified: SystemTime,
) {
    entry.parent.hash(fingerprint);
    entry.name.hash(fingerprint);
    if query.newest_first || (*total >= query.offset && page.len() < query.max_results) {
        let mut result = entry.result();
        result.modified = modified
            .duration_since(UNIX_EPOCH)
            .ok()
            .map(|time| time.as_secs());
        page.push(result);
    }
    *total += 1;
}
