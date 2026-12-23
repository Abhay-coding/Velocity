//! Turns everyday phrases into the same filters people can type.
//!
//! Every rule is a fixed local pattern. Nothing here learns, guesses from other
//! files or leaves the computer. A phrase that is not clearly a request stays an
//! ordinary filename search.

use std::{ops::Range, path::Path};

use chrono::NaiveDate;

use crate::{
    date_filter::DateRange,
    file_kind::FileKind,
    query_syntax::{filter, tokenize, Operator},
    size_filter::SizeRange,
};

pub struct Context<'a> {
    pub today: NaiveDate,
    /// What "this folder" means right now.
    pub folder: Option<&'a Path>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    pub span: Range<usize>,
    pub filter: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reading {
    /// Phrases that became filters, in the order they were typed.
    pub parts: Vec<Part>,
    /// Words that still have to be in the filename.
    pub words: Vec<String>,
    /// The phrase is clearly a request. Otherwise only offer it as a suggestion.
    pub certain: bool,
}

impl Reading {
    pub fn expression(&self) -> String {
        self.without(usize::MAX)
    }

    /// The same request with one filter removed.
    pub fn without(&self, part: usize) -> String {
        let filters = self.parts.iter().enumerate().filter(|(index, _)| *index != part).map(|(_, part)| part.filter.as_str());
        self.words.iter().map(String::as_str).chain(filters).collect::<Vec<_>>().join(" ")
    }
}

const LOCATIONS: [&str; 7] = ["downloads", "documents", "desktop", "pictures", "music", "videos", "onedrive"];
const VERBS: [&[&str]; 10] = [
    &["show", "me"], &["find", "me"], &["give", "me"], &["search", "for"], &["look", "for"],
    &["where", "are"], &["where", "is"], &["show"], &["find"], &["list"],
];
const FILLERS: [&str; 8] = ["all", "my", "the", "any", "some", "every", "of", "that"];
const CHANGED: [&str; 7] = ["modified", "changed", "edited", "updated", "saved", "dated", "created"];

struct Word<'a> {
    raw: &'a str,
    text: String,
    span: Range<usize>,
    quoted: bool,
}

struct Match {
    words: usize,
    filter: String,
    /// Two points make a request on their own. One needs company.
    points: u32,
}

fn found(words: usize, points: u32, filter: String) -> Option<Match> {
    Some(Match { words, filter, points })
}

pub fn read(text: &str, context: &Context) -> Option<Reading> {
    let (tokens, open_quote) = tokenize(text);
    if open_quote || tokens.is_empty() || tokens.len() > 24 {
        return None;
    }
    let words: Vec<_> = tokens.iter().map(|token| {
        let raw = &text[token.span.clone()];
        Word {
            raw,
            text: token.text.trim_end_matches([',', '.', '?', '!']).to_ascii_lowercase(),
            span: token.span.clone(),
            quoted: token.quoted,
        }
    }).collect();
    let mut start = 0;
    let mut points = 0;
    if let Some(verb) = VERBS.iter().find(|verb| {
        words.len() > verb.len() && verb.iter().zip(&words).all(|(verb, word)| !word.quoted && *verb == word.text)
    }) {
        start = verb.len();
        points = 1;
    }
    let mut parts: Vec<Part> = Vec::new();
    let mut rest = Vec::new();
    let mut index = start;
    while index < words.len() {
        let after_kind = parts.last().is_some_and(|part| part.span.end == words[index.max(1) - 1].span.end);
        if let Some(hit) = matched(&words[index..], context, after_kind) {
            let end = words[index + hit.words - 1].span.end;
            points += hit.points;
            parts.push(Part { span: words[index].span.clone().start..end, filter: hit.filter });
            index += hit.words;
            continue;
        }
        let word = &words[index];
        // "called" introduces a name. Small words around filters carry no meaning.
        let introduces = matches!(word.text.as_str(), "called" | "named" | "titled") && index + 1 < words.len();
        if introduces { points += 2; }
        let filler = !word.quoted && FILLERS.contains(&word.text.as_str())
            && (index == start && points > 0
                || words.get(index + 1..).is_some_and(|next| !next.is_empty() && matched(next, context, false).is_some()));
        if !introduces && !filler { rest.push(word.raw.to_owned()); }
        index += 1;
    }
    if parts.is_empty() {
        return None;
    }
    // A sentence can only ask for one place, date range, size and order.
    for operator in ["in:", "modified:", "size:", "sort:", "type:"] {
        if parts.iter().filter(|part| part.filter.starts_with(operator)).count() > 1 {
            return None;
        }
    }
    Some(Reading { parts, words: rest, certain: points >= 2 })
}

