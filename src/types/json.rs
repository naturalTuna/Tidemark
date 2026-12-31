//! JSON: the checks of the `json` type, which keeps its text as given, and
//! the values of `jsonb`, which keeps what the text says.
//!
//! A jsonb value is stored as a varlena: a tag byte for each value, then for
//! a number or a string its length and bytes, for an array the number of its
//! elements and these, for an object the number of its members and for each
//! the key (length, bytes) and the value. Lengths and counts take 7 bits a
//! byte, the lowest first. The members of an object are in the order of
//! PostgreSQL's (by the length of the key, then by its bytes), each key once.

use std::cmp::Ordering;
use std::fmt::Write;

use super::numeric::Numeric;
use super::{Result, TypeError};

/// How deep arrays and objects may lie in each other: what goes through
/// them does so recursively.
pub const MAX_DEPTH: usize = 256;

/// What a jsonb value holds.
#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Number(Numeric),
    String(String),
    Array(Vec<Json>),
    Object(Members),
}

/// The members of an object, by the length of their keys, then their bytes.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Members(Vec<(String, Json)>);

fn key_order(a: &str, b: &str) -> Ordering {
    (a.len().cmp(&b.len())).then_with(|| a.as_bytes().cmp(b.as_bytes()))
}

impl Members {
    /// Of members in any order; the last of several with one key counts.
    pub fn new(mut members: Vec<(String, Json)>) -> Self {
        members.sort_by(|a, b| key_order(&a.0, &b.0));
        // `dedup_by` drops its first argument, the later one.
        members.dedup_by(|later, earlier| {
            let same = later.0 == earlier.0;
            if same {
                std::mem::swap(later, earlier);
            }
            same
        });
        Self(members)
    }

    fn find(&self, key: &str) -> std::result::Result<usize, usize> {
        self.0.binary_search_by(|(k, _)| key_order(k, key))
    }

    pub fn get(&self, key: &str) -> Option<&Json> {
        self.find(key).ok().map(|i| &self.0[i].1)
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut Json> {
        self.find(key).ok().map(|i| &mut self.0[i].1)
    }

    pub fn insert(&mut self, key: String, v: Json) {
        match self.find(&key) {
            Ok(i) => self.0[i].1 = v,
            Err(i) => self.0.insert(i, (key, v)),
        }
    }

    pub fn remove(&mut self, key: &str) -> Option<Json> {
        self.find(key).ok().map(|i| self.0.remove(i).1)
    }

    pub fn retain(&mut self, mut keep: impl FnMut(&str, &mut Json) -> bool) {
        self.0.retain_mut(|(k, v)| keep(k, v));
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn iter(&self) -> impl ExactSizeIterator<Item = (&str, &Json)> {
        self.0.iter().map(|(k, v)| (k.as_str(), v))
    }
}

/// Why a text is not JSON.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum JsonError {
    /// With PostgreSQL's detail message.
    #[error("invalid input syntax for type json")]
    Syntax(String),
    /// `\u0000`, which no text can hold.
    #[error("unsupported Unicode escape sequence")]
    Nul,
    #[error("a number in JSON: {0}")]
    Number(super::NumericError),
    #[error("JSON nested deeper than {MAX_DEPTH} levels")]
    Depth,
}

type Parsed<T> = std::result::Result<T, JsonError>;

/// Reads JSON text. Without `build` it only checks it, and what it returns
/// for containers, strings and numbers says nothing.
struct Parser<'a> {
    text: &'a str,
    pos: usize,
    build: bool,
    depth: usize,
}

/// Parses `s` as a jsonb value.
pub fn parse(s: &str) -> Parsed<Json> {
    whole(s, true)
}

/// Checks that `s` is JSON.
pub fn check(s: &str) -> Parsed<()> {
    whole(s, false).map(drop)
}

fn whole(s: &str, build: bool) -> Parsed<Json> {
    let mut p = Parser::new(s, build);
    let v = p.value("JSON value")?;
    match p.peek() {
        None => Ok(v),
        Some(_) => Err(p.expected("end of input")),
    }
}

