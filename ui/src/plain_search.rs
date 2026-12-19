use std::path::Path;

use chrono::{Datelike, Days, NaiveDate};
use velocity_core::date_filter::DateRange;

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

pub(crate) struct Translation {
    pub expression: String,
    pub dates: DateRange,
}

pub(crate) fn translate(
    text: &str,
    scope: Option<&Path>,
    today: impl FnOnce() -> NaiveDate,
) -> Option<Result<Translation, &'static str>> {
    let text = text.trim();
    // ASCII case folding preserves byte positions in folder names.
    let lower = text.to_ascii_lowercase();
    let prefix = ["show me ", "find "]
        .into_iter()
        .find(|prefix| lower.starts_with(*prefix))
        .map_or(0, str::len);
    let lower = &lower[prefix..];
    let text = &text[prefix..];
    if text.starts_with('"') {
        return None;
    }
    let (kind, tail) = lower.split_once(" in ")?;
    if !tail.contains(" modified ") && !tail.ends_with(" modified") {
        return None;
    }
    let kind_filter = match kind {
        "pdfs" | "pdf files" => "ext:pdf",
        "word documents" => "ext:doc;docx",
        "images" => "ext:jpg;jpeg;png;gif;webp;bmp;tif;tiff",
        "files" => "file:",
        "folders" => "folder:",
        _ => return Some(Err("Try PDFs, Word documents, images, files, or folders.")),
    };
    let Some((_, when)) = tail.rsplit_once(" modified ") else {
        return Some(Err("Add a date such as today, last week, or YYYY-MM-DD."));
    };
    let tail_start = lower.len() - tail.len();
    let folder = text[tail_start..tail_start + tail.len() - when.len() - " modified ".len()].trim();
    let folder = folder
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .unwrap_or(folder);
    if folder.is_empty() || folder.contains(['"', '\n', '\r']) {
        return Some(Err(
            "Give a folder name such as Downloads or use this project.",
        ));
    }
    let location = if folder.eq_ignore_ascii_case("this project") {
        match scope {
            Some(scope) => format!("in:\"{}\"", scope.display()),
            None => {
                return Some(Err(
                    "Choose Search here on a result to set the current project.",
                ))
            }
        }
    } else {
        format!("in:\"{folder}\"")
    };
    let Some(dates) = resolve_dates(when.trim(), today()) else {
        return Some(Err(
            "Use today, yesterday, this week, last week, this month, last month, or YYYY-MM-DD.",
        ));
    };
    Some(Ok(Translation {
        expression: format!("{kind_filter} {location} modified:{dates}"),
        dates,
    }))
}

pub(crate) fn resolve_dates(text: &str, today: NaiveDate) -> Option<DateRange> {
    let monday =
        || today.checked_sub_days(Days::new(today.weekday().num_days_from_monday().into()));
    let month_start = || today.with_day(1);
    let (from, through) = match text {
        "today" => (today, today),
        "yesterday" => {
            let yesterday = today.pred_opt()?;
            (yesterday, yesterday)
        }
        "this week" => (monday()?, today),
        "last week" => (
            monday()?.checked_sub_days(Days::new(7))?,
            monday()?.pred_opt()?,
        ),
        "this month" => (month_start()?, today),
        "last month" => {
            let last_day = month_start()?.pred_opt()?;
            (last_day.with_day(1)?, last_day)
        }
        _ => return DateRange::parse(text),
    };
    Some(DateRange { from, through })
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

    use super::*;

    #[test]
    fn resolves_local_calendar_boundaries_and_requires_unambiguous_dates() {
        let boundary = NaiveDate::from_ymd_opt(2024, 3, 1).unwrap();
        assert_eq!(
            resolve_dates("last month", boundary).unwrap().to_string(),
            "2024-02-01..2024-02-29"
        );
        assert_eq!(
            resolve_dates("this week", boundary).unwrap().to_string(),
            "2024-02-26..2024-03-01"
        );
        assert_eq!(
            resolve_dates("yesterday", boundary).unwrap().to_string(),
            "2024-02-29"
        );
        assert_eq!(
            resolve_dates("last week", boundary).unwrap().to_string(),
            "2024-02-19..2024-02-25"
        );
        for query in [
            "PDFs in Downloads modified 03/01/2024",
            "Videos in Downloads modified today",
            "PDFs in this project modified today",
        ] {
            assert!(matches!(translate(query, None, || boundary), Some(Err(_))));
        }
        assert!(translate("quarterly budget", None, || boundary).is_none());
        let translated = translate(
            "PDFs in \"Café Projects\" modified last month",
            None,
            || boundary,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            translated.expression,
            "ext:pdf in:\"Café Projects\" modified:2024-02-01..2024-02-29"
        );
    }
}
