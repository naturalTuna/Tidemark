//! The text form of one-dimensional arrays (`{1,"a b",NULL}`), and their
//! functions and operators.

use std::cmp::Ordering;

use super::datum::format_value;
use super::error::{Result, SqlError, code};
use super::expr::{Func, compare, compare_nulls_last};
use crate::types::{Array, Value};

/// The most elements of an array (PostgreSQL's MaxArraySize).
const MAX_ITEMS: usize = 134_217_727;

/// The elements of `s`, `None` for NULL, and the subscript of the first.
pub fn parse(s: &str) -> Result<(Vec<Option<String>>, i32)> {
    let malformed = || {
        SqlError::new(
            code::INVALID_TEXT_REPRESENTATION,
            format!("malformed array literal: \"{s}\""),
        )
    };
    let mut rest = s.trim();
    let mut bounds = None;
    // `[0:1]={a,b}`, or `[2]={a,b}`
    if let Some(r) = rest.strip_prefix('[') {
        let (b, r) = r.split_once(']').ok_or_else(malformed)?;
        let (lower, upper) = b.split_once(':').unwrap_or(("1", b));
        let int = |s: &str| s.trim().parse::<i32>().map_err(|_| malformed());
        bounds = Some((int(lower)?, int(upper)?));
        if r.trim_start().starts_with('[') {
            return Err(several_dimensions());
        }
        rest = r.trim_start().strip_prefix('=').ok_or_else(malformed)?;
        rest = rest.trim_start();
    }
    let body = rest
        .strip_prefix('{')
        .and_then(|s| s.strip_suffix('}'))
        .ok_or_else(malformed)?;
    let items = parse_items(body, &malformed)?;
    let Some((lower, upper)) = bounds else {
        return Ok((items, 1));
    };
    let len = i64::from(upper) - i64::from(lower) + 1;
    if i64::try_from(items.len()) != Ok(len) || items.is_empty() {
        return Err(malformed());
    }
    Ok((items, lower))
}

fn several_dimensions() -> SqlError {
    SqlError::unsupported("an array of more than one dimension")
}

fn parse_items(body: &str, malformed: &dyn Fn() -> SqlError) -> Result<Vec<Option<String>>> {
    let mut out = Vec::new();
    if body.trim().is_empty() {
        return Ok(out);
    }
    let mut chars = body.chars().peekable();
    loop {
        while chars.next_if(char::is_ascii_whitespace).is_some() {}
        let mut item = String::new();
        if chars.next_if_eq(&'"').is_some() {
            loop {
                match chars.next().ok_or_else(malformed)? {
                    '"' => break,
                    '\\' => item.push(chars.next().ok_or_else(malformed)?),
                    c => item.push(c),
                }
            }
            while chars.next_if(char::is_ascii_whitespace).is_some() {}
            out.push(Some(item));
        } else {
            let mut escaped = false;
            while let Some(c) = chars.next_if(|c| *c != ',') {
                match c {
                    '\\' => {
                        escaped = true;
                        item.push(chars.next().ok_or_else(malformed)?);
                    }
                    '{' if item.trim().is_empty() => return Err(several_dimensions()),
                    '{' | '}' | '"' => return Err(malformed()),
                    c => item.push(c),
                }
            }
            let item = item.trim_end();
            if item.is_empty() {
                return Err(malformed());
            }
            let null = !escaped && item.eq_ignore_ascii_case("null");
            out.push((!null).then(|| item.to_owned()));
        }
        match chars.next() {
            None => return Ok(out),
            Some(',') => {}
            Some(_) => return Err(malformed()),
        }
    }
}

/// The text of an array with these elements, the first at `lower`.
pub fn format<S: AsRef<str>>(items: impl IntoIterator<Item = Option<S>>, lower: i32) -> String {
    let mut out = String::from("{");
    let mut n = 0i64;
    for item in items {
        if n > 0 {
            out.push(',');
        }
        n += 1;
        let Some(s) = item else {
            out.push_str("NULL");
            continue;
        };
        let s = s.as_ref();
        let plain = !s.is_empty()
            && !s.eq_ignore_ascii_case("null")
            && !s.contains(|c: char| {
                matches!(c, '{' | '}' | ',' | '"' | '\\' | '\x0b') || c.is_ascii_whitespace()
            });
        if plain {
            out.push_str(s);
        } else {
            out.push('"');
            for c in s.chars() {
                if matches!(c, '"' | '\\') {
                    out.push('\\');
                }
                out.push(c);
            }
            out.push('"');
        }
    }
    out.push('}');
    if lower != 1 && n > 0 {
        out.insert_str(0, &format!("[{lower}:{}]=", i64::from(lower) + n - 1));
    }
    out
}

