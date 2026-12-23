use chrono::Local;
use std::path::Path;

use slint::{ComponentHandle, Model, ModelRc, VecModel};
use velocity_core::{
    date_filter::DateRange,
    file_kind::FileKind,
    index_provider::Ranking,
    query_syntax::{complete, replace_token, tokenize, Operator},
    size_filter::SizeRange,
};

use crate::{assist::{self, Assist}, QueryAction, QueryParts, SearchBar};

pub(crate) fn wire(ui: &SearchBar) {
    let weak = ui.as_weak();
    ui.on_split_filters(move |text, filters, typing| {
        let native = weak.upgrade().is_some_and(|ui| ui.get_native_backend());
        let (words, filters) = native.then(|| split(&text, &filters, typing)).flatten()
            .unwrap_or_else(|| (text.into(), filters.into()));
        QueryParts { words: words.into(), filters: filters.into() }
    });
    let weak = ui.as_weak();
    ui.on_apply_search_filter(move |kind, value| {
        let Some(ui) = weak.upgrade() else { return };
        match filter_expression(kind.as_str(), value.as_str(), ui.get_visual_filters().as_str()) {
            Ok(expression) => ui.invoke_restore_filters(expression.into()),
            Err(message) => ui.set_filter_error(message.into()),
        }
    });
}

/// Filters typed without a space after them become chips when someone leaves the box.
/// The search stays the same, so the results and the selected row stay as well.
pub(crate) fn settle(ui: &SearchBar, assist: &Assist, folder: Option<&Path>) {
    let (text, filters) = (ui.get_query_text(), ui.get_visual_filters());
    if !ui.get_native_backend() || assist.exact(&text) {
        return;
    }
    let Some((words, lifted)) = split(&text, &filters, false) else { return };
    let search = |text: &str, filters: &str| {
        let whole = combine(&assist::understand(text, folder, false).query, filters);
        let mut parts: Vec<_> = tokenize(&whole).0.into_iter().map(|token| whole[token.span].to_owned()).collect();
        parts.sort();
        parts
    };
    let same = search(&text, &filters) == search(&words, &lifted);
    ui.invoke_show_parts(words.as_str().into(), lifted.into());
    if same {
        update(ui, &words, assist, folder);
    } else {
        ui.invoke_refresh_search();
    }
}

/// Moves finished filters from the words to the filters, which show as chips.
/// While someone types, only the filter they just ended moves. None leaves everything as it is.
fn split(text: &str, filters: &str, typing: bool) -> Option<(String, String)> {
    // The app launcher has its own words.
    if text.trim_start().starts_with('>') {
        return None;
    }
    let (tokens, open_quote) = tokenize(text);
    let ended = text.ends_with(char::is_whitespace) || (text.ends_with('"') && !open_quote);
    if typing && !ended {
        return None;
    }
    let first = if typing { tokens.len().saturating_sub(1) } else { 0 };
    let finished: Vec<_> = tokens[first..].iter()
        .filter_map(|token| token.filter().filter(|(operator, argument)| is_finished(*operator, argument)).map(|(operator, _)| (operator, token.span.clone())))
        .collect();
    if finished.is_empty() {
        return None;
    }
    // A new date or size takes the place of the old one. Every excluded word counts.
    let mut filters = filters.trim().to_owned();
    for token in tokenize(&filters).0.iter().rev() {
        let replaced = token.filter().is_some_and(|(kind, _)| finished.iter().any(|(operator, span)| {
            *operator == kind && (kind != Operator::Exclude || filters[token.span.clone()] == text[span.clone()])
        }));
        if replaced { filters = replace_token(&filters, token.span.clone(), ""); }
    }
    let mut words = text.to_owned();
    for (_, span) in finished.iter().rev() {
        words = replace_token(&words, span.clone(), "");
    }
    for (_, span) in finished {
        filters = combine(&filters, &text[span]);
    }
    let mut words = words.trim().to_owned();
    // The next word stays apart from the one before the filter.
    if typing && !words.is_empty() { words.push(' '); }
    Some((words, filters))
}

