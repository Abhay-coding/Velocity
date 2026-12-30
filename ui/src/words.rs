//! Messages that are put together away from the window, in the language of the interface.
//! They come from the same catalogs as the texts of the window. What has no translation stays English.
use std::{collections::HashMap, fmt::Display, sync::{atomic::{AtomicUsize, Ordering}, LazyLock}};

/// In the order of the languages in the settings, after English.
static CATALOGS: LazyLock<[HashMap<String, String>; 2]> = LazyLock::new(|| [
    read(include_str!("../../screens/translations/es/LC_MESSAGES/velocity-screens.po")),
    read(include_str!("../../screens/translations/fr/LC_MESSAGES/velocity-screens.po")),
]);
static LANGUAGE: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn choose(language: usize) {
    LANGUAGE.store(language, Ordering::Relaxed);
}

/// Puts the values where the text has `{}`.
pub(crate) fn say(text: &str, values: &[&dyn Display]) -> String {
    say_in(LANGUAGE.load(Ordering::Relaxed), text, values)
}

/// "1 file" or "3 files". Both are whole texts, because languages differ in more than an "s".
pub(crate) fn count(count: u64, one: &str) -> String {
    if count == 1 { say(&format!("1 {one}"), &[]) } else { say(&format!("{{}} {one}s"), &[&count]) }
}

fn say_in(language: usize, text: &str, values: &[&dyn Display]) -> String {
    let catalog = language.checked_sub(1).and_then(|at| CATALOGS.get(at));
    let text = catalog.and_then(|catalog| catalog.get(text)).map_or(text, String::as_str);
    let mut said = String::with_capacity(text.len());
    let mut parts = text.split("{}");
    said.push_str(parts.next().unwrap_or_default());
    for (at, part) in parts.enumerate() {
        if let Some(value) = values.get(at) {
            said.push_str(&value.to_string());
        }
        said.push_str(part);
    }
    said
}

fn read(catalog: &str) -> HashMap<String, String> {
    let quoted = |line: &str| line.trim().strip_prefix('"').and_then(|line| line.strip_suffix('"')).map(|text| text.replace("\\\"", "\"").replace("\\n", "\n"));
    let (mut words, mut id) = (HashMap::new(), None);
    for line in catalog.lines() {
        if let Some(text) = line.strip_prefix("msgid ").and_then(quoted) {
            id = Some(text);
        } else if let Some(text) = line.strip_prefix("msgstr ").and_then(quoted) {
            if let Some(id) = id.take().filter(|id| !id.is_empty() && !text.is_empty()) {
                words.insert(id, text);
            }
        }
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_follow_the_language_and_fall_back_to_english() {
        let text = "{} sent to the Windows Recycle Bin";
        assert_eq!(say_in(0, text, &[&2]), "2 sent to the Windows Recycle Bin");
        assert_eq!(say_in(1, text, &[&2]), "2 enviados a la Papelera de reciclaje de Windows");
        assert_eq!(say_in(2, text, &[&2]), "2 envoyés dans la Corbeille de Windows");
        assert_eq!(say_in(9, "No such text {}", &[&"{}"]), "No such text {}");
        assert_eq!(say_in(1, "No such text {}", &[&1]), "No such text 1");
    }

    #[test]
    fn every_translation_keeps_the_places_for_values() {
        for catalog in CATALOGS.iter() {
            assert!(catalog.len() > 150);
            for (id, text) in catalog {
                assert_eq!(id.matches("{}").count(), text.matches("{}").count(), "{id}");
            }
        }
        let missing: Vec<_> = CATALOGS[0].keys().filter(|id| !CATALOGS[1].contains_key(*id)).collect();
        assert!(missing.is_empty(), "{missing:?}");
    }
}
