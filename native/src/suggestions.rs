use std::{ops::Range, sync::Arc};

use memchr::memmem::Finder;
use velocity_core::index_provider::{NameSpan, SearchResult};

use crate::{query::Term, Entry};

const MAX_SUGGESTIONS: usize = 5;

pub(crate) async fn find(
    terms: &[Term],
    entries: &[Arc<Entry>],
    limit: usize,
) -> Vec<SearchResult> {
    let mut names = Vec::new();
    let mut filters = Vec::new();
    for term in terms {
        match term {
            Term::Name { finder, quoted } => {
                let fuzzy = (!quoted).then(|| FuzzyName::new(finder)).flatten();
                names.push((finder, fuzzy));
            }
            filter => filters.push(filter),
        }
    }
    if names.iter().all(|(_, fuzzy)| fuzzy.is_none()) {
        return Vec::new();
    }
    let limit = limit.min(MAX_SUGGESTIONS);
    let mut best = Vec::with_capacity(limit + 1);
    for chunk in entries.chunks(1024) {
        for entry in chunk {
            if !filters
                .iter()
                .all(|term| term.matches(&entry.name_key, &entry.path_key, entry.is_directory))
            {
                continue;
            }
            let Some(score) = score(&names, entry, |_| {}) else {
                continue;
            };
            // The snapshot is already sorted by filename and path for ties.
            let position = best.partition_point(|(quality, _)| *quality <= score);
            if position < limit {
                best.insert(position, (score, entry));
                best.truncate(limit);
            }
        }
        tokio::task::yield_now().await;
    }
    best.into_iter()
        .map(|(_, entry)| {
            let mut ranges = Vec::new();
        let _ = score(&names, entry, |range| ranges.push(range));
            let mut result = entry.result();
            result.suggested_name = highlight(&result.name, &ranges);
            result
        })
        .collect()
}

type NameTerm<'a> = (&'a Finder<'static>, Option<FuzzyName<'a>>);

