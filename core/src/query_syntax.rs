use std::ops::Range;

use crate::{file_kind::FileKind, index_provider::Ranking};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operator {
    Extension,
    Folder,
    Exclude,
    Files,
    Folders,
    Modified,
    Type,
    Size,
    Content,
    Sort,
}

impl Operator {
    pub const ALL: [Self; 10] = [
        Self::Extension,
        Self::Folder,
        Self::Exclude,
        Self::Files,
        Self::Folders,
        Self::Modified,
        Self::Type,
        Self::Size,
        Self::Content,
        Self::Sort,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Extension => "ext",
            Self::Folder => "in",
            Self::Exclude => "exclude",
            Self::Files => "file",
            Self::Folders => "folder",
            Self::Modified => "modified",
            Self::Type => "type",
            Self::Size => "size",
            Self::Content => "content",
            Self::Sort => "sort",
        }
    }

    pub fn instruction(self) -> &'static str {
        match self {
            Self::Extension => "Use ext:pdf or ext:pdf;docx.",
            Self::Folder => "Use in:Downloads or in:\"C:\\Work\\Project Name\".",
            Self::Exclude => "Use exclude:draft or exclude:\"old draft\".",
            Self::Files => "Use file: to search files only.",
            Self::Folders => "Use folder: to search folders only.",
            Self::Modified => "Use modified:today, modified:\"last week\", modified:2026-03 or modified:2026-01-01..2026-03-31.",
            Self::Type => "Use type:image, or video, audio, document, pdf, spreadsheet, presentation, archive, code, program or folder.",
            Self::Size => "Use size:>10mb, size:<500kb, size:1mb..5mb, size:empty or size:large.",
            Self::Content => "Use content:invoice or content:\"payment terms\" to look inside files.",
            Self::Sort => "Use sort:newest, sort:relevance, sort:name or sort:size.",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|operator| name.eq_ignore_ascii_case(operator.name()))
    }

    pub fn label(self, argument: &str) -> String {
        match self {
            Self::Extension => format!("Format {}", argument.replace(';', ", ")),
            Self::Folder => format!("In {argument}"),
            Self::Exclude => format!("Exclude {argument}"),
            Self::Files => "Files only".into(),
            Self::Folders => "Folders only".into(),
            Self::Modified => format!("Modified {}", modified_label(argument)),
            Self::Type => FileKind::parse_list(argument).map_or_else(
                || format!("Type {argument}"),
                |kinds| kinds.into_iter().map(FileKind::label).collect::<Vec<_>>().join(", "),
            ),
            Self::Size => size_label(argument),
            Self::Content => format!("Containing {argument}"),
            Self::Sort => Ranking::parse(argument).map_or_else(|| format!("Sort {argument}"), |rank| rank.label().into()),
        }
    }
}

fn modified_label(argument: &str) -> String {
    for (mark, word) in [(">=", "since"), ("<=", "up to"), (">", "after"), ("<", "before")] {
        if let Some(rest) = argument.strip_prefix(mark) {
            return format!("{word} {}", rest.trim());
        }
    }
    match argument.split_once("..") {
        Some((from, "")) => format!("since {from}"),
        Some(("", through)) => format!("up to {through}"),
        Some((from, through)) => format!("{from} to {through}"),
        None => argument.to_owned(),
    }
}

fn size_label(argument: &str) -> String {
    let readable = |size: &str| {
        let size = size.trim().to_ascii_uppercase();
        match size.find(|ch: char| ch.is_ascii_alphabetic()) {
            Some(split) => format!("{} {}", size[..split].trim(), &size[split..]),
            None => format!("{size} bytes"),
        }
    };
    for (mark, word) in [(">=", "At least"), ("<=", "At most"), (">", "Larger than"), ("<", "Smaller than")] {
        if let Some(rest) = argument.strip_prefix(mark) {
            return format!("{word} {}", readable(rest));
        }
    }
    if let Some((from, through)) = argument.split_once("..") {
        return format!("{} to {}", readable(from), readable(through));
    }
    match argument.to_ascii_lowercase().as_str() {
        "empty" => "Empty files".into(),
        "tiny" => "Tiny files".into(),
        "small" => "Under 1 MB".into(),
        "medium" => "1 to 128 MB".into(),
        "large" | "big" => "Over 128 MB".into(),
        "huge" => "Over 1 GB".into(),
        _ => format!("About {}", readable(argument)),
    }
}

/// Joins a filter name and its value, with quotes when the value needs them.
pub fn filter(operator: Operator, argument: &str) -> String {
    if argument.contains(char::is_whitespace) {
        format!("{}:\"{argument}\"", operator.name())
    } else {
        format!("{}:{argument}", operator.name())
    }
}

pub struct Token {
    pub text: String,
    pub span: Range<usize>,
    pub quoted: bool,
    pub operator: bool,
}

impl Token {
    pub fn filter(&self) -> Option<(Operator, &str)> {
        if !self.operator {
            return None;
        }
        let (name, argument) = self.text.split_once(':')?;
        Some((Operator::parse(name)?, argument))
    }
}

// Keep source spans so the UI can edit one token without changing the others.
pub fn tokenize(text: &str) -> (Vec<Token>, bool) {
    let mut tokens = Vec::new();
    let mut start = 0;
    let mut value = String::new();
    let mut quoted = false;
    let mut was_quoted = false;
    let mut operator = false;
    for (index, ch) in text.char_indices().chain([(text.len(), ' ')]) {
        match ch {
            '"' => {
                quoted = !quoted;
                was_quoted = true;
            }
            ch if ch.is_whitespace() && !quoted => {
                if !value.is_empty() {
                    tokens.push(Token {
                        text: std::mem::take(&mut value),
                        span: start..index,
                        quoted: was_quoted,
                        operator,
                    });
                }
                start = index + ch.len_utf8();
                was_quoted = false;
                operator = false;
            }
            ch => {
                operator |= !quoted && matches!(ch, ':' | '!' | '|' | '<' | '>' | '*' | '?');
                value.push(ch);
            }
        }
    }
    (tokens, quoted)
}

pub fn replace_token(text: &str, span: Range<usize>, replacement: &str) -> String {
    let Some(before) = text.get(..span.start) else {
        return text.to_owned();
    };
    let Some(after) = text.get(span.end..) else {
        return text.to_owned();
    };
    if !replacement.is_empty() {
        return format!("{before}{replacement}{after}");
    }
    match (before.trim_end(), after.trim_start()) {
        ("", tail) => tail.to_owned(),
        (head, "") => head.to_owned(),
        (head, tail) => format!("{head} {tail}"),
    }
}

pub fn complete(name: &str) -> Vec<Operator> {
    let name = name.to_ascii_lowercase();
    Operator::ALL
        .into_iter()
        .filter(|candidate| {
            candidate.name().starts_with(&name)
                || (name.len() >= 3 && one_edit(name.as_bytes(), candidate.name().as_bytes()))
        })
        .collect()
}

fn one_edit(left: &[u8], right: &[u8]) -> bool {
    let (short, long) = if left.len() <= right.len() {
        (left, right)
    } else {
        (right, left)
    };
    let first = short.iter().zip(long).take_while(|(a, b)| a == b).count();
    match long.len() - short.len() {
        0 if first == short.len() => true,
        0 => {
            short[first + 1..] == long[first + 1..]
                || (first + 1 < short.len()
                    && short[first] == long[first + 1]
                    && short[first + 1] == long[first]
                    && short[first + 2..] == long[first + 2..])
        }
        1 => short[first..] == long[first + 1..],
        _ => false,
    }
}
