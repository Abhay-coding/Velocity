//! A small tokenizer for source previews. It colors text and never runs or parses programs.
use super::Span;

pub(super) const PLAIN: i32 = 0;
const KEYWORD: i32 = 1;
const STRING: i32 = 2;
const NUMBER: i32 = 3;
const COMMENT: i32 = 4;
const NAME: i32 = 5;

struct Language {
    line: &'static [&'static str],
    block: Option<(&'static str, &'static str)>,
    quotes: &'static str,
    triple: bool,
    words: &'static str,
    any_case: bool,
}

const C_WORDS: &str = " if else for while do switch case default break continue return goto sizeof static const extern struct union enum typedef void int char long short float double unsigned signed bool auto register volatile inline class public private protected virtual override namespace using template typename new delete this try catch throw nullptr true false operator friend final constexpr noexcept ";
const JS_WORDS: &str = " if else for while do switch case default break continue return function var let const class extends new delete typeof instanceof in of this super import export from as async await yield try catch finally throw null undefined true false void interface type enum implements private public protected readonly static abstract declare namespace keyof string number boolean any never unknown ";
const JAVA_WORDS: &str = " if else for foreach while do switch case default break continue return class interface enum record struct extends implements new this base super import package namespace using public private protected internal static final const readonly sealed abstract override virtual void int long short byte char float double bool boolean string var object try catch finally throw throws async await yield null true false in out ref is as get set where synchronized volatile transient instanceof fun val when object companion data suspend func let guard protocol extension init deinit nil self inout ";
const RUST_WORDS: &str = " as async await break const continue crate dyn else enum extern false fn for if impl in let loop match mod move mut pub ref return self Self static struct super trait true type unsafe use where while u8 u16 u32 u64 u128 usize i8 i16 i32 i64 i128 isize f32 f64 bool char str ";
const GO_WORDS: &str = " break case chan const continue default defer else fallthrough for func go goto if import interface map package range return select struct switch type var nil true false string int int64 int32 uint8 byte rune error bool float64 any ";
const PY_WORDS: &str = " and as assert async await break class continue def del elif else except finally for from global if import in is lambda nonlocal not or pass raise return try while with yield None True False self match case ";
const SH_WORDS: &str = " if then else elif fi for while until do done case esac in function return exit local export readonly declare unset set shift break continue echo source param begin process end foreach switch try catch finally throw trap true false ";
const SQL_WORDS: &str = " select from where and or not null is in like between join inner left right full outer cross on group by order having limit offset union all distinct as insert into values update set delete create table view index primary key foreign references drop alter add column constraint default case when then else end exists with recursive returning begin commit rollback int integer text varchar char date timestamp boolean decimal numeric real unique check if asc desc count sum avg min max ";
const DATA_WORDS: &str = " true false null yes no on off nan inf ";
const RUBY_WORDS: &str = " def end class module if elsif else unless while until for do in return yield begin rescue ensure raise self nil true false and or not then case when require include attr_accessor local function repeat require echo print ";