fn matched(words: &[Word], context: &Context, after_filter: bool) -> Option<Match> {
    let first = words.first().filter(|word| !word.quoted)?;
    if first.text.contains([':', '\\', '/']) && !first.text.starts_with("c:") {
        return None;
    }
    content(words, after_filter)
        .or_else(|| size(words))
        .or_else(|| date(words, context.today))
        .or_else(|| place(words, context, after_filter))
        .or_else(|| kind(words))
        .or_else(|| order(words))
        .or_else(|| exclusion(words))
}

fn plain<'a>(words: &'a [Word], at: usize) -> &'a str {
    words.get(at).filter(|word| !word.quoted).map_or("", |word| word.text.as_str())
}

/// Skips a leading "the" or "my".
fn article(words: &[Word], at: usize) -> usize {
    at + usize::from(matches!(plain(words, at), "the" | "my" | "a" | "an" | "our"))
}

fn kind(words: &[Word]) -> Option<Match> {
    let by = |kind: FileKind| filter(Operator::Type, kind.name());
    let pair = (plain(words, 0), plain(words, 1));
    let files = matches!(pair.1, "files" | "documents" | "docs" | "file");
    if files {
        let filter = match pair.0 {
            "word" => Some("ext:doc;docx".to_owned()),
            "text" => Some("ext:txt".into()),
            "markdown" => Some("ext:md".into()),
            "python" => Some("ext:py".into()),
            "rust" => Some("ext:rs".into()),
            "javascript" => Some("ext:js".into()),
            "typescript" => Some("ext:ts;tsx".into()),
            "zip" => Some("ext:zip".into()),
            "csv" => Some("ext:csv".into()),
            "json" => Some("ext:json".into()),
            "excel" => Some(by(FileKind::Spreadsheet)),
            "powerpoint" => Some(by(FileKind::Presentation)),
            "log" => Some("ext:log".into()),
            word => FileKind::parse(word).filter(|kind| *kind != FileKind::Folder).map(by),
        };
        if let Some(filter) = filter {
            return found(2, 1, filter);
        }
    }
    let plural = matches!(pair.0, "music" | "audio") || pair.0.ends_with('s');
    if plural && pair.0 != "clips" && pair.0 != "sheets" && pair.0 != "sounds" {
        if let Some(kind) = FileKind::parse(pair.0) {
            return found(1, 1, by(kind));
        }
    }
    match pair.0 {
        "files" => found(1, 1, "file:".into()),
        "directories" => found(1, 1, by(FileKind::Folder)),
        // "The pdf from yesterday": one of these is singular but still a kind.
        "pdf" | "photo" | "picture" | "video" | "spreadsheet" | "presentation" => found(1, 0, by(FileKind::parse(pair.0)?)),
        _ => None,
    }
}

fn order(words: &[Word]) -> Option<Match> {
    let skip = usize::from(plain(words, 0) == "most");
    let filter = match plain(words, skip) {
        "recent" | "newest" | "latest" => "sort:newest",
        "largest" | "biggest" if skip == 0 => "sort:size",
        _ => return None,
    };
    (words.len() > skip + 1).then_some(Match { words: skip + 1, filter: filter.into(), points: 1 })
}

