//! A wider net for a search that found nothing, even with one typo allowed:
//! two mistakes in a long word, a missing space, or the initials of a name.

use std::{ops::Range, sync::Arc};

use velocity_core::index_provider::SearchResult;

use crate::{names::Names, query::Term, suggestions::highlight, Entry};

/// Better matches sort first: the kind of match, unmatched letters, name length.
type Score = (u8, usize, usize);

struct Word {
    letters: Vec<char>,
    seen: u64,
    /// Mistakes that are forgiven in a word this long.
    allowed: usize,
}

pub(crate) async fn find(terms: &[Term], entries: &[Arc<Entry>], names: Option<&Names>, limit: usize) -> Vec<SearchResult> {
    let mut words = Vec::new();
    for term in terms {
        if let Term::Name { finder, quoted } = term {
            let text = std::str::from_utf8(finder.needle()).unwrap_or_default();
            if *quoted || !text.chars().all(char::is_alphanumeric) {
                return Vec::new();
            }
            let letters: Vec<_> = text.chars().take(33).collect();
            let allowed = match letters.len() { 8.. => 2, 4.. => 1, _ => 0 };
            words.push(Word { seen: letters.iter().fold(0, |seen, ch| seen | bit(*ch)), letters, allowed });
        }
    }
    if words.is_empty() || words.iter().any(|word| !(3..=32).contains(&word.letters.len())) {
        return Vec::new();
    }
    let mut best: Vec<(Score, usize)> = Vec::with_capacity(limit + 1);
    for (chunk, group) in entries.chunks(4096).enumerate() {
        for (index, entry) in group.iter().enumerate() {
            let index = chunk * 4096 + index;
            let name = names.map_or_else(|| entry.name_key(), |names| names.get(index));
            // Most names lack too many of the letters to be worth comparing.
            let seen = if name.is_ascii() {
                name.bytes().fold(0, |seen, byte| seen | BITS[usize::from(byte & 0x7f)])
            } else {
                name.chars().fold(0, |seen, ch| seen | bit(ch))
            };
            if words.iter().any(|word| (word.seen & !seen).count_ones() as usize > word.allowed) {
                continue;
            }
            let Some(score) = score(&words, name, seen, |_| {}) else { continue };
            if best.len() == limit && best.last().is_some_and(|(worst, _)| *worst <= score) {
                continue;
            }
            if !terms.iter().all(|term| matches!(term, Term::Name { .. }) || term.matches(entry, name)) {
                continue;
            }
            let position = best.partition_point(|(quality, _)| *quality <= score);
            best.insert(position, (score, index));
            best.truncate(limit);
        }
        tokio::task::yield_now().await;
    }
    best.into_iter().map(|(_, index)| {
        let entry = &entries[index];
        let mut ranges = Vec::new();
        let _ = score(&words, entry.name_key(), u64::MAX, |range| ranges.push(range));
        let mut result = entry.result();
        result.suggested_name = highlight(&result.name, &ranges);
        result
    }).collect()
}

static BITS: [u64; 128] = {
    let mut bits = [0; 128];
    let mut byte = 0;
    while byte < 128 {
        if (byte as u8).is_ascii_alphanumeric() { bits[byte] = 1 << (byte % 64); }
        byte += 1;
    }
    bits
};

fn bit(ch: char) -> u64 {
    if ch.is_alphanumeric() { 1 << (ch as u32 % 64) } else { 0 }
}

/// `seen` marks the letters in `name`. A word with a letter that is missing there can only match by mistakes.
fn score(words: &[Word], name: &str, seen: u64, mut matched: impl FnMut(Range<usize>)) -> Option<Score> {
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| if stem.is_empty() { name } else { stem });
    let mut total = (0, 0, name.len());
    for word in words {
        let complete = word.seen & !seen == 0;
        let (kind, extra) = complete.then(|| joined(&word.letters, stem, &mut matched)).flatten()
            .or_else(|| two_mistakes(word, stem, &mut matched))
            .or_else(|| complete.then(|| initials(&word.letters, stem, &mut matched)).flatten())?;
        total.0 += kind;
        total.1 += extra;
    }
    Some(total)
}

/// "budgetreport" finds "budget-report".
fn joined(word: &[char], stem: &str, matched: &mut impl FnMut(Range<usize>)) -> Option<(u8, usize)> {
    let letters: Vec<_> = stem.char_indices().filter(|(_, ch)| ch.is_alphanumeric()).collect();
    let start = letters.windows(word.len()).position(|window| window.iter().zip(word).all(|((_, left), right)| left == right))?;
    for &(at, ch) in &letters[start..start + word.len()] {
        matched(at..at + ch.len_utf8());
    }
    Some((0, letters.len() - word.len()))
}

/// "qbr" finds "Quarterly business report".
fn initials(word: &[char], stem: &str, matched: &mut impl FnMut(Range<usize>)) -> Option<(u8, usize)> {
    if word.len() > 6 {
        return None;
    }
    let mut boundary = true;
    let starts: Vec<_> = stem.char_indices().filter(|(_, ch)| {
        let starts = boundary && ch.is_alphanumeric();
        boundary = !ch.is_alphanumeric();
        starts
    }).collect();
    let start = starts.windows(word.len()).position(|window| window.iter().zip(word).all(|((_, left), right)| left == right))?;
    for &(at, ch) in &starts[start..start + word.len()] {
        matched(at..at + ch.len_utf8());
    }
    Some((2, starts.len() - word.len()))
}

