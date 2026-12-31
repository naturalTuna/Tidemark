//! Functions and operators of json and jsonb.
//!
//! json is worked on as text, so that what comes out of a value is written
//! as it was in it. What builds JSON builds text; the jsonb form of such a
//! function parses it.

use super::datum::format_value;
use super::error::{Result, SqlError, code};
use super::expr::{CastMode, Func, cast};
use crate::types::json::{MAX_DEPTH, Members, Parts, parts, quote};
use crate::types::{Array, DataType, Json, Value};

fn error(code: &'static str, message: impl Into<String>) -> SqlError {
    SqlError::new(code, message)
}

fn invalid(message: impl Into<String>) -> SqlError {
    error(code::INVALID_PARAMETER_VALUE, message)
}

/// A value of either type.
#[derive(Clone, Copy)]
pub enum Doc<'a> {
    Text(&'a str),
    Tree(&'a Json),
}

impl<'a> Doc<'a> {
    pub fn of(v: &'a Value) -> Option<Self> {
        match v {
            Value::Json(s) => Some(Doc::Text(s.trim_ascii())),
            Value::Jsonb(j) => Some(Doc::Tree(j)),
            _ => None,
        }
    }

    /// As a value of its type.
    fn value(self) -> Value {
        match self {
            Doc::Text(s) => Value::Json(s.to_owned()),
            Doc::Tree(j) => Value::Jsonb(Box::new(j.clone())),
        }
    }

    /// What `->>` gives: a string without its quotes, NULL for null.
    fn text(self) -> Result<Value> {
        let written = |j: &Json| {
            let mut out = String::new();
            j.write(&mut out);
            Value::Text(out)
        };
        Ok(match self {
            Doc::Text("null") => Value::Null,
            Doc::Text(s) if s.starts_with('"') => match crate::types::json::parse(s)? {
                Json::String(s) => Value::Text(s),
                _ => return Err(SqlError::internal("json string")),
            },
            Doc::Text(s) => Value::Text(s.to_owned()),
            Doc::Tree(Json::Null) => Value::Null,
            Doc::Tree(Json::String(s)) => Value::Text(s.clone()),
            Doc::Tree(j) => written(j),
        })
    }

    fn type_name(self) -> &'static str {
        match self {
            Doc::Text(s) => match s.as_bytes().first() {
                Some(b'{') => "object",
                Some(b'[') => "array",
                Some(b'"') => "string",
                Some(b't' | b'f') => "boolean",
                Some(b'n') => "null",
                _ => "number",
            },
            Doc::Tree(j) => type_name(j),
        }
    }

    /// The elements of an array.
    pub fn items(self) -> Result<Option<Vec<Doc<'a>>>> {
        Ok(match self {
            Doc::Tree(Json::Array(a)) => Some(a.iter().map(Doc::Tree).collect()),
            Doc::Tree(_) => None,
            Doc::Text(s) => match parts(s)? {
                Parts::Array(a) => Some(a.into_iter().map(Doc::Text).collect()),
                _ => None,
            },
        })
    }

    /// The members of an object.
    pub fn members(self) -> Result<Option<Vec<(String, Doc<'a>)>>> {
        let tree = |(k, v): (&str, &'a Json)| (k.to_owned(), Doc::Tree(v));
        Ok(match self {
            Doc::Tree(Json::Object(m)) => Some(m.iter().map(tree).collect()),
            Doc::Tree(_) => None,
            Doc::Text(s) => match parts(s)? {
                Parts::Object(m) => Some(m.into_iter().map(|(k, v)| (k, Doc::Text(v))).collect()),
                _ => None,
            },
        })
    }

    fn member(self, key: &str) -> Result<Option<Doc<'a>>> {
        if let Doc::Tree(j) = self {
            return Ok(match j {
                Json::Object(m) => m.get(key).map(Doc::Tree),
                _ => None,
            });
        }
        let members = self.members()?.unwrap_or_default();
        Ok((members.into_iter().rev()).find_map(|(k, v)| (k == key).then_some(v)))
    }

    /// Element `i` of an array, from its end if negative.
    fn item(self, i: i32) -> Result<Option<Doc<'a>>> {
        if let Doc::Tree(j) = self {
            return Ok(match j {
                Json::Array(a) => index(i, a.len()).map(|i| Doc::Tree(&a[i])),
                Json::Object(_) => None,
                // jsonb has a scalar as an array of one.
                j => index(i, 1).map(|_| Doc::Tree(j)),
            });
        }
        let items = self.items()?.unwrap_or_default();
        Ok(index(i, items.len()).map(|i| items[i]))
    }

    /// The value at `path`, whose steps are keys and numbers of elements.
    fn at(self, path: &Array) -> Result<Option<Doc<'a>>> {
        let mut doc = self;
        for step in &path.items {
            let Value::Text(step) = step else {
                return Ok(None);
            };
            let next = match doc.type_name() {
                "object" => doc.member(step)?,
                "array" => match step.trim_start().parse() {
                    Ok(i) => doc.item(i)?,
                    Err(_) => None,
                },
                _ => None,
            };
            match next {
                Some(d) => doc = d,
                None => return Ok(None),
            }
        }
        Ok(Some(doc))
    }
}

