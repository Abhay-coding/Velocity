//! Built-in readers for Word and Excel files. They need no Office install.
//! Macros, links and embedded objects are never followed.
use std::{fs::File, io::{BufReader, Read}};

use anyhow::{ensure, Result};
use quick_xml::{events::{BytesStart, Event}, Reader};

use super::{document::Answer, styled::{self, cell, clean, escape}, Line, Table};

pub(crate) type Zip = zip::ZipArchive<BufReader<File>>;

const PART: u64 = 64 * 1024 * 1024;
const LINES: usize = 2_000;
const ROWS: usize = 1_000;
const COLUMNS: usize = 60;
const SHEETS: usize = 12;

/// How much of a workbook to read.
pub(crate) struct Limits { sheets: usize, rows: usize, letters: usize }
const PREVIEW: Limits = Limits { sheets: SHEETS, rows: ROWS, letters: 200 };
pub(crate) const SEARCH: Limits = Limits { sheets: 200, rows: 20_000, letters: 32_767 };

pub(crate) fn archive(file: File) -> Result<Zip> {
    let zip = zip::ZipArchive::new(BufReader::new(file))?;
    ensure!(zip.len() <= 20_000, "Too many parts");
    Ok(zip)
}

/// A decompression bomb stops at the part limit.
pub(crate) fn part(zip: &mut Zip, name: &str) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    zip.by_name(name)?.take(PART + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= PART, "Document part exceeds the preview limit");
    Ok(bytes)
}

pub(crate) fn attribute(tag: &BytesStart, name: &[u8]) -> Option<String> {
    tag.attributes().flatten().find(|item| item.key.local_name().as_ref() == name)
        .and_then(|item| String::from_utf8(item.value.into_owned()).ok())
        .map(|value| quick_xml::escape::unescape(&value).map(|value| value.into_owned()).unwrap_or(value))
}

pub(crate) fn entity(entity: &quick_xml::events::BytesRef) -> String {
    if let Ok(Some(ch)) = entity.resolve_char_ref() {
        return ch.into();
    }
    entity.decode().ok().and_then(|name| quick_xml::escape::resolve_predefined_entity(&name).map(str::to_owned)).unwrap_or_default()
}

fn enabled(tag: &BytesStart) -> bool {
    !matches!(attribute(tag, b"val").as_deref(), Some("0" | "false" | "none"))
}

pub(super) fn document(file: File) -> Result<Answer> {
    let mut zip = archive(file)?;
    let xml = part(&mut zip, "word/document.xml")?;
    let mut reader = Reader::from_reader(xml.as_slice());
    let mut buffer = Vec::new();
    let mut lines = Vec::<Line>::new();
    let (mut plain, mut rich, mut kind) = (String::new(), String::new(), styled::PARAGRAPH);
    let (mut bold, mut italic, mut underline, mut depth) = (false, false, false, 0usize);
    let (mut reading, mut in_run, mut tables) = (false, false, 0);
    let mut cells = Vec::<String>::new();
    let mut in_cell = String::new();
    loop {
        let event = reader.read_event_into(&mut buffer)?;
        let empty = matches!(event, Event::Empty(_));
        match event {
            Event::Start(tag) | Event::Empty(tag) => match tag.local_name().as_ref() {
                b"p" => { kind = styled::PARAGRAPH; depth = 0; }
                b"pStyle" => {
                    let style = attribute(&tag, b"val").unwrap_or_default().to_ascii_lowercase();
                    if style == "title" { kind = styled::HEADING; }
                    else if let Some(level) = style.strip_prefix("heading") { kind = styled::HEADING + level.parse::<i32>().unwrap_or(1).clamp(1, 3) - 1; }
                    else if style.contains("quote") { kind = styled::QUOTE; }
                    else if style.starts_with("listbullet") { kind = styled::BULLET; }
                }
                b"numPr" => if kind == styled::PARAGRAPH { kind = styled::BULLET },
                b"ilvl" => depth = attribute(&tag, b"val").and_then(|level| level.parse().ok()).unwrap_or(0).min(8),
                b"r" => { (bold, italic, underline) = (false, false, false); in_run = !empty; }
                b"b" if in_run => bold = enabled(&tag),
                b"i" if in_run => italic = enabled(&tag),
                b"u" if in_run => underline = enabled(&tag),
                b"t" => reading = !empty,
                b"tab" if in_run => { plain.push('\t'); rich.push_str("    "); }
                b"br" => { plain.push(' '); rich.push(' '); }
                b"drawing" | b"pict" if !empty => { plain.push_str("[Picture]"); rich.push_str("*Picture*"); }
                b"tbl" => tables += 1,
                b"tr" => cells.clear(),
                b"tc" => in_cell.clear(),
                _ => {}
            },
            Event::Text(text) if reading => push(&text.decode()?, (bold, italic, underline), &mut plain, &mut rich),
            Event::GeneralRef(name) if reading => push(&entity(&name), (bold, italic, underline), &mut plain, &mut rich),
            Event::End(tag) => match tag.local_name().as_ref() {
                b"t" => reading = false,
                b"r" => in_run = false,
                b"p" if tables > 0 => {
                    if !in_cell.is_empty() && !plain.is_empty() { in_cell.push(' '); }
                    in_cell.push_str(&plain);
                    plain.clear();
                    rich.clear();
                }
                b"p" => {
                    if !plain.trim().is_empty() {
                        let mark = if kind == styled::BULLET { format!("{}•  ", "\u{2003}".repeat(depth)) } else { String::new() };
                        lines.push(Line { text: format!("{mark}{plain}"), rich: format!("{mark}{}", merge(&rich)), kind, ..Line::default() });
                    }
                    plain.clear();
                    rich.clear();
                }
                b"tc" => cells.push(cell(&in_cell)),
                b"tr" => {
                    let text = std::mem::take(&mut cells).join("   │   ");
                    if !text.trim().is_empty() {
                        lines.push(Line { rich: escape(&text), text, kind: styled::PARAGRAPH, ..Line::default() });
                    }
                }
                b"tbl" => tables -= 1,
                _ => {}
            },
            Event::Eof => break,
            _ => {}
        }
        if lines.len() >= LINES {
            break;
        }
        buffer.clear();
    }
    ensure!(!lines.is_empty(), "No text");
    Ok(Answer { clipped: lines.len() >= LINES, lines, ..Answer::default() })
}