/// The parts of a JSON text, as they are written in it.
#[derive(Debug, PartialEq)]
pub enum Parts<'a> {
    Scalar,
    Array(Vec<&'a str>),
    /// With the keys as they read.
    Object(Vec<(String, &'a str)>),
}

/// Takes the outermost level of `s` apart.
pub fn parts(s: &str) -> Parsed<Parts<'_>> {
    let mut p = Parser::new(s, false);
    Ok(match p.peek() {
        Some(b'[') => {
            let mut items = Vec::new();
            p.array(|p, what| {
                items.push(p.raw(what)?);
                Ok(())
            })?;
            Parts::Array(items)
        }
        Some(b'{') => {
            let mut members = Vec::new();
            p.object(true, |p, k| {
                members.push((k, p.raw("JSON value")?));
                Ok(())
            })?;
            Parts::Object(members)
        }
        _ => Parts::Scalar,
    })
}

impl<'a> Parser<'a> {
    fn new(text: &'a str, build: bool) -> Self {
        Self {
            text,
            pos: 0,
            build,
            depth: 0,
        }
    }

    /// The next byte that is not space.
    fn peek(&mut self) -> Option<u8> {
        let rest = &self.text.as_bytes()[self.pos..];
        let space = |b: &&u8| matches!(b, b' ' | b'\t' | b'\n' | b'\r');
        self.pos += rest.iter().take_while(space).count();
        self.text.as_bytes().get(self.pos).copied()
    }

    /// The token at the current place, as PostgreSQL shows it.
    fn token(&self) -> &'a str {
        let rest = &self.text[self.pos..];
        let word = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+' | '.');
        let n = match rest.chars().next() {
            Some('"') => {
                let mut p = Parser::new(self.text, false);
                p.pos = self.pos;
                match p.string() {
                    Ok(_) => p.pos - self.pos,
                    Err(_) => rest.len(),
                }
            }
            Some(c) if word(c) || !c.is_ascii() => rest
                .find(|c: char| !word(c) && c.is_ascii())
                .unwrap_or(rest.len()),
            Some(c) => c.len_utf8(),
            None => 0,
        };
        &rest[..n]
    }

    fn invalid(&self) -> JsonError {
        JsonError::Syntax(format!("Token \"{}\" is invalid.", self.token()))
    }

    /// The error for something else than `what`.
    fn expected(&self, what: &str) -> JsonError {
        let rest = &self.text.as_bytes()[self.pos..];
        let Some(first) = rest.first() else {
            return JsonError::Syntax("The input string ended unexpectedly.".to_owned());
        };
        // What is no token at all is said to be so.
        let known = match first {
            b'{' | b'}' | b'[' | b']' | b',' | b':' => true,
            b'"' => {
                let mut p = Parser::new(self.text, false);
                p.pos = self.pos;
                match p.string() {
                    Ok(_) => true,
                    Err(e) => return e,
                }
            }
            b'-' | b'0'..=b'9' => {
                let mut p = Parser::new(self.text, false);
                p.pos = self.pos;
                p.number().is_ok()
            }
            _ => matches!(self.token(), "true" | "false" | "null"),
        };
        match known {
            true => JsonError::Syntax(format!("Expected {what}, but found \"{}\".", self.token())),
            false => self.invalid(),
        }
    }

    /// The text of the next value.
    fn raw(&mut self, what: &str) -> Parsed<&'a str> {
        self.peek();
        let start = self.pos;
        self.value(what)?;
        Ok(&self.text[start..self.pos])
    }

    fn value(&mut self, what: &str) -> Parsed<Json> {
        Ok(match self.peek() {
            Some(b'{') => {
                let mut members = Vec::new();
                self.object(self.build, |p, k| {
                    let v = p.value("JSON value")?;
                    if p.build {
                        members.push((k, v));
                    }
                    Ok(())
                })?;
                Json::Object(Members::new(members))
            }
            Some(b'[') => {
                let mut items = Vec::new();
                self.array(|p, what| {
                    let v = p.value(what)?;
                    if p.build {
                        items.push(v);
                    }
                    Ok(())
                })?;
                Json::Array(items)
            }
            Some(b'"') => Json::String(self.string()?),
            Some(b'-' | b'0'..=b'9') => {
                let text = self.number()?;
                match self.build {
                    true => Json::Number(Numeric::parse(text).map_err(JsonError::Number)?),
                    false => Json::Null,
                }
            }
            _ => {
                let word = self.token();
                let v = match word {
                    "null" => Json::Null,
                    "true" => Json::Bool(true),
                    "false" => Json::Bool(false),
                    _ => return Err(self.expected(what)),
                };
                self.pos += word.len();
                v
            }
        })
    }

    /// Goes one level down; `self.pos` is at the bracket.
    fn enter(&mut self) -> Parsed<()> {
        self.pos += 1;
        self.depth += 1;
        match self.depth > MAX_DEPTH {
            true => Err(JsonError::Depth),
            false => Ok(()),
        }
    }

    fn leave(&mut self) {
        self.pos += 1;
        self.depth -= 1;
    }

    /// Reads an array; `item` reads each of its elements, given what is
    /// expected there.
    fn array(&mut self, mut item: impl FnMut(&mut Self, &str) -> Parsed<()>) -> Parsed<()> {
        self.enter()?;
        if self.peek() != Some(b']') {
            let mut what = "array element or \"]\"";
            loop {
                item(self, what)?;
                what = "JSON value";
                match self.peek() {
                    Some(b',') => self.pos += 1,
                    Some(b']') => break,
                    _ => return Err(self.expected("\",\" or \"]\"")),
                }
            }
        }
        self.leave();
        Ok(())
    }

    /// Reads an object; `member` gets the key (if `keys`) and reads the
    /// value.
    fn object(
        &mut self,
        keys: bool,
        mut member: impl FnMut(&mut Self, String) -> Parsed<()>,
    ) -> Parsed<()> {
        self.enter()?;
        if self.peek() != Some(b'}') {
            let mut what = "string or \"}\"";
            loop {
                if self.peek() != Some(b'"') {
                    return Err(self.expected(what));
                }
                let build = std::mem::replace(&mut self.build, keys);
                let key = self.string();
                self.build = build;
                let key = key?;
                if self.peek() != Some(b':') {
                    return Err(self.expected("\":\""));
                }
                self.pos += 1;
                member(self, key)?;
                match self.peek() {
                    Some(b',') => self.pos += 1,
                    Some(b'}') => break,
                    _ => return Err(self.expected("\",\" or \"}\"")),
                }
                what = "string";
            }
        }
        self.leave();
        Ok(())
    }

    /// The text of a number, which must follow the rules of JSON.
    fn number(&mut self) -> Parsed<&'a str> {
        let b = &self.text.as_bytes()[self.pos..];
        let digits = |from: usize| b[from..].iter().take_while(|b| b.is_ascii_digit()).count();
        let mut n = usize::from(b.first() == Some(&b'-'));
        let whole = digits(n);
        let mut ok = whole == 1 || (whole > 1 && b[n] != b'0');
        n += whole;
        if b.get(n) == Some(&b'.') {
            let fraction = digits(n + 1);
            ok &= fraction > 0;
            n += 1 + fraction;
        }
        if matches!(b.get(n), Some(b'e' | b'E')) {
            n += 1 + usize::from(matches!(b.get(n + 1), Some(b'+' | b'-')));
            let exponent = digits(n);
            ok &= exponent > 0;
            n += exponent;
        }
        let token = self.token();
        if !ok || token.len() != n {
            return Err(self.invalid());
        }
        self.pos += n;
        Ok(token)
    }

    /// A string, whose opening quote is next.
    fn string(&mut self) -> Parsed<String> {
        let start = self.pos;
        let rest =
            |p: &Self| JsonError::Syntax(format!("Token \"{}\" is invalid.", &p.text[start..]));
        self.pos += 1;
        let mut out = String::new();
        // The first half of a surrogate pair.
        let mut high: Option<u32> = None;
        let lone =
            || JsonError::Syntax("Unicode low surrogate must follow a high surrogate.".to_owned());
        loop {
            let b = &self.text.as_bytes()[self.pos..];
            let plain = |b: &&u8| !matches!(b, b'"' | b'\\' | 0..0x20);
            let n = b.iter().take_while(plain).count();
            if n > 0 && high.is_some() {
                return Err(lone());
            }
            if self.build {
                out.push_str(&self.text[self.pos..self.pos + n]);
            }
            self.pos += n;
            match b.get(n) {
                None => return Err(rest(self)),
                Some(b'"') if high.is_some() => return Err(lone()),
                Some(b'"') => {
                    self.pos += 1;
                    return Ok(out);
                }
                Some(b'\\') => {}
                Some(c) => {
                    return Err(JsonError::Syntax(format!(
                        "Character with value 0x{c:02x} must be escaped."
                    )));
                }
            }
            let Some(c) = self.text[self.pos + 1..].chars().next() else {
                return Err(rest(self));
            };
            self.pos += 1 + c.len_utf8();
            let plain = match c {
                '"' | '\\' | '/' => c,
                'b' => '\x08',
                'f' => '\x0c',
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                'u' => {
                    let hex = self.text.as_bytes().get(self.pos..self.pos + 4);
                    let hex = hex.filter(|h| h.iter().all(u8::is_ascii_hexdigit));
                    let Some(hex) = hex else {
                        return Err(JsonError::Syntax(
                            "\"\\u\" must be followed by four hexadecimal digits.".to_owned(),
                        ));
                    };
                    self.pos += 4;
                    if !self.build {
                        continue;
                    }
                    let digit = |b: &u8| char::from(*b).to_digit(16).unwrap_or(0);
                    let code = hex.iter().fold(0, |c, b| c << 4 | digit(b));
                    let code = match (high.take(), code) {
                        (Some(_), 0xD800..0xDC00) => {
                            return Err(JsonError::Syntax(
                                "Unicode high surrogate must not follow a high surrogate."
                                    .to_owned(),
                            ));
                        }
                        (None, 0xD800..0xDC00) => {
                            high = Some(code);
                            continue;
                        }
                        (Some(h), 0xDC00..0xE000) => {
                            0x10000 + ((h - 0xD800) << 10) + (code - 0xDC00)
                        }
                        (Some(_), _) | (None, 0xDC00..0xE000) => return Err(lone()),
                        (None, 0) => return Err(JsonError::Nul),
                        (None, code) => code,
                    };
                    out.extend(char::from_u32(code));
                    continue;
                }
                c => {
                    return Err(JsonError::Syntax(format!(
                        "Escape sequence \"\\{c}\" is invalid."
                    )));
                }
            };
            if high.is_some() {
                return Err(lone());
            }
            if self.build {
                out.push(plain);
            }
        }
    }
}

