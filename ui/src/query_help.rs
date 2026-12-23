use chrono::Local;
use std::path::Path;

use slint::{ComponentHandle, Model, ModelRc, VecModel};
use velocity_core::{
    date_filter::DateRange,
    file_kind::FileKind,
    query_syntax::{complete, replace_token, tokenize, Operator},
    size_filter::SizeRange,
};

use crate::{assist::{self, Assist}, QueryAction, SearchBar};

pub(crate) fn wire(ui: &SearchBar) {
    let weak = ui.as_weak();
    ui.on_apply_search_filter(move |kind, value| {
        let Some(ui) = weak.upgrade() else { return };
        match filter_expression(kind.as_str(), value.as_str(), ui.get_visual_filters().as_str()) {
            Ok(expression) => ui.invoke_restore_filters(expression.into()),
            Err(message) => ui.set_filter_error(message.into()),
        }
    });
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