fn push(text: &str, (bold, italic, underline): (bool, bool, bool), plain: &mut String, rich: &mut String) {
    if plain.len() > 20_000 {
        return;
    }
    plain.push_str(text);
    let body = text.trim();
    // Markup must touch the word it styles, so outer spaces stay outside.
    let lead = &text[..text.len() - text.trim_start().len()];
    let tail = if body.is_empty() { "" } else { &text[text.trim_end().len()..] };
    rich.push_str(lead);
    if !body.is_empty() {
        let mark = match (bold, italic) { (true, true) => "***", (true, false) => "**", (false, true) => "*", _ => "" };
        let (open, close) = if underline { ("<u>", "</u>") } else { ("", "") };
        rich.push_str(&format!("{open}{mark}{}{mark}{close}", escape(body)));
    }
    rich.push_str(tail);
}

/// Word splits one bold phrase into many runs. Joined marks would cancel out.
fn merge(rich: &str) -> String {
    rich.replace("******", "").replace("****", "").replace("</u><u>", "")
}

struct Formats { styles: Vec<u32>, custom: Vec<(u32, String)> }

impl Formats {
    fn read(xml: &[u8]) -> Self {
        let mut formats = Self { styles: Vec::new(), custom: Vec::new() };
        let mut reader = Reader::from_reader(xml);
        let mut buffer = Vec::new();
        let mut cells = false;
        while let Ok(event) = reader.read_event_into(&mut buffer) {
            match event {
                Event::Start(tag) | Event::Empty(tag) => match tag.local_name().as_ref() {
                    b"cellXfs" => cells = true,
                    b"xf" if cells && formats.styles.len() < 70_000 => formats.styles.push(attribute(&tag, b"numFmtId").and_then(|id| id.parse().ok()).unwrap_or(0)),
                    b"numFmt" => if let (Some(id), Some(code)) = (attribute(&tag, b"numFmtId").and_then(|id| id.parse().ok()), attribute(&tag, b"formatCode")) {
                        formats.custom.push((id, code.to_ascii_lowercase()));
                    },
                    _ => {}
                },
                Event::End(tag) if tag.local_name().as_ref() == b"cellXfs" => cells = false,
                Event::Eof => break,
                _ => {}
            }
            buffer.clear();
        }
        formats
    }