/// Appends `s` as a JSON string.
pub fn quote(s: &str, out: &mut String) {
    out.push('"');
    let mut from = 0;
    for (i, b) in s.bytes().enumerate() {
        let escape = match b {
            b'"' => "\\\"",
            b'\\' => "\\\\",
            0x08 => "\\b",
            0x0c => "\\f",
            b'\n' => "\\n",
            b'\r' => "\\r",
            b'\t' => "\\t",
            0..0x20 => "",
            _ => continue,
        };
        out.push_str(&s[from..i]);
        match escape {
            // Writing to a string does not fail.
            "" => drop(write!(out, "\\u{b:04x}")),
            e => out.push_str(e),
        }
        from = i + 1;
    }
    out.push_str(&s[from..]);
    out.push('"');
}

/// How a value is written.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Layout {
    /// As jsonb is: `{"a": [1, 2]}`.
    Usual,
    /// jsonb_pretty(): indented by this many levels.
    Pretty(usize),
}

impl Json {
    pub fn write(&self, out: &mut String) {
        self.write_in(Layout::Usual, out);
    }

    /// jsonb_pretty()
    pub fn pretty(&self) -> String {
        let mut out = String::new();
        self.write_in(Layout::Pretty(0), &mut out);
        out
    }

    fn write_in(&self, layout: Layout, out: &mut String) {
        let inner = match layout {
            Layout::Usual => Layout::Usual,
            Layout::Pretty(n) => Layout::Pretty(n + 1),
        };
        // What stands before item `i`, and after the last.
        let before = |i: usize, out: &mut String| match layout {
            Layout::Usual if i > 0 => out.push_str(", "),
            Layout::Usual => {}
            Layout::Pretty(n) => {
                out.push_str(if i > 0 { ",\n" } else { "\n" });
                out.extend(std::iter::repeat_n("    ", n + 1));
            }
        };
        let after = |out: &mut String| {
            if let Layout::Pretty(n) = layout {
                out.push('\n');
                out.extend(std::iter::repeat_n("    ", n));
            }
        };
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Json::Number(n) => drop(write!(out, "{n}")),
            Json::String(s) => quote(s, out),
            Json::Array(items) => {
                out.push('[');
                for (i, v) in items.iter().enumerate() {
                    before(i, out);
                    v.write_in(inner, out);
                }
                after(out);
                out.push(']');
            }
            Json::Object(members) => {
                out.push('{');
                for (i, (k, v)) in members.iter().enumerate() {
                    before(i, out);
                    quote(k, out);
                    out.push_str(": ");
                    v.write_in(inner, out);
                }
                after(out);
                out.push('}');
            }
        }
    }

    /// The bytes it takes in memory besides itself, about.
    pub fn heap_size(&self) -> usize {
        const ALLOCATION: usize = 16;
        match self {
            Json::Null | Json::Bool(_) => 0,
            Json::Number(n) => ALLOCATION + n.encoded_len(),
            Json::String(s) => ALLOCATION + s.capacity(),
            Json::Array(items) => {
                let inside: usize = items.iter().map(Json::heap_size).sum();
                ALLOCATION + items.capacity() * size_of::<Json>() + inside
            }
            Json::Object(m) => {
                let size = |(k, v): &(String, Json)| ALLOCATION + k.capacity() + v.heap_size();
                let inside: usize = m.0.iter().map(size).sum();
                ALLOCATION + m.0.capacity() * size_of::<(String, Json)>() + inside
            }
        }
    }

    /// PostgreSQL's order of values: null, strings, numbers, booleans,
    /// arrays, objects; larger containers above smaller ones. For its old
    /// indexes' sake an empty array that is a whole value is below all.
    pub fn compare(&self, other: &Json) -> Ordering {
        let empty = |j: &Json| matches!(j, Json::Array(a) if a.is_empty());
        match (empty(self), empty(other)) {
            (true, true) => Ordering::Equal,
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            (false, false) => self.compare_part(other),
        }
    }

    fn compare_part(&self, other: &Json) -> Ordering {
        let class = |j: &Json| match j {
            Json::Null => 0,
            Json::String(_) => 1,
            Json::Number(_) => 2,
            Json::Bool(_) => 3,
            Json::Array(_) => 4,
            Json::Object(_) => 5,
        };
        match (self, other) {
            (Json::String(a), Json::String(b)) => a.as_bytes().cmp(b.as_bytes()),
            (Json::Number(a), Json::Number(b)) => a.cmp(b),
            (Json::Bool(a), Json::Bool(b)) => a.cmp(b),
            (Json::Array(a), Json::Array(b)) => a.len().cmp(&b.len()).then_with(|| {
                let mut parts = a.iter().zip(b).map(|(a, b)| a.compare_part(b));
                parts.find(|o| o.is_ne()).unwrap_or(Ordering::Equal)
            }),
            (Json::Object(a), Json::Object(b)) => a.len().cmp(&b.len()).then_with(|| {
                let part = |((k, v), (l, w)): ((&str, &Json), (&str, &Json))| {
                    (k.as_bytes().cmp(l.as_bytes())).then_with(|| v.compare_part(w))
                };
                let mut parts = a.iter().zip(b.iter()).map(part);
                parts.find(|o| o.is_ne()).unwrap_or(Ordering::Equal)
            }),
            _ => class(self).cmp(&class(other)),
        }
    }

    fn same(&self, other: &Json) -> bool {
        self.compare_part(other) == Ordering::Equal
    }

    /// `self @> other`
    pub fn contains(&self, other: &Json) -> bool {
        match (self, other) {
            // An array contains a value of its own.
            (
                Json::Array(items),
                Json::Null | Json::Bool(_) | Json::Number(_) | Json::String(_),
            ) => items.iter().any(|i| i.same(other)),
            _ => self.contains_part(other),
        }
    }

    fn contains_part(&self, other: &Json) -> bool {
        match (self, other) {
            (Json::Object(a), Json::Object(b)) => {
                (b.iter()).all(|(k, want)| a.get(k).is_some_and(|have| have.contains_part(want)))
            }
            (Json::Array(a), Json::Array(b)) => {
                (b.iter()).all(|want| a.iter().any(|have| have.contains_part(want)))
            }
            _ => self.same(other),
        }
    }

    /// Appends the stored form.
    pub(crate) fn encode(&self, out: &mut Vec<u8>) {
        match self {
            Json::Null => out.push(NULL),
            Json::Bool(false) => out.push(FALSE),
            Json::Bool(true) => out.push(TRUE),
            Json::Number(n) => {
                out.push(NUMBER);
                put_len(n.encoded_len(), out);
                n.encode(out);
            }
            Json::String(s) => {
                out.push(STRING);
                put_str(s, out);
            }
            Json::Array(items) => {
                out.push(ARRAY);
                put_len(items.len(), out);
                items.iter().for_each(|i| i.encode(out));
            }
            Json::Object(members) => {
                out.push(OBJECT);
                put_len(members.len(), out);
                for (k, v) in members.iter() {
                    put_str(k, out);
                    v.encode(out);
                }
            }
        }
    }

    pub(crate) fn encoded_len(&self) -> usize {
        let str_len = |s: &str| len_len(s.len()) + s.len();
        1 + match self {
            Json::Null | Json::Bool(_) => 0,
            Json::Number(n) => len_len(n.encoded_len()) + n.encoded_len(),
            Json::String(s) => str_len(s),
            Json::Array(a) => len_len(a.len()) + a.iter().map(Json::encoded_len).sum::<usize>(),
            Json::Object(m) => {
                let members = m.iter().map(|(k, v)| str_len(k) + v.encoded_len());
                len_len(m.len()) + members.sum::<usize>()
            }
        }
    }

    /// The value of a whole payload.
    pub(crate) fn decode(mut buf: &[u8]) -> Result<Json> {
        let v = take_value(&mut buf, 0)?;
        match buf.is_empty() {
            true => Ok(v),
            false => Err(TypeError::Corrupt("jsonb length")),
        }
    }
}