fn type_name(j: &Json) -> &'static str {
    match j {
        Json::Null => "null",
        Json::Bool(_) => "boolean",
        Json::Number(_) => "number",
        Json::String(_) => "string",
        Json::Array(_) => "array",
        Json::Object(_) => "object",
    }
}

/// Where element `i` is of `len`.
fn index(i: i32, len: usize) -> Option<usize> {
    let i = i64::from(i);
    let i = if i < 0 { i + len as i64 } else { i };
    usize::try_from(i).ok().filter(|i| *i < len)
}

/// A jsonb value as the number or boolean that it is.
pub fn to_scalar(j: Json, to: DataType, mode: CastMode) -> Result<Value> {
    match j {
        Json::Null => Ok(Value::Null),
        Json::Bool(b) if to == DataType::Bool => Ok(Value::Bool(b)),
        Json::Number(n) if to != DataType::Bool => cast(Value::Numeric(n), to, mode),
        j => Err(invalid(format!(
            "cannot cast jsonb {} to type {to}",
            match type_name(&j) {
                "number" => "numeric",
                name => name,
            }
        ))),
    }
}

/// Appends `v` as JSON.
fn write(v: &Value, out: &mut String) {
    let text = || format_value(v).unwrap_or_default();
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Int2(_) | Value::Int4(_) | Value::Int8(_) | Value::Json(_) => out.push_str(&text()),
        Value::Float8(x) if x.is_finite() => out.push_str(&text()),
        Value::Numeric(n) if n.is_finite() => out.push_str(&text()),
        Value::Jsonb(j) => j.write(out),
        Value::Array(a) => {
            out.push('[');
            for (i, v) in a.items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write(v, out);
            }
            out.push(']');
        }
        // As ISO 8601 has them.
        Value::Timestamp(_) => quote(&text().replacen(' ', "T", 1), out),
        Value::TimestampTz(_) => {
            let mut s = text().replacen(' ', "T", 1);
            let zone = s.rfind(['+', '-']).map(|i| s.len() - i);
            if zone == Some(3) {
                s.push_str(":00");
            } else if s.ends_with(" BC") {
                let time = s.trim_end_matches(" BC").to_owned();
                let whole = time.rfind(['+', '-']).is_some_and(|i| time.len() - i == 3);
                s = time + if whole { ":00 BC" } else { " BC" };
            }
            quote(&s, out);
        }
        _ => quote(&text(), out),
    }
}

/// Appends `v` as the key of a member.
fn write_key(v: &Value, out: &mut String) -> Result<()> {
    match v {
        Value::Null => return Err(null_key()),
        Value::Array(_) | Value::Json(_) | Value::Jsonb(_) => {
            return Err(invalid(
                "key value must be scalar, not array, composite, or json",
            ));
        }
        _ => {}
    }
    let mut key = String::new();
    write(v, &mut key);
    match key.starts_with('"') {
        true => out.push_str(&key),
        false => quote(&key, out),
    }
    Ok(())
}

