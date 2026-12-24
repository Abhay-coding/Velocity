use std::path::Path;

use velocity_core::{
    error::{VelocityError, VelocityResult},
    index_provider::{SearchResult, SearchResults},
};

pub(crate) fn latest_pdf_request(text: &str) -> bool {
    let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ").to_ascii_lowercase();
    matches!(
        normalized.as_str(),
        "pdf i last downloaded" | "last pdf i downloaded" | "last downloaded pdf"
            | "latest downloaded pdf" | "most recent downloaded pdf" | "latest pdf in downloads"
            | "last pdf in downloads" | "most recent pdf in downloads"
    )
}

pub(crate) fn latest_downloaded_pdf() -> VelocityResult<SearchResults> {
    let folder = crate::workspace::downloads_address()
        .ok_or_else(|| VelocityError::IndexProvider("Windows Downloads folder unavailable".into()))?;
    newest_pdf(&folder).map_err(|err| VelocityError::IndexProvider(format!("Cannot read Downloads: {err}")))
}

fn newest_pdf(folder: &Path) -> std::io::Result<SearchResults> {
    let started = std::time::Instant::now();
    let mut newest = None;
    for entry in std::fs::read_dir(folder)? {
        let entry = entry?;
        let path = entry.path();
        if !path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("pdf")) {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let created = meta.created().or_else(|_| meta.modified())?;
        if newest.as_ref().is_none_or(|(time, _, _)| created > *time) {
            newest = Some((created, path, meta));
        }
    }
    let results: Vec<_> = newest.into_iter().map(|(_, path, meta)| SearchResult {
        name: path.file_name().unwrap_or_default().to_string_lossy().into_owned(),
        path,
        previous_name: None,
        event: None,
        suggested_name: vec![],
        size: Some(meta.len()),
        modified: meta.modified().ok().and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs()),
        extension: Some("pdf".into()),
        is_directory: false,
        archive: None,
    }).collect();
    Ok(SearchResults {
        total_count: Some(results.len()),
        results,
        snapshot_revision: None,
        partial: false,
        observed: vec![],
        query_time_ms: started.elapsed().as_millis() as u64,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn searches_the_downloads_directory_for_the_last_pdf() {
        assert!(super::latest_pdf_request(" PDF I last downloaded "));
        assert!(!super::latest_pdf_request("pdf invoice"));
        let folder = tempfile::tempdir().unwrap();
        std::fs::create_dir(folder.path().join("folder.pdf")).unwrap();
        std::fs::write(folder.path().join("draft.pdf.part"), b"").unwrap();
        assert!(super::newest_pdf(folder.path()).unwrap().results.is_empty());
        std::fs::write(folder.path().join("old.pdf"), b"").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));
        std::fs::write(folder.path().join("latest.PDF"), b"").unwrap();
        let page = super::newest_pdf(folder.path()).unwrap();
        assert_eq!(page.results.len(), 1);
        assert_eq!(page.results[0].name, "latest.PDF");
    }
}
