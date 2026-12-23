//! Turns text files into lines, documents and tables.
use std::sync::Arc;

use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

use super::{code, Content, Line, Table, Text, LINE_CHARS};

pub(super) const PARAGRAPH: i32 = 1;
pub(super) const HEADING: i32 = 2; // 2, 3 and 4 are heading levels.
pub(super) const BULLET: i32 = 5;
pub(super) const CODE: i32 = 6;
pub(super) const QUOTE: i32 = 7;
pub(super) const RULE: i32 = 8;

const TABLE_ROWS: usize = 2_000;
const TABLE_COLUMNS: usize = 60;
const MARKDOWN_LINES: usize = 3_000;

pub(super) fn format(text: String, clipped: bool, extension: &str) -> Content {
    match extension {
        "md" | "markdown" => markdown(&text, clipped),
        "csv" => table(&text, delimiter(&text), clipped).unwrap_or_else(|| source(text, clipped, "")),
        "tsv" => table(&text, b'\t', clipped).unwrap_or_else(|| source(text, clipped, "")),
        _ => source(text, clipped, extension),
    }
}

fn source(text: String, clipped: bool, extension: &str) -> Content {
    let colored = code::color(text.lines().map(cut), extension);
    let numbered = colored.is_some();
    let mut width = 0;
    let lines: Vec<Line> = match colored {
        Some(lines) => lines.into_iter().enumerate().map(|(index, spans)| {
            let text: String = spans.iter().map(|span| span.text.as_str()).collect();
            width = width.max(columns(&text));
            Line { text, kind: code::PLAIN, number: index as i32 + 1, spans, rich: String::new() }
        }).collect(),
        None => text.lines().map(|line| {
            let line = cut(line);
            width = width.max(columns(line));
            Line { text: line.to_owned(), ..Line::default() }
        }).collect(),
    };
    Content::Text(Text { lines: Arc::new(lines), width, numbered, clipped })
}

fn columns(line: &str) -> usize {
    line.chars().map(|ch| if ch == '\t' { 4 } else { 1 }).sum()
}

fn cut(line: &str) -> &str {
    line.char_indices().nth(LINE_CHARS).map_or(line, |(end, _)| &line[..end])
}

/// Escapes text so markup characters in a file stay ordinary characters.
pub(super) fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for ch in text.chars() {
        if ch.is_ascii_punctuation() {
            out.push('\\');
        }
        out.push(if ch.is_control() { ' ' } else { ch });
    }
    out
}

fn markdown(input: &str, clipped: bool) -> Content {
    let mut lines = Vec::<Line>::new();
    let (mut plain, mut rich) = (String::new(), String::new());
    let mut quote = 0;
    let mut lists = Vec::<Option<u64>>::new();
    let mut code_block = None::<(String, String)>;
    let mut image = 0;
    let mut row = Vec::<String>::new();
    let mut in_table = false;
    let flush = |lines: &mut Vec<Line>, plain: &mut String, rich: &mut String, kind: i32| {
        if !plain.trim().is_empty() {
            lines.push(Line { text: plain.trim_end().to_owned(), rich: rich.trim_end().to_owned(), kind, ..Line::default() });
        }
        plain.clear();
        rich.clear();
    };
    for event in Parser::new_ext(input, Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS) {
        if lines.len() >= MARKDOWN_LINES {
            break;
        }
        let body = if quote > 0 { QUOTE } else if lists.is_empty() { PARAGRAPH } else { BULLET };
        match event {
            Event::Start(Tag::BlockQuote(_)) => quote += 1,
            Event::End(TagEnd::BlockQuote(_)) => quote -= 1,
            Event::Start(Tag::List(first)) => {
                flush(&mut lines, &mut plain, &mut rich, body);
                lists.push(first);
            }
            Event::End(TagEnd::List(_)) => { lists.pop(); }
            Event::Start(Tag::Item) => {
                let depth = "\u{2003}".repeat(lists.len().saturating_sub(1).min(8));
                let mark = match lists.last_mut() {
                    Some(Some(number)) => { *number += 1; format!("{depth}{}. ", *number - 1) }
                    _ => format!("{depth}•  "),
                };
                rich.push_str(&escape(&mark));
                plain.push_str(&mark);
            }
            Event::TaskListMarker(done) => {
                let mark = if done { "☑ " } else { "☐ " };
                plain.push_str(mark);
                rich.push_str(mark);
            }
            Event::Start(Tag::CodeBlock(kind)) => {
                let name = match kind {
                    CodeBlockKind::Fenced(name) => name.split([',', ' ']).next().unwrap_or_default().to_ascii_lowercase(),
                    CodeBlockKind::Indented => String::new(),
                };
                let extension = match name.as_str() {
                    "rust" => "rs", "python" => "py", "javascript" => "js", "typescript" => "ts", "shell" | "console" => "sh",
                    "powershell" | "pwsh" => "ps1", "csharp" => "cs", "c++" => "cpp", other => other,
                };
                code_block = Some((extension.to_owned(), String::new()));
            }
            Event::End(TagEnd::CodeBlock) => {
                if let Some((extension, text)) = code_block.take() {
                    let colored = code::color(text.lines().map(cut), &extension);
                    for (index, line) in text.lines().map(cut).enumerate() {
                        let spans = colored.as_ref().map(|lines| lines[index].clone()).unwrap_or_default();
                        lines.push(Line { text: line.to_owned(), kind: CODE, spans, ..Line::default() });
                    }
                }
            }
            Event::Start(Tag::Image { .. }) => { image += 1; plain.push('['); rich.push_str("\\["); }
            Event::End(TagEnd::Image) => { image -= 1; plain.push(']'); rich.push_str("\\]"); }
            Event::Start(Tag::Table(_)) => in_table = true,
            Event::End(TagEnd::Table) => in_table = false,
            Event::End(TagEnd::TableCell) => { row.push(std::mem::take(&mut plain)); rich.clear(); }
            Event::End(TagEnd::TableHead | TagEnd::TableRow) => {
                let kind = if tag_is_head(&event) { HEADING + 2 } else { PARAGRAPH };
                let text = std::mem::take(&mut row).join("   │   ");
                lines.push(Line { rich: escape(&text), text, kind, ..Line::default() });
            }
            Event::Start(Tag::Strong) if !in_table => rich.push_str("**"),
            Event::End(TagEnd::Strong) if !in_table => rich.push_str("**"),
            Event::Start(Tag::Emphasis) if !in_table => rich.push('*'),
            Event::End(TagEnd::Emphasis) if !in_table => rich.push('*'),
            Event::Start(Tag::Strikethrough) if !in_table => rich.push_str("~~"),
            Event::End(TagEnd::Strikethrough) if !in_table => rich.push_str("~~"),
            Event::Start(Tag::Link { .. }) => rich.push_str("<u>"),
            Event::End(TagEnd::Link) => rich.push_str("</u>"),
            Event::Code(text) => {
                plain.push_str(&text);
                // Escapes have no effect inside code spans, so ticks fall back to plain text.
                if text.contains('`') { rich.push_str(&escape(&text)); } else { rich.push_str(&format!("`{text}`")); }
            }
            Event::Text(text) => match &mut code_block {
                Some((_, code)) => code.push_str(&text),
                None => {
                    let text: &str = if image > 0 { text.lines().next().unwrap_or_default() } else { &text };
                    plain.push_str(text);
                    rich.push_str(&escape(text));
                }
            },
            Event::SoftBreak => { plain.push(' '); rich.push(' '); }
            Event::HardBreak => flush(&mut lines, &mut plain, &mut rich, body),
            Event::Rule => lines.push(Line { kind: RULE, ..Line::default() }),
            Event::End(TagEnd::Heading(level)) => flush(&mut lines, &mut plain, &mut rich, HEADING + (level as i32 - 1).min(2)),
            Event::End(TagEnd::Paragraph | TagEnd::Item) => flush(&mut lines, &mut plain, &mut rich, body),
            _ => {}
        }
    }
    let clipped = clipped || lines.len() >= MARKDOWN_LINES;
    flush(&mut lines, &mut plain, &mut rich, PARAGRAPH);
    if lines.is_empty() {
        return Content::Details("This Markdown file has no text.".into());
    }
    Content::Text(Text { lines: Arc::new(lines), width: 0, numbered: false, clipped })
}

