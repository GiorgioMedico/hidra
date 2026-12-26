//! The format of `logid.cfg`: libconfig, as much of it as a file can hold. The text is someone
//! else's, so size and depth are limited.

use crate::transfer::IMPORT_MAX_BYTES;
use std::collections::HashSet;

/// Groups, arrays and lists inside one another.
const DEPTH_MAX: usize = 32;
/// This much of a name of the file is quoted in an error.
const QUOTED_MAX: usize = 60;

#[derive(Debug, PartialEq)]
pub enum Value {
    Int(i64),
    /// A number no setting takes: with decimals, or too large.
    Number,
    Bool(bool),
    Str(String),
    /// An array `[]` or a list `()`: the same to what reads them.
    List(Vec<Value>),
    Group(Group),
}

impl Value {
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_int(&self) -> Option<i64> {
        match self {
            Self::Int(n) => Some(*n),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_list(&self) -> Option<&[Value]> {
        match self {
            Self::List(list) => Some(list),
            _ => None,
        }
    }

    pub fn as_group(&self) -> Option<&Group> {
        match self {
            Self::Group(group) => Some(group),
            _ => None,
        }
    }
}

/// The settings of a group, in the order of the file; no name is there twice.
pub type Group = Vec<(String, Value)>;

/// Where the text is not libconfig, and why (for the log).
#[derive(Debug, PartialEq)]
pub struct SyntaxError {
    pub line: usize,
    pub why: String,
}

/// The settings of the whole text.
pub fn parse(text: &str) -> Result<Group, SyntaxError> {
    if text.len() > IMPORT_MAX_BYTES {
        return Err(SyntaxError {
            line: 1,
            why: format!("over {IMPORT_MAX_BYTES} bytes"),
        });
    }
    Parser { text, at: 0 }.settings(0, None)
}

/// `at` only moves over ASCII or to just before it, so it is always between two characters.
struct Parser<'a> {
    text: &'a str,
    at: usize,
}

impl<'a> Parser<'a> {
    fn rest(&self) -> &'a str {
        &self.text[self.at..]
    }

    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.at).copied()
    }

    fn eat(&mut self, byte: u8) -> bool {
        let found = self.peek() == Some(byte);
        self.at += usize::from(found);
        found
    }

    fn error(&self, why: impl Into<String>) -> SyntaxError {
        let before = &self.text.as_bytes()[..self.at];
        SyntaxError {
            line: 1 + before.iter().filter(|&&b| b == b'\n').count(),
            why: why.into(),
        }
    }

    /// The run of bytes `of` takes, from here.
    fn run(&mut self, of: impl Fn(u8) -> bool) -> &'a str {
        let rest = self.rest();
        let end = rest.bytes().position(|b| !of(b)).unwrap_or(rest.len());
        self.at += end;
        &rest[..end]
    }

    /// Blanks and comments.
    fn space(&mut self) -> Result<(), SyntaxError> {
        loop {
            self.run(|b| b.is_ascii_whitespace() || b == 0x0b);
            let rest = self.rest();
            if rest.starts_with('#') || rest.starts_with("//") {
                self.run(|b| b != b'\n');
            } else if let Some(comment) = rest.strip_prefix("/*") {
                let end = comment.find("*/");
                self.at += 4 + end.ok_or_else(|| self.error("unclosed comment"))?;
            } else {
                return Ok(());
            }
        }
    }

    /// `name = value` until `close`, or the end of the text if there is none.
    fn settings(&mut self, depth: usize, close: Option<u8>) -> Result<Group, SyntaxError> {
        let mut group = Group::new();
        let mut seen = HashSet::new();
        loop {
            self.space()?;
            if close.is_some_and(|c| self.eat(c)) || (close.is_none() && self.peek().is_none()) {
                return Ok(group);
            }
            let name = self.name()?;
            self.space()?;
            if !(self.eat(b'=') || self.eat(b':')) {
                return Err(self.error(format!("no = or : after {}", quoted(name))));
            }
            let value = self.value(depth)?;
            if !seen.insert(name) {
                return Err(self.error(format!("{} is there twice", quoted(name))));
            }
            group.push((name.to_string(), value));
            self.space()?;
            let _ = self.eat(b';') || self.eat(b',');
        }
    }

    fn name(&mut self) -> Result<&'a str, SyntaxError> {
        match self.peek() {
            Some(b'@') => Err(self.error("@include is not supported")),
            Some(b) if b.is_ascii_alphabetic() || b == b'*' => {
                Ok(self.run(|b| b.is_ascii_alphanumeric() || b"-_*".contains(&b)))
            }
            _ => Err(self.error("a setting's name was expected")),
        }
    }

    fn value(&mut self, depth: usize) -> Result<Value, SyntaxError> {
        self.space()?;
        match self.peek() {
            Some(b'"') => Ok(Value::Str(self.strings()?)),
            Some(open @ (b'{' | b'[' | b'(')) => {
                if depth == DEPTH_MAX {
                    return Err(self.error(format!("over {DEPTH_MAX} levels deep")));
                }
                self.at += 1;
                match open {
                    b'{' => Ok(Value::Group(self.settings(depth + 1, Some(b'}'))?)),
                    b'[' => self.list(depth + 1, b']'),
                    _ => self.list(depth + 1, b')'),
                }
            }
            _ => {
                let word = self.run(|b| b.is_ascii_alphanumeric() || b"_.+-".contains(&b));
                scalar(word).ok_or_else(|| self.error("a value was expected"))
            }
        }
    }

    /// The values up to `close`, with commas between them and maybe one more.
    fn list(&mut self, depth: usize, close: u8) -> Result<Value, SyntaxError> {
        let mut values = Vec::new();
        loop {
            self.space()?;
            if self.eat(close) {
                return Ok(Value::List(values));
            }
            values.push(self.value(depth)?);
            self.space()?;
            if !self.eat(b',') && self.peek() != Some(close) {
                return Err(self.error("unclosed list"));
            }
        }
    }

    /// One string, with the ones right after it.
    fn strings(&mut self) -> Result<String, SyntaxError> {
        let mut out = String::new();
        while self.eat(b'"') {
            loop {
                let rest = self.rest();
                let end = rest.find(['"', '\\']);
                let end = end.ok_or_else(|| self.error("unclosed string"))?;
                out.push_str(&rest[..end]);
                self.at += end;
                if self.eat(b'"') {
                    break;
                }
                self.escape(&mut out);
            }
            self.space()?;
        }
        Ok(out)
    }

    /// At a backslash. What is no escape stays as written.
    fn escape(&mut self, out: &mut String) {
        self.at += 1;
        let plain = match self.peek() {
            Some(b'\\') => '\\',
            Some(b'"') => '"',
            Some(b'n') => '\n',
            Some(b'r') => '\r',
            Some(b't') => '\t',
            Some(b'f') => '\u{c}',
            Some(b'a') => '\u{7}',
            Some(b'b') => '\u{8}',
            Some(b'v') => '\u{b}',
            Some(b'x') => match self.hex() {
                Some(byte) => {
                    self.at += 2;
                    char::from(byte)
                }
                None => return out.push('\\'),
            },
            _ => return out.push('\\'),
        };
        self.at += 1;
        out.push(plain);
    }

    /// The two hex digits after the `x`.
    fn hex(&self) -> Option<u8> {
        let digits = self.text.get(self.at + 1..self.at + 3)?;
        let hex = digits.bytes().all(|b| b.is_ascii_hexdigit());
        u8::from_str_radix(digits, 16).ok().filter(|_| hex)
    }
}

