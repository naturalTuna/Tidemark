//! A jsonb value as it is stored (see [`super::json`] for the format), and
//! what is asked of it without building the tree of what it holds.
//!
//! A scan makes one of these for each row. A [`Json`] tree would take an
//! allocation for every string, number and container in it, only to look at
//! one of them; this takes one for all, which the next row reuses.

use std::cmp::Ordering;
use std::fmt::Write;

use super::json::{
    ARRAY, FALSE, Json, MAX_DEPTH, NULL, NUMBER, OBJECT, STRING, TRUE, key_order, quote, take_byte,
    take_bytes, take_len,
};
use super::numeric::Numeric;
use super::{Result, TypeError};

/// The stored form of a jsonb value, checked when it was made.
#[derive(Debug, Clone)]
pub struct Jsonb(Vec<u8>);

/// By what it says: `1.0` is stored in another way than `1`.
impl PartialEq for Jsonb {
    fn eq(&self, other: &Self) -> bool {
        self.part().same(other.part())
    }
}

impl From<&Json> for Jsonb {
    fn from(j: &Json) -> Self {
        let mut b = Vec::with_capacity(j.encoded_len());
        j.encode(&mut b);
        Self(b)
    }
}

impl From<Json> for Jsonb {
    fn from(j: Json) -> Self {
        Self::from(&j)
    }
}

impl From<Part<'_>> for Jsonb {
    fn from(p: Part<'_>) -> Self {
        Self(p.whole.to_vec())
    }
}

impl Jsonb {
    /// Of a whole payload, which may be damaged.
    pub fn from_payload(b: &[u8]) -> Result<Self> {
        check(b)?;
        Ok(Self(b.to_vec()))
    }

    /// As [`Jsonb::from_payload`], in the memory of this one.
    pub fn read_into(&mut self, b: &[u8]) -> Result<()> {
        check(b)?;
        self.0.clear();
        self.0.extend_from_slice(b);
        Ok(())
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// The bytes it takes in memory besides itself.
    pub fn heap_size(&self) -> usize {
        self.0.capacity()
    }

    pub fn part(&self) -> Part<'_> {
        Part {
            whole: &self.0,
            kind: Kind::at(&mut self.0.as_slice()),
        }
    }

    /// The tree of what it holds, to change it.
    pub fn tree(&self) -> Result<Json> {
        Json::decode(&self.0)
    }
}

/// Checks that `b` is one whole value, so that the readers below need not.
fn check(mut b: &[u8]) -> Result<()> {
    check_value(&mut b, 0)?;
    match b.is_empty() {
        true => Ok(()),
        false => Err(TypeError::Corrupt("jsonb length")),
    }
}

fn check_text<'a>(b: &mut &'a [u8]) -> Result<&'a [u8]> {
    let s = take_bytes(b)?;
    if !s.is_ascii() && std::str::from_utf8(s).is_err() {
        return Err(TypeError::InvalidUtf8);
    }
    Ok(s)
}

fn check_value(b: &mut &[u8], depth: usize) -> Result<()> {
    if depth > MAX_DEPTH {
        return Err(TypeError::Corrupt("jsonb nesting"));
    }
    match take_byte(b)? {
        NULL | FALSE | TRUE => {}
        NUMBER => Numeric::check(take_bytes(b)?)?,
        STRING => drop(check_text(b)?),
        ARRAY => {
            for _ in 0..take_len(b)? {
                check_value(b, depth + 1)?;
            }
        }
        OBJECT => {
            let mut last: Option<&[u8]> = None;
            for _ in 0..take_len(b)? {
                let key = check_text(b)?;
                if last.is_some_and(|l| key_order(l, key).is_ge()) {
                    return Err(TypeError::Corrupt("jsonb keys"));
                }
                last = Some(key);
                check_value(b, depth + 1)?;
            }
        }
        _ => return Err(TypeError::Corrupt("jsonb tag")),
    }
    Ok(())
}

/// Moves `b` behind the value it starts with.
fn skip(b: &mut &[u8]) {
    // Containers are counted down here, not gone into.
    let mut left = 1usize;
    while left > 0 {
        left -= 1;
        match byte(b) {
            NUMBER | STRING => drop(bytes(b)),
            ARRAY => left += len(b),
            OBJECT => {
                for _ in 0..len(b) {
                    bytes(b);
                    skip(b);
                }
            }
            _ => {}
        }
    }
}