fn exclusion(words: &[Word]) -> Option<Match> {
    let skip = match (plain(words, 0), plain(words, 1)) {
        ("but" | "and", "not") => 2,
        ("not" | "without" | "excluding" | "except", _) => 1,
        _ => return None,
    };
    let word = words.get(skip)?;
    let value = word.raw.trim_matches('"');
    (!value.is_empty() && !value.contains(':')).then(|| Match {
        words: skip + 1,
        filter: filter(Operator::Exclude, value),
        points: if skip == 2 || plain(words, 0) == "excluding" { 2 } else { 1 },
    })
}

fn content(words: &[Word], after_filter: bool) -> Option<Match> {
    let skip = match (plain(words, 0), plain(words, 1), plain(words, 2)) {
        ("with" | "that", "the", "text" | "words" | "phrase" | "word") => 3,
        ("that", "contain" | "contains" | "mention" | "mentions" | "say" | "says", _) => 2,
        ("containing" | "mentioning", "the", "text" | "words" | "phrase" | "word") => 3,
        ("containing" | "mentioning", _, _) => 1,
        // "Documents about car repair". On its own, "about me" is more likely a name.
        ("about", _, _) if after_filter => 1,
        _ => return None,
    };
    let value = words.get(skip)?;
    // Without quotes take the words up to the end. A phrase can contain anything.
    let (count, value) = if value.quoted {
        (skip + 1, value.raw.trim_matches('"').to_owned())
    } else {
        (words.len(), words[skip..].iter().map(|word| word.raw.trim_matches('"')).collect::<Vec<_>>().join(" "))
    };
    (!value.trim().is_empty()).then(|| Match { words: count, filter: format!("content:\"{}\"", value.trim()), points: 2 })
}

/// Reads "10 mb" or "10mb" and returns the words used.
fn measure(words: &[Word], at: usize) -> Option<(usize, String)> {
    let first = plain(words, at);
    if first.is_empty() || !first.starts_with(|ch: char| ch.is_ascii_digit()) {
        return None;
    }
    let joined = format!("{first}{}", plain(words, at + 1));
    if first.ends_with(|ch: char| ch.is_ascii_digit()) {
        return SizeRange::parse(&joined).filter(|_| words.len() > at + 1).map(|_| (2, joined));
    }
    SizeRange::parse(first).map(|_| (1, first.to_owned()))
}

fn size(words: &[Word]) -> Option<Match> {
    let (first, second, third) = (plain(words, 0), plain(words, 1), plain(words, 2));
    let (skip, mark) = match (first, second, third) {
        ("larger" | "bigger" | "greater" | "more" | "heavier", "than", _) => (2, ">"),
        ("smaller" | "less" | "lighter", "than", _) => (2, "<"),
        ("at", "least", _) => (2, ">="),
        ("at", "most", _) | ("up", "to", _) => (2, "<="),
        ("over" | "above", _, _) => (1, ">"),
        ("under" | "below", _, _) => (1, "<"),
        ("between", _, _) => {
            let (used, from) = measure(words, 1)?;
            let and = 1 + used;
            if plain(words, and) != "and" { return None; }
            let (more, to) = measure(words, and + 1)?;
            return found(and + 1 + more, 2, format!("size:{from}..{to}"));
        }
        ("empty" | "large" | "big" | "huge" | "small" | "tiny", _, _) => {
            // "Large videos" is a size. "Large hadron" is a name.
            return kind(&words[1..]).filter(|_| words.len() > 1).and_then(|_| found(1, 1, format!("size:{first}")));
        }
        _ => return None,
    };
    let (used, value) = measure(words, skip)?;
    found(skip + used, 2, format!("size:{mark}{value}"))
}

