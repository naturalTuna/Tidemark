//! One-dimensional arrays in PostgreSQL's text form (`{1,"a b",NULL}`).
//!
//! There is no array type. The system views give array columns as this text,
//! and the functions and operators that read such columns (`= ANY (...)`,
//! subscripts, `array_to_string`, `unnest`, ...) take it apart.

use super::error::{Result, SqlError, code};

/// The elements of `s`; `None` for NULL.
pub fn parse(s: &str) -> Result<Vec<Option<String>>> {
    let malformed = || {
        SqlError::new(
            code::INVALID_TEXT_REPRESENTATION,
            format!("malformed array literal: \"{s}\""),
        )
    };
    let body = s
        .trim()
        .strip_prefix('{')
        .and_then(|s| s.strip_suffix('}'))
        .ok_or_else(malformed)?;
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
                    '{' | '}' => {
                        return Err(SqlError::unsupported("arrays of several dimensions"));
                    }
                    '"' => return Err(malformed()),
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

/// The text of an array with these elements.
pub fn format<S: AsRef<str>>(items: impl IntoIterator<Item = Option<S>>) -> String {
    let mut out = String::from("{");
    for (i, item) in items.into_iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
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
    out
}

/// The elements of the array a query computed, and the subscript of the
/// first: 0 for the vectors of the catalogs (`pg_index.indkey`), which
/// PostgreSQL writes as `1 2`.
pub fn elements(text: &str) -> Result<(Vec<Option<String>>, i64)> {
    let vector = |c: char| c.is_ascii_digit() || c == ' ' || c == '-';
    if !text.is_empty() && text.chars().all(vector) {
        let items = text.split_ascii_whitespace();
        return Ok((items.map(|i| Some(i.to_owned())).collect(), 0));
    }
    Ok((parse(text)?, 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn literals() {
        let some = |s: &str| Some(s.to_owned());
        assert_eq!(parse("{}").unwrap(), vec![]);
        assert_eq!(
            parse(r#" { 1 , "a, b" ,NULL,"NULL",x\,y z} "#).unwrap(),
            vec![some("1"), some("a, b"), None, some("NULL"), some("x,y z")]
        );
        for bad in [
            "", "1", "{1", "{1,}", "{,1}", "{\"a}", "{a\"b\"}", "{\"a\"b}",
        ] {
            let e = parse(bad).unwrap_err();
            assert_eq!(e.code, code::INVALID_TEXT_REPRESENTATION, "{bad}");
        }
        assert_eq!(
            parse("{{1},{2}}").unwrap_err().code,
            code::FEATURE_NOT_SUPPORTED
        );
    }

    proptest! {
        #[test]
        fn what_is_written_reads_back(
            items in proptest::collection::vec(proptest::option::of("[a-cN{},\"\\\\ \n한]{0,4}|null"), 0..5),
        ) {
            prop_assert_eq!(parse(&format(items.clone())).unwrap(), items);
        }
    }
}
