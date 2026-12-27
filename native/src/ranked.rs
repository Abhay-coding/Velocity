//! Scans one snapshot, applies the filters and keeps the best rows for a page.

use std::{collections::HashMap, sync::Arc};

use memchr::memmem::Finder;
use velocity_core::index_provider::Ranking;

use crate::{names::Names, query::Term, Entry};

/// Entries checked before other work, including cancellation, gets a turn.
const CHUNK: usize = 16_384;

type Key = (u64, u64, u32);

/// A sorted list of files that can be searched.
pub(crate) trait Rows {
    fn len(&self) -> usize;
    fn names(&self) -> Option<&Names>;
    /// The lowercase name.
    fn name(&self, index: usize) -> &str;
    fn matches(&self, term: &Term, index: usize, name: &str) -> bool;
    /// The date and the size.
    fn details(&self, index: usize) -> (u64, u64);
    fn is_directory(&self, index: usize) -> bool;
}

pub(crate) struct Listed<'a> {
    pub(crate) entries: &'a [Arc<Entry>],
    pub(crate) names: Option<&'a Names>,
}

impl Rows for Listed<'_> {
    fn len(&self) -> usize {
        self.entries.len()
    }

    fn names(&self) -> Option<&Names> {
        self.names
    }

    fn name(&self, index: usize) -> &str {
        self.entries[index].name_key()
    }

    fn matches(&self, term: &Term, index: usize, name: &str) -> bool {
        term.matches(&self.entries[index], name)
    }

    fn details(&self, index: usize) -> (u64, u64) {
        (self.entries[index].modified(), self.entries[index].size())
    }

    fn is_directory(&self, index: usize) -> bool {
        self.entries[index].is_directory
    }
}

pub(crate) struct Page {
    pub(crate) rows: Vec<usize>,
    /// What each row is ordered by. Empty when that is the name alone.
    pub(crate) keys: Vec<(u64, u64)>,
    pub(crate) total: usize,
    /// Changes whenever a match, its date or its size changes. Zero when the search uses neither.
    pub(crate) fingerprint: u64,
}

pub(crate) struct Scan<'a, R> {
    pub(crate) list: &'a R,
    pub(crate) terms: &'a [Term],
    pub(crate) rank: Ranking,
    pub(crate) offset: usize,
    pub(crate) limit: usize,
    /// Search only these positions, in ascending order.
    pub(crate) only: Option<Vec<usize>>,
    /// Entries that follow the others, with their place among themselves.
    pub(crate) after: HashMap<usize, u64>,
    /// Entries that match through a name they had earlier.
    pub(crate) renamed: &'a HashMap<usize, String>,
}

/// Keeps the smallest keys. Far pages keep many, so they are cut now and then instead of being held in order.
struct Best {
    keep: usize,
    keys: Vec<Key>,
    /// Only keys below this one can still be on the page.
    worst: Option<Key>,
}

impl Best {
    fn new(keep: usize) -> Self {
        Self { keep, keys: Vec::new(), worst: None }
    }

    fn push(&mut self, key: Key) {
        if self.keep == 0 || self.worst.is_some_and(|worst| key >= worst) {
            return;
        }
        self.keys.push(key);
        if self.keys.len() >= self.keep.saturating_add((self.keep / 2).max(1024)) {
            self.cut();
        }
    }

    fn cut(&mut self) {
        if self.keep > 0 && self.keys.len() > self.keep {
            self.worst = Some(*self.keys.select_nth_unstable(self.keep - 1).1);
            self.keys.truncate(self.keep);
        }
    }

    /// The kept keys in order, without the first `offset`.
    fn page(mut self, offset: usize) -> Vec<Key> {
        self.cut();
        if offset >= self.keys.len() {
            return Vec::new();
        }
        if offset > 0 {
            self.keys.select_nth_unstable(offset);
        }
        let mut page = self.keys.split_off(offset);
        page.sort_unstable();
        page
    }
}

struct Collector<'a, R> {
    scan: &'a Scan<'a, R>,
    wanted: Vec<&'a Finder<'static>>,
    /// Terms to compare with the name, and those that need more than the name.
    by_name: Vec<&'a Term>,
    by_entry: Vec<&'a Term>,
    uses_metadata: bool,
    best: Best,
    page: Page,
}

impl<R: Rows> Collector<'_, R> {
    fn visit(&mut self, index: usize, name: &str) {
        let scan = self.scan;
        let matches = self.by_name.iter().all(|term| term.allows_name(name))
            && self.by_entry.iter().all(|term| scan.list.matches(term, index, name));
        if !matches && !scan.renamed.contains_key(&index) {
            return;
        }
        let page = &mut self.page;
        let position = page.total;
        page.total += 1;
        if !self.uses_metadata {
            if position >= scan.offset && page.rows.len() < scan.limit {
                page.rows.push(index);
            }
            return;
        }
        // Each value is read once, so the order and the fingerprint always agree.
        let (modified, size) = scan.list.details(index);
        let after = if matches!(scan.rank, Ranking::Newest | Ranking::Relevance) { scan.after.get(&index) } else { None };
        for value in [index as u64, modified, size, after.map_or(0, |place| place + 1)] {
            page.fingerprint = (page.fingerprint.rotate_left(5) ^ value).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
        if scan.rank == Ranking::Name {
            if position >= scan.offset && page.rows.len() < scan.limit {
                page.rows.push(index);
            }
            return;
        }
        let key = match scan.rank {
            _ if after.is_some() => (u64::MAX, 1 + after.copied().unwrap_or_default(), index as u32),
            Ranking::Size => (!size, !modified, index as u32),
            Ranking::Relevance => (relevance(&self.wanted, name, scan.list.is_directory(index)), !modified, index as u32),
            Ranking::Newest | Ranking::Name => (!modified, 0, index as u32),
        };
        self.best.push(key);
    }
}