fn date(words: &[Word], today: NaiveDate) -> Option<Match> {
    let mut at = 0;
    let changed = CHANGED.contains(&plain(words, at)) && words.len() > 1;
    if changed { at += 1; }
    let lead = plain(words, at);
    if lead == "between" || (lead == "from" && words.len() > at + 2) {
        let join = if lead == "between" { "and" } else { "to" };
        if let Some((used, from)) = period(words, at + 1, today) {
            let next = at + 1 + used;
            if plain(words, next) == join {
                if let Some((more, to)) = period(words, next + 1, today) {
                    let value = format!("{from}..{to}");
                    if DateRange::resolve(&value, today).is_some() {
                        return found(next + 1 + more, 2, filter(Operator::Modified, &value));
                    }
                }
            }
        }
    }
    let (skip, mark) = match lead {
        "since" => (1, ">="),
        "after" => (1, ">"),
        "before" => (1, "<"),
        "from" | "during" => (1, ""),
        "in" | "on" => (1, ""),
        "within" => (1, ""),
        _ => (0, ""),
    };
    at += skip;
    let at = article(words, at);
    let (used, value) = period(words, at, today)?;
    let bare = !changed && skip == 0;
    let relative = matches!(value.as_str(), "today" | "yesterday") || value.starts_with("this ")
        || value.starts_with("last ") || value.starts_with("past ") || value.ends_with(" ago");
    // On its own, "march" or "2024" is far more likely to be part of a name.
    if bare && !relative { return None; }
    let vague = matches!(lead, "in" | "on") && !changed && value.len() < 5 && !relative;
    found(at + used, if (bare && relative) || vague { 1 } else { 2 }, filter(Operator::Modified, &format!("{mark}{value}")))
}

fn period(words: &[Word], at: usize, today: NaiveDate) -> Option<(usize, String)> {
    (1..=3).rev().find_map(|count| {
        let slice = words.get(at..at + count)?;
        if slice.iter().any(|word| word.quoted) { return None; }
        let text = slice.iter().map(|word| word.text.trim_end_matches("'s")).collect::<Vec<_>>().join(" ");
        let text = text.strip_prefix("the ").unwrap_or(&text).to_owned();
        if text.contains(['.', '<', '>']) { return None; }
        DateRange::resolve(&text, today).map(|_| (count, text))
    })
}