fn language(extension: &str) -> Option<Language> {
    let base = Language { line: &["//"], block: Some(("/*", "*/")), quotes: "\"'", triple: false, words: C_WORDS, any_case: false };
    Some(match extension {
        "rs" => Language { quotes: "\"", words: RUST_WORDS, ..base },
        "c" | "h" | "cpp" | "cc" | "hpp" | "ino" | "glsl" | "hlsl" => base,
        "js" | "mjs" | "cjs" | "jsx" | "ts" | "tsx" | "vue" | "svelte" | "slint" => Language { quotes: "\"'`", words: JS_WORDS, ..base },
        "java" | "cs" | "kt" | "kts" | "swift" | "dart" | "scala" | "groovy" | "gradle" | "php" => Language { words: JAVA_WORDS, ..base },
        "go" => Language { quotes: "\"'`", words: GO_WORDS, ..base },
        "css" | "scss" | "less" => Language { words: " important media import keyframes supports root ", ..base },
        "py" | "pyw" => Language { line: &["#"], block: None, triple: true, words: PY_WORDS, ..base },
        "rb" | "lua" | "pl" | "r" => Language { line: if extension == "lua" { &["--"] } else { &["#"] }, block: None, words: RUBY_WORDS, ..base },
        "sh" | "bash" | "zsh" | "ps1" | "psm1" | "psd1" => Language { line: &["#"], block: Some(("<#", "#>")), words: SH_WORDS, any_case: true, ..base },
        "bat" | "cmd" => Language { line: &["::", "rem ", "REM "], block: None, quotes: "\"", words: SH_WORDS, any_case: true, ..base },
        "sql" => Language { line: &["--"], words: SQL_WORDS, any_case: true, ..base },
        "json" | "jsonl" | "jsonc" | "json5" | "ipynb" => Language { quotes: "\"", words: DATA_WORDS, ..base },
        "toml" | "yaml" | "yml" | "ini" | "cfg" | "conf" | "properties" | "env" | "gitignore" | "dockerfile" | "makefile" | "cmake" =>
            Language { line: if extension == "ini" { &[";", "#"] } else { &["#"] }, block: None, words: DATA_WORDS, any_case: true, ..base },
        "xml" | "html" | "htm" | "svg" | "xaml" | "csproj" | "plist" =>
            Language { line: &[], block: Some(("<!--", "-->")), words: " ", ..base },
        _ => return None,
    })
}

pub(super) fn known(extension: &str) -> bool {
    language(extension).is_some()
}

/// Splits each line into colored runs.
pub(super) fn color<'a>(lines: impl Iterator<Item = &'a str>, extension: &str) -> Option<Vec<Vec<Span>>> {
    let language = language(extension)?;
    let markup = language.block == Some(("<!--", "-->"));
    // The delimiter that ends a comment or string started on an earlier line.
    let mut open = None::<(&'static str, i32)>;
    Some(lines.map(|line| {
        let mut spans = Vec::<Span>::new();
        let mut push = |text: &str, kind: i32| {
            if text.is_empty() {
                return;
            }
            match spans.last_mut() {
                // Spaces take any color, which keeps the number of runs low.
                Some(last) if last.kind == kind || text.trim().is_empty() => last.text.push_str(text),
                _ => spans.push(Span { text: text.to_owned(), kind }),
            }
        };
        let mut rest = line;
        let mut tag = false;
        'line: while !rest.is_empty() {
            if let Some((end, kind)) = open {
                let Some(at) = rest.find(end) else {
                    push(rest, kind);
                    break;
                };
                let (done, next) = rest.split_at(at + end.len());
                push(done, kind);
                rest = next;
                open = None;
                continue;
            }
            for start in language.line {
                let begins = rest.len() == line.len() || line[..line.len() - rest.len()].ends_with([' ', '\t', ';', '{', '}', ')', ',']);
                if rest.starts_with(start) && (begins || *start == "//" && !line[..line.len() - rest.len()].ends_with(':')) {
                    push(rest, COMMENT);
                    break 'line;
                }
            }
            if let Some((start, end)) = language.block {
                if let Some(body) = rest.strip_prefix(start) {
                    push(start, COMMENT);
                    rest = body;
                    open = Some((end, COMMENT));
                    continue;
                }
            }
            if language.triple {
                if let Some(quote) = ["\"\"\"", "'''"].into_iter().find(|quote| rest.starts_with(quote)) {
                    push(quote, STRING);
                    rest = &rest[3..];
                    open = Some((quote, STRING));
                    continue;
                }
            }
            let first = rest.chars().next().unwrap();
            if language.quotes.contains(first) && (!markup || tag) {
                let mut escaped = false;
                let end = rest.char_indices().skip(1).find_map(|(at, ch)| {
                    let closes = ch == first && !escaped;
                    escaped = ch == '\\' && !escaped;
                    closes.then_some(at + 1)
                });
                let end = end.unwrap_or(rest.len());
                // A key in a data file reads better as a name.
                let key = matches!(extension, "json" | "jsonl" | "jsonc" | "json5" | "ipynb") && rest[end..].trim_start().starts_with(':');
                push(&rest[..end], if key { NAME } else { STRING });
                rest = &rest[end..];
                continue;
            }
            if first.is_alphanumeric() || first == '_' {
                let end = rest.find(|ch: char| !(ch.is_alphanumeric() || ch == '_' || (markup && matches!(ch, '-' | ':')))).unwrap_or(rest.len());
                let word = &rest[..end];
                let kind = if first.is_ascii_digit() {
                    NUMBER
                } else if markup {
                    if tag { NAME } else { PLAIN }
                } else if is_word(&language, word) {
                    KEYWORD
                } else if rest[end..].starts_with(['(', '!']) || first.is_uppercase() {
                    NAME
                } else {
                    PLAIN
                };
                push(word, kind);
                rest = &rest[end..];
                continue;
            }
            if markup && matches!(first, '<' | '>') {
                tag = first == '<';
                let end = if rest.starts_with("</") { 2 } else { 1 };
                let name = rest[end..].find(|ch: char| !(ch.is_alphanumeric() || matches!(ch, '-' | ':' | '_' | '!' | '?' | '.'))).map_or(rest.len(), |at| at + end);
                let end = if tag { name } else { end };
                push(&rest[..end], KEYWORD);
                rest = &rest[end..];
                continue;
            }
            push(&rest[..first.len_utf8()], PLAIN);
            rest = &rest[first.len_utf8()..];
        }
        spans
    }).collect())
}