/// The text of `a`.
pub fn format_array(a: &Array) -> String {
    if a.vector {
        let items: Vec<String> = a.items.iter().filter_map(format_value).collect();
        return items.join(" ");
    }
    format(a.items.iter().map(format_value), a.lower)
}

/// Orders arrays as PostgreSQL does: by their elements, NULL above all
/// others, then by length, then by the first subscript. `None` for elements
/// of different types.
pub fn compare_arrays(a: &Array, b: &Array) -> Option<Ordering> {
    for (x, y) in a.items.iter().zip(&b.items) {
        let o = match (x.is_null(), y.is_null()) {
            (false, false) => compare(x, y)?,
            _ => compare_nulls_last(x, y),
        };
        if o != Ordering::Equal {
            return Some(o);
        }
    }
    Some(match a.items.len().cmp(&b.items.len()) {
        Ordering::Equal if !a.items.is_empty() => a.lower.cmp(&b.lower),
        o => o,
    })
}

/// An array as a value.
pub fn value(items: Vec<Value>) -> Value {
    Value::Array(Box::new(Array::new(items)))
}

/// `a` with other elements; an empty array has no subscripts.
fn with_items(a: &Array, items: Vec<Value>) -> Value {
    let mut out = Array::new(items);
    if !out.items.is_empty() && !a.items.is_empty() {
        out.lower = a.lower;
    }
    Value::Array(Box::new(out))
}

/// IS NOT DISTINCT FROM
fn same(a: &Value, b: &Value) -> bool {
    match (a.is_null(), b.is_null()) {
        (false, false) => equal(a, b),
        (a, b) => a && b,
    }
}

/// Whether neither is NULL and they are equal.
fn equal(a: &Value, b: &Value) -> bool {
    compare(a, b) == Some(Ordering::Equal)
}

fn int(n: usize) -> Value {
    Value::Int4(i32::try_from(n).unwrap_or(i32::MAX))
}

/// `a[lower:upper]`, whose subscripts start at 1.
fn slice(a: &Array, lower: i32, upper: i32) -> Value {
    let at = |i: i64| usize::try_from(i - i64::from(a.lower)).unwrap_or(0);
    let end = at(i64::from(upper) + 1).min(a.items.len());
    let items = a.items.get(at(i64::from(lower))..end).unwrap_or_default();
    value(items.to_vec())
}

fn too_many() -> SqlError {
    SqlError::new(
        code::PROGRAM_LIMIT_EXCEEDED,
        format!("array size exceeds the maximum allowed ({MAX_ITEMS})"),
    )
}