// What follows reads values that were checked: there is nothing it could
// find missing.

fn byte(b: &mut &[u8]) -> u8 {
    take_byte(b).unwrap_or(NULL)
}

fn len(b: &mut &[u8]) -> usize {
    take_len(b).unwrap_or(0)
}

fn bytes<'a>(b: &mut &'a [u8]) -> &'a [u8] {
    take_bytes(b).unwrap_or_default()
}

fn text(b: &[u8]) -> &str {
    std::str::from_utf8(b).unwrap_or_default()
}

/// A value inside a [`Jsonb`].
#[derive(Debug, Clone, Copy)]
pub struct Part<'a> {
    /// Its bytes.
    whole: &'a [u8],
    pub kind: Kind<'a>,
}

#[derive(Debug, Clone, Copy)]
pub enum Kind<'a> {
    Null,
    Bool(bool),
    Number(Number<'a>),
    String(&'a str),
    Array(Items<'a>),
    Object(Members<'a>),
}

impl<'a> Kind<'a> {
    /// Of the value `b` starts with; moves `b` behind it, but only to the
    /// first item of a container.
    fn at(b: &mut &'a [u8]) -> Self {
        match byte(b) {
            FALSE => Kind::Bool(false),
            TRUE => Kind::Bool(true),
            NUMBER => Kind::Number(Number(bytes(b))),
            STRING => Kind::String(text(bytes(b))),
            ARRAY => Kind::Array(Items {
                left: len(b),
                rest: b,
            }),
            OBJECT => Kind::Object(Members {
                left: len(b),
                rest: b,
            }),
            _ => Kind::Null,
        }
    }
}

/// A number as it is stored.
#[derive(Debug, Clone, Copy)]
pub struct Number<'a>(&'a [u8]);

impl Number<'_> {
    pub fn get(self) -> Numeric {
        Numeric::decode(self.0).unwrap_or(Numeric::NaN)
    }

    fn cmp(self, other: Self) -> Ordering {
        match self.0 == other.0 {
            true => Ordering::Equal,
            false => self.get().cmp(&other.get()),
        }
    }
}

/// The elements of an array.
#[derive(Debug, Clone, Copy)]
pub struct Items<'a> {
    left: usize,
    rest: &'a [u8],
}

impl<'a> Iterator for Items<'a> {
    type Item = Part<'a>;

    fn next(&mut self) -> Option<Part<'a>> {
        self.left = self.left.checked_sub(1)?;
        Some(Part::at(&mut self.rest))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.left, Some(self.left))
    }
}

impl ExactSizeIterator for Items<'_> {}

/// The members of an object, in the order of [`key_order`].
#[derive(Debug, Clone, Copy)]
pub struct Members<'a> {
    left: usize,
    rest: &'a [u8],
}

impl<'a> Members<'a> {
    /// The value of `key`, moving on to what is behind it: keys that are
    /// asked for in their order take one pass.
    fn advance_to(&mut self, key: &[u8]) -> Option<Part<'a>> {
        while self.left > 0 {
            let mut rest = self.rest;
            let order = key_order(bytes(&mut rest), key);
            if order.is_gt() {
                return None;
            }
            self.left -= 1;
            if order.is_eq() {
                let v = Part::at(&mut rest);
                self.rest = rest;
                return Some(v);
            }
            skip(&mut rest);
            self.rest = rest;
        }
        None
    }

    pub fn get(mut self, key: &str) -> Option<Part<'a>> {
        self.advance_to(key.as_bytes())
    }
}

impl<'a> Iterator for Members<'a> {
    type Item = (&'a str, Part<'a>);

    fn next(&mut self) -> Option<Self::Item> {
        self.left = self.left.checked_sub(1)?;
        let key = bytes(&mut self.rest);
        Some((text(key), Part::at(&mut self.rest)))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.left, Some(self.left))
    }
}

impl ExactSizeIterator for Members<'_> {}

/// How a value is written.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Layout {
    /// As jsonb is: `{"a": [1, 2]}`.
    Usual,
    /// jsonb_pretty(): indented by this many levels.
    Pretty(usize),
}

impl<'a> Part<'a> {
    /// The value `b` starts with; moves `b` behind it.
    fn at(b: &mut &'a [u8]) -> Self {
        let start = *b;
        let kind = Kind::at(b);
        if matches!(kind, Kind::Array(_) | Kind::Object(_)) {
            *b = start;
            skip(b);
        }
        Self {
            whole: &start[..start.len() - b.len()],
            kind,
        }
    }