/// Whether the search understands the filter as it is, so nobody is still typing its value.
fn is_finished(operator: Operator, argument: &str) -> bool {
    let argument = argument.trim().to_lowercase();
    match operator {
        Operator::Files | Operator::Folders => argument.is_empty(),
        _ if argument.is_empty() => false,
        Operator::Extension => argument.split(';').all(|format| {
            let format = format.strip_prefix('.').unwrap_or(format);
            !format.is_empty() && format.chars().all(char::is_alphanumeric)
        }),
        Operator::Folder => Path::new(&argument).is_absolute()
            || (!argument.contains(['/', '\\', ':', '*', '?']) && !matches!(argument.as_str(), "." | "..")),
        Operator::Modified => DateRange::resolve(&argument, Local::now().date_naive()).is_some(),
        Operator::Type => FileKind::parse_list(&argument).is_some(),
        Operator::Size => SizeRange::parse(&argument).is_some(),
        Operator::Sort => Ranking::parse(&argument).is_some(),
        Operator::Exclude | Operator::Content => true,
    }
}

fn filter_expression(kind: &str, value: &str, query: &str) -> Result<String, &'static str> {
    let value = value.trim();
    let operator = Operator::parse(kind).ok_or("Choose a search filter.")?;
    let argument = match operator {
        Operator::Extension => {
            let formats: Vec<_> = value
                .split([',', ';'])
                .map(|format| format.trim().trim_start_matches('.'))
                .collect();
            if !formats.iter().all(|format| !format.is_empty() && format.chars().all(char::is_alphanumeric)) {
                return Err("Enter one or more file extensions, such as pdf, docx.");
            }
            formats.join(";")
        }
        Operator::Folder | Operator::Exclude => {
            if value.is_empty() || value.contains(['"', '\r', '\n']) {
                return Err(if operator == Operator::Folder { "Enter a folder name or full path." } else { "Enter the text to exclude from filenames." });
            }
            if operator == Operator::Folder
                && (value.contains(['*', '?']) || matches!(value, "." | "..")
                    || (!std::path::Path::new(value).is_absolute() && value.contains(['/', '\\', ':'])))
            {
                return Err("Enter a folder name or full path.");
            }
            format!("\"{value}\"")
        }
        Operator::Modified => {
            // Keep "last week" as it is, so a saved search follows the calendar.
            let value = value.to_lowercase();
            DateRange::resolve(&value, Local::now().date_naive())
                .ok_or("Enter a date or range, such as 2026-12-01..2026-12-05, or use today or last week.")?;
            if value.contains(char::is_whitespace) { format!("\"{value}\"") } else { value }
        }
        Operator::Type => {
            FileKind::parse_list(value).ok_or(operator.instruction())?;
            value.into()
        }
        Operator::Size => {
            let value: String = value.split_whitespace().collect();
            SizeRange::parse(&value.to_lowercase()).ok_or("Enter a size such as >10mb, <500kb or 1mb..5mb.")?;
            value
        }
        Operator::Content => {
            if value.is_empty() || value.contains(['"', '\r', '\n']) {
                return Err("Enter the words to find inside files, without quotation marks.");
            }
            format!("\"{value}\"")
        }
        _ => return Err("Choose Files or Folders in the toolbar."),
    };

    let (tokens, _) = tokenize(query);
    let predicate = format!("{}:{argument}", operator.name());
    if let Some(token) = tokens.iter().rev().find(|token| token.filter().is_some_and(|(kind, _)| kind == operator)) {
        return Ok(replace_token(query, token.span.clone(), &predicate));
    }
    let query = query.trim();
    Ok(if query.is_empty() { predicate } else { format!("{query} {predicate}") })
}