pub fn null_key() -> SqlError {
    error(
        code::NULL_VALUE_NOT_ALLOWED,
        "null value not allowed for object key",
    )
}

/// The text of an object with these members, in the style of
/// json_build_object().
fn object<'v>(members: impl Iterator<Item = (&'v Value, &'v Value)>) -> Result<String> {
    let mut out = String::from("{");
    for (i, (k, v)) in members.enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        write_key(k, &mut out)?;
        out.push_str(" : ");
        write(v, &mut out);
    }
    out.push('}');
    Ok(out)
}

/// json_agg() of `values`; `rows`: they are rows of a table.
pub fn aggregate<'v>(values: impl Iterator<Item = &'v Value>, rows: bool) -> String {
    let mut out = String::from("[");
    for (i, v) in values.enumerate() {
        if i > 0 {
            out.push_str(", ");
            if !v.is_null() && (rows || matches!(v, Value::Array(_))) {
                out.push_str("\n ");
            }
        }
        write(v, &mut out);
    }
    out.push(']');
    out
}

/// json_object_agg() of members whose keys are text.
pub fn aggregate_object<'v>(members: impl Iterator<Item = (&'v str, &'v Value)>) -> String {
    let mut out = String::from("{ ");
    for (i, (k, v)) in members.enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        quote(k, &mut out);
        out.push_str(" : ");
        write(v, &mut out);
    }
    out.push_str(" }");
    out
}

fn strip_nulls(j: &mut Json) {
    match j {
        Json::Object(m) => m.retain(|_, v| {
            strip_nulls(v);
            *v != Json::Null
        }),
        Json::Array(a) => a.iter_mut().for_each(strip_nulls),
        _ => {}
    }
}

/// json_strip_nulls(), which leaves the values that stay as they are but
/// for the space between them.
fn strip_text(s: &str, out: &mut String) -> Result<()> {
    match parts(s)? {
        Parts::Scalar => out.push_str(s.trim_ascii()),
        Parts::Array(items) => {
            out.push('[');
            for (i, v) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                strip_text(v, out)?;
            }
            out.push(']');
        }
        Parts::Object(members) => {
            out.push('{');
            let left = members.iter().filter(|(_, v)| *v != "null");
            for (i, (k, v)) in left.enumerate() {
                if i > 0 {
                    out.push(',');
                }
                quote(k, out);
                out.push(':');
                strip_text(v, out)?;
            }
            out.push('}');
        }
    }
    Ok(())
}

/// What is done at the end of a path.
enum Change {
    /// jsonb_set(); whether what is not there is added.
    Set(Json, bool),
    /// jsonb_insert(); whether behind the element.
    Insert(Json, bool),
    Delete,
}

fn step(path: &[Value], level: usize) -> Result<&str> {
    match &path[level] {
        Value::Text(s) => Ok(s),
        _ => Err(error(
            code::NULL_VALUE_NOT_ALLOWED,
            format!("path element at position {} is null", level + 1),
        )),
    }
}