    fn show(&self, value: &str, style: usize) -> String {
        let Ok(number) = value.parse::<f64>() else { return value.to_owned() };
        let id = self.styles.get(style).copied().unwrap_or(0);
        let code = self.custom.iter().find(|(custom, _)| *custom == id).map_or("", |(_, code)| code.as_str());
        let date = matches!(id, 14..=22 | 45..=47) || (code.contains(['y', 'd']) || code.contains("h:") || code.contains("mm:")) && !code.contains('#');
        if date && (0. ..2_958_466.).contains(&number) {
            let base = chrono::NaiveDate::from_ymd_opt(1899, 12, 30).and_then(|day| day.and_hms_opt(0, 0, 0));
            if let Some(time) = base.and_then(|base| base.checked_add_signed(chrono::Duration::seconds((number * 86_400.).round() as i64))) {
                return time.format(if number < 1. { "%H:%M" } else if number.fract() < 1e-6 { "%Y-%m-%d" } else { "%Y-%m-%d %H:%M" }).to_string();
            }
        }
        if matches!(id, 9 | 10) || code.contains('%') {
            return format!("{}%", trim(number * 100., 2));
        }
        trim(number, if matches!(id, 2 | 4) || code.contains("0.00") { 2 } else { 6 })
    }
}

fn trim(number: f64, places: usize) -> String {
    let text = format!("{number:.places$}");
    let text = if text.contains('.') { text.trim_end_matches('0').trim_end_matches('.') } else { &text };
    if text == "-0" { "0".into() } else { text.into() }
}

fn column(reference: &str) -> Option<usize> {
    let mut value = 0usize;
    for ch in reference.bytes().take_while(u8::is_ascii_alphabetic).take(3) {
        value = value * 26 + (ch.to_ascii_uppercase() - b'A') as usize + 1;
    }
    value.checked_sub(1)
}

pub(crate) fn relations(zip: &mut Zip, name: &str) -> Vec<(String, String, String)> {
    let Ok(xml) = part(zip, name) else { return Vec::new() };
    let mut reader = Reader::from_reader(xml.as_slice());
    let mut buffer = Vec::new();
    let mut links = Vec::new();
    while let Ok(event) = reader.read_event_into(&mut buffer) {
        match event {
            Event::Start(tag) | Event::Empty(tag) if tag.local_name().as_ref() == b"Relationship" => {
                // External targets are never opened.
                if attribute(&tag, b"TargetMode").is_none_or(|mode| mode != "External") {
                    if let (Some(id), Some(target)) = (attribute(&tag, b"Id"), attribute(&tag, b"Target")) {
                        links.push((id, target, attribute(&tag, b"Type").unwrap_or_default()));
                    }
                }
            }
            Event::Eof => break,
            _ => {}
        }
        buffer.clear();
        if links.len() > 20_000 { break; }
    }
    links
}

fn shared(xml: &[u8], letters: usize) -> Vec<String> {
    let mut reader = Reader::from_reader(xml);
    let mut buffer = Vec::new();
    let (mut strings, mut value, mut reading) = (Vec::new(), String::new(), false);
    while let Ok(event) = reader.read_event_into(&mut buffer) {
        match event {
            Event::Start(tag) => match tag.local_name().as_ref() { b"si" => value.clear(), b"t" => reading = true, b"rPh" => reading = false, _ => {} },
            Event::Empty(tag) if tag.local_name().as_ref() == b"si" => strings.push(String::new()),
            Event::Text(text) if reading && value.len() < letters * 4 => value.push_str(&text.decode().unwrap_or_default()),
            Event::GeneralRef(name) if reading => value.push_str(&entity(&name)),
            Event::End(tag) => match tag.local_name().as_ref() { b"t" => reading = false, b"si" => strings.push(clean(&value, letters)), _ => {} },
            Event::Eof => break,
            _ => {}
        }
        if strings.len() >= 400_000 { break; }
        buffer.clear();
    }
    strings
}

pub(super) fn workbook(file: File) -> Result<Answer> {
    let mut tables = Vec::new();
    let clipped = sheets(&mut archive(file)?, &PREVIEW, |name, rows| { tables.push(Table::new(name, rows, false)); true })?;
    ensure!(!tables.is_empty(), "No worksheets");
    Ok(Answer { tables, clipped, ..Answer::default() })
}

