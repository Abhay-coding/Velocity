//! Explains a search as removable filters and offers ways to finish typing it.

use std::{
    cell::RefCell,
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use chrono::Local;
use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use velocity_core::{
    file_kind::FileKind,
    index_provider::Ranking,
    plain_language::{self, Context},
    query_syntax::{filter, replace_token, tokenize, Operator},
};
use velocity_native::FolderProvider;

use crate::{folder_setup, LocationItem, QueryAction, SearchBar};

const SUGGESTIONS: usize = 5;
const HISTORY: usize = 50;

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Preferences {
    rank: Option<Ranking>,
    /// Off until someone turns it on.
    remember_searches: bool,
    searches: Vec<String>,
}

pub(crate) struct Assist {
    provider: Option<Arc<FolderProvider>>,
    path: Option<PathBuf>,
    preferences: RefCell<Preferences>,
    /// Text that should be searched for exactly as it was typed.
    exact: RefCell<String>,
    roots: RefCell<Vec<PathBuf>>,
}

pub(crate) struct Understood {
    pub query: String,
    pub chips: Vec<QueryAction>,
    pub reworded: bool,
    /// The text itself, offered as a request when it is not clearly one.
    offer: Option<QueryAction>,
}

/// Turn a clear request into filters. Everything else stays as it was typed.
pub(crate) fn understand(text: &str, folder: Option<&Path>, exact: bool) -> Understood {
    let text = text.trim();
    let mut result = Understood { query: text.into(), chips: Vec::new(), reworded: false, offer: None };
    if exact {
        // Quotes keep words such as "from" and "in" part of the name.
        return result;
    }
    let today = Local::now().date_naive();
    let Some(reading) = plain_language::read(text, &Context { today, folder }) else { return result };
    if !reading.certain {
        let expression = reading.expression();
        result.offer = Some(action(format!("Search as {}", describe(&expression)), expression, "Use these words as filters"));
        return result;
    }
    result.chips = reading.parts.iter().enumerate().map(|(index, part)| {
        action(describe(&part.filter), reading.without(index), "Remove filter")
    }).collect();
    result.query = reading.expression();
    result.reworded = true;
    result
}

/// Filters in words, for example "invoice, Images, Modified last week".
fn describe(expression: &str) -> String {
    let (tokens, _) = tokenize(expression);
    let words = tokens.iter().filter(|token| token.filter().is_none()).map(|token| token.text.as_str()).collect::<Vec<_>>().join(" ");
    let filters = tokens.iter().filter_map(|token| token.filter()).map(|(operator, argument)| operator.label(argument));
    (!words.is_empty()).then(|| format!("“{words}”")).into_iter().chain(filters).collect::<Vec<_>>().join(", ")
}

/// A search as people see it: their own words, then any filters by name.
pub(crate) fn in_words(search: &str) -> String {
    let (tokens, _) = tokenize(search);
    let words = tokens.iter().filter(|token| token.filter().is_none()).map(|token| &search[token.span.clone()]).collect::<Vec<_>>().join(" ");
    let filters = tokens.iter().filter_map(|token| token.filter()).map(|(operator, argument)| operator.label(argument));
    (!words.is_empty()).then_some(words).into_iter().chain(filters).collect::<Vec<_>>().join(" · ")
}

/// Day/month and month/day look the same, so ask instead of guessing.
pub(crate) fn unclear_date(text: &str) -> bool {
    text.split_whitespace().any(|word| {
        let parts: Vec<_> = word.split('/').collect();
        parts.len() == 3 && parts.iter().all(|part| !part.is_empty() && part.len() <= 4 && part.bytes().all(|byte| byte.is_ascii_digit()))
    })
}

fn action(label: String, expression: String, description: &str) -> QueryAction {
    QueryAction { label: label.into(), expression: expression.into(), description: description.into() }
}

fn values(operator: Operator) -> Vec<&'static str> {
    match operator {
        Operator::Type => FileKind::ALL.iter().map(|kind| kind.name()).collect(),
        Operator::Size => vec![">10mb", ">100mb", ">1gb", "<1mb", "empty"],
        Operator::Modified => vec!["today", "yesterday", "this week", "last week", "this month", "last month", "this year"],
        Operator::Sort => Ranking::ALL.iter().map(|rank| rank.name()).collect(),
        Operator::Extension => vec!["pdf", "docx", "xlsx", "jpg", "png", "mp4", "zip", "txt"],
        Operator::Folder => vec!["Downloads", "Documents", "Desktop", "Pictures"],
        _ => Vec::new(),
    }
}

