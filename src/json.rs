//! JSON tree that keeps key order and the exact text of every number.
//!
//! `serde_json::Value` would rewrite large integers and floats, which corrupts ids. The
//! `arbitrary_precision` feature avoids that but breaks untagged enums in other crates.

use std::fmt::Write;
use std::ops::Range;

use serde_json::value::RawValue;

const MAX_DEPTH: usize = 128;

#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Num(String),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    /// Parses a complete JSON document. Returns `None` if it is invalid or nested too deeply.
    pub fn parse(text: &str) -> Option<Json> {
        // serde_json validates the syntax, so the parser below only has to walk it.
        let raw: &RawValue = serde_json::from_str(text).ok()?;
        let mut p = Parser { s: raw.get(), i: 0 };
        p.value(0)
    }

    /// The keys of the object that starts at `at`, and where their values are. The text must be
    /// valid JSON.
    pub fn members(text: &str, at: usize) -> Option<Vec<(String, Range<usize>)>> {
        let mut p = Parser { s: text, i: at };
        if p.peek()? != b'{' {
            return None;
        }
        p.i += 1;
        let mut members = Vec::new();
        loop {
            match p.peek()? {
                b'}' => return Some(members),
                b',' => p.i += 1,
                _ => {
                    let key = p.string()?;
                    p.peek()?; // ':'
                    p.i += 1;
                    p.peek()?;
                    let start = p.i;
                    p.value(0)?;
                    members.push((key, start..p.i));
                }
            }
        }
    }

    pub fn str(s: impl Into<String>) -> Json {
        Json::Str(s.into())
    }

    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(m) => m.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut Json> {
        match self {
            Json::Obj(m) => m.iter_mut().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn remove(&mut self, key: &str) {
        if let Json::Obj(m) = self {
            m.retain(|(k, _)| k != key);
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn is_scalar(&self) -> bool {
        !matches!(self, Json::Arr(_) | Json::Obj(_))
    }

    /// Null, or an empty string, array or object.
    pub fn is_blank(&self) -> bool {
        match self {
            Json::Null => true,
            Json::Str(s) => s.is_empty(),
            Json::Arr(a) => a.is_empty(),
            Json::Obj(m) => m.is_empty(),
            _ => false,
        }
    }

    /// Compact JSON text.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        self.write(&mut out);
        out
    }

    /// Laid out over several lines, for files that people read. `line` is what the line on which
    /// this starts is indented by.
    pub fn to_pretty(&self, indent: &str, line: &str) -> String {
        fn write(v: &Json, indent: &str, line: &str, out: &mut String) {
            let inner = format!("{line}{indent}");
            let item = |out: &mut String, i: usize| {
                out.push_str(if i == 0 { "\n" } else { ",\n" });
                out.push_str(&inner);
            };
            match v {
                Json::Arr(a) if !a.is_empty() => {
                    out.push('[');
                    for (i, v) in a.iter().enumerate() {
                        item(out, i);
                        write(v, indent, &inner, out);
                    }
                    let _ = write!(out, "\n{line}]");
                }
                Json::Obj(m) if !m.is_empty() => {
                    out.push('{');
                    for (i, (k, v)) in m.iter().enumerate() {
                        item(out, i);
                        write_str(k, out);
                        out.push_str(": ");
                        write(v, indent, &inner, out);
                    }
                    let _ = write!(out, "\n{line}}}");
                }
                _ => v.write(out),
            }
        }
        let mut out = String::new();
        write(self, indent, line, &mut out);
        out
    }

    pub fn write(&self, out: &mut String) {
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Json::Num(n) => out.push_str(n),
            Json::Str(s) => write_str(s, out),
            Json::Arr(a) => {
                out.push('[');
                for (i, v) in a.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    v.write(out);
                }
                out.push(']');
            }
            Json::Obj(m) => {
                out.push('{');
                for (i, (k, v)) in m.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write_str(k, out);
                    out.push(':');
                    v.write(out);
                }
                out.push('}');
            }
        }
    }
}

/// Replaces comments and trailing commas by spaces, so that every position stays the same.
pub fn without_comments(text: &str) -> String {
    let mut out = text.as_bytes().to_vec();
    if text.starts_with('\u{feff}') {
        out[..3].fill(b' ');
    }
    let mut comma = None; // the last one, if nothing has followed yet
    let mut i = 0;
    while i < out.len() {
        let end = match (out[i], out.get(i + 1)) {
            (b'"', _) => {
                let mut end = i + 1;
                while end < out.len() && out[end] != b'"' {
                    end += if out[end] == b'\\' { 2 } else { 1 };
                }
                comma = None;
                i = end + 1;
                continue;
            }
            (b'/', Some(b'/')) => text[i..].find('\n').map_or(out.len(), |n| i + n),
            (b'/', Some(b'*')) => text[i + 2..].find("*/").map_or(out.len(), |n| i + n + 4),
            (b, _) => {
                match b {
                    b',' => comma = Some(i),
                    b'}' | b']' => {
                        if let Some(at) = comma.take() {
                            out[at] = b' ';
                        }
                    }
                    b if !b.is_ascii_whitespace() => comma = None,
                    _ => {}
                }
                i += 1;
                continue;
            }
        };
        out[i..end].iter_mut().filter(|b| **b != b'\n').for_each(|b| *b = b' ');
        i = end;
    }
    String::from_utf8(out).expect("only whole characters were replaced")
}