const NULL: u8 = 0;
const FALSE: u8 = 1;
const TRUE: u8 = 2;
const NUMBER: u8 = 3;
const STRING: u8 = 4;
const ARRAY: u8 = 5;
const OBJECT: u8 = 6;

fn put_len(mut n: usize, out: &mut Vec<u8>) {
    while n >= 0x80 {
        out.push(n as u8 | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
}

fn len_len(n: usize) -> usize {
    (usize::BITS - n.leading_zeros()).max(1).div_ceil(7) as usize
}

fn put_str(s: &str, out: &mut Vec<u8>) {
    put_len(s.len(), out);
    out.extend_from_slice(s.as_bytes());
}

fn take_byte(buf: &mut &[u8]) -> Result<u8> {
    let (b, rest) = buf.split_first().ok_or(TypeError::Truncated)?;
    *buf = rest;
    Ok(*b)
}

fn take_len(buf: &mut &[u8]) -> Result<usize> {
    let mut n = 0;
    for shift in [0, 7, 14, 21, 28] {
        let b = take_byte(buf)?;
        n |= usize::from(b & 0x7F) << shift;
        if b & 0x80 == 0 {
            return Ok(n);
        }
    }
    Err(TypeError::Corrupt("jsonb length"))
}

fn take_bytes<'a>(buf: &mut &'a [u8]) -> Result<&'a [u8]> {
    let n = take_len(buf)?;
    let (b, rest) = buf.split_at_checked(n).ok_or(TypeError::Truncated)?;
    *buf = rest;
    Ok(b)
}