pub(crate) fn update(ui: &SearchBar, text: &str, assist: &Assist, folder: Option<&Path>) {
    if !ui.get_native_backend() {
        return;
    }
    let (tokens, open_quote) = tokenize(text);
    let mut hint = if open_quote {
        "Close the quoted phrase.".into()
    } else {
        String::new()
    };
    let mut completions = Vec::new();
    if let Some(token) = tokens.last().filter(|token| token.span.end == text.len()) {
        if let Some((operator, argument)) = token.filter() {
            if argument.is_empty()
                || matches!(operator, Operator::Files | Operator::Folders)
                || (operator == Operator::Modified
                    && velocity_core::date_filter::DateRange::parse(argument).is_none())
            {
                hint = operator.instruction().into();
            }
        } else if token.operator && !open_quote && !token.text.contains(['/', '\\']) {
            let (name, argument) = token.text.split_once(':').unwrap_or((&token.text, ""));
            let raw_argument = text[token.span.clone()]
                .split_once(':')
                .map_or(argument, |(_, value)| value);
            for operator in complete(name) {
                let replacement = format!("{}:{raw_argument}", operator.name());
                let expression = replace_token(text, token.span.clone(), &replacement);
                completions.push(action(
                    format!("{}:", operator.name()),
                    expression,
                    operator.instruction(),
                ));
            }
            if !completions.is_empty() {
                hint = "Choose a corrected filter.".into();
            }
        }
    }
    let understood = assist::understand(text, folder, assist.exact(text));
    let suggestions = if hint.is_empty() || completions.is_empty() {
        let saved: Vec<_> = ui.get_saved_searches().iter().map(|search| search.expression.to_string()).filter(|text| !text.is_empty()).collect();
        assist.suggest(text, &understood, &saved)
    } else {
        Vec::new()
    };
    ui.set_reworded(understood.reworded);
    ui.set_search_suggestions(ModelRc::new(VecModel::from(suggestions)));
    ui.set_query_note(if assist::unclear_date(text) { "Write dates as YYYY-MM-DD, for example 2026-12-01." } else { "" }.into());
    ui.set_query_filters(ModelRc::new(VecModel::from(if understood.reworded { understood.chips } else { filter_actions(text) })));
    ui.set_syntax_hint(hint.into());
    ui.set_operator_suggestions(ModelRc::new(VecModel::from(completions)));
    ui.set_visual_filter_actions(ModelRc::new(VecModel::from(filter_actions(&ui.get_visual_filters()))));
}

pub(crate) fn combine(query: &str, filters: &str) -> String {
    match (query.trim(), filters.trim()) {
        (query, "") => query.into(),
        ("", filters) => filters.into(),
        (query, filters) => format!("{query} {filters}"),
    }
}

fn filter_actions(text: &str) -> Vec<QueryAction> {
    let (tokens, _) = tokenize(text);
    tokens.iter()
        .filter_map(|token| {
            let (operator, argument) = token.filter()?;
            if argument.is_empty() && !matches!(operator, Operator::Files | Operator::Folders) {
                return None;
            }
            Some(action(
                operator.label(argument),
                replace_token(text, token.span.clone(), ""),
                "Remove filter",
            ))
        })
        .collect()
}

fn action(label: String, expression: String, description: &str) -> QueryAction {
    QueryAction {
        label: label.into(),
        expression: expression.into(),
        description: description.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn moved(text: &str, filters: &str, typing: bool) -> Option<(String, String)> {
        split(text, filters, typing)
    }

    fn parts(words: &str, filters: &str) -> Option<(String, String)> {
        Some((words.into(), filters.into()))
    }

    #[test]
    fn a_typed_filter_moves_once_it_is_finished() {
        for unfinished in ["ext:pdf", "ext: ", "content:\"harbour to", "content:\"\"", "size:big10 ", "modified:01/12/2026 ", "in:a/b ", "report ", "\"meeting notes\"", "exr:pdf ", ">size:1mb ", ""] {
            assert_eq!(moved(unfinished, "", true), None, "{unfinished}");
        }
        assert_eq!(moved("content:\"harbour tour\"", "", true), parts("", "content:\"harbour tour\""));
        assert_eq!(moved("report ext:pdf ", "", true), parts("report ", "ext:pdf"));
        assert_eq!(moved("folder: ", "", true), parts("", "folder:"));
        // Someone may still be changing an earlier filter.
        assert_eq!(moved("ext:p report ", "", true), None);
    }

    #[test]
    fn chosen_and_saved_filters_all_move() {
        assert_eq!(moved("ext:pdf Größe modified:\"last week\" 東京", "", false), parts("Größe 東京", "ext:pdf modified:\"last week\""));
        assert_eq!(moved("budget draft", "ext:pdf", false), None);
        // Quoted words stay words, whatever they look like.
        assert_eq!(moved("\"ext:pdf\" size:>10mb", "", false), parts("\"ext:pdf\"", "size:>10mb"));
        assert_eq!(moved("exclude:old exclude:draft", "exclude:draft exclude:copy", false), parts("", "exclude:copy exclude:old exclude:draft"));
        assert_eq!(moved("size:>10mb", "ext:pdf size:<1mb in:\"Client Work\"", false), parts("", "ext:pdf in:\"Client Work\" size:>10mb"));
    }
}