fn tag_is_head(event: &Event) -> bool {
    matches!(event, Event::End(TagEnd::TableHead))
}

/// Excel saves CSV with semicolons in many regions.
fn delimiter(text: &str) -> u8 {
    let first = text.lines().next().unwrap_or_default();
    let count = |mark: char| first.matches(mark).count();
    if count(';') > count(',') { b';' } else if count('\t') > count(',') { b'\t' } else { b',' }
}

fn table(input: &str, delimiter: u8, clipped: bool) -> Option<Content> {
    let mut csv = csv::ReaderBuilder::new().has_headers(false).delimiter(delimiter).flexible(true).from_reader(input.as_bytes());
    let mut rows = Vec::new();
    for record in csv.records().take(TABLE_ROWS + 1) {
        let Ok(record) = record else { break };
        rows.push(record.iter().take(TABLE_COLUMNS).map(cell).collect::<Vec<_>>());
    }
    if rows.is_empty() {
        return None;
    }
    let clipped = clipped || rows.len() > TABLE_ROWS;
    rows.truncate(TABLE_ROWS);
    Some(Content::Tables { tables: Arc::new(vec![Table::new(String::new(), rows, true)]), clipped, note: String::new() })
}

pub(super) fn cell(value: &str) -> String { clean(value, 200) }

pub(super) fn clean(value: &str, letters: usize) -> String {
    value.chars().take(letters).map(|ch| match ch {
        '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => '\u{fffd}',
        ch if ch.is_control() => ' ',
        ch => ch,
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_keeps_structure_and_escapes_file_text() {
        let Content::Text(text) = markdown("# Title\n\nSome **bold** <b>*x*</b> \\*star\\*\n\n- one\n- two\n\n```rust\nlet x = 1;\n```\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n---\n> said", false) else { panic!() };
        let kinds: Vec<_> = text.lines.iter().map(|line| line.kind).collect();
        assert_eq!(kinds, [HEADING, PARAGRAPH, BULLET, BULLET, CODE, HEADING + 2, PARAGRAPH, RULE, QUOTE]);
        assert!(text.lines[1].rich.contains("**bold**") && text.lines[1].rich.contains("\\*star\\*"));
        assert!(!text.lines[4].spans.is_empty());
        for line in text.lines.iter().filter(|line| !line.rich.is_empty()) {
            slint::StyledText::from_markdown(&line.rich).unwrap();
        }
    }

    #[test]
    fn tables_find_their_delimiter_and_stay_bounded() {
        let rows = "a;b\n".to_owned() + &"1;2\n".repeat(5000);
        let Content::Tables { tables, clipped, .. } = format(rows, false, "csv") else { panic!() };
        assert_eq!((tables[0].rows.len(), tables[0].rows[0].len(), clipped), (TABLE_ROWS, 2, true));
        assert_eq!(cell("a\u{202e}b\nc"), "a\u{fffd}b c");
    }
}