fn take_string(buf: &mut &[u8]) -> Result<String> {
    let b = take_bytes(buf)?;
    let s = std::str::from_utf8(b).map_err(|_| TypeError::InvalidUtf8)?;
    Ok(s.to_owned())
}

fn take_value(buf: &mut &[u8], depth: usize) -> Result<Json> {
    if depth > MAX_DEPTH {
        return Err(TypeError::Corrupt("jsonb nesting"));
    }
    // Every element takes a byte: a wrong count reserves no memory.
    let count = |buf: &mut &[u8]| match take_len(buf)? {
        n if n > buf.len() => Err(TypeError::Truncated),
        n => Ok(n),
    };
    Ok(match take_byte(buf)? {
        NULL => Json::Null,
        FALSE => Json::Bool(false),
        TRUE => Json::Bool(true),
        NUMBER => Json::Number(Numeric::decode(take_bytes(buf)?)?),
        STRING => Json::String(take_string(buf)?),
        ARRAY => {
            let n = count(buf)?;
            let items = (0..n).map(|_| take_value(buf, depth + 1));
            Json::Array(items.collect::<Result<_>>()?)
        }
        OBJECT => {
            let n = count(buf)?;
            let member = |_| Ok((take_string(buf)?, take_value(buf, depth + 1)?));
            let members = (0..n).map(member).collect::<Result<Vec<_>>>()?;
            if !members.is_sorted_by(|a, b| key_order(&a.0, &b.0).is_lt()) {
                return Err(TypeError::Corrupt("jsonb keys"));
            }
            Json::Object(Members(members))
        }
        _ => return Err(TypeError::Corrupt("jsonb tag")),
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use proptest::prelude::*;

    fn text(s: &str) -> String {
        let mut out = String::new();
        parse(s)
            .unwrap_or_else(|e| panic!("{s}: {e:?}"))
            .write(&mut out);
        out
    }

    #[test]
    fn values_are_normalized() {
        for (from, to) in [
            (" null ", "null"),
            ("[ ]", "[]"),
            ("{}", "{}"),
            ("[1.50, -0, 1e3, 12E-1]", "[1.50, 0, 1000, 1.2]"),
            (
                r#"{"bb":1,"a":2,"c":3,"a":4}"#,
                r#"{"a": 4, "c": 3, "bb": 1}"#,
            ),
            (r#""\u00e9\ud83d\ude00\/\n\u0001""#, "\"é😀/\\n\\u0001\""),
        ] {
            assert_eq!(text(from), to);
        }
    }

    #[test]
    fn what_is_not_json() {
        for (bad, why) in [
            ("", "The input string ended unexpectedly."),
            ("nul", "Token \"nul\" is invalid."),
            ("{'a':1}", "Token \"'\" is invalid."),
            ("[1,]", "Expected JSON value, but found \"]\"."),
            ("[1 2]", "Expected \",\" or \"]\", but found \"2\"."),
            ("{\"a\" 1}", "Expected \":\", but found \"1\"."),
            ("{\"a\":1,}", "Expected string, but found \"}\"."),
            ("{1:2}", "Expected string or \"}\", but found \"1\"."),
            ("1 2", "Expected end of input, but found \"2\"."),
            ("01", "Token \"01\" is invalid."),
            ("1.", "Token \"1.\" is invalid."),
            ("+1", "Token \"+1\" is invalid."),
            ("\"a", "Token \"\"a\" is invalid."),
            ("\"\n\"", "Character with value 0x0a must be escaped."),
            ("\"\\x\"", "Escape sequence \"\\x\" is invalid."),
            (
                "\"\\u12\"",
                "\"\\u\" must be followed by four hexadecimal digits.",
            ),
        ] {
            let want = Err(JsonError::Syntax(why.to_owned()));
            assert_eq!(check(bad), want, "{bad}");
            assert_eq!(parse(bad).map(drop), want, "{bad}");
        }
        // What only a text cannot hold is JSON.
        for odd in ["\"\\u0000\"", "\"\\ud800\"", "\"\\udc00x\""] {
            assert_eq!(check(odd), Ok(()));
            assert!(parse(odd).is_err());
        }
    }

    #[test]
    fn deep_nesting_is_an_error() {
        // With half the stack a thread usually has.
        let thread = std::thread::Builder::new().stack_size(1 << 20);
        let r = thread.spawn(deep_nesting).unwrap().join();
        assert!(r.is_ok());
    }

    fn deep_nesting() {
        let deep = |n: usize| "[".repeat(n) + &"]".repeat(n);
        let v = parse(&deep(MAX_DEPTH)).unwrap();
        let mut b = Vec::new();
        v.encode(&mut b);
        assert_eq!(Json::decode(&b).unwrap(), v);
        assert_eq!(v.compare(&v.clone()), Ordering::Equal);
        assert_eq!(parse(&deep(MAX_DEPTH + 1)), Err(JsonError::Depth));
        assert_eq!(check(&"[".repeat(1_000_000)), Err(JsonError::Depth));
    }

    #[test]
    fn parts_keep_their_text() {
        let s = r#" {"a" : [1,  2] , "\u0062":{ "c":1 }, "a":" x"} "#;
        let Parts::Object(m) = parts(s).unwrap() else {
            panic!("an object")
        };
        let want = [("a", "[1,  2]"), ("b", "{ \"c\":1 }"), ("a", "\" x\"")];
        assert_eq!(m, want.map(|(k, v)| (k.to_owned(), v)));
        assert_eq!(parts("[1 , null]"), Ok(Parts::Array(vec!["1", "null"])));
        assert_eq!(parts(" 1"), Ok(Parts::Scalar));
    }

    #[test]
    fn damaged_values_are_errors() {
        let v = parse(r#"{"a":[1,true,null,"xyz"],"b":{"c":2.5}}"#).unwrap();
        let mut b = Vec::new();
        v.encode(&mut b);
        assert_eq!(b.len(), v.encoded_len());
        for n in 0..b.len() {
            assert!(Json::decode(&b[..n]).is_err(), "{n}");
        }
        for bad in [&[9][..], &[ARRAY, 0xFF, 0xFF, 0xFF, 0x7F, 0], &[NULL, NULL]] {
            assert!(Json::decode(bad).is_err());
        }
        // Keys out of order would not be found.
        assert!(Json::decode(&[OBJECT, 2, 1, b'b', NULL, 1, b'a', NULL]).is_err());
    }

    /// Small values that are often alike.
    pub(crate) fn any_json() -> impl Strategy<Value = Json> {
        let leaf = prop_oneof![
            Just(Json::Null),
            any::<bool>().prop_map(Json::Bool),
            "-?[1-3]{1,2}(\\.[05]{1,2})?".prop_map(|s| Json::Number(Numeric::parse(&s).unwrap())),
            "[ab\"\\\\\n\u{1}é]{0,3}".prop_map(Json::String),
        ];
        leaf.prop_recursive(3, 12, 4, |inner| {
            prop_oneof![
                proptest::collection::vec(inner.clone(), 0..4).prop_map(Json::Array),
                proptest::collection::vec(("[ab]{0,2}", inner), 0..4)
                    .prop_map(|m| Json::Object(Members::new(m))),
            ]
        })
    }

    proptest! {
        #[test]
        fn roundtrip(v in any_json()) {
            let mut s = String::new();
            v.write(&mut s);
            prop_assert_eq!(&parse(&s).unwrap(), &v);
            prop_assert_eq!(&parse(&v.pretty()).unwrap(), &v);
            check(&s).unwrap();
            let mut b = Vec::new();
            v.encode(&mut b);
            prop_assert_eq!(b.len(), v.encoded_len());
            prop_assert_eq!(&Json::decode(&b).unwrap(), &v);
            prop_assert!(v.contains(&v));
        }

        #[test]
        fn the_order_is_total(a in any_json(), b in any_json(), c in any_json()) {
            prop_assert_eq!(a.compare(&b), b.compare(&a).reverse());
            let mut v = [a, b, c];
            v.sort_by(Json::compare);
            prop_assert!(v[0].compare(&v[2]).is_le());
        }
    }
}
