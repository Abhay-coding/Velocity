use std::{ops::Range, sync::Arc};

use memchr::memmem::Finder;
use velocity_core::index_provider::{NameSpan, SearchResult};

use crate::{names::Names, query::Term, Entry};

const MAX_SUGGESTIONS: usize = 5;
const CHUNK: usize = 16_384;

pub(crate) async fn find(
    terms: &[Term],
    entries: &[Arc<Entry>],
    packed: Option<&Names>,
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
    // A close name holds at least one half of every word, so look for those halves first.
    let anchors = names.iter().filter_map(|(_, fuzzy)| fuzzy.as_ref()).max_by_key(|fuzzy| fuzzy.letters.len())
        .map(|fuzzy| &fuzzy.anchors);
    let mut candidates = Vec::new();
    for start in (0..entries.len()).step_by(CHUNK) {
        let range = start..(start + CHUNK).min(entries.len());
        candidates.clear();
        if let Some((packed, anchors)) = packed.zip(anchors) {
            for anchor in anchors { packed.find(anchor, range.clone(), |index| candidates.push(index)); }
            candidates.sort_unstable();
            candidates.dedup();
        } else {
            candidates.extend(range);
        }
        for &index in &candidates {
            let entry = &entries[index];
            let name = packed.map_or_else(|| entry.name_key(), |names| names.get(index));
            // Reading the entry is the slow part, so ask only when the name can still make the list.
            let worst = if best.len() == limit { best.last().map(|(score, _)| *score) } else { None };
            let fits = |score: &Option<_>| score.is_some_and(|score| worst.is_none_or(|worst| score < worst));
            let stem = file_stem(name);
            if name.is_ascii() && !fits(&Some((1, 0, stem.len()))) {
                continue;
            }
            let as_file = score(&names, name, stem, worst, |_| {});
            // Only the end of a folder name such as "my.report" can make the folder closer than a file.
            let end = &name[stem.len()..];
            if !fits(&as_file) && (end.len() <= 4 || !names.iter().any(|(_, fuzzy)| fuzzy.as_ref().is_some_and(|fuzzy| fuzzy.possible(end)))) {
                continue;
            }
            let found = if entry.is_directory { score(&names, name, name, worst, |_| {}) } else { as_file };
            let Some(score) = found.filter(|_| fits(&found)) else {
                continue;
            };
            if !filters.iter().all(|term| term.matches(entry, name)) {
                continue;
            }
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
            let name = entry.name_key();
            let stem = if entry.is_directory { name } else { file_stem(name) };
            let _ = score(&names, name, stem, None, |range| ranges.push(range));
            let mut result = entry.result();
            result.suggested_name = highlight(&result.name, &ranges);
            result
        })
        .collect()
}

/// The name without its extension.
fn file_stem(name: &str) -> &str {
    name.rsplit_once('.')
        .filter(|(stem, _)| !stem.is_empty())
        .map_or(name, |(stem, _)| stem)
}

type NameTerm<'a> = (&'a Finder<'static>, Option<FuzzyName<'a>>);

fn score(
    names: &[NameTerm<'_>],
    name: &str,
    // The part of the name that may hold a mistake.
    stem: &str,
    // The score to beat. A name that cannot do that may give nothing.
    worst: Option<(u8, usize, usize)>,
    mut matched: impl FnMut(Range<usize>),
) -> Option<(u8, usize, usize)> {
    if names.iter().any(|(finder, fuzzy)| {
        !fuzzy.as_ref().is_some_and(|fuzzy| fuzzy.possible(name)) && finder.find(name.as_bytes()).is_none()
    }) {
        return None;
    }
    if let Some(worst) = worst.filter(|_| names.len() > 1 && name.is_ascii()) {
        let mistakes = names.iter().filter(|(finder, _)| finder.find(name.as_bytes()).is_none()).count();
        if worst <= (mistakes.min(3) as u8, 0, stem.len()) {
            return None;
        }
    }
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

    fn possible(&self, name: &str) -> bool {
        self.anchors.iter().any(|anchor| anchor.find(name.as_bytes()).is_some())
    }

    fn best_word(&self, stem: &str) -> Option<WordMatch> {
        let mut best: Option<WordMatch> = None;
        let mut compare = |word: Range<usize>| {
            if let Some(candidate) = self.match_word(&stem[word.clone()], word.start) {
                if best.as_ref().is_none_or(|current| {
                    (candidate.leftover, candidate.gap.is_some())
                        < (current.leftover, current.gap.is_some())
                }) {
                    best = Some(candidate);
                }
            }
        };
        let mut start = 0;
        if stem.is_ascii() {
            for (end, byte) in stem.bytes().enumerate() {
                if !byte.is_ascii_alphanumeric() {
                    // One mistake leaves a word at most one letter shorter.
                    if end - start + 1 >= self.letters.len() { compare(start..end); }
                    start = end + 1;
                }
            }
        } else {
            for (end, separator) in stem.match_indices(|ch: char| !ch.is_alphanumeric()) {
                compare(start..end);
                start = end + separator.len();
            }
        }
        compare(start..stem.len());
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

pub(crate) fn highlight(name: &str, ranges: &[Range<usize>]) -> Vec<NameSpan> {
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Skipping names early must give the same five rows as scoring every one of them.
    #[tokio::test]
    async fn suggestions_equal_a_full_comparison() {
        let mut state = 3_u64;
        let mut next = |below: usize| {
            state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (state >> 33) as usize % below
        };
        let parent = Arc::<std::path::Path>::from(std::path::Path::new("C:/files"));
        let words = ["budget", "bugdet", "report", "reports", "rpeort", "harbour", "é", "budgets2", "a", "repart", "bud"];
        let ends = ["", ".txt", ".report", ".budgt", ".rep", ".docx"];
        let mut suggested = 0;
        for _ in 0..300 {
            let mut entries: Vec<_> = (0..60).map(|_| {
                let name = format!("{} {}{}", words[next(words.len())], words[next(words.len())], ends[next(ends.len())]);
                crate::folder::make_entry(&parent, name.into(), next(3) == 0, Default::default())
            }).collect();
            entries.sort_by(crate::compare_entries);
            let packed = Names::build(&entries, None);
            for text in ["budgte", "reprot", "budegt reprot", "budgte report", "harbor ext:txt", "bugget type:folder"] {
                let terms = Term::parse(text).unwrap();
                let names: Vec<NameTerm> = terms.iter().filter_map(|term| match term {
                    Term::Name { finder, .. } => Some((finder, FuzzyName::new(finder))),
                    _ => None,
                }).collect();
                let mut expected: Vec<_> = entries.iter().enumerate().filter_map(|(index, entry)| {
                    let name = entry.name_key();
                    let stem = if entry.is_directory { name } else { file_stem(name) };
                    let score = score(&names, name, stem, None, |_| {})?;
                    terms.iter().all(|term| matches!(term, Term::Name { .. }) || term.matches(entry, name)).then_some((score, index))
                }).collect();
                expected.sort_unstable();
                expected.truncate(5);
                let expected: Vec<_> = expected.into_iter().map(|(_, index)| entries[index].result().name).collect();
                for packed in [packed.as_ref(), None] {
                    let found: Vec<_> = find(&terms, &entries, packed, 50).await.into_iter().map(|row| row.name).collect();
                    assert_eq!(found, expected, "{text}");
                }
                suggested += expected.len();
            }
        }
        assert!(suggested > 3000);
    }
}