impl Assist {
    pub fn wire(ui: &SearchBar, provider: Option<Arc<FolderProvider>>, path: Option<PathBuf>) -> Rc<Self> {
        let preferences = path.as_deref().and_then(|path| fs::read_to_string(path).ok())
            .and_then(|text| toml::from_str::<Preferences>(&text).ok()).unwrap_or_default();
        let assist = Rc::new(Self {
            provider, path,
            preferences: RefCell::new(preferences),
            exact: RefCell::default(),
            roots: RefCell::default(),
        });
        assist.show(ui);
        let weak = ui.as_weak();
        let ranked = assist.clone();
        ui.on_rank_requested(move |index| {
            let Some(ui) = weak.upgrade() else { return };
            let Some(rank) = Ranking::ALL.get(index as usize) else { return };
            ranked.change(&ui, |next| next.rank = Some(*rank));
            ui.invoke_refresh_search();
        });
        let weak = ui.as_weak();
        let exact = assist.clone();
        ui.on_exact_requested(move || {
            let Some(ui) = weak.upgrade() else { return };
            *exact.exact.borrow_mut() = ui.get_query_text().trim().to_owned();
            ui.invoke_refresh_search();
        });
        let weak = ui.as_weak();
        let remembered = assist.clone();
        ui.on_search_history_action(move |command| {
            let Some(ui) = weak.upgrade() else { return };
            remembered.change(&ui, |next| {
                if command == 0 { next.remember_searches = !next.remember_searches; }
                // Turning it off forgets everything, the same as "Clear".
                if command == 1 || !next.remember_searches { next.searches.clear(); }
            });
        });
        let weak = ui.as_weak();
        let located = assist.clone();
        ui.on_location_requested(move |index| {
            let Some(ui) = weak.upgrade() else { return };
            {
                let mut roots = located.roots.borrow_mut();
                match ui.get_search_locations().row_data(index.max(0) as usize).filter(|_| index >= 0) {
                    None => roots.clear(),
                    Some(item) => {
                        let path = PathBuf::from(item.path.as_str());
                        if roots.contains(&path) { roots.retain(|root| *root != path); } else { roots.push(path); }
                    }
                }
            }
            located.locate(&ui);
            ui.invoke_refresh_search();
        });
        assist
    }

    pub fn rank(&self) -> Ranking {
        self.preferences.borrow().rank.unwrap_or(Ranking::Newest)
    }

    pub fn roots(&self) -> Vec<PathBuf> {
        self.roots.borrow().clone()
    }

    pub fn set_rank(&self, ui: &SearchBar, rank: Ranking) {
        self.change(ui, |next| next.rank = Some(rank));
    }

    pub fn set_roots(&self, ui: &SearchBar, roots: Vec<PathBuf>) {
        *self.roots.borrow_mut() = roots;
        self.locate(ui);
    }

    pub fn exact(&self, text: &str) -> bool {
        let exact = self.exact.borrow();
        !exact.is_empty() && *exact == text.trim()
    }

    /// Keep the location menu in step with the folders in the index.
    pub fn show_locations(&self, ui: &SearchBar, folders: &[PathBuf]) {
        let shown = ui.get_search_locations();
        if shown.iter().map(|item| PathBuf::from(item.path.as_str())).eq(folders.iter().cloned()) { return; }
        self.roots.borrow_mut().retain(|root| folders.contains(root));
        ui.set_search_locations(ModelRc::new(VecModel::from(folders.iter().map(|path| LocationItem {
            name: path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default().into(),
            path: path.to_string_lossy().into_owned().into(),
            selected: false,
        }).collect::<Vec<_>>())));
        self.locate(ui);
    }

    fn locate(&self, ui: &SearchBar) {
        let roots = self.roots.borrow();
        let items = ui.get_search_locations();
        for index in 0..items.row_count() {
            let Some(mut item) = items.row_data(index) else { continue };
            let selected = roots.contains(&PathBuf::from(item.path.as_str()));
            if item.selected != selected {
                item.selected = selected;
                items.set_row_data(index, item);
            }
        }
        ui.set_location_label(match roots.as_slice() {
            [] => "Everywhere".into(),
            [one] => one.file_name().map_or_else(|| one.to_string_lossy().into_owned(), |name| name.to_string_lossy().into_owned()).into(),
            many => format!("{} locations", many.len()).into(),
        });
    }

    fn change(&self, ui: &SearchBar, change: impl FnOnce(&mut Preferences)) {
        let mut next = self.preferences.borrow().clone();
        change(&mut next);
        if let Some(error) = self.path.as_deref().and_then(|path| folder_setup::save(path, &next).err()) {
            ui.set_saved_message(format!("Could not save search settings. {error}").into());
        }
        *self.preferences.borrow_mut() = next;
        self.show(ui);
    }

    fn show(&self, ui: &SearchBar) {
        let preferences = self.preferences.borrow();
        let rank = preferences.rank.unwrap_or(Ranking::Newest);
        ui.set_rank_index(Ranking::ALL.iter().position(|item| *item == rank).unwrap_or(0) as i32);
        ui.set_remember_searches(preferences.remember_searches);
        ui.set_recent_searches(ModelRc::new(VecModel::from(
            preferences.searches.iter().take(8).map(|text| action(in_words(text), text.clone(), "")).collect::<Vec<_>>(),
        )));
    }

