use std::ops::Range;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Operator {
    Extension,
    Folder,
    Exclude,
    Files,
    Folders,
    Modified,
}

impl Operator {
    pub const ALL: [Self; 6] = [
        Self::Extension,
        Self::Folder,
        Self::Exclude,
        Self::Files,
        Self::Folders,
        Self::Modified,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Extension => "ext",
            Self::Folder => "in",
            Self::Exclude => "exclude",
            Self::Files => "file",
            Self::Folders => "folder",
            Self::Modified => "modified",
        }
    }

    pub fn instruction(self) -> &'static str {
        match self {
            Self::Extension => "Use ext:pdf or ext:pdf;docx.",
            Self::Folder => "Use in:Downloads or in:\"C:\\Work\\Project Name\".",
            Self::Exclude => "Use exclude:draft or exclude:\"old draft\".",
            Self::Files => "Use file: to search files only.",
            Self::Folders => "Use folder: to search folders only.",
            Self::Modified => "Use modified:YYYY-MM-DD or modified:YYYY-MM-DD..YYYY-MM-DD.",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|operator| name.eq_ignore_ascii_case(operator.name()))
    }

    pub fn label(self, argument: &str) -> String {
        match self {
            Self::Extension => format!("Type {argument}"),
            Self::Folder => format!("In {argument}"),
            Self::Exclude => format!("Exclude {argument}"),
            Self::Files => "Files only".into(),
            Self::Folders => "Folders only".into(),
            Self::Modified => format!("Modified {argument}"),
        }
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
