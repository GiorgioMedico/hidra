//! Every source text is in every catalogue, and nothing else is.
//!
//! The texts are read from `devices/*/device.toml` (labels) and from the sources: the literal
//! given to `tr`, `trf` or `txt`. `Text` can only be made by `txt`, so a constant cannot hide
//! one, and those three names followed by anything but a literal fail the test, so a variable
//! cannot either. A bare literal given to one of `SETTERS` fails too.
#![allow(clippy::unwrap_used, reason = "a test helper fails like a test")]

// shortcut: a bare literal that gets on screen another way (a variable, `format!`, a constructor, `add_titled`) is not seen; look for those in review.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use hidra_config::lang::languages;
use hidra_config::parse_descriptor;
use serde::Deserialize;

const MARKERS: [&str; 3] = ["tr", "trf", "txt"];
/// What puts a text on screen: a literal given to one of these was not translated.
const SETTERS: [&str; 16] = [
    "label",
    "set_label",
    "with_label",
    "title",
    "set_title",
    "subtitle",
    "set_subtitle",
    "description",
    "set_description",
    "tooltip_text",
    "set_tooltip_text",
    "placeholder_text",
    "set_placeholder_text",
    "button_label",
    "set_button_label",
    "tr_device",
];
/// The same in every language.
const NOT_WORDS: [&str; 2] = ["Hidra", "ms"];
/// Defines the markers.
const LANG_MODULE: &str = "hidra-config/src/lang.rs";
const TEST_MODULE: &str = "#[cfg(test)]\nmod tests {";

#[derive(Deserialize)]
struct Catalogue {
    text: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq)]
enum Token {
    Word(String),
    Str(String),
    Punct(char),
}

fn crates_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

/// The text inside a literal that starts after its quote, and how many bytes it takes.
fn string_literal(rest: &str) -> (String, usize) {
    let mut text = String::new();
    let mut chars = rest.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return (text, i + 1),
            '\\' => match chars.next().expect("an escape").1 {
                'n' => text.push('\n'),
                '\n' => while chars.next_if(|(_, c)| c.is_whitespace()).is_some() {},
                'u' => {
                    let hex = chars.by_ref().map(|(_, c)| c).take_while(|c| *c != '}');
                    let hex: String = hex.filter(|c| *c != '{').collect();
                    let code = u32::from_str_radix(&hex, 16).expect("a code point");
                    text.push(char::from_u32(code).expect("a character"));
                }
                other => text.push(other),
            },
            c => text.push(c),
        }
    }
    panic!("a literal without its end: {rest:.40}");
}

/// Enough of a Rust lexer for this workspace's sources: comments go, literals stay whole.
fn tokens(source: &str) -> Vec<Token> {
    let mut out = Vec::new();
    let mut rest = source;
    while let Some(c) = rest.chars().next() {
        let unknown = ["/*", "r\"", "r#\""].iter().any(|s| rest.starts_with(s));
        assert!(!unknown, "teach the lexer this: {rest:.40}");
        let mut taken = c.len_utf8();
        if rest.starts_with("//") {
            taken = rest.find('\n').unwrap_or(rest.len());
        } else if rest.starts_with("'\"'") {
            taken = 3;
        } else if rest.starts_with("'\\") {
            taken = 3 + rest[3..].find('\'').expect("a character literal");
        } else if c == '"' {
            let (text, len) = string_literal(&rest[1..]);
            out.push(Token::Str(text));
            taken = 1 + len;
        } else if c.is_alphanumeric() || c == '_' {
            let end = rest.find(|c: char| !c.is_alphanumeric() && c != '_');
            taken = end.unwrap_or(rest.len());
            out.push(Token::Word(rest[..taken].into()));
        } else if !c.is_whitespace() {
            out.push(Token::Punct(c));
        }
        rest = &rest[taken..];
    }
    out
}