impl<R: Rows> Scan<'_, R> {
    pub(crate) async fn run(&self, mut first_page: impl FnMut(&[usize])) -> Page {
        let wanted: Vec<_> = self.terms.iter().filter_map(|term| match term {
            Term::Name { finder, .. } => Some(finder),
            _ => None,
        }).collect();
        let anchor = wanted.iter().copied().filter(|finder| !finder.needle().is_empty() && !finder.needle().contains(&0))
            .max_by_key(|finder| finder.needle().len());
        // The names of the list are looked through for this one word, so each match has it already.
        let anchor = anchor.filter(|_| self.only.is_none() && self.renamed.is_empty() && self.list.names().is_some());
        let mut found = Collector {
            scan: self,
            wanted,
            by_name: self.terms.iter().filter(|term| match (term, anchor) {
                (Term::Name { finder, .. }, Some(anchor)) => !std::ptr::eq(finder, anchor),
                _ => true,
            }).collect(),
            by_entry: self.terms.iter().filter(|term| !term.only_name()).collect(),
            uses_metadata: self.rank != Ranking::Name || self.terms.iter().any(Term::uses_metadata),
            best: Best::new(if self.limit == 0 { 0 } else { self.offset.saturating_add(self.limit) }),
            page: Page { rows: Vec::new(), keys: Vec::new(), total: 0, fingerprint: 0 },
        };
        let mut announced = self.rank != Ranking::Name || self.limit == 0;
        if let Some(only) = &self.only {
            for chunk in only.chunks(CHUNK) {
                for &index in chunk {
                    found.visit(index, self.list.name(index));
                }
                tokio::task::yield_now().await;
            }
        } else {
            let mut start = 0;
            while start < self.list.len() {
                let end = (start + CHUNK).min(self.list.len());
                match (self.list.names(), anchor) {
                    (Some(names), Some(anchor)) => {
                        names.find(anchor, start..end, |index| found.visit(index, names.get(index)));
                    }
                    (Some(names), _) => (start..end).for_each(|index| found.visit(index, names.get(index))),
                    (None, _) => (start..end).for_each(|index| found.visit(index, self.list.name(index))),
                }
                start = end;
                if !announced && found.page.total > self.offset.saturating_add(self.limit) {
                    announced = true;
                    first_page(&found.page.rows);
                }
                // A newer search drops this one here.
                tokio::task::yield_now().await;
            }
        }
        let mut page = found.page;
        if self.rank != Ranking::Name {
            (page.rows, page.keys) = found.best.page(self.offset).into_iter().map(|key| (key.2 as usize, (key.0, key.1))).unzip();
        }
        page
    }
}

/// Lower is better: how each word sits in the name, then the shorter name.
fn relevance(wanted: &[&Finder<'static>], name: &str, is_directory: bool) -> u64 {
    let stem = if is_directory { name } else { name.rsplit_once('.').map_or(name, |(stem, _)| if stem.is_empty() { name } else { stem }) };
    let class: u64 = wanted.iter().map(|finder| {
        let needle = finder.needle();
        if needle == stem.as_bytes() || needle == name.as_bytes() {
            return 0;
        }
        if name.as_bytes().starts_with(needle) {
            return 1;
        }
        let mut from = 0;
        while let Some(at) = finder.find(&name.as_bytes()[from..]).map(|at| at + from) {
            if name[..at].chars().next_back().is_some_and(|ch| !ch.is_alphanumeric()) {
                return 2;
            }
            // The needle is valid text, so step over its whole first letter.
            from = at + name[at..].chars().next().map_or(1, char::len_utf8);
        }
        3
    }).sum();
    (class << 32) | name.len() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_equal_a_full_sort() {
        let mut state = 9_u64;
        for count in [0, 1, 50, 1023, 1025, 5000, 20_000] {
            let mut keys: Vec<Key> = (0..count).map(|index| {
                state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
                // Few different values, so many keys differ only by their place.
                ((state >> 60), (state >> 40) % 3, index)
            }).collect();
            for order in 0..3 {
                match order { 1 => keys.sort_unstable(), 2 => keys.reverse(), _ => {} }
                let mut sorted = keys.clone();
                sorted.sort_unstable();
                for (offset, limit) in [(0, 0), (0, 1), (0, 50), (50, 50), (3000, 7), (19_990, 50), (30_000, 50), (0, usize::MAX), (10, usize::MAX)] {
                    let mut best = Best::new(if limit == 0 { 0 } else { offset + limit.min(usize::MAX - offset) });
                    keys.iter().for_each(|key| best.push(*key));
                    let expected: Vec<_> = sorted.iter().copied().skip(offset).take(limit).collect();
                    assert_eq!(best.page(offset), expected, "{count} {order} {offset} {limit}");
                }
            }
        }
    }
}
