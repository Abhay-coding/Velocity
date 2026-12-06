use std::path::Path;

use chrono::{Datelike, Days, NaiveDate};
use velocity_core::date_filter::DateRange;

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
