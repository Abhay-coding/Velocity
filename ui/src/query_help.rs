use chrono::Local;
use slint::{ComponentHandle, ModelRc, VecModel};
use velocity_core::query_syntax::{complete, replace_token, tokenize, Operator};

use crate::{QueryAction, SearchBar};

pub(crate) fn wire(ui: &SearchBar) {
    let weak = ui.as_weak();
    ui.on_apply_search_filter(move |kind, value, query| {
        let Some(ui) = weak.upgrade() else { return };
        match filter_expression(kind.as_str(), value.as_str(), query.as_str()) {
            Ok(expression) => ui.invoke_restore_search(expression.into(), ui.get_result_filter()),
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
        Operator::Modified => crate::plain_search::resolve_dates(&value.to_ascii_lowercase(), Local::now().date_naive())
            .ok_or("Enter a date or range, such as 2026-12-01..2026-12-05, or use today or last week.")?
            .to_string(),
        _ => return Err("Choose Files or Folders in the toolbar."),
    };

    let (tokens, open_quote) = tokenize(query);
    if open_quote {
        return Err("Close the quote in the search box before applying a filter.");
    }
    let predicate = format!("{}:{argument}", operator.name());
    if let Some(token) = tokens.iter().rev().find(|token| token.filter().is_some_and(|(kind, _)| kind == operator)) {
        return Ok(replace_token(query, token.span.clone(), &predicate));
    }
    let query = query.trim();
    Ok(if query.is_empty() { predicate } else { format!("{query} {predicate}") })
}

pub(crate) fn update(ui: &SearchBar, text: &str) {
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
        } else if !open_quote && !token.text.contains(['/', '\\']) {
            let (name, argument) = token.text.split_once(':').unwrap_or((&token.text, ""));
            if !token.quoted || token.operator {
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
                if token.operator && !completions.is_empty() {
                    hint = "Choose a corrected filter.".into();
                }
            }
        }
    }
    let filters = tokens
        .iter()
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
        .collect::<Vec<_>>();
    ui.set_syntax_hint(hint.into());
    ui.set_operator_suggestions(ModelRc::new(VecModel::from(completions)));
    ui.set_query_filters(ModelRc::new(VecModel::from(filters)));
}

fn action(label: String, expression: String, description: &str) -> QueryAction {
    QueryAction {
        label: label.into(),
        expression: expression.into(),
        description: description.into(),
    }
}
