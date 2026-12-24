//! Scans one snapshot, applies the filters and keeps the best rows for a page.

use std::{collections::{BinaryHeap, HashMap}, sync::Arc};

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
    /// Changes whenever a match, its date or its size changes.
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

struct Collector<'a, R> {
    scan: &'a Scan<'a, R>,
    wanted: Vec<&'a Finder<'static>>,
    keep: usize,
    best: BinaryHeap<Key>,
    page: Page,
}

impl<R: Rows> Collector<'_, R> {
    fn visit(&mut self, index: usize, name: &str) {
        let scan = self.scan;
        if !scan.terms.iter().all(|term| term.allows_name(name)) && !scan.renamed.contains_key(&index) {
            return;
        }
        if !scan.terms.iter().all(|term| scan.list.matches(term, index, name)) && !scan.renamed.contains_key(&index) {
            return;
        }
        let page = &mut self.page;
        let position = page.total;
        page.total += 1;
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
        if self.best.len() < self.keep {
            self.best.push(key);
        } else if let Some(mut worst) = self.best.peek_mut() {
            if key < *worst {
                *worst = key;
            }
        }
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
        let mut found = Collector {
            scan: self,
            wanted,
            keep: if self.limit == 0 { 0 } else { self.offset.saturating_add(self.limit) },
            best: BinaryHeap::new(),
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
                    (Some(names), Some(anchor)) if self.renamed.is_empty() => {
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
            (page.rows, page.keys) = found.best.into_sorted_vec().into_iter().skip(self.offset).map(|key| (key.2 as usize, (key.0, key.1))).unzip();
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