/// The literal that `after`, what follows the name of a setter, passes to it.
fn bare_word(after: &[Token]) -> Option<&str> {
    let text = match after {
        [Token::Punct('('), Token::Str(text), ..] => text,
        [
            Token::Punct('('),
            Token::Word(some),
            Token::Punct('('),
            Token::Str(text),
            ..,
        ] if some == "Some" => text,
        _ => return None,
    };
    let word = text.contains(char::is_alphabetic) && !NOT_WORDS.contains(&text.as_str());
    word.then_some(text)
}

/// The source texts of one file; the error names a marker used on something else, or a
/// text without one.
fn source_texts(source: &str) -> Result<Vec<String>, String> {
    let code = source.split(TEST_MODULE).next().unwrap_or(source);
    let tokens = tokens(code);
    let mut texts = Vec::new();
    let mut importing = false;
    for (i, token) in tokens.iter().enumerate() {
        match token {
            Token::Word(w) if w == "use" => importing = true,
            Token::Punct(';') => importing = false,
            Token::Word(w) if SETTERS.contains(&w.as_str()) => {
                if let Some(text) = bare_word(&tokens[i + 1..]) {
                    return Err(format!("{w} {text:?}"));
                }
            }
            // `text.tr()` reads a `Text`, whose literal is counted at its `txt`.
            Token::Word(w)
                if MARKERS.contains(&w.as_str())
                    && !matches!(
                        i.checked_sub(1).map(|p| &tokens[p]),
                        Some(Token::Punct('.'))
                    ) =>
            {
                match (tokens.get(i + 1), tokens.get(i + 2), tokens.get(i + 3)) {
                    (
                        Some(Token::Punct('(')),
                        Some(Token::Str(text)),
                        Some(Token::Punct(',' | ')')),
                    ) => texts.push(text.clone()),
                    (Some(Token::Punct(',' | ';' | '}')), ..) if importing => {}
                    (next, arg, _) => return Err(format!("{w} {next:?} {arg:?}")),
                }
            }
            _ => {}
        }
    }
    Ok(texts)
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

fn device_texts() -> BTreeSet<String> {
    let mut texts = BTreeSet::new();
    for entry in fs::read_dir(crates_dir().join("../devices")).unwrap() {
        let dir = entry.unwrap().path();
        let file = fs::read_to_string(dir.join("device.toml")).unwrap();
        for control in parse_descriptor(&dir, &file).unwrap().controls {
            texts.extend([control.label, control.default]);
        }
    }
    texts
}

fn all_texts() -> BTreeSet<String> {
    let mut files = Vec::new();
    for entry in fs::read_dir(crates_dir()).unwrap() {
        rust_files(&entry.unwrap().path().join("src"), &mut files);
    }
    let mut texts = device_texts();
    for path in files.iter().filter(|p| !p.ends_with(LANG_MODULE)) {
        let source = fs::read_to_string(path).unwrap();
        let found = source_texts(&source);
        texts.extend(
            found.unwrap_or_else(|e| panic!("{}: not a marked literal: {e}", path.display())),
        );
    }
    texts
}

/// The `{names}` in a text.
fn placeholders(text: &str) -> BTreeSet<&str> {
    let after_brace = text.split('{').skip(1);
    after_brace
        .filter_map(|s| Some(s.split_once('}')?.0))
        .collect()
}

/// What is wrong with a catalogue, one line each.
fn faults(sources: &BTreeSet<String>, catalogue: &BTreeMap<String, String>) -> Vec<String> {
    let missing = sources.iter().filter(|s| !catalogue.contains_key(*s));
    let stale = catalogue.keys().filter(|k| !sources.contains(*k));
    let differ = catalogue
        .iter()
        .filter(|(k, v)| v.is_empty() || placeholders(k) != placeholders(v));
    missing
        .map(|s| format!("missing: {s:?}"))
        .chain(stale.map(|k| format!("stale: {k:?}")))
        .chain(differ.map(|(k, _)| format!("empty or other placeholders: {k:?}")))
        .collect()
}

#[test]
fn catalogues_are_complete() {
    let sources = all_texts();
    assert!(sources.len() > 5, "the scan found the texts: {sources:?}");
    let known: BTreeSet<&str> = languages().map(|(code, _)| code).collect();
    let mut found = BTreeSet::from(["en".to_string()]);
    for entry in fs::read_dir(crates_dir().join("hidra-config/lang")).unwrap() {
        let path = entry.unwrap().path();
        let code = path.file_stem().unwrap().to_str().unwrap().to_string();
        let catalogue: Catalogue = toml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        let faults = faults(&sources, &catalogue.text);
        assert!(faults.is_empty(), "{code}:\n{}", faults.join("\n"));
        found.insert(code);
    }
    assert!(found.iter().map(String::as_str).eq(known), "{found:?}");
}

/// French and German put a space that does not break the line before some marks.
#[test]
fn marks_have_their_space() {
    for (code, marks) in [("fr", ":;?!%"), ("de", "%")] {
        let path = crates_dir().join(format!("hidra-config/lang/{code}.toml"));
        let catalogue: Catalogue = toml::from_str(&fs::read_to_string(path).unwrap()).unwrap();
        for text in catalogue.text.values() {
            for (i, mark) in text.match_indices(|c| marks.contains(c)) {
                assert!(text[..i].ends_with('\u{a0}'), "{code}, {mark}: {text:?}");
            }
        }
    }
}

#[test]
fn faults_are_found() {
    let set = |v: &[&str]| v.iter().map(|s| (*s).to_string()).collect();
    let map = |v: &[(&str, &str)]| {
        let pairs = v.iter().map(|(k, t)| ((*k).to_string(), (*t).to_string()));
        pairs.collect()
    };
    let sources: BTreeSet<String> = set(&["A", "{n} b"]);
    assert!(faults(&sources, &map(&[("A", "a"), ("{n} b", "B {n}")])).is_empty());
    assert_eq!(faults(&sources, &map(&[("A", "a")])).len(), 1);
    assert_eq!(
        faults(&sources, &map(&[("A", ""), ("{n} b", "B {m}"), ("C", "c")])).len(),
        3
    );
}

#[test]
fn the_scan_sees_every_marker() {
    let texts = |s: &str| source_texts(s).unwrap();
    assert_eq!(
        texts(r#"f(tr("a")); trf("b {n}", &[]); const C: Text = txt("c");"#),
        ["a", "b {n}", "c"]
    );
    assert_eq!(
        texts("tr(\n    \"a\\\"\\u{e0} \\\n     b\",\n)"),
        ["a\"\u{e0} b"]
    );
    // Not a marker: a method, part of a word, a comment, a literal's inside, an import.
    let others = "use l::{tr, txt};\nT.tr(); str(\"x\"); // tr(x)\nf(\"tr(y)\", '\"', '\\'')";
    assert!(texts(others).is_empty());
    // Shown as they are: signs, names and units.
    assert!(texts("b.label(\"●\"); b.label(\"\"); b.title(\"Hidra\"); l.label(name)").is_empty());
    assert_eq!(
        texts("tr(\"a\")\n\n#[cfg(test)]\nmod tests {\n tr(\"b\") }"),
        ["a"]
    );
    for hidden in [
        "tr(NAME)",
        "txt(concat!(\"a\"))",
        "names.map(tr)",
        "let f = tr;",
        "trf(if x { \"a\" } else { \"b\" }, &[])",
        "tr(\"a\".trim())",
        "use lang::tr as t;",
        "b.label(\"Foo\")",
        "w.set_title(\n    \"Foo\")",
        "w.set_placeholder_text(Some(\"Foo\"))",
        "b.set_tooltip_text(Some(\"Foo\"))",
        "tr_device(\"Foo\")",
    ] {
        assert!(source_texts(hidden).is_err(), "{hidden}");
    }
}
