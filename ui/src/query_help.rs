use slint::{ModelRc, VecModel};
use velocity_core::query_syntax::{complete, replace_token, tokenize, Operator};

use crate::{QueryAction, SearchBar};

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
    let menu = Operator::ALL
        .into_iter()
        .map(|operator| {
            let expression = if text.trim().is_empty() {
                format!("{}:", operator.name())
            } else {
                format!("{} {}:", text.trim_end(), operator.name())
            };
            action(
                format!("{}:", operator.name()),
                expression,
                operator.instruction(),
            )
        })
        .collect::<Vec<_>>();
    ui.set_syntax_hint(hint.into());
    ui.set_operator_suggestions(ModelRc::new(VecModel::from(completions)));
    ui.set_query_filters(ModelRc::new(VecModel::from(filters)));
    ui.set_operator_menu(ModelRc::new(VecModel::from(menu)));
}

fn action(label: String, expression: String, description: &str) -> QueryAction {
    QueryAction {
        label: label.into(),
        expression: expression.into(),
        description: description.into(),
    }
}