fn change(j: &mut Json, path: &[Value], level: usize, what: Change) -> Result<()> {
    let last = level + 1 == path.len();
    match j {
        Json::Object(m) => {
            let key = step(path, level)?;
            if !last {
                return match m.get_mut(key) {
                    Some(v) => change(v, path, level + 1, what),
                    None => Ok(()),
                };
            }
            let there = m.get(key).is_some();
            match what {
                Change::Insert(..) if there => {
                    return Err(invalid("cannot replace existing key"));
                }
                Change::Set(v, create) if there || create => m.insert(key.to_owned(), v),
                Change::Set(..) => {}
                Change::Insert(v, _) => m.insert(key.to_owned(), v),
                Change::Delete => drop(m.remove(key)),
            }
        }
        Json::Array(a) => {
            let key = step(path, level)?;
            let i: i32 = key.trim_start().parse().map_err(|_| {
                error(
                    code::INVALID_TEXT_REPRESENTATION,
                    format!(
                        "path element at position {} is not an integer: \"{key}\"",
                        level + 1
                    ),
                )
            })?;
            let found = index(i, a.len());
            if !last {
                return match found {
                    Some(i) => change(&mut a[i], path, level + 1, what),
                    None => Ok(()),
                };
            }
            // Beyond an end, a new element goes to that end.
            let end = if i < 0 { 0 } else { a.len() };
            match (what, found) {
                (Change::Set(v, _), Some(i)) => a[i] = v,
                (Change::Set(v, true), None) => a.insert(end, v),
                (Change::Set(_, false), None) => {}
                (Change::Insert(v, after), Some(i)) => a.insert(i + usize::from(after), v),
                (Change::Insert(v, _), None) => a.insert(end, v),
                (Change::Delete, Some(i)) => drop(a.remove(i)),
                (Change::Delete, None) => {}
            }
        }
        // Nothing lies within a scalar.
        _ => {}
    }
    Ok(())
}

fn is_scalar(j: &Json) -> bool {
    !matches!(j, Json::Array(_) | Json::Object(_))
}

/// A changed value, unless it got too deep to be read again.
fn result(j: Json) -> Result<Value> {
    fn depth(j: &Json) -> usize {
        match j {
            Json::Array(a) => 1 + a.iter().map(depth).max().unwrap_or(0),
            Json::Object(m) => 1 + m.iter().map(|(_, v)| depth(v)).max().unwrap_or(0),
            _ => 0,
        }
    }
    if depth(&j) > MAX_DEPTH {
        return Err(crate::types::json::JsonError::Depth.into());
    }
    Ok(Value::Jsonb(Box::new(j)))
}

/// `j ? key`
fn exists(j: &Json, key: &str) -> bool {
    let is_key = |j: &Json| matches!(j, Json::String(s) if s == key);
    match j {
        Json::Object(m) => m.get(key).is_some(),
        Json::Array(a) => a.iter().any(is_key),
        j => is_key(j),
    }
}

fn texts(a: &Array) -> impl Iterator<Item = &str> {
    a.items.iter().filter_map(|v| match v {
        Value::Text(s) => Some(s.as_str()),
        _ => None,
    })
}

fn delete_keys(j: &Json, gone: &dyn Fn(&str) -> bool) -> Result<Value> {
    let mut j = j.clone();
    match &mut j {
        Json::Object(m) => m.retain(|k, _| !gone(k)),
        Json::Array(a) => a.retain(|i| !matches!(i, Json::String(s) if gone(s))),
        _ => return Err(invalid("cannot delete from scalar")),
    }
    Ok(Value::Jsonb(Box::new(j)))
}

fn found(d: Option<Doc<'_>>) -> Value {
    d.map_or(Value::Null, Doc::value)
}

fn found_text(d: Option<Doc<'_>>) -> Result<Value> {
    d.map_or(Ok(Value::Null), Doc::text)
}