fn is_word(language: &Language, word: &str) -> bool {
    let lower;
    let word = if language.any_case { lower = word.to_ascii_lowercase(); &lower } else { word };
    language.words.split(' ').any(|known| known == word && !known.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(source: &str, extension: &str) -> Vec<Vec<(String, i32)>> {
        color(source.lines(), extension).unwrap().into_iter()
            .map(|line| line.into_iter().map(|span| (span.text.trim().to_owned(), span.kind)).collect()).collect()
    }

    #[test]
    fn source_text_survives_coloring_exactly() {
        let source = "fn main() { let x = \"a\\\"b\"; } // done\n/* open\nstill */ let π = 3.5;\n\"unterminated\n<a href=\"x\">é</a>";
        for extension in ["rs", "py", "html", "json", "sql", "ps1", "yaml", "js"] {
            let lines = color(source.lines(), extension).unwrap();
            for (line, spans) in source.lines().zip(lines) {
                assert_eq!(line, spans.iter().map(|span| span.text.as_str()).collect::<String>(), "{extension}");
            }
        }
    }

    #[test]
    fn comments_strings_and_keywords_are_told_apart() {
        let lines = kinds("let url = \"https://a\"; // note\n/* one\ntwo */ return 5", "rs");
        assert_eq!(lines[0][0], ("let".into(), KEYWORD));
        assert!(lines[0].contains(&("\"https://a\"".into(), STRING)));
        assert_eq!(lines[0].last().unwrap(), &("// note".into(), COMMENT));
        assert_eq!(lines[1], [("/* one".into(), COMMENT)]);
        assert_eq!(lines[2][0], ("two */".into(), COMMENT));
        assert_eq!(lines[2].last().unwrap(), &("5".into(), NUMBER));
        let python = kinds("\"\"\"doc\nmore\"\"\"\ndef go(): pass", "py");
        assert_eq!(python[1], [("more\"\"\"".into(), STRING)]);
        assert_eq!(python[2][0], ("def".into(), KEYWORD));
        assert_eq!(kinds("{\"key\": \"value\"}", "json")[0][1], ("\"key\"".into(), NAME));
    }
}