fn two_mistakes(word: &Word, stem: &str, matched: &mut impl FnMut(Range<usize>)) -> Option<(u8, usize)> {
    let (word, allowed) = (word.letters.as_slice(), word.allowed);
    if allowed == 0 { return exact(word, stem, matched); }
    let mut best: Option<(usize, usize, Range<usize>)> = None;
    let mut start = 0;
    for (end, separator) in stem.match_indices(|ch: char| !ch.is_alphanumeric()).chain([(stem.len(), "")]) {
        let part = &stem[start..end];
        if part.len() + allowed >= word.len() && part.chars().next().is_some_and(|first| word[..2].contains(&first)) {
            let letters: Vec<_> = part.char_indices().take(word.len() + allowed).collect();
            if let Some((edits, width)) = prefix_edits(word, &letters, allowed) {
                let extra = part.chars().count() - width;
                if best.as_ref().is_none_or(|current| (edits, extra) < (current.0, current.1)) {
                    let stop = letters.get(width).map_or(end, |(at, _)| start + at);
                    best = Some((edits, extra, start..stop));
                }
            }
        }
        start = end + separator.len();
    }
    let (_, extra, range) = best?;
    matched(range);
    Some((1, extra))
}

fn exact(word: &[char], stem: &str, matched: &mut impl FnMut(Range<usize>)) -> Option<(u8, usize)> {
    let text: String = word.iter().collect();
    let at = stem.find(&text)?;
    matched(at..at + text.len());
    Some((0, 0))
}

/// The fewest mistakes between `word` and the start of `letters`, and how many letters that uses.
/// A missing, extra, wrong or swapped letter is one mistake.
fn prefix_edits(word: &[char], letters: &[(usize, char)], allowed: usize) -> Option<(usize, usize)> {
    let width = letters.len().min(word.len() + allowed);
    let mut older = [0; 36];
    let mut previous: [usize; 36] = std::array::from_fn(|column| column);
    for (row, ch) in word.iter().enumerate() {
        let mut current = [row + 1; 36];
        for column in 1..=width {
            let letter = letters[column - 1].1;
            let mut cost = (previous[column - 1] + usize::from(letter != *ch)).min(previous[column] + 1).min(current[column - 1] + 1);
            if row > 0 && column > 1 && letter == word[row - 1] && letters[column - 2].1 == *ch {
                cost = cost.min(older[column - 2] + 1);
            }
            current[column] = cost;
        }
        if current[..=width].iter().min().is_none_or(|least| *least > allowed) {
            return None;
        }
        older = previous;
        previous = current;
    }
    // On a tie prefer the width closest to the word that was typed.
    (0..=width).map(|column| (previous[column], column.abs_diff(word.len()), column)).min()
        .filter(|(edits, ..)| *edits <= allowed).map(|(edits, _, column)| (edits, column))
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn found(text: &str) -> Vec<String> {
        let parent = Arc::<std::path::Path>::from(std::path::Path::new("C:/files"));
        let mut entries: Vec<_> = [
            "Presentation final.pptx", "budget-report.xlsx", "Quarterly business review.pdf",
            "screenshot 12.png", "representation.txt", "notes.md", "Zurück in Köln.txt",
        ].iter().map(|name| crate::folder::make_entry(&parent, (*name).into(), false, Default::default())).collect();
        entries.sort_unstable_by(crate::compare_entries);
        let names = Names::build(&entries, None);
        let terms = Term::parse(text).unwrap();
        let with_names = find(&terms, &entries, names.as_ref(), 5).await;
        let without: Vec<_> = find(&terms, &entries, None, 5).await.into_iter().map(|row| row.name).collect();
        for row in &with_names {
            assert_eq!(row.suggested_name.iter().map(|span| span.text.as_str()).collect::<String>(), row.name);
            assert!(row.suggested_name.iter().any(|span| span.matched));
        }
        let names: Vec<_> = with_names.into_iter().map(|row| row.name).collect();
        assert_eq!(names, without);
        names
    }

    #[tokio::test]
    async fn forgives_what_people_really_type() {
        for (text, expected) in [
            ("presntatoin", "Presentation final.pptx"),
            ("persentaton", "Presentation final.pptx"),
            ("budgetreport", "budget-report.xlsx"),
            ("qbr", "Quarterly business review.pdf"),
            ("screnshoot", "screenshot 12.png"),
            ("presntatoin finl", "Presentation final.pptx"),
            ("qbr type:pdf", "Quarterly business review.pdf"),
        ] {
            assert_eq!(found(text).await.first().map(String::as_str), Some(expected), "{text}");
        }
        for text in ["qbr ext:txt", "zzzzzzzz", "xq", "\"budgetreport\"", "elephant"] {
            assert!(found(text).await.is_empty(), "{text}");
        }
    }
}
