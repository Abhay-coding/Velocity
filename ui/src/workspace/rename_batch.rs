//! Renaming many items at once. The preview is pure, so it can follow every key press.
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

use anyhow::{ensure, Context, Result};
use regex::{NoExpand, Regex, RegexBuilder};

use crate::file_jobs::{self, Identity, Receipt};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum Case {
    #[default]
    Keep,
    Lower,
    Upper,
    Title,
}

#[derive(Clone, Debug)]
pub(super) struct Rule {
    /// {name}, {n}, {date}, {folder} and {ext}. The extension stays unless {ext} is used.
    pub pattern: String,
    pub find: String,
    pub replace: String,
    pub regex: bool,
    pub start: i64,
    pub step: i64,
    pub digits: usize,
    pub case: Case,
}

impl Default for Rule {
    fn default() -> Self {
        Self {
            pattern: "{name}".into(),
            find: String::new(),
            replace: String::new(),
            regex: false,
            start: 1,
            step: 1,
            digits: 1,
            case: Case::Keep,
        }
    }
}

struct Item {
    path: PathBuf,
    name: String,
    stem: String,
    extension: String,
    date: String,
    identity: Option<Identity>,
}

pub(super) struct Batch {
    items: Vec<Item>,
    /// Lowercase names in each folder, without the items of this batch.
    others: HashMap<PathBuf, HashSet<String>>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Problem {
    Unavailable,
    Invalid,
    Twice,
    Taken,
}

impl Problem {
    pub fn text(self) -> &'static str {
        match self {
            Self::Unavailable => "In use or unavailable",
            Self::Invalid => "Not a valid name",
            Self::Twice => "Same name twice",
            Self::Taken => "Name already exists here",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Change {
    pub name: String,
    pub problem: Option<Problem>,
    pub changed: bool,
}

fn title_case(text: &str) -> String {
    let mut start = true;
    text.chars()
        .flat_map(|ch| {
            let first = std::mem::replace(&mut start, !ch.is_alphanumeric() && ch != '\'');
            let upper = first.then(|| ch.to_uppercase().collect::<String>());
            upper.unwrap_or_else(|| ch.to_lowercase().collect()).chars().collect::<Vec<_>>()
        })
        .collect()
}

impl Batch {
    /// Reads what the preview needs once. Runs on a worker.
    pub fn read(paths: Vec<PathBuf>, cancel: &AtomicBool) -> Result<Self> {
        ensure!(!paths.is_empty(), "Select the items to rename first");
        let mut others: HashMap<PathBuf, HashSet<String>> = HashMap::new();
        let mut items = Vec::with_capacity(paths.len());
        for path in paths {
            ensure!(!cancel.load(Ordering::Acquire), "Canceled");
            let folder = path.parent().context("This item cannot be renamed")?;
            if !others.contains_key(folder) {
                let names = std::fs::read_dir(folder)
                    .with_context(|| format!("Could not read {}", folder.display()))?
                    .flatten()
                    .map(|child| child.file_name().to_string_lossy().to_lowercase())
                    .collect();
                others.insert(folder.to_owned(), names);
            }
            let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let data = path.symlink_metadata().ok();
            let folder = data.as_ref().is_some_and(|data| data.is_dir());
            let part = |part: Option<&std::ffi::OsStr>| part.unwrap_or_default().to_string_lossy().into_owned();
            let (stem, extension) = if folder {
                (name.clone(), String::new())
            } else {
                (part(path.file_stem()), path.extension().map(|_| format!(".{}", part(path.extension()))).unwrap_or_default())
            };
            let date = data
                .and_then(|data| data.modified().ok())
                .map(|time| chrono::DateTime::<chrono::Local>::from(time).format("%Y-%m-%d").to_string())
                .unwrap_or_default();
            // A name that is not valid Unicode cannot be written back safely.
            let identity = path.file_name().and_then(|name| name.to_str()).and_then(|_| file_jobs::file_identity(&path).ok());
            items.push(Item { name, stem, extension, date, identity, path });
        }
        for item in &items {
            if let Some(names) = item.path.parent().and_then(|folder| others.get_mut(folder)) {
                names.remove(&item.name.to_lowercase());
            }
        }
        Ok(Self { items, others })
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.items.iter().map(|item| item.name.as_str())
    }

    /// The new name of every item, in order.
    pub fn preview(&self, rule: &Rule) -> Result<Vec<Change>> {
        let find = (!rule.find.is_empty())
            .then(|| {
                let pattern = if rule.regex { rule.find.clone() } else { regex::escape(&rule.find) };
                RegexBuilder::new(&pattern).case_insensitive(!rule.regex).size_limit(1 << 20).build()
            })
            .transpose()
            .context("This search pattern is not complete")?;
        let mut changes: Vec<_> = self.items.iter().enumerate().map(|(at, item)| self.change(at, item, rule, find.as_ref())).collect();
        let key = |item: &'_ Item, change: &Change| change.name.to_lowercase() + "\0" + &item.path.parent().map(|p| p.to_string_lossy()).unwrap_or_default();
        let mut counts: HashMap<String, usize> = HashMap::new();
        for (item, change) in self.items.iter().zip(&changes) {
            *counts.entry(key(item, change)).or_default() += 1;
        }
        for (item, change) in self.items.iter().zip(&mut changes) {
            if change.problem.is_some() || !change.changed && counts[&key(item, change)] < 2 {
                continue;
            }
            let taken = item
                .path
                .parent()
                .and_then(|folder| self.others.get(folder))
                .is_some_and(|names| names.contains(&change.name.to_lowercase()));
            change.problem = if counts[&key(item, change)] > 1 {
                Some(Problem::Twice)
            } else {
                taken.then_some(Problem::Taken)
            };
        }
        Ok(changes)
    }

    fn change(&self, at: usize, item: &Item, rule: &Rule, find: Option<&Regex>) -> Change {
        let stem = match find {
            Some(find) if rule.regex => find.replace_all(&item.stem, rule.replace.as_str()),
            Some(find) => find.replace_all(&item.stem, NoExpand(&rule.replace)),
            None => item.stem.as_str().into(),
        };
        let stem = match rule.case {
            Case::Keep => stem.into_owned(),
            Case::Lower => stem.to_lowercase(),
            Case::Upper => stem.to_uppercase(),
            Case::Title => title_case(&stem),
        };
        let number = rule.start.saturating_add((at as i64).saturating_mul(rule.step));
        let folder = item.path.parent().and_then(Path::file_name).unwrap_or_default().to_string_lossy();
        // One pass, so a file called "{n}" is never expanded a second time.
        let mut name = String::new();
        let mut rest = rule.pattern.as_str();
        let mut extension = false;
        while let Some(open) = rest.find('{') {
            name.push_str(&rest[..open]);
            rest = &rest[open..];
            let token = rest.find('}').map(|close| &rest[..=close]);
            match token {
                Some("{name}") => name.push_str(&stem),
                Some("{n}") => name.push_str(&format!("{number:0width$}", width = rule.digits.min(12))),
                Some("{date}") => name.push_str(&item.date),
                Some("{folder}") => name.push_str(&folder),
                Some("{ext}") => {
                    extension = true;
                    name.push_str(&item.extension);
                }
                _ => {
                    name.push('{');
                    rest = &rest[1..];
                    continue;
                }
            }
            rest = &rest[token.map_or(1, str::len)..];
        }
        name.push_str(rest);
        if !extension {
            name.push_str(&item.extension);
        }
        let problem = if item.identity.is_none() {
            Some(Problem::Unavailable)
        } else {
            (!crate::archives::valid_filename(&name)).then_some(Problem::Invalid)
        };
        Change { changed: name != item.name, name, problem }
    }

    /// Renames what the preview showed. Names may be swapped inside the batch.
    pub fn run(&self, changes: &[Change], cancel: &AtomicBool, mut progress: impl FnMut(usize, usize)) -> (Vec<Receipt>, Vec<PathBuf>, String) {
        struct Move {
            now: PathBuf,
            target: PathBuf,
            identity: Identity,
            original: PathBuf,
        }
        let lower = |path: &Path| path.to_string_lossy().to_lowercase();
        let mut steps: Vec<Option<Move>> = self
            .items
            .iter()
            .zip(changes)
            .filter(|(_, change)| change.changed && change.problem.is_none())
            .filter_map(|(item, change)| {
                Some(Some(Move {
                    now: item.path.clone(),
                    target: item.path.with_file_name(&change.name),
                    identity: item.identity?,
                    original: item.path.clone(),
                }))
            })
            .collect();
        let total = steps.len();
        // Names that members of this batch still occupy, and who waits for each of them.
        let mut occupied: HashSet<String> = steps.iter().flatten().map(|step| lower(&step.now)).collect();
        let mut waiting: HashMap<String, usize> = HashMap::new();
        let mut ready = Vec::new();
        for (at, step) in steps.iter().enumerate().rev() {
            let Some(step) = step else { continue };
            let target = lower(&step.target);
            if occupied.contains(&target) && target != lower(&step.now) {
                waiting.insert(target, at);
            } else {
                ready.push(at);
            }
        }
        let (mut receipts, mut arrived, mut problems) = (Vec::new(), Vec::new(), Vec::new());
        let (mut parked, mut done, mut canceled, mut circle) = (0, 0, 0, 0);
        let label = |path: &Path| path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        loop {
            let Some(at) = ready.pop() else {
                // Only circles are left, such as a swap. One item steps aside and opens the circle.
                while circle < steps.len() && steps[circle].is_none() {
                    circle += 1;
                }
                let Some(step) = steps.get_mut(circle).and_then(Option::as_mut) else { break };
                let freed = lower(&step.now);
                if cancel.load(Ordering::Acquire) {
                    canceled += 1;
                    steps[circle] = None;
                } else {
                    parked += 1;
                    let aside = format!(".velocity-rename-{}-{parked}", std::process::id());
                    match file_jobs::rename_checked(&step.now, &aside, step.identity) {
                        Ok(receipt) => {
                            receipts.push(receipt);
                            step.now.set_file_name(aside);
                        }
                        Err(error) => {
                            problems.push(format!("{} · {error:#}", label(&step.now)));
                            steps[circle] = None;
                        }
                    }
                }
                occupied.remove(&freed);
                ready.extend(waiting.remove(&freed));
                continue;
            };
            let Some(step) = steps[at].take() else { continue };
            let freed = lower(&step.now);
            let moved_aside = step.now != step.original;
            if cancel.load(Ordering::Acquire) && !moved_aside {
                canceled += 1;
            } else {
                match file_jobs::rename_checked(&step.now, &label(&step.target), step.identity) {
                    Ok(receipt) => {
                        receipts.push(receipt);
                        arrived.push(step.target.clone());
                        done += 1;
                        progress(done, total);
                    }
                    Err(error) => {
                        problems.push(format!("{} · {error:#}", label(&step.original)));
                        if moved_aside {
                            // Never leave an item under its temporary name.
                            match file_jobs::rename_checked(&step.now, &label(&step.original), step.identity) {
                                Ok(receipt) => receipts.push(receipt),
                                Err(_) => problems.push(format!("{} is now called {}", label(&step.original), step.now.display())),
                            }
                        }
                    }
                }
            }
            // After a failure the name is still in use, and Windows refuses to replace it.
            occupied.remove(&freed);
            ready.extend(waiting.remove(&freed));
        }
        let mut parts = vec![format!("{done} renamed")];
        if canceled > 0 {
            parts.push(format!("{canceled} left unchanged after canceling"));
        }
        if !problems.is_empty() {
            parts.push(format!("{} failed", problems.len()));
            parts.extend(problems.into_iter().take(3));
        }
        (receipts, arrived, parts.join(" · "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn batch(root: &Path, names: &[&str]) -> Batch {
        for name in names {
            fs::write(root.join(name), name).unwrap();
        }
        Batch::read(names.iter().map(|name| root.join(name)).collect(), &AtomicBool::new(false)).unwrap()
    }

    fn names(changes: &[Change]) -> Vec<&str> {
        changes.iter().map(|change| change.name.as_str()).collect()
    }

    #[test]
    fn patterns_number_replace_and_change_case() {
        let root = tempfile::tempdir().unwrap();
        let batch = batch(root.path(), &["IMG_1.JPG", "img_2.jpg", "no extension", "{n}.txt"]);
        let rule = |rule: Rule| batch.preview(&rule).unwrap();
        let numbered = rule(Rule { pattern: "Trip {n}".into(), start: 9, step: 2, digits: 3, ..Rule::default() });
        assert_eq!(names(&numbered), ["Trip 009.JPG", "Trip 011.jpg", "Trip 013", "Trip 015.txt"]);
        let found = rule(Rule { find: "img_".into(), replace: "$1 ".into(), ..Rule::default() });
        assert_eq!(names(&found)[..2], ["$1 1.JPG", "$1 2.jpg"]);
        let pattern = rule(Rule { find: r"(?i)img_(\d)".into(), replace: "$1-photo".into(), regex: true, ..Rule::default() });
        assert_eq!(names(&pattern)[..2], ["1-photo.JPG", "2-photo.jpg"]);
        let title = rule(Rule { case: Case::Title, ..Rule::default() });
        assert_eq!(names(&title), ["Img_1.JPG", "Img_2.jpg", "No Extension", "{N}.txt"]);
        // A token inside a real name is only text.
        assert_eq!(names(&rule(Rule { pattern: "{name}-{n}".into(), ..Rule::default() }))[3], "{n}-4.txt");
        assert!(batch.preview(&Rule { find: "(".into(), regex: true, ..Rule::default() }).is_err());
    }

    #[test]
    fn conflicts_are_found_before_anything_changes() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("Taken 2.txt"), "other").unwrap();
        let batch = batch(root.path(), &["a.txt", "b.txt"]);
        let problems = |pattern: &str| {
            let changes = batch.preview(&Rule { pattern: pattern.into(), ..Rule::default() }).unwrap();
            changes.iter().map(|change| change.problem).collect::<Vec<_>>()
        };
        assert_eq!(problems("same"), [Some(Problem::Twice); 2]);
        assert_eq!(problems("taken {n}"), [None, Some(Problem::Taken)]);
        assert_eq!(problems("bad/{n}"), [Some(Problem::Invalid); 2]);
        assert_eq!(problems("{name}"), [None; 2]);
        // A name that appears after the preview is still never replaced.
        let changes = batch.preview(&Rule { pattern: "new {n}".into(), ..Rule::default() }).unwrap();
        fs::write(root.path().join("new 1.txt"), "arrived later").unwrap();
        let (_, _, message) = batch.run(&changes, &AtomicBool::new(false), |_, _| {});
        assert!(message.contains("1 renamed") && message.contains("1 failed"), "{message}");
        assert_eq!(fs::read(root.path().join("new 1.txt")).unwrap(), b"arrived later");
        assert_eq!(fs::read(root.path().join("a.txt")).unwrap(), b"a.txt");
    }

    #[test]
    fn names_can_shift_and_swap_and_everything_can_be_undone() {
        let root = tempfile::tempdir().unwrap();
        let count = 3000;
        let all: Vec<_> = (1..=count).map(|n| format!("{n}.txt")).collect();
        let shifted = batch(root.path(), &all.iter().map(String::as_str).collect::<Vec<_>>());
        let rule = Rule { pattern: "{n}".into(), start: 2, ..Rule::default() };
        let changes = shifted.preview(&rule).unwrap();
        let created = |name: &str| fs::metadata(root.path().join(name)).unwrap().created().unwrap();
        let before = created("3000.txt");
        assert!(changes.iter().all(|change| change.problem.is_none()));
        let (receipts, arrived, message) = shifted.run(&changes, &AtomicBool::new(false), |_, _| {});
        assert_eq!((receipts.len(), arrived.len()), (count, count), "{message}");
        assert_eq!(fs::read(root.path().join("3001.txt")).unwrap(), b"3000.txt");
        assert_eq!(created("3001.txt"), before);
        assert_eq!(fs::read(root.path().join("2.txt")).unwrap(), b"1.txt");
        for mut receipt in receipts.into_iter().rev() {
            receipt.toggle().unwrap();
        }
        assert_eq!(fs::read(root.path().join("1.txt")).unwrap(), b"1.txt");

        let other = tempfile::tempdir().unwrap();
        let swap = batch(other.path(), &["a.txt", "b.txt", "c.txt"]);
        let to = |name: &str| Change { name: name.into(), problem: None, changed: true };
        let (receipts, _, message) = swap.run(&[to("b.txt"), to("c.txt"), to("A.txt")], &AtomicBool::new(false), |_, _| {});
        assert!(message.starts_with("3 renamed") && !message.contains("failed"), "{message}");
        assert_eq!(fs::read(other.path().join("a.txt")).unwrap(), b"c.txt");
        assert_eq!(fs::read(other.path().join("b.txt")).unwrap(), b"a.txt");
        for mut receipt in receipts.into_iter().rev() {
            receipt.toggle().unwrap();
        }
        assert_eq!(fs::read(other.path().join("a.txt")).unwrap(), b"a.txt");
        assert_eq!(fs::read_dir(other.path()).unwrap().count(), 3);
    }
}