/// Gives each visible sheet to `each` in order until it returns false, and returns
/// whether something was left out.
pub(crate) fn sheets(zip: &mut Zip, limits: &Limits, mut each: impl FnMut(String, Vec<Vec<String>>) -> bool) -> Result<bool> {
    let xml = part(zip, "xl/workbook.xml")?;
    let links = relations(zip, "xl/_rels/workbook.xml.rels");
    let mut sheets = Vec::new();
    let mut reader = Reader::from_reader(xml.as_slice());
    let mut buffer = Vec::new();
    loop {
        match reader.read_event_into(&mut buffer)? {
            Event::Start(tag) | Event::Empty(tag) if tag.local_name().as_ref() == b"sheet" => {
                if attribute(&tag, b"state").is_none_or(|state| state == "visible") {
                    let id = tag.attributes().flatten().find(|item| item.key.as_ref().ends_with(b":id")).map(|item| String::from_utf8_lossy(&item.value).into_owned());
                    let target = links.iter().find(|link| Some(&link.0) == id.as_ref()).map(|link| link.1.trim_start_matches("/xl/").to_owned());
                    sheets.extend(target.map(|target| (cell(&attribute(&tag, b"name").unwrap_or_default()), target)));
                }
            }
            Event::Eof => break,
            _ => {}
        }
        buffer.clear();
    }
    let strings = part(zip, "xl/sharedStrings.xml").map(|xml| shared(&xml, limits.letters)).unwrap_or_default();
    let formats = Formats::read(&part(zip, "xl/styles.xml").unwrap_or_default());
    let mut clipped = sheets.len() > limits.sheets;
    for (name, target) in sheets.into_iter().take(limits.sheets) {
        let Ok(xml) = part(zip, &format!("xl/{target}")) else { continue };
        let (rows, more) = sheet(&xml, &strings, &formats, limits);
        clipped |= more;
        if !each(name, rows) { return Ok(true); }
    }
    Ok(clipped)
}

fn sheet(xml: &[u8], strings: &[String], formats: &Formats, limits: &Limits) -> (Vec<Vec<String>>, bool) {
    let mut reader = Reader::from_reader(xml);
    let mut buffer = Vec::new();
    let mut rows = Vec::<Vec<String>>::new();
    let (mut at, mut kind, mut style, mut value, mut reading) = (0, String::new(), 0, String::new(), false);
    while let Ok(event) = reader.read_event_into(&mut buffer) {
        match event {
            Event::Start(tag) => match tag.local_name().as_ref() {
                b"row" => {
                    let number = attribute(&tag, b"r").and_then(|row| row.parse::<usize>().ok()).unwrap_or(rows.len() + 1);
                    if number > limits.rows || rows.len() >= limits.rows { return (rows, true); }
                    rows.resize(number.max(rows.len() + 1), Vec::new());
                    at = 0;
                }
                b"c" => {
                    at = attribute(&tag, b"r").and_then(|cell| column(&cell)).unwrap_or(at);
                    kind = attribute(&tag, b"t").unwrap_or_default();
                    style = attribute(&tag, b"s").and_then(|style| style.parse().ok()).unwrap_or(0);
                    value.clear();
                }
                b"v" | b"t" => reading = true,
                _ => {}
            },
            Event::Text(text) if reading && value.len() < limits.letters * 4 => value.push_str(&text.decode().unwrap_or_default()),
            Event::GeneralRef(name) if reading => value.push_str(&entity(&name)),
            Event::End(tag) => match tag.local_name().as_ref() {
                b"v" | b"t" => reading = false,
                b"c" => {
                    if at < COLUMNS && !value.is_empty() {
                        if let Some(row) = rows.last_mut() {
                            row.resize(row.len().max(at + 1), String::new());
                            row[at] = match kind.as_str() {
                                "s" => value.parse::<usize>().ok().and_then(|index| strings.get(index)).cloned().unwrap_or_default(),
                                "b" => if value == "1" { "TRUE".into() } else { "FALSE".into() },
                                "" | "n" => formats.show(&value, style),
                                _ => clean(&value, limits.letters),
                            };
                        }
                    }
                    at += 1;
                }
                _ => {}
            },
            Event::Eof => break,
            _ => {}
        }
        buffer.clear();
    }
    (rows, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sheets_keep_positions_dates_and_percentages() {
        let formats = Formats { styles: vec![0, 14, 9], custom: vec![] };
        let xml = br#"<sheetData><row r="2"><c r="B2" t="s"><v>1</v></c><c r="D2" s="1"><v>45000</v></c><c r="E2" s="2"><v>0.125</v></c></row><row r="99999999"><c><v>1</v></c></row></sheetData>"#;
        let (rows, clipped) = sheet(xml, &["a".into(), "b".into()], &formats, &PREVIEW);
        assert_eq!(rows, [vec![], vec![String::new(), "b".into(), String::new(), "2023-03-15".into(), "12.5%".into()]]);
        assert!(clipped, "Far rows must not allocate the space before them");
    }

    #[test]
    fn word_runs_become_valid_markup() {
        let (mut plain, mut rich) = (String::new(), String::new());
        for (text, style) in [("Big ", (true, false, false)), ("deal*", (true, false, false)), (" now", (false, true, true))] {
            push(text, style, &mut plain, &mut rich);
        }
        assert_eq!(plain, "Big deal* now");
        slint::StyledText::from_markdown(&merge(&rich)).unwrap();
    }
}