/// Evaluates `f` if it is a function of JSON.
pub fn call(f: Func, args: &[Value]) -> Result<Option<Value>> {
    use Value::{Array as Arr, Bool, Int4, Jsonb, Null, Text};
    let doc = args.first().and_then(Doc::of);
    Ok(Some(match (f, args, doc) {
        (Func::JsonGet, [_, Text(k)], Some(d)) => found(d.member(k)?),
        (Func::JsonGet, [_, Int4(i)], Some(d)) => found(d.item(*i)?),
        (Func::JsonGetText, [_, Text(k)], Some(d)) => found_text(d.member(k)?)?,
        (Func::JsonGetText, [_, Int4(i)], Some(d)) => found_text(d.item(*i)?)?,
        (Func::JsonPath, [_, Arr(p)], Some(d)) => found(d.at(p)?),
        (Func::JsonPathText, [_, Arr(p)], Some(d)) => found_text(d.at(p)?)?,
        (Func::JsonContains, [Jsonb(a), Jsonb(b)], _) => Bool(a.contains(b)),
        (Func::JsonExists, [Jsonb(j), Text(k)], _) => Bool(exists(j, k)),
        (Func::JsonExistsAny, [Jsonb(j), Arr(k)], _) => Bool(texts(k).any(|k| exists(j, k))),
        (Func::JsonExistsAll, [Jsonb(j), Arr(k)], _) => Bool(texts(k).all(|k| exists(j, k))),
        (Func::JsonConcat, [Jsonb(a), Jsonb(b)], _) => {
            let items = |j: &Json| match j {
                Json::Array(a) => a.clone(),
                j => vec![j.clone()],
            };
            result(match (&**a, &**b) {
                (Json::Object(a), Json::Object(b)) => {
                    let all = a.iter().chain(b.iter());
                    let all = all.map(|(k, v)| (k.to_owned(), v.clone()));
                    Json::Object(Members::new(all.collect()))
                }
                (a, b) => Json::Array([items(a), items(b)].concat()),
            })?
        }
        (Func::JsonDelete, [Jsonb(j), Text(k)], _) => delete_keys(j, &|key| key == k)?,
        (Func::JsonDelete, [Jsonb(j), Arr(k)], _) => {
            delete_keys(j, &|key| texts(k).any(|k| k == key))?
        }
        (Func::JsonDelete, [Jsonb(j), Int4(i)], _) => match &**j {
            Json::Array(a) => {
                let mut a = a.clone();
                if let Some(i) = index(*i, a.len()) {
                    a.remove(i);
                }
                Jsonb(Box::new(Json::Array(a)))
            }
            Json::Object(_) => {
                return Err(invalid("cannot delete from object using integer index"));
            }
            _ => return Err(invalid("cannot delete from scalar")),
        },
        (Func::JsonDeletePath, [Jsonb(j), Arr(path)], _) => {
            if is_scalar(j) {
                return Err(invalid("cannot delete path in scalar"));
            }
            let mut j = j.clone();
            if !path.items.is_empty() {
                change(&mut j, &path.items, 0, Change::Delete)?;
            }
            Jsonb(j)
        }
        (Func::JsonbSet | Func::JsonbInsert, [Jsonb(j), Arr(path), Jsonb(v), rest @ ..], _) => {
            if is_scalar(j) {
                return Err(invalid("cannot set path in scalar"));
            }
            let mut j = (**j).clone();
            let v = (**v).clone();
            let what = match f {
                Func::JsonbSet => Change::Set(v, rest.first() != Some(&Bool(false))),
                _ => Change::Insert(v, rest.first() == Some(&Bool(true))),
            };
            if !path.items.is_empty() {
                change(&mut j, &path.items, 0, what)?;
            }
            result(j)?
        }
        (Func::JsonStripNulls, [Jsonb(j)], _) => {
            let mut j = j.clone();
            strip_nulls(&mut j);
            Jsonb(j)
        }
        (Func::JsonStripNulls, [Value::Json(s)], _) => {
            let mut out = String::new();
            strip_text(s, &mut out)?;
            Value::Json(out)
        }
        (Func::JsonbPretty, [Jsonb(j)], _) => Text(j.pretty()),
        (Func::JsonTypeof, [_], Some(d)) => Text(d.type_name().to_owned()),
        (Func::JsonArrayLength, [_], Some(d)) => match (d.items()?, d.type_name()) {
            (Some(a), _) => Int4(i32::try_from(a.len()).unwrap_or(i32::MAX)),
            (None, "object") => return Err(invalid("cannot get array length of a non-array")),
            _ => return Err(invalid("cannot get array length of a scalar")),
        },
        (Func::ToJson, [Null], _) => Null,
        (Func::ToJson, [v], _) => {
            let mut out = String::new();
            write(v, &mut out);
            Value::Json(out)
        }
        (Func::JsonBuildArray, items, _) => {
            let mut out = String::from("[");
            for (i, v) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write(v, &mut out);
            }
            out.push(']');
            Value::Json(out)
        }
        (Func::JsonBuildObject, args, _) => {
            let (members, rest) = args.as_chunks::<2>();
            if !rest.is_empty() {
                return Err(invalid("argument list must have even number of elements"));
            }
            Value::Json(object(members.iter().map(|[k, v]| (k, v)))?)
        }
        // The names of the columns, then their values.
        (Func::JsonRow, [Arr(names), values @ ..], _) => {
            let mut out = String::from("{");
            for (i, (k, v)) in texts(names).zip(values).enumerate() {
                if i > 0 {
                    out.push(',');
                }
                quote(k, &mut out);
                out.push(':');
                write(v, &mut out);
            }
            out.push('}');
            Value::Json(out)
        }
        (Func::JsonObject, [Arr(a)], _) => {
            let (members, rest) = a.items.as_chunks::<2>();
            if !rest.is_empty() {
                return Err(error(
                    code::ARRAY_SUBSCRIPT_ERROR,
                    "array must have even number of elements",
                ));
            }
            Value::Json(object(members.iter().map(|[k, v]| (k, v)))?)
        }
        (Func::JsonObject, [Arr(k), Arr(v)], _) => {
            if k.items.len() != v.items.len() {
                return Err(error(
                    code::ARRAY_SUBSCRIPT_ERROR,
                    "mismatched array dimensions",
                ));
            }
            Value::Json(object(k.items.iter().zip(&v.items))?)
        }
        _ => return Ok(None),
    }))
}