/// `name`, cut if it is long.
fn quoted(name: &str) -> String {
    match name.char_indices().nth(QUOTED_MAX) {
        Some((end, _)) => format!("{}…", &name[..end]),
        None => name.to_string(),
    }
}

/// A boolean or a number.
fn scalar(word: &str) -> Option<Value> {
    if word.eq_ignore_ascii_case("true") || word.eq_ignore_ascii_case("false") {
        return Some(Value::Bool(word.eq_ignore_ascii_case("true")));
    }
    let digits = word.strip_suffix("LL").or_else(|| word.strip_suffix('L'));
    integer(digits.unwrap_or(word)).or_else(|| {
        let float = word.contains(['.', 'e', 'E']) && word.parse::<f64>().is_ok();
        float.then_some(Value::Number)
    })
}

fn integer(word: &str) -> Option<Value> {
    const RADICES: [(&str, u32); 3] = [("0x", 16), ("0b", 2), ("0o", 8)];
    let prefixed = RADICES.iter().find_map(|&(prefix, radix)| {
        let start = word.get(..prefix.len())?;
        let rest = word.get(prefix.len()..)?;
        start.eq_ignore_ascii_case(prefix).then_some((rest, radix))
    });
    let (digits, radix) = prefixed.unwrap_or((word, 10));
    let unsigned = match prefixed {
        Some(_) => digits,
        None => digits.strip_prefix(['+', '-']).unwrap_or(digits),
    };
    if unsigned.is_empty() || !unsigned.chars().all(|c| c.is_digit(radix)) {
        return None;
    }
    // Only too many digits can fail here.
    let number = i64::from_str_radix(digits, radix);
    Some(number.map_or(Value::Number, Value::Int))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn one(value: &str) -> Value {
        let mut group = parse(&format!("a = {value}")).unwrap();
        assert_eq!(group.len(), 1, "{value}");
        group.remove(0).1
    }

    fn refused(text: &str) -> SyntaxError {
        parse(text).expect_err(text)
    }

    fn names(group: &Group) -> Vec<&str> {
        group.iter().map(|(n, _)| n.as_str()).collect()
    }

    #[test]
    fn settings_end_in_a_semicolon_a_comma_or_nothing() {
        let text = "a = 1; b : 2, c=3\nd: 4 e-f_g*: 5;";
        assert_eq!(names(&parse(text).unwrap()), ["a", "b", "c", "d", "e-f_g*"]);
        assert_eq!(parse("").unwrap(), []);
        assert_eq!(parse("  \n").unwrap(), []);
    }

    #[test]
    fn comments_of_three_kinds() {
        let text = "# one\n// two\n/* three\n lines */ a /* in */ = /* it */ 1 # end";
        assert_eq!(parse(text).unwrap(), [("a".into(), Value::Int(1))]);
        assert_eq!(
            one("\"# not // one /* */\""),
            Value::Str("# not // one /* */".into())
        );
    }

    #[test]
    fn integers_floats_and_booleans() {
        for (text, n) in [
            ("10", 10),
            ("-3", -3),
            ("+7", 7),
            ("0x1F", 31),
            ("0Xc3", 0xC3),
            ("0b101", 5),
            ("0o17", 15),
            ("10L", 10),
            ("0x10LL", 16),
        ] {
            assert_eq!(one(text), Value::Int(n), "{text}");
        }
        for text in ["1.5", "-.5", "2.", "1e3", "1.0E-2", "99999999999999999999"] {
            assert_eq!(one(text), Value::Number, "{text}");
        }
        for text in ["true", "TRUE", "True"] {
            assert_eq!(one(text), Value::Bool(true), "{text}");
        }
        assert_eq!(one("fAlSe"), Value::Bool(false));
        for text in ["yes", "0x", "0b2", "1-2", "0x+1", "inf", "nan", "L", "."] {
            refused(&format!("a = {text};"));
        }
    }

    #[test]
    fn strings_with_escapes_and_adjacent_ones() {
        assert_eq!(
            one(r#""a\\b\"c\nd\re\tf\fg\ah\bi\vj\x41""#),
            Value::Str("a\\b\"c\nd\re\tf\u{c}g\u{7}h\u{8}i\u{b}jA".into())
        );
        // An escape that is none stays as it is written.
        assert_eq!(one(r#""\q \xZZ \é""#), Value::Str(r"\q \xZZ \é".into()));
        assert_eq!(
            one("\"ab\" /* x */ \"cd\"\n\"é\""),
            Value::Str("abcdé".into())
        );
    }

    #[test]
    fn arrays_lists_and_groups() {
        let ints = |v: &[i64]| Value::List(v.iter().map(|&n| Value::Int(n)).collect());
        assert_eq!(one("[1, 2, 3]"), ints(&[1, 2, 3]));
        assert_eq!(one("(1, 2,)"), ints(&[1, 2]));
        assert_eq!(one("[]"), ints(&[]));
        assert_eq!(one("()"), ints(&[]));
        let group = Value::Group(vec![("b".into(), Value::Int(1))]);
        assert_eq!(one("{ b = 1; }"), group);
        assert_eq!(one("{}"), Value::Group(Vec::new()));
        for text in ["[1 2]", "[1,,2]", "(,)", "[1)", "{ a = 1 ]", "{", "[", "("] {
            refused(&format!("a = {text}"));
        }
    }

    #[test]
    fn what_is_wrong_and_on_which_line() {
        assert_eq!(refused("a = 1;\nb = ;").line, 2);
        assert_eq!(refused("\n\na = \"open").line, 3);
        for text in ["a", "a =", "= 1", "a 1", "}", "1a = 2", "a = 1; /* open"] {
            refused(text);
        }
        assert!(refused("@include \"other.cfg\"").why.contains("@include"));
        assert!(refused("a = 1; a = 2;").why.contains("twice"));
        refused("g = { a = 1; a = 2; };");
        parse("g = { a = 1; }; h = { a = 2; };").unwrap();
    }

    #[test]
    fn an_error_cuts_the_name_it_quotes() {
        let long = "n".repeat(100_000);
        for text in [format!("{long} 1"), format!("{long}=1; {long}=2;")] {
            let why = refused(&text).why;
            assert!(why.chars().count() < 100 && why.contains("nnn…"), "{why}");
        }
    }

    #[test]
    fn the_size_and_the_depth_are_limited() {
        let deep = |n: usize| format!("a = {}{}", "(".repeat(n), ")".repeat(n));
        parse(&deep(DEPTH_MAX)).unwrap();
        refused(&deep(DEPTH_MAX + 1));
        let groups = "a = {".repeat(DEPTH_MAX + 1) + &"}".repeat(DEPTH_MAX + 1);
        refused(&groups);
        refused(&" ".repeat(IMPORT_MAX_BYTES + 1));
    }

    #[test]
    fn a_hostile_file_is_answered_quickly() {
        let mb = IMPORT_MAX_BYTES - 16;
        for text in [
            "(".repeat(mb),
            format!("a = {}", "(".repeat(mb)),
            format!("a = \"{}", "x".repeat(mb)),
            format!("a = \"{}", "\\".repeat(mb)),
            format!("/*{}", "*".repeat(mb)),
            format!("a = {}", "\"\"".repeat(mb / 2)),
            format!("a = [{}]", "1,".repeat(mb / 2 - 4)),
            format!("{} = 1", "a".repeat(mb)),
            "\n".repeat(mb) + "?",
            "a=1 ".repeat(mb / 4),
            (0..60_000).map(|i| format!("n{i}=1;")).collect(),
            "é".repeat(mb / 2),
            "\u{202e}\u{0}".repeat(mb / 4),
        ] {
            // Some of these parse, the rest are refused: neither panics.
            let begin = Instant::now();
            let _ = parse(&text);
            let head: String = text.chars().take(8).collect();
            assert!(begin.elapsed() < Duration::from_secs(1), "{head:?}");
        }
    }

    #[test]
    fn every_cut_of_a_file_is_answered() {
        let text = "a : ( { b = \"é\\x41\" \"y\"; /* c */ d = [0x1, 2.5]; } ); # é";
        for cut in (0..=text.len()).filter(|&i| text.is_char_boundary(i)) {
            let _ = parse(&text[..cut]);
        }
    }
}