pub fn write_str(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

struct Parser<'a> {
    s: &'a str,
    i: usize,
}

impl Parser<'_> {
    fn peek(&mut self) -> Option<u8> {
        let b = self.s.as_bytes();
        while matches!(b.get(self.i), Some(b' ' | b'\n' | b'\r' | b'\t')) {
            self.i += 1;
        }
        b.get(self.i).copied()
    }

    fn value(&mut self, depth: usize) -> Option<Json> {
        if depth > MAX_DEPTH {
            return None;
        }
        match self.peek()? {
            b'{' => {
                self.i += 1;
                let mut m = Vec::new();
                loop {
                    match self.peek()? {
                        b'}' => break,
                        b',' => self.i += 1,
                        _ => {
                            let k = self.string()?;
                            self.peek()?; // ':'
                            self.i += 1;
                            m.push((k, self.value(depth + 1)?));
                        }
                    }
                }
                self.i += 1;
                Some(Json::Obj(m))
            }
            b'[' => {
                self.i += 1;
                let mut a = Vec::new();
                loop {
                    match self.peek()? {
                        b']' => break,
                        b',' => self.i += 1,
                        _ => a.push(self.value(depth + 1)?),
                    }
                }
                self.i += 1;
                Some(Json::Arr(a))
            }
            b'"' => self.string().map(Json::Str),
            b't' => self.word(4, Json::Bool(true)),
            b'f' => self.word(5, Json::Bool(false)),
            b'n' => self.word(4, Json::Null),
            _ => {
                let start = self.i;
                let b = self.s.as_bytes();
                while matches!(b.get(self.i), Some(b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E')) {
                    self.i += 1;
                }
                (self.i > start).then(|| Json::Num(self.s[start..self.i].to_owned()))
            }
        }
    }

    fn word(&mut self, len: usize, v: Json) -> Option<Json> {
        self.i += len;
        Some(v)
    }

    fn string(&mut self) -> Option<String> {
        self.peek()?;
        let start = self.i;
        let b = self.s.as_bytes();
        self.i += 1;
        let mut escaped = false;
        while *b.get(self.i)? != b'"' {
            if b[self.i] == b'\\' {
                escaped = true;
                self.i += 1;
            }
            self.i += 1;
        }
        self.i += 1;
        let raw = &self.s[start..self.i];
        if escaped { serde_json::from_str(raw).ok() } else { Some(raw[1..raw.len() - 1].to_owned()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_exactly() {
        for s in [
            r#"{"b":1,"a":[1.10,1e5,-0,123456789012345678901234567890],"c":{"d":null,"e":true}}"#,
            r#"["a\"b\\c\n","日本語 😀",""]"#,
            "[]",
            "{}",
            "false",
        ] {
            assert_eq!(Json::parse(s).unwrap().to_text(), s);
        }
        let spaced = "{ \"a\" : [ 1 , 2 ] ,\n \"b\" : \"\\u3042\\ud83d\\ude00\" }";
        assert_eq!(Json::parse(spaced).unwrap().to_text(), r#"{"a":[1,2],"b":"あ😀"}"#);
    }

    #[test]
    fn comments_are_blanked_in_place() {
        let text = "\u{feff}// あ\n{\"a//b\": [1, 2, /* x, */ ], \"c\\\"\": {\"d\": \"/*\"},\n}";
        let plain = without_comments(text);
        assert_eq!(plain.len(), text.len());
        assert_eq!(Json::parse(&plain).unwrap().to_text(), r#"{"a//b":[1,2],"c\"":{"d":"/*"}}"#);
        let members = Json::members(&plain, plain.find('{').unwrap()).unwrap();
        assert_eq!(&text[members[1].1.clone()], r#"{"d": "/*"}"#);
        for broken in ["{\"a", "{ /* ", "{,}", "\"\\"] {
            assert!(Json::parse(&without_comments(broken)).is_none_or(|_| broken == "{,}"), "{broken}");
        }
    }

    #[test]
    fn rejects_bad_input() {
        for s in ["", "{", "[1,]", "hello", "{\"a\":1} x"] {
            assert!(Json::parse(s).is_none(), "{s}");
        }
        assert!(Json::parse(&("[".repeat(100_000) + &"]".repeat(100_000))).is_none());
    }
}