/// The rows of a set-returning function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expand {
    /// json_array_elements(), json_array_elements_text()
    Items { text: bool },
    /// json_each(), json_each_text(): keys and values
    Members { text: bool },
    /// json_object_keys()
    Keys,
}

/// The rows `what` takes `v` apart into.
pub fn expand(what: Expand, v: &Value) -> Result<Vec<Vec<Value>>> {
    let doc = Doc::of(v).ok_or_else(|| SqlError::internal("a JSON value"))?;
    let binary = matches!(v, Value::Jsonb(_));
    let value = |d: Doc<'_>, text: bool| if text { d.text() } else { Ok(d.value()) };
    let array = doc.type_name() == "array";
    let scalar = !array && doc.type_name() != "object";
    let b = if binary { "b" } else { "" };
    match what {
        Expand::Items { text } => {
            let Some(items) = doc.items()? else {
                let suffix = if text { "_text" } else { "" };
                return Err(invalid(match (binary, scalar) {
                    (true, true) => "cannot extract elements from a scalar".to_owned(),
                    (true, false) => "cannot extract elements from an object".to_owned(),
                    (false, true) => format!("cannot call json_array_elements{suffix} on a scalar"),
                    (false, false) => {
                        format!("cannot call json_array_elements{suffix} on a non-array")
                    }
                }));
            };
            items
                .into_iter()
                .map(|d| Ok(vec![value(d, text)?]))
                .collect()
        }
        Expand::Members { text } => {
            let Some(members) = doc.members()? else {
                let suffix = if text { "_text" } else { "" };
                return Err(invalid(match (binary, scalar) {
                    (true, _) => format!("cannot call jsonb_each{suffix} on a non-object"),
                    (false, true) => "cannot deconstruct a scalar".to_owned(),
                    (false, false) => "cannot deconstruct an array as an object".to_owned(),
                }));
            };
            let row = |(k, d): (String, Doc<'_>)| Ok(vec![Value::Text(k), value(d, text)?]);
            members.into_iter().map(row).collect()
        }
        Expand::Keys => {
            let Some(members) = doc.members()? else {
                let what = if array { "an array" } else { "a scalar" };
                return Err(invalid(format!(
                    "cannot call json{b}_object_keys on {what}"
                )));
            };
            Ok((members.into_iter())
                .map(|(k, _)| vec![Value::Text(k)])
                .collect())
        }
    }
}