fn place(words: &[Word], context: &Context, after_filter: bool) -> Option<Match> {
    if !matches!(plain(words, 0), "in" | "from" | "inside" | "within" | "under" | "on") {
        return None;
    }
    if matches!((plain(words, 1), plain(words, 2)), ("this" | "current", "folder" | "project" | "directory")) {
        return context.folder.and_then(|folder| found(3, 2, format!("in:\"{}\"", folder.display())));
    }
    if plain(words, 1) == "here" {
        return context.folder.and_then(|folder| found(2, 2, format!("in:\"{}\"", folder.display())));
    }
    let at = article(words, 1);
    let target = words.get(at)?;
    if target.quoted {
        let value = target.raw.trim_matches('"');
        return (!value.is_empty()).then(|| Match { words: at + 1, filter: format!("in:\"{value}\""), points: 2 });
    }
    let folder_word = |at: usize| usize::from(matches!(plain(words, at), "folder" | "directory"));
    if LOCATIONS.contains(&target.text.as_str()) {
        return found(at + 1 + folder_word(at + 1), 2, format!("in:{}", target.raw.trim_end_matches([',', '.', '?', '!'])));
    }
    // "on d:", "on the d drive" and "in d:\work".
    let letter = target.text.trim_end_matches(['\\', '/']).trim_end_matches(':');
    if letter.len() == 1 && letter.starts_with(|ch: char| ch.is_ascii_alphabetic()) {
        let named = plain(words, at + 1) == "drive";
        if named || target.text.contains(':') {
            return found(at + 1 + usize::from(named), 2, format!("in:{}:\\", letter.to_ascii_uppercase()));
        }
    }
    if target.text.as_bytes().get(1) == Some(&b':') && Path::new(target.raw).is_absolute() {
        return found(at + 1, 2, format!("in:{}", target.raw));
    }
    if target.text.contains([':', '/', '\\']) {
        return None;
    }
    // "in the client work folder"
    for count in 1..=4 {
        if folder_word(at + count) == 1 {
            let name = words[at..at + count].iter().map(|word| word.raw).collect::<Vec<_>>().join(" ");
            return found(at + count + 1, 2, format!("in:\"{name}\""));
        }
    }
    // "PDFs in Client Work modified today": only right after a kind, up to the next filter.
    if after_filter && plain(words, 0) == "in" {
        let mut count = 1;
        while let Some(word) = words.get(at + count) {
            if word.quoted || matched(&words[at + count..], context, false).is_some() { break; }
            count += 1;
        }
        let name = words[at..at + count].iter().map(|word| word.raw).collect::<Vec<_>>().join(" ");
        let end = at + count == words.len();
        return found(at + count, u32::from(!end || count == 1), format!("in:\"{name}\""));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reading(text: &str) -> Option<Reading> {
        let today = NaiveDate::from_ymd_opt(2026, 12, 23).unwrap();
        read(text, &Context { today, folder: Some(Path::new(r"C:\Acme")) })
    }

    #[test]
    fn understands_everyday_requests() {
        for (text, expected) in [
            ("PDFs in Downloads", "type:pdf in:Downloads"),
            ("PDFs in Client Work modified today", "type:pdf in:\"Client Work\" modified:today"),
            ("show me photos from last week", "type:image modified:\"last week\""),
            ("large videos on the D drive", "size:large type:video in:D:\\"),
            ("invoice pdfs larger than 10 MB", "invoice type:pdf size:>10mb"),
            ("find word documents edited yesterday", "ext:doc;docx modified:yesterday"),
            ("files over 1gb", "file: size:>1gb"),
            ("budget from 2024", "budget modified:2024"),
            ("reports since march 2025", "reports modified:\">=march 2025\""),
            ("spreadsheets between 1mb and 5 mb", "type:spreadsheet size:1mb..5mb"),
            ("notes modified between monday and today", "notes modified:monday..today"),
            ("latest presentations", "sort:newest type:presentation"),
            ("the largest files in my documents folder", "sort:size file: in:documents"),
            ("folders called archive 2019", "archive 2019 type:folder"),
            ("pdfs containing payment terms", "type:pdf content:\"payment terms\""),
            ("documents about car repair", "type:document content:\"car repair\""),
            ("documents in this folder", "type:document in:\"C:\\Acme\""),
            ("photos in the summer trip folder", "type:image in:\"summer trip\""),
            ("holiday photos from last year but not draft", "holiday type:image modified:\"last year\" exclude:draft"),
            ("the pdf from yesterday", "type:pdf modified:yesterday"),
            ("music under 5 mb", "type:audio size:<5mb"),
            ("report from the last 7 days", "report modified:\"last 7 days\""),
        ] {
            let reading = reading(text).unwrap_or_else(|| panic!("{text}"));
            assert_eq!(reading.expression(), expected, "{text}");
            assert!(reading.certain, "{text}");
        }
    }

    #[test]
    fn ordinary_names_stay_ordinary_searches() {
        for text in [
            "report", "images", "budget 2024", "march madness", "report in progress", "large hadron",
            "\"photos from last week\"", "main.rs", "meeting notes", "ext:pdf invoice", "readme",
            "notes on physics", "monday", "over the rainbow", "not", "in", "from", "find", "up to date",
            "the", "show me", "10 mb", "file size", "", "\"open", "between us",
        ] {
            assert!(reading(text).is_none_or(|reading| !reading.certain), "{text}: {:?}", reading(text));
        }
    }

    #[test]
    fn unclear_phrases_are_offered_and_filters_can_be_removed() {
        let offered = reading("holiday photos").unwrap();
        assert!(!offered.certain);
        assert_eq!(offered.expression(), "holiday type:image");
        let request = reading("holiday photos from last week in downloads").unwrap();
        assert_eq!(request.without(1), "holiday type:image in:downloads");
        assert_eq!(&"holiday photos from last week in downloads"[request.parts[1].span.clone()], "from last week");
    }

    #[test]
    fn never_panics_on_odd_text() {
        for text in ["ß in ß folder", "Ｆind 写真 from last week", "in in in in folder", "between 5 and", "over 9999999999999999999 tb", "from to from to", "the the the photos", "after", "\u{202e}photos from today"] {
            let _ = reading(text).map(|reading| reading.expression());
        }
    }
}