/// Evaluates `f` if it is a function of arrays.
pub fn call(f: Func, args: &[Value]) -> Result<Option<Value>> {
    use Value::{Array as Arr, Bool, Int4, Null, Text};
    let empty = Array::new(Vec::new());
    let or_empty = |v: &Value| match v {
        Arr(a) => (**a).clone(),
        _ => empty.clone(),
    };
    Ok(Some(match (f, args) {
        (Func::ArrayOf, items) => value(items.to_vec()),
        (Func::ArrayItem, [Arr(a), Int4(i)]) => a.get(*i).cloned().unwrap_or(Null),
        (Func::ArraySlice, [Arr(a), lower, upper]) => {
            // A bound left out is given as false.
            let bound = |v: &Value, open| match v {
                Int4(i) => Some(*i),
                Bool(_) => Some(open),
                _ => None,
            };
            match (bound(lower, a.lower), bound(upper, a.upper())) {
                (Some(l), Some(u)) => slice(a, l, u),
                _ => Null,
            }
        }
        (Func::ArrayCat, [Null, a] | [a, Null]) => a.clone(),
        (Func::ArrayCat, [Arr(a), Arr(b)]) => {
            let first = if a.items.is_empty() { b } else { a };
            with_items(first, a.items.iter().chain(&b.items).cloned().collect())
        }
        (Func::ArrayAppend, [a, x]) => {
            let mut a = or_empty(a);
            let mut items = std::mem::take(&mut a.items);
            if items.is_empty() {
                a.lower = 1;
            }
            items.push(x.clone());
            Arr(Box::new(Array {
                items,
                vector: false,
                ..a
            }))
        }
        (Func::ArrayPrepend, [x, a]) => {
            let mut a = or_empty(a);
            if a.items.is_empty() {
                a.lower = 1;
            }
            a.vector = false;
            a.items.insert(0, x.clone());
            Arr(Box::new(a))
        }
        (Func::ArrayRemove, [Arr(a), x]) => {
            let kept = a.items.iter().filter(|i| !same(i, x));
            with_items(a, kept.cloned().collect())
        }
        (Func::ArrayReplace, [Arr(a), from, to]) => {
            let items = a.items.iter().map(|i| if same(i, from) { to } else { i });
            with_items(a, items.cloned().collect())
        }
        (Func::ArrayPosition, [Arr(_), _, Null]) => {
            return Err(SqlError::new(
                code::NULL_VALUE_NOT_ALLOWED,
                "initial position must not be null",
            ));
        }
        (Func::ArrayPosition, [Arr(a), x, rest @ ..]) => {
            let from = match rest {
                [Int4(i)] => *i,
                _ => a.lower,
            };
            let mut at = (a.lower..).zip(&a.items);
            at.find(|(i, v)| *i >= from && same(v, x))
                .map_or(Null, |(i, _)| Int4(i))
        }
        (Func::ArrayPositions, [Arr(a), x]) => {
            let at = (a.lower..).zip(&a.items).filter(|(_, v)| same(v, x));
            value(at.map(|(i, _)| Int4(i)).collect())
        }
        (
            Func::ArrayRemove | Func::ArrayReplace | Func::ArrayPosition | Func::ArrayPositions,
            [Null, ..],
        ) => Null,
        (Func::ArrayToString, [Null, ..] | [_, Null, ..]) => Null,
        (Func::ArrayToString, [Arr(a), Text(sep), rest @ ..]) => {
            let null = match rest {
                [Text(s)] => Some(s.clone()),
                _ => None,
            };
            let items = a.items.iter().filter_map(|i| match i {
                Null => null.clone(),
                i => format_value(i),
            });
            Text(items.collect::<Vec<_>>().join(sep))
        }
        (Func::StringToArray, [Null, ..]) => Null,
        (Func::StringToArray, [Text(s), sep, rest @ ..]) => {
            let items: Vec<&str> = match sep {
                _ if s.is_empty() => Vec::new(),
                Text(sep) if sep.is_empty() => vec![s],
                Text(sep) => s.split(sep.as_str()).collect(),
                _ => s.split("").filter(|c| !c.is_empty()).collect(),
            };
            let null = match rest {
                [Text(s)] => Some(s.as_str()),
                _ => None,
            };
            let item = |i: &str| match Some(i) == null {
                true => Null,
                false => Text(i.to_owned()),
            };
            value(items.into_iter().map(item).collect())
        }
        (Func::Cardinality, [Arr(a)]) => int(a.items.len()),
        (Func::ArrayNdims | Func::ArrayDims, [Arr(a)]) if a.items.is_empty() => Null,
        (Func::ArrayNdims, [Arr(_)]) => Int4(1),
        (Func::ArrayDims, [Arr(a)]) => Text(format!("[{}:{}]", a.lower, a.upper())),
        (Func::ArrayLength | Func::ArrayLower | Func::ArrayUpper, [Arr(a), Int4(d)]) => match f {
            _ if a.items.is_empty() || *d != 1 => Null,
            Func::ArrayLength => int(a.items.len()),
            Func::ArrayLower => Int4(a.lower),
            _ => Int4(a.upper()),
        },
        (Func::TrimArray, [Arr(a), Int4(n)]) => {
            let kept = usize::try_from(*n)
                .ok()
                .and_then(|n| a.items.len().checked_sub(n));
            let Some(kept) = kept else {
                return Err(SqlError::new(
                    code::ARRAY_ELEMENT_ERROR,
                    format!(
                        "number of elements to trim must be between 0 and {}",
                        a.items.len()
                    ),
                ));
            };
            value(a.items[..kept].to_vec())
        }
        (Func::ArrayReverse, [Arr(a)]) => with_items(a, a.items.iter().rev().cloned().collect()),
        (Func::ArraySort, [Arr(a), rest @ ..]) => {
            let desc = matches!(rest.first(), Some(Bool(true)));
            let nulls_first = rest.get(1).map_or(desc, |v| *v == Bool(true));
            let mut items = a.items.clone();
            items.sort_by(|x, y| match (x.is_null(), y.is_null()) {
                (false, false) => {
                    let o = compare(x, y).unwrap_or(Ordering::Equal);
                    if desc { o.reverse() } else { o }
                }
                (x, y) if nulls_first => y.cmp(&x),
                (x, y) => x.cmp(&y),
            });
            with_items(a, items)
        }
        (Func::ArrayFill, [_, Null, ..] | [_, _, Null]) => {
            return Err(SqlError::new(
                code::NULL_VALUE_NOT_ALLOWED,
                "dimension array or low bound array cannot be null",
            ));
        }
        (Func::ArrayFill, [x, Arr(dimensions), rest @ ..]) => {
            let n = match dimensions.items.as_slice() {
                [] => return Ok(Some(value(Vec::new()))),
                [Int4(n)] => usize::try_from(*n).map_err(|_| too_many())?,
                [Null] => {
                    return Err(SqlError::new(
                        code::NULL_VALUE_NOT_ALLOWED,
                        "dimension values cannot be null",
                    ));
                }
                _ => return Err(several_dimensions()),
            };
            // What the elements themselves take is bounded as a text is.
            let bytes = format_value(x).map_or(1, |s| s.len().max(1));
            if n.saturating_mul(bytes) > MAX_ITEMS {
                return Err(too_many());
            }
            let mut out = Array::new(vec![x.clone(); n]);
            if let [Arr(lower)] = rest {
                match lower.items.as_slice() {
                    [Int4(l)] if n > 0 => out.lower = *l,
                    [_] => {}
                    _ => {
                        return Err(SqlError::new(
                            code::ARRAY_SUBSCRIPT_ERROR,
                            "wrong number of array subscripts",
                        ));
                    }
                }
            }
            Arr(Box::new(out))
        }
        (Func::ArrayContains, [Arr(a), Arr(b)]) => {
            Bool(b.items.iter().all(|x| a.items.iter().any(|y| equal(x, y))))
        }
        (Func::ArrayOverlap, [Arr(a), Arr(b)]) => {
            Bool(b.items.iter().any(|x| a.items.iter().any(|y| equal(x, y))))
        }
        _ => return Ok(None),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn literals() {
        let some = |s: &str| Some(s.to_owned());
        assert_eq!(parse("{}").unwrap(), (vec![], 1));
        assert_eq!(
            parse(r#" { 1 , "a, b" ,NULL,"NULL",x\,y z} "#).unwrap().0,
            vec![some("1"), some("a, b"), None, some("NULL"), some("x,y z")]
        );
        assert_eq!(
            parse("[-1:0]={a,b}").unwrap(),
            (vec![some("a"), some("b")], -1)
        );
        for bad in [
            "",
            "1",
            "{1",
            "{1,}",
            "{,1}",
            "{\"a}",
            "{a\"b\"}",
            "{\"a\"b}",
            "[0:1]={1}",
            "[0:1]{1,2}",
            "[a:1]={1}",
            "[1:0]={}",
        ] {
            let e = parse(bad).unwrap_err();
            assert_eq!(e.code, code::INVALID_TEXT_REPRESENTATION, "{bad}");
        }
        for deep in ["{{1},{2}}", "[1:1][1:1]={{1}}"] {
            assert_eq!(parse(deep).unwrap_err().code, code::FEATURE_NOT_SUPPORTED);
        }
    }

    proptest! {
        #[test]
        fn what_is_written_reads_back(
            items in proptest::collection::vec(proptest::option::of("[a-cN{},\"\\\\ \n한]{0,4}|null"), 0..5),
            lower in -2i32..3,
        ) {
            let lower = if items.is_empty() { 1 } else { lower };
            prop_assert_eq!(parse(&format(items.clone(), lower)).unwrap(), (items, lower));
        }
    }
}
