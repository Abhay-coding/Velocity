use super::{Content, PreviewLine};
use pulldown_cmark::{Event, Parser, Tag, TagEnd};

fn rendered(lines: Vec<PreviewLine>, clipped: bool) -> Content {
    let excerpt = lines
        .iter()
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    Content::Styled {
        lines,
        excerpt,
        clipped,
    }
}

fn line(text: &str, kind: i32) -> PreviewLine {
    PreviewLine {
        text: text.chars().take(300).collect::<String>().into(),
        kind,
    }
}

pub(super) fn format(text: Content, extension: &str) -> Content {
    let Content::Text { excerpt, clipped } = text else {
        return text;
    };
    match extension {
        "md" => markdown(&excerpt, clipped),
        "csv" | "tsv" => table(
            &excerpt,
            if extension == "csv" { b',' } else { b'\t' },
            clipped,
        ),
        "rs" | "py" | "js" | "ts" | "ps1" | "sh" | "c" | "cpp" | "h" | "go" | "java" | "cs"
        | "sql" => {
            let lines = excerpt
                .lines()
                .map(|source| {
                    let trim = source.trim_start();
                    let keyword = trim
                        .split(|ch: char| !ch.is_alphanumeric() && ch != '_')
                        .next()
                        .unwrap_or_default();
                    let kind = if trim.starts_with("//")
                        || trim.starts_with("# ")
                        || trim.starts_with("--")
                        || trim.starts_with("/*")
                    {
                        4
                    } else if matches!(
                        keyword,
                        "fn" | "pub"
                            | "use"
                            | "let"
                            | "const"
                            | "import"
                            | "from"
                            | "class"
                            | "def"
                            | "function"
                            | "struct"
                            | "enum"
                            | "SELECT"
                            | "CREATE"
                            | "return"
                    ) {
                        1
                    } else {
                        0
                    };
                    line(source, kind)
                })
                .collect();
            Content::Styled {
                lines,
                excerpt,
                clipped,
            }
        }
        _ => Content::Text { excerpt, clipped },
    }
}

fn markdown(input: &str, clipped: bool) -> Content {
    let mut lines = Vec::new();
    let mut value = String::new();
    let mut code = false;
    for event in Parser::new(input) {
        match event {
            Event::Start(Tag::Item) => value.push_str("• "),
            Event::Start(Tag::CodeBlock(_)) => code = true,
            Event::Text(text) | Event::Code(text) => value.push_str(&text),
            Event::SoftBreak if !code => value.push(' '),
            Event::SoftBreak | Event::HardBreak => value.push('\n'),
            Event::End(
                tag @ (TagEnd::Heading(_) | TagEnd::Paragraph | TagEnd::CodeBlock | TagEnd::Item),
            ) => {
                let kind = match tag {
                    TagEnd::Heading(_) => 2,
                    TagEnd::CodeBlock => 1,
                    _ => 6,
                };
                lines.extend(
                    value
                        .lines()
                        .take(200usize.saturating_sub(lines.len()))
                        .map(|text| line(text, kind)),
                );
                value.clear();
                if tag == TagEnd::CodeBlock {
                    code = false;
                }
                if lines.len() >= 200 {
                    return rendered(lines, true);
                }
            }
            _ => {}
        }
    }
    if !value.is_empty() {
        lines.push(line(&value, 6));
    }
    rendered(lines, clipped)
}

fn table(input: &str, delimiter: u8, clipped: bool) -> Content {
    let mut csv = csv::ReaderBuilder::new()
        .has_headers(false)
        .delimiter(delimiter)
        .flexible(true)
        .from_reader(input.as_bytes());
    let mut table = Vec::new();
    let mut widths = [0usize; 12];
    for record in csv.records().take(64) {
        let Ok(record) = record else { break };
        let row = record
            .iter()
            .take(widths.len())
            .enumerate()
            .map(|(column, field)| {
                let value: String = field
                    .chars()
                    .take(21)
                    .map(|ch| if ch.is_control() { ' ' } else { ch })
                    .collect();
                widths[column] = widths[column].max(value.chars().count());
                value
            })
            .collect::<Vec<_>>();
        table.push(row);
    }
    let lines = table
        .iter()
        .enumerate()
        .map(|(i, row)| {
            let text = row
                .iter()
                .enumerate()
                .map(|(column, field)| format!("{field:<width$}", width = widths[column]))
                .collect::<Vec<_>>()
                .join(" │ ");
            line(&text, if i == 0 { 3 } else { 5 })
        })
        .collect();
    rendered(lines, clipped || table.len() == 64)
}