    pub fn is_scalar(self) -> bool {
        !matches!(self.kind, Kind::Array(_) | Kind::Object(_))
    }

    pub fn write(self, out: &mut String) {
        self.write_in(Layout::Usual, out);
    }

    /// jsonb_pretty()
    pub fn pretty(self) -> String {
        let mut out = String::new();
        self.write_in(Layout::Pretty(0), &mut out);
        out
    }

    fn write_in(self, layout: Layout, out: &mut String) {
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
        match self.kind {
            Kind::Null => out.push_str("null"),
            Kind::Bool(b) => out.push_str(if b { "true" } else { "false" }),
            // Writing to a string does not fail.
            Kind::Number(n) => drop(write!(out, "{}", n.get())),
            Kind::String(s) => quote(s, out),
            Kind::Array(items) => {
                out.push('[');
                for (i, v) in items.enumerate() {
                    before(i, out);
                    v.write_in(inner, out);
                }
                after(out);
                out.push(']');
            }
            Kind::Object(members) => {
                out.push('{');
                for (i, (k, v)) in members.enumerate() {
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

    /// PostgreSQL's order of values: null, strings, numbers, booleans,
    /// arrays, objects; larger containers above smaller ones. For its old
    /// indexes' sake an empty array that is a whole value is below all.
    pub fn compare(self, other: Part<'_>) -> Ordering {
        let empty = |p: Part<'_>| matches!(p.kind, Kind::Array(a) if a.len() == 0);
        match (empty(self), empty(other)) {
            (true, true) => Ordering::Equal,
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            (false, false) => self.compare_part(other),
        }
    }

    fn compare_part(self, other: Part<'_>) -> Ordering {
        let class = |k: Kind<'_>| match k {
            Kind::Null => 0,
            Kind::String(_) => 1,
            Kind::Number(_) => 2,
            Kind::Bool(_) => 3,
            Kind::Array(_) => 4,
            Kind::Object(_) => 5,
        };
        match (self.kind, other.kind) {
            (Kind::String(a), Kind::String(b)) => a.as_bytes().cmp(b.as_bytes()),
            (Kind::Number(a), Kind::Number(b)) => a.cmp(b),
            (Kind::Bool(a), Kind::Bool(b)) => a.cmp(&b),
            (Kind::Array(a), Kind::Array(b)) => a.len().cmp(&b.len()).then_with(|| {
                let mut parts = a.zip(b).map(|(a, b)| a.compare_part(b));
                parts.find(|o| o.is_ne()).unwrap_or(Ordering::Equal)
            }),
            (Kind::Object(a), Kind::Object(b)) => a.len().cmp(&b.len()).then_with(|| {
                let mut parts = a.zip(b).map(|((k, v), (l, w))| {
                    (k.as_bytes().cmp(l.as_bytes())).then_with(|| v.compare_part(w))
                });
                parts.find(|o| o.is_ne()).unwrap_or(Ordering::Equal)
            }),
            (a, b) => class(a).cmp(&class(b)),
        }
    }

    fn same(self, other: Part<'_>) -> bool {
        self.whole == other.whole || self.compare_part(other) == Ordering::Equal
    }

    /// `self @> other`
    pub fn contains(self, other: Part<'_>) -> bool {
        match self.kind {
            // An array contains a value of its own.
            Kind::Array(mut items) if other.is_scalar() => items.any(|i| i.same(other)),
            _ => self.contains_part(other),
        }
    }

    fn contains_part(self, other: Part<'_>) -> bool {
        match (self.kind, other.kind) {
            (Kind::Object(mut a), Kind::Object(mut b)) => b.all(|(k, want)| {
                a.advance_to(k.as_bytes())
                    .is_some_and(|have| have.contains_part(want))
            }),
            (Kind::Array(a), Kind::Array(mut b)) => {
                b.all(|want| a.into_iter().any(|have| have.contains_part(want)))
            }
            _ => self.same(other),
        }
    }

    /// `self ? key`
    pub fn has_key(self, key: &str) -> bool {
        let is_key = |k: Kind<'_>| matches!(k, Kind::String(s) if s == key);
        match self.kind {
            Kind::Object(m) => m.get(key).is_some(),
            Kind::Array(mut a) => a.any(|i| is_key(i.kind)),
            k => is_key(k),
        }
    }
}