    /// Someone opened a result, so this search was worth keeping.
    pub fn remember(&self, ui: &SearchBar, text: &str) {
        let text = text.trim();
        if !self.preferences.borrow().remember_searches || text.chars().count() < 2
            || self.preferences.borrow().searches.first().is_some_and(|first| first == text)
        {
            return;
        }
        self.change(ui, |next| {
            next.searches.retain(|search| !search.eq_ignore_ascii_case(text));
            next.searches.insert(0, text.to_owned());
            next.searches.truncate(HISTORY);
        });
    }

    pub fn suggest(&self, text: &str, understood: &Understood, saved: &[String]) -> Vec<QueryAction> {
        let typed = text.trim();
        if typed.is_empty() { return Vec::new(); }
        let mut found = Vec::new();
        found.extend(understood.offer.clone());
        let (tokens, open_quote) = tokenize(text);
        let last = tokens.last().filter(|token| token.span.end == text.len() && !open_quote);
        if let Some((token, (operator, argument))) = last.and_then(|token| Some((token, token.filter()?))) {
            let argument = argument.to_lowercase();
            for value in values(operator) {
                if value.to_lowercase().starts_with(&argument) && !value.eq_ignore_ascii_case(&argument) {
                    let typed = filter(operator, value);
                    found.push(action(operator.label(value), replace_token(text, token.span.clone(), &typed), "Finish this filter"));
                }
            }
        }
        let lower = typed.to_lowercase();
        let starts = |search: &String| search.to_lowercase().starts_with(&lower) && !search.eq_ignore_ascii_case(typed);
        found.extend(saved.iter().filter(|search| starts(search)).take(2)
            .map(|search| action(format!("Saved: {}", in_words(search)), search.clone(), "Run this saved search")));
        found.extend(self.preferences.borrow().searches.iter().filter(|search| starts(search)).take(3)
            .map(|search| action(format!("Recent: {}", in_words(search)), search.clone(), "Search for this again")));
        if let (Some(provider), Some(token)) = (&self.provider, last.filter(|token| !token.operator && !token.quoted)) {
            let (words, folders) = provider.complete(&token.text, 3);
            found.extend(words.into_iter().map(|word| action(word.clone(), replace_token(text, token.span.clone(), &word), "Finish this word")));
            found.extend(folders.into_iter().filter(|folder| !folder.contains('"')).take(1).map(|folder| {
                action(format!("In {folder}"), replace_token(text, token.span.clone(), &format!("in:\"{folder}\"")), "Search inside this folder")
            }));
        }
        let mut seen = HashSet::from([lower.clone()]);
        found.retain(|item| seen.insert(item.expression.trim().to_lowercase()));
        found.truncate(SUGGESTIONS);
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assist(searches: &[&str]) -> Assist {
        Assist {
            provider: None, path: None, exact: RefCell::default(), roots: RefCell::default(),
            preferences: RefCell::new(Preferences {
                rank: None, remember_searches: true, searches: searches.iter().map(|text| (*text).to_owned()).collect(),
            }),
        }
    }

    fn labels(assist: &Assist, text: &str) -> Vec<String> {
        assist.suggest(text, &understand(text, None, false), &["Invoices 2025".into()]).iter().map(|item| item.label.to_string()).collect()
    }

    #[test]
    fn clear_requests_become_removable_filters() {
        let understood = understand("invoice pdfs in Downloads larger than 10 mb", None, false);
        assert_eq!(understood.query, "invoice type:pdf in:Downloads size:>10mb");
        assert_eq!(understood.chips.iter().map(|chip| chip.label.as_str()).collect::<Vec<_>>(), ["PDFs", "In Downloads", "Larger than 10 MB"]);
        assert_eq!(understood.chips[2].expression, "invoice type:pdf in:Downloads");
        // What is left after removing a filter still means the same thing.
        assert_eq!(understand(&understood.chips[1].expression, None, false).query, "invoice type:pdf size:>10mb");
        // The examples on the home page.
        for (example, chips) in [("PDFs from last week larger than 1 MB", 3), ("holiday photos from last year", 2), ("large videos", 2), ("PDFs but not draft", 2)] {
            assert_eq!(understand(example, None, false).chips.len(), chips, "{example}");
        }
        let exact = understand("photos from last week", None, true);
        assert!(!exact.reworded && exact.chips.is_empty() && exact.query == "photos from last week");
    }

    #[test]
    fn suggests_filters_saved_searches_and_history() {
        let assist = assist(&["invoice march", "holiday"]);
        assert_eq!(labels(&assist, "inv"), ["Saved: Invoices 2025", "Recent: invoice march"]);
        assert_eq!(labels(&assist, "report type:p"), ["PDFs", "Presentations", "Programs"]);
        assert_eq!(labels(&assist, "holiday photos"), ["Search as “holiday”, Images"]);
        assert_eq!(in_words("\"old plan\" ext:pdf content:\"harbour tour\""), "\"old plan\" · Format pdf · Containing harbour tour");
        assert!(labels(&assist, "").is_empty());
        assert!(labels(&assist, "zzz").is_empty());
    }

    #[test]
    fn only_slashed_dates_are_unclear() {
        assert!(unclear_date("PDFs modified 01/12/2026"));
        assert!(!unclear_date("a/b/c src/main/java 2026-12-01 1/2"));
    }
}
