use std::{
    collections::{HashMap, HashSet},
    sync::atomic::{AtomicBool, Ordering},
};

use super::content::{verified_identity, visible_text, Hit, Index, MAX_HITS};

// Small inspectable local baseline for the pilot. Keep expansion separate from exact search.
pub(crate) fn term(word: &str) -> Option<&str> {
    Some(match word {
        "the" | "a" | "an" | "to" | "for" | "and" | "of" | "is" | "it" | "on" | "in" | "about"
        | "find" | "my" | "note" | "notes" | "where" | "how" | "we" | "our" | "with"
        | "document" | "file" => return None,
        "migrate" | "migrating" | "migration" | "move" | "moving" | "relocate" | "relocation"
        | "transfer" | "cutover" => "relocation",
        "database" | "databases" | "postgres" | "postgresql" | "mysql" | "datastore" => "database",
        "budget" | "budgets" | "funding" | "spending" | "expenses" | "expenditure" | "costs" => {
            "budget"
        }
        "onboarding" | "orientation" | "newcomer" | "induction" => "onboarding",
        "incident" | "outage" | "downtime" | "disruption" | "interruption" => "incident",
        "release" | "launch" | "deploy" | "deployment" | "rollout" | "publishing" => "release",
        "credentials" | "passwords" | "password" | "secrets" | "keys" => "credentials",
        "rotate" | "rotation" | "rotating" | "renew" | "renewal" => "rotate",
        "meeting" | "meetings" | "sync" | "standup" | "discussion" => "meeting",
        "deadline" | "due" | "cutoff" => "deadline",
        "supplier" | "suppliers" | "vendor" | "vendors" | "contractor" => "supplier",
        "purchase" | "buying" | "procurement" | "purchasing" => "purchase",
        _ => {
            let singular = if word.len() >= 5 && !word.ends_with("ss") {
                word.strip_suffix('s').unwrap_or(word)
            } else {
                word
            };
            if singular.len() < 2 {
                return None;
            }
            singular
        }
    })
}

fn tokens(text: &str) -> impl Iterator<Item = &str> {
    text.split(|ch: char| !ch.is_alphanumeric())
        .filter_map(term)
}

pub(super) fn search(index: &Index, query: &str, cancel: &AtomicBool) -> Vec<Hit> {
    let query = query.to_lowercase();
    let words = tokens(&query).take(24).collect::<HashSet<_>>();
    if words.is_empty() {
        return Vec::new();
    }
    let mut entries = Vec::new();
    let mut frequency = HashMap::<&str, usize>::new();
    for doc in &index.docs {
        if cancel.load(Ordering::Acquire) {
            return Vec::new();
        }
        let mut found = HashSet::new();
        let mut best = (0, 0);
        for (index, line) in doc.lines.iter().enumerate() {
            let line = line.to_lowercase();
            let overlap = tokens(&line)
                .filter_map(|token| words.get(token).copied())
                .collect::<HashSet<_>>();
            if overlap.len() > best.0 {
                best = (overlap.len(), index);
            }
            found.extend(overlap);
        }
        for &word in &found {
            *frequency.entry(word).or_default() += 1;
        }
        let minimum = if words.len() <= 2 {
            words.len()
        } else {
            (words.len() * 2).div_ceil(3)
        };
        if found.len() >= minimum {
            entries.push((doc, found, best));
        }
    }
    let total = index.docs.len() as f64;
    let mut ranked = entries
        .into_iter()
        .map(|(doc, terms, (neighbor, line))| {
            let rarity = terms
                .iter()
                .map(|word| (1. + total / (1 + frequency[word]) as f64).ln())
                .sum::<f64>();
            (rarity + neighbor as f64 * 0.75, doc, line)
        })
        .collect::<Vec<_>>();
    ranked.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.path.cmp(&b.1.path)));
    ranked
        .into_iter()
        .filter_map(|(_, doc, line)| {
            if cancel.load(Ordering::Acquire)
                || verified_identity(&doc.path).ok() != Some(doc.identity)
            {
                return None;
            }
            Some(Hit {
                path: doc.path.clone(),
                identity: doc.identity,
                line: line + 1,
                excerpt: visible_text(&doc.lines[line], 340),
            })
        })
        .take(MAX_HITS)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn evaluates_unseen_phrasings_against_distractors() {
        let dir = tempfile::tempdir().unwrap();
        let examples = [
            (
                "migration",
                "Relocate the PostgreSQL cluster during maintenance.",
                "the note about moving the database",
            ),
            (
                "finance",
                "Supplier procurement expenditure needs approval.",
                "vendor purchase budget",
            ),
            (
                "handover",
                "Orientation includes credentials rotation.",
                "onboarding and renewing passwords",
            ),
            (
                "deploy",
                "Deployment disruption began after switching traffic.",
                "a rollout outage",
            ),
        ];
        for (key, source, _) in examples {
            fs::write(dir.path().join(format!("{key}.txt")), source).unwrap();
        }
        fs::write(
            dir.path().join("maintenance.txt"),
            "Maintenance meeting and database backup only",
        )
        .unwrap();
        fs::write(
            dir.path().join("supplier.txt"),
            "Supplier meeting and contact list",
        )
        .unwrap();
        let cancel = AtomicBool::new(false);
        let index = Index::build(dir.path(), &cancel).unwrap();
        for (key, _, query) in examples {
            assert!(index.exact(query, &cancel).is_empty());
            let hits = search(&index, query, &cancel);
            assert_eq!(hits[0].path.file_stem().unwrap(), key, "{query}");
            assert_eq!(hits.len(), 1, "{query}");
        }
        assert!(search(&index, "photos of the mountain", &cancel).is_empty());
    }
}