fn score(
    names: &[NameTerm<'_>],
    entry: &Entry,
    mut matched: impl FnMut(Range<usize>),
) -> Option<(u8, usize, usize)> {
    let name = entry.name_key.as_str();
    let stem = if entry.is_directory {
        name
    } else {
        name.rsplit_once('.')
            .filter(|(stem, _)| !stem.is_empty())
            .map_or(name, |(stem, _)| stem)
    };
    let mut edits = 0;
    let mut extra = 0;
    for (finder, fuzzy) in names {
        if let Some(start) = finder.find(name.as_bytes()) {
            matched(start..start + finder.needle().len());
            continue;
        }
        if edits == 2 {
            return None;
        }
        let word = fuzzy.as_ref()?.best_word(stem)?;
        edits += 1;
        extra += word.leftover;
        if let Some(gap) = word.gap {
            matched(word.span.start..gap.start);
            matched(gap.end..word.span.end);
        } else {
            matched(word.span);
        }
    }
    (edits != 0).then(|| (edits, extra, stem.chars().count()))
}

struct FuzzyName<'a> {
    bytes: &'a [u8],
    letters: Vec<char>,
    anchors: [Finder<'a>; 2],
}

impl<'a> FuzzyName<'a> {
    fn new(finder: &'a Finder<'static>) -> Option<Self> {
        let bytes = finder.needle();
        let needle = std::str::from_utf8(bytes).ok()?;
        let letters: Vec<_> = needle.chars().collect();
        let length = letters.len();
        if !(4..=24).contains(&length)
            || !letters.iter().all(|ch| ch.is_alphanumeric())
            || !letters.iter().any(|ch| ch.is_alphabetic())
        {
            return None;
        }
        // Separated anchors reject most words without doing an edit comparison.
        // One edit, including a swap, can disrupt at most one of these anchors.
        let prefix = byte_index(needle, (length - 1) / 2);
        let suffix = byte_index(needle, length / 2 + 1);
        Some(Self {
            bytes,
            letters,
            anchors: [Finder::new(&bytes[..prefix]), Finder::new(&bytes[suffix..])],
        })
    }

    fn best_word(&self, stem: &str) -> Option<WordMatch> {
        if !self
            .anchors
            .iter()
            .any(|anchor| anchor.find(stem.as_bytes()).is_some())
        {
            return None;
        }
        let mut start = 0;
        let mut best: Option<WordMatch> = None;
        for (end, separator) in stem
            .match_indices(|ch: char| !ch.is_alphanumeric())
            .chain([(stem.len(), "")])
        {
            let word = &stem[start..end];
            if let Some(candidate) = self.match_word(word, start) {
                if best.as_ref().is_none_or(|current| {
                    (candidate.leftover, candidate.gap.is_some())
                        < (current.leftover, current.gap.is_some())
                }) {
                    best = Some(candidate);
                }
            }
            start = end + separator.len();
        }
        best
    }

    fn match_word(&self, word: &str, start: usize) -> Option<WordMatch> {
        if word.len() < 4 {
            return None;
        }
        let (edit, leftover) = if word.is_ascii() && self.bytes.is_ascii() {
            let edit = one_edit(self.bytes, word.as_bytes())?;
            (edit, word.len() - edit.width)
        } else {
            let chars: Vec<_> = word.chars().take(self.letters.len() + 1).collect();
            if chars.len() < 4 {
                return None;
            }
            let edit = one_edit(&self.letters, &chars)?;
            (edit, word.chars().count() - edit.width)
        };
        Some(WordMatch {
            span: start..start + byte_index(word, edit.width),
            gap: edit
                .gap
                .map(|gap| start + byte_index(word, gap)..start + byte_index(word, gap + 1)),
            leftover,
        })
    }
}

struct WordMatch {
    span: Range<usize>,
    gap: Option<Range<usize>>,
    leftover: usize,
}

#[derive(Clone, Copy)]
struct Edit {
    width: usize,
    gap: Option<usize>,
}

fn one_edit<T: Eq>(needle: &[T], word: &[T]) -> Option<Edit> {
    let length = needle.len();
    if word.len() + 1 < length {
        return None;
    }
    let first = needle
        .iter()
        .zip(word)
        .take_while(|(left, right)| left == right)
        .count();
    if first == length {
        return None;
    }
    if first + 1 < length
        && word.get(first + 1) == Some(&needle[first])
        && word.get(first) == Some(&needle[first + 1])
        && word.get(first + 2..length) == Some(&needle[first + 2..])
    {
        return Some(Edit {
            width: length,
            gap: None,
        });
    }
    if word.get(first + 1..length + 1) == Some(&needle[first..]) {
        return Some(Edit {
            width: length + 1,
            gap: Some(first),
        });
    }
    if word.get(first + 1..length) == Some(&needle[first + 1..]) {
        return Some(Edit {
            width: length,
            gap: Some(first),
        });
    }
    if word.get(first..length - 1) == Some(&needle[first + 1..]) {
        return Some(Edit {
            width: length - 1,
            gap: None,
        });
    }
    None
}

fn byte_index(text: &str, index: usize) -> usize {
    if text.is_ascii() {
        return index.min(text.len());
    }
    text.char_indices()
        .nth(index)
        .map_or(text.len(), |(offset, _)| offset)
}

fn highlight(name: &str, ranges: &[Range<usize>]) -> Vec<NameSpan> {
    let mut spans: Vec<NameSpan> = Vec::new();
    let mut start = 0;
    for ch in name.chars() {
        let end = start + ch.to_lowercase().map(char::len_utf8).sum::<usize>();
        let matched = ranges
            .iter()
            .any(|range| start < range.end && range.start < end);
        if let Some(last) = spans.last_mut().filter(|last| last.matched == matched) {
            last.text.push(ch);
        } else {
            spans.push(NameSpan {
                text: ch.to_string(),
                matched,
            });
        }
        start = end;
    }
    spans
}
