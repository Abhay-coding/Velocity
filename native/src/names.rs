use std::sync::Arc;

use memchr::memmem::Finder;

use crate::Entry;

/// Every lowercase name of one snapshot, back to back in snapshot order.
///
/// Reading one block of memory is far quicker than following a million
/// pointers. A NUL ends each name, and no file system allows one in a name.
#[derive(Default)]
pub(crate) struct Names {
    text: String,
    starts: Vec<u32>,
}

impl Names {
    /// Build the names for `entries`, copying whatever `previous` already holds.
    /// Returns `None` when they do not fit, and searches then read each entry.
    pub(crate) fn build(entries: &[Arc<Entry>], previous: Option<(&Names, &[Arc<Entry>])>) -> Option<Self> {
        let mut names = Self {
            text: String::with_capacity(previous.map_or(0, |(old, _)| old.text.len() + 4096)),
            starts: Vec::with_capacity(entries.len() + 1),
        };
        let mut old_index = 0;
        let mut index = 0;
        while index < entries.len() {
            if let Some((old, old_entries)) = previous {
                // Both lists have the same order, so step over removed entries.
                while old_entries.get(old_index).is_some_and(|entry| {
                    !Arc::ptr_eq(entry, &entries[index]) && crate::compare_entries(entry, &entries[index]).is_lt()
                }) {
                    old_index += 1;
                }
                let run = old_entries[old_index.min(old_entries.len())..]
                    .iter()
                    .zip(&entries[index..])
                    .take_while(|(left, right)| Arc::ptr_eq(left, right))
                    .count();
                if run > 0 {
                    let from = old.starts[old_index];
                    let to = old.starts[old_index + run];
                    let base = u32::try_from(names.text.len()).ok()?;
                    base.checked_add(to - from)?;
                    names.starts.extend(old.starts[old_index..old_index + run].iter().map(|start| start - from + base));
                    names.text.push_str(&old.text[from as usize..to as usize]);
                    old_index += run;
                    index += run;
                    continue;
                }
            }
            names.starts.push(u32::try_from(names.text.len()).ok()?);
            names.text.push_str(entries[index].name_key());
            names.text.push('\0');
            index += 1;
        }
        names.starts.push(u32::try_from(names.text.len()).ok()?);
        Some(names)
    }

    /// Adds the next name of a list that is made in order. `close` ends the list.
    pub(crate) fn push(&mut self, name: &str) {
        self.starts.push(self.text.len() as u32);
        self.text.push_str(name);
        self.text.push('\0');
    }

    pub(crate) fn close(&mut self) {
        self.starts.push(self.text.len() as u32);
        self.text.shrink_to_fit();
        self.starts.shrink_to_fit();
    }

    /// Names that were written to a file with `text`.
    pub(crate) fn read(text: &str) -> Option<Self> {
        if !text.is_empty() && !text.ends_with('\0') {
            return None;
        }
        u32::try_from(text.len()).ok()?;
        let starts = std::iter::once(0).chain(memchr::memchr_iter(0, text.as_bytes()).map(|end| end as u32 + 1)).collect();
        Some(Self { text: text.to_owned(), starts })
    }

    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    pub(crate) fn bytes(&self) -> usize {
        self.text.capacity() + self.starts.capacity() * size_of::<u32>()
    }

    pub(crate) fn len(&self) -> usize {
        self.starts.len().saturating_sub(1)
    }

    pub(crate) fn get(&self, index: usize) -> &str {
        &self.text[self.starts[index] as usize..self.starts[index + 1] as usize - 1]
    }

    /// Visit each name in `range` that contains the text.
    pub(crate) fn find(&self, finder: &Finder<'_>, range: std::ops::Range<usize>, mut visit: impl FnMut(usize)) {
        let end = self.starts[range.end] as usize;
        let mut index = range.start;
        let mut position = self.starts[index] as usize;
        while let Some(found) = finder.find(&self.text.as_bytes()[position..end]) {
            let hit = (position + found) as u32;
            // Matches are usually close together, so widen the search from here.
            let mut step = 1;
            while index + step < range.end && self.starts[index + step] <= hit {
                step *= 2;
            }
            let last = (index + step + 1).min(range.end);
            index += self.starts[index..last].partition_point(|&start| start <= hit) - 1;
            visit(index);
            index += 1;
            if index >= range.end {
                break;
            }
            position = self.starts[index] as usize;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn entries(names: &[&str]) -> Vec<Arc<Entry>> {
        let parent = Arc::<Path>::from(Path::new("C:/files"));
        let mut entries: Vec<_> = names.iter().map(|name| crate::folder::make_entry(&parent, (*name).into(), false, Default::default())).collect();
        entries.sort_unstable_by(crate::compare_entries);
        entries
    }

    #[test]
    fn copied_names_equal_a_fresh_build() {
        let all = entries(&["Alpha.txt", "beta.txt", "Gamma report.pdf", "delta", "Éclair.md", "zeta report.txt", "a", "report"]);
        let old = Names::build(&all, None).unwrap();
        for mask in 0..256_u32 {
            let mut kept: Vec<_> = all.iter().enumerate().filter(|(index, _)| mask >> index & 1 == 1).map(|(_, entry)| entry.clone()).collect();
            kept.extend(entries(&["0 first", "echo", "zz last"]).into_iter().take(mask as usize % 4));
            kept.sort_unstable_by(crate::compare_entries);
            let fresh = Names::build(&kept, None).unwrap();
            let copied = Names::build(&kept, Some((&old, &all))).unwrap();
            assert_eq!((fresh.text, fresh.starts), (copied.text, copied.starts), "{mask}");
        }
    }

    #[test]
    fn finds_every_name_once_and_in_order() {
        let all = entries(&["report", "a report report", "none", "reporter", "prep", "ort", "é report"]);
        let names = Names::build(&all, None).unwrap();
        for needle in ["report", "r", "", "missing", "é"] {
            let finder = Finder::new(needle);
            for start in 0..=all.len() {
                let mut found = Vec::new();
                if start < all.len() { names.find(&finder, start..all.len(), |index| found.push(index)); }
                let expected: Vec<_> = (start..all.len()).filter(|&index| all[index].name_key().contains(needle)).collect();
                assert_eq!(found, expected, "{needle} from {start}");
            }
        }
    }
}
