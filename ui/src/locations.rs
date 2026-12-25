use std::{
    collections::HashMap,
    path::{Component, Path, PathBuf},
};

use crate::SearchResultItem;

#[derive(Default)]
struct Suffix {
    count: usize,
    children: HashMap<String, Suffix>,
}

impl Suffix {
    fn add(&mut self, parent: &Path) {
        let mut node = self;
        for component in parent.components().rev() {
            node = node
                .children
                .entry(component.as_os_str().to_string_lossy().to_lowercase())
                .or_default();
            node.count += 1;
        }
    }

    fn label<'a>(&self, parent: &'a Path) -> &'a Path {
        let mut node = self;
        let length = parent.components().count();
        for (depth, component) in parent.components().rev().enumerate() {
            if matches!(component, Component::Prefix(_) | Component::RootDir) {
                return parent;
            }
            node = &node.children[&component.as_os_str().to_string_lossy().to_lowercase()];
            if node.count == 1 {
                let mut suffix = parent.components();
                for _ in 0..length - depth - 1 {
                    suffix.next();
                }
                return suffix.as_path();
            }
        }
        parent
    }
}

pub fn label_locations(rows: &mut [SearchResultItem], paths: &[PathBuf]) {
    let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
    for (index, row) in rows.iter().enumerate() {
        by_name
            .entry(row.name.to_lowercase())
            .or_default()
            .push(index);
    }
    for group in by_name.values() {
        // Only the whole location of files with the same name tells them apart.
        if let [index] = group[..] {
            rows[index].place = brief(&rows[index].location).into();
            continue;
        }
        let parent = |index: usize| paths[index].parent().unwrap_or(&paths[index]);
        let mut suffixes = Suffix::default();
        for &index in group {
            suffixes.add(parent(index));
        }
        for &index in group {
            rows[index].location = suffixes
                .label(parent(index))
                .to_string_lossy()
                .into_owned()
                .into();
        }
    }
}

/// The last two folders of a location, for a column that has no room for all of it.
fn brief(location: &str) -> String {
    let mut cuts = location.trim_end_matches('\\').rmatch_indices('\\').skip(1);
    match cuts.next() {
        // The name of a drive or server says enough by itself.
        Some((cut, _)) if cut > 3 => format!("…{}", &location[cut..]),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_location_is_told_by_its_last_folders() {
        let briefs = [r"C:\", r"C:\Users", r"C:\Users\Me", r"C:\Users\Me\Papers", r"\\server\Shared\Docs\2026"].map(brief);
        assert_eq!(briefs, ["", "", "", r"…\Me\Papers", r"…\Docs\2026"]);
    }

    #[test]
    fn labels_use_the_shortest_distinct_suffix_and_keep_drive_or_share() {
        let paths = [
            r"C:\Customers\Acme\2026\report.pdf",
            r"C:\Customers\Orion\2026\Report.pdf",
            r"C:\Customers\Orion\2025\report.pdf",
            r"D:\Projects\Acme\2026\invoice.pdf",
            r"E:\Projects\Acme\2026\invoice.pdf",
            r"\\first\Shared\Docs\notes.txt",
            r"\\second\Shared\docs\notes.txt",
        ]
        .map(PathBuf::from);
        let mut rows = paths
            .iter()
            .map(|path| SearchResultItem {
                name: path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
                    .into(),
                ..Default::default()
            })
            .collect::<Vec<_>>();
        label_locations(&mut rows, &paths);
        assert_eq!(
            rows.iter()
                .map(|row| row.location.as_str())
                .collect::<Vec<_>>(),
            [
                r"Acme\2026",
                r"Orion\2026",
                "2025",
                r"D:\Projects\Acme\2026",
                r"E:\Projects\Acme\2026",
                r"\\first\Shared\Docs",
                r"\\second\Shared\docs",
            ]
        );
    }
}
