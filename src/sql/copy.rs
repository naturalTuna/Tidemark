//! COPY data formats: PostgreSQL's text and CSV formats (copyfromparse.c,
//! copyto.c). The binary format is not supported.
//!
//! [`Reader`] splits the input of COPY FROM into records and fields. Input
//! arrives in chunks that need not end at a record boundary (CopyData
//! messages), so it is buffered until a whole record is there.

use sqlparser::ast;

use super::error::{Result, SqlError, code};

/// How COPY data is written: the options of one COPY statement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyFormat {
    pub csv: bool,
    pub delimiter: u8,
    /// The text standing for NULL (`\N` in text format, empty in CSV).
    pub null: String,
    /// The first line holds column names (skipped on input).
    pub header: bool,
    /// CSV only.
    pub quote: u8,
    /// CSV only: escapes the quote character inside a quoted field.
    pub escape: u8,
}

fn conflicting() -> SqlError {
    SqlError::new(code::SYNTAX_ERROR, "conflicting or redundant options")
}

fn single_byte(c: char, what: &str) -> Result<u8> {
    u8::try_from(c).ok().filter(u8::is_ascii).ok_or_else(|| {
        SqlError::new(
            code::FEATURE_NOT_SUPPORTED,
            format!("COPY {what} must be a single one-byte character"),
        )
    })
}

/// Collects an option, rejecting it the second time.
fn set<T>(slot: &mut Option<T>, v: T) -> Result<()> {
    if slot.replace(v).is_some() {
        return Err(conflicting());
    }
    Ok(())
}

/// The format a COPY statement's options describe, checked as
/// PostgreSQL's ProcessCopyOptions does.
pub fn format(options: &[ast::CopyOption], legacy: &[ast::CopyLegacyOption]) -> Result<CopyFormat> {
    let mut fmt: Option<String> = None;
    let mut delimiter = None;
    let mut null = None;
    let mut header = None;
    let mut quote = None;
    let mut escape = None;
    for o in options {
        use ast::CopyOption as O;
        match o {
            O::Format(f) => set(&mut fmt, f.value.to_ascii_lowercase())?,
            O::Freeze(_) => {}
            O::Delimiter(c) => set(&mut delimiter, single_byte(*c, "delimiter")?)?,
            O::Null(s) => set(&mut null, s.clone())?,
            O::Header(h) => set(&mut header, *h)?,
            O::Quote(c) => set(&mut quote, single_byte(*c, "quote")?)?,
            O::Escape(c) => set(&mut escape, single_byte(*c, "escape")?)?,
            O::Encoding(e) => {
                let e = e.to_ascii_uppercase().replace(['-', '_'], "");
                if e != "UTF8" {
                    return Err(SqlError::unsupported(format!("COPY encoding {e}")));
                }
            }
            other => return Err(SqlError::unsupported(format!("COPY option {other}"))),
        }
    }
    for o in legacy {
        use ast::CopyLegacyOption as L;
        match o {
            L::Binary => set(&mut fmt, "binary".to_owned())?,
            L::Delimiter(c) => set(&mut delimiter, single_byte(*c, "delimiter")?)?,
            L::Null(s) => set(&mut null, s.clone())?,
            L::Header => set(&mut header, true)?,
            L::Csv(csv_options) => {
                set(&mut fmt, "csv".to_owned())?;
                for c in csv_options {
                    use ast::CopyLegacyCsvOption as C;
                    match c {
                        C::Header => set(&mut header, true)?,
                        C::Quote(c) => set(&mut quote, single_byte(*c, "quote")?)?,
                        C::Escape(c) => set(&mut escape, single_byte(*c, "escape")?)?,
                        other => {
                            return Err(SqlError::unsupported(format!("COPY option {other}")));
                        }
                    }
                }
            }
            other => return Err(SqlError::unsupported(format!("COPY option {other}"))),
        }
    }
    let csv = match fmt.as_deref() {
        None | Some("text") => false,
        Some("csv") => true,
        Some("binary") => return Err(SqlError::unsupported("COPY format \"binary\"")),
        Some(f) => {
            return Err(SqlError::new(
                code::INVALID_PARAMETER_VALUE,
                format!("COPY format \"{f}\" not recognized"),
            ));
        }
    };
    if !csv && quote.is_some() {
        return Err(SqlError::new(
            code::FEATURE_NOT_SUPPORTED,
            "COPY QUOTE requires CSV mode",
        ));
    }
    if !csv && escape.is_some() {
        return Err(SqlError::new(
            code::FEATURE_NOT_SUPPORTED,
            "COPY ESCAPE requires CSV mode",
        ));
    }
    let delimiter = delimiter.unwrap_or(if csv { b',' } else { b'\t' });
    let quote = quote.unwrap_or(b'"');
    let f = CopyFormat {
        csv,
        delimiter,
        null: null.unwrap_or_else(|| if csv { String::new() } else { "\\N".to_owned() }),
        header: header.unwrap_or(false),
        quote,
        escape: escape.unwrap_or(quote),
    };
    let invalid = |m: &str| Err(SqlError::new(code::INVALID_PARAMETER_VALUE, m.to_owned()));
    if matches!(f.delimiter, b'\n' | b'\r') {
        return invalid("COPY delimiter cannot be newline or carriage return");
    }
    if f.null.contains(['\n', '\r']) {
        return invalid("COPY null representation cannot use newline or carriage return");
    }
    if !csv && b"\\.abcdefghijklmnopqrstuvwxyz0123456789".contains(&f.delimiter) {
        return Err(SqlError::new(
            code::INVALID_PARAMETER_VALUE,
            format!("COPY delimiter cannot be \"{}\"", char::from(f.delimiter)),
        ));
    }
    if csv && f.delimiter == f.quote {
        return invalid("COPY delimiter and quote must be different");
    }
    if f.null.as_bytes().contains(&f.delimiter) {
        return invalid("COPY delimiter character must not appear in the NULL specification");
    }
    Ok(f)
}

fn bad_format(message: impl Into<String>) -> SqlError {
    SqlError::new(code::BAD_COPY_FILE_FORMAT, message)
}

/// One record of COPY input: a field per column, `None` for NULL.
pub type Record = Vec<Option<String>>;

/// Splits COPY FROM input into records (see the module comment).
#[derive(Debug)]
pub struct Reader {
    fmt: CopyFormat,
    buf: Vec<u8>,
    /// Where the next record starts in `buf` (what precedes it is
    /// dropped when more input comes).
    start: usize,
    /// Where scanning for the end of the next record goes on, with the
    /// quoting state there.
    scanned: usize,
    in_quote: bool,
    /// Records read so far (PostgreSQL's line number in error contexts).
    line: u64,
    /// The end-of-data marker `\.` was read: the rest is ignored.
    done: bool,
}

impl Reader {
    pub fn new(fmt: CopyFormat) -> Self {
        Self {
            fmt,
            buf: Vec::new(),
            start: 0,
            scanned: 0,
            in_quote: false,
            line: 0,
            done: false,
        }
    }

    /// Adds input.
    pub fn feed(&mut self, data: &[u8]) {
        if !self.done {
            self.buf.drain(..self.start);
            self.scanned -= self.start;
            self.start = 0;
            self.buf.extend_from_slice(data);
        }
    }

    /// The line number of the last record returned.
    pub fn line(&self) -> u64 {
        self.line
    }

    /// The next record of the input fed so far; `at_end`: no more input
    /// follows, so a last record without a newline is whole.
    pub fn next_record(&mut self, at_end: bool) -> Result<Option<Record>> {
        loop {
            if self.done {
                return Ok(None);
            }
            let Some(raw) = self.take_line(at_end)? else {
                return Ok(None);
            };
            self.line += 1;
            if raw == b"\\." {
                self.done = true;
                self.buf.clear();
                self.start = 0;
                self.scanned = 0;
                return Ok(None);
            }
            if self.line == 1 && self.fmt.header {
                continue;
            }
            return if self.fmt.csv {
                self.csv_fields(&raw)
            } else {
                self.text_fields(&raw)
            }
            .map(Some);
        }
    }

    /// Takes the next whole line (without its newline, and without a
    /// carriage return before it) from the buffer.
    fn take_line(&mut self, at_end: bool) -> Result<Option<Vec<u8>>> {
        let f = &self.fmt;
        let len = self.buf.len();
        let mut i = self.scanned;
        let end = loop {
            let Some(&c) = self.buf.get(i) else {
                self.scanned = i.min(len);
                if !at_end || self.start == len {
                    return Ok(None);
                }
                if self.in_quote {
                    return Err(bad_format("unterminated CSV quoted field"));
                }
                break len;
            };
            if f.csv {
                if self.in_quote {
                    if c == f.escape && f.escape != f.quote {
                        // The escaped byte cannot end the quote.
                        if i + 1 >= len && !at_end {
                            self.scanned = i;
                            return Ok(None);
                        }
                        i += 2;
                        continue;
                    }
                    if c == f.quote {
                        self.in_quote = false;
                    }
                } else if c == f.quote {
                    self.in_quote = true;
                } else if c == b'\n' {
                    break i;
                }
            } else if c == b'\\' {
                // A backslash escapes the next byte, a newline too.
                if i + 1 >= len && !at_end {
                    self.scanned = i;
                    return Ok(None);
                }
                i += 2;
                continue;
            } else if c == b'\n' {
                break i;
            }
            i += 1;
        };
        let mut line = self.buf[self.start..end].to_vec();
        self.start = (end + 1).min(len);
        self.scanned = self.start;
        self.in_quote = false;
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        Ok(Some(line))
    }

    /// The fields of a text-format line (CopyReadAttributesText).
    fn text_fields(&self, line: &[u8]) -> Result<Record> {
        let delim = self.fmt.delimiter;
        let null = self.fmt.null.as_bytes();
        let mut fields = Vec::new();
        let mut start = 0;
        let mut out = Vec::new();
        let mut i = 0;
        loop {
            let Some(&c) = line.get(i) else {
                fields.push(text_field(&line[start..], null, &mut out)?);
                return Ok(fields);
            };
            i += 1;
            if c == delim {
                fields.push(text_field(&line[start..i - 1], null, &mut out)?);
                start = i;
                continue;
            }
            if c == b'\r' {
                return Err(bad_format("literal carriage return found in data"));
            }
            if c != b'\\' {
                out.push(c);
                continue;
            }
            let Some(&e) = line.get(i) else {
                // A backslash at the end of the line stands for itself.
                out.push(c);
                continue;
            };
            i += 1;
            out.push(match e {
                b'b' => 8,
                b'f' => 12,
                b'n' => b'\n',
                b'r' => b'\r',
                b't' => b'\t',
                b'v' => 11,
                b'0'..=b'7' => {
                    let mut v = u32::from(e - b'0');
                    for _ in 0..2 {
                        match line.get(i) {
                            Some(&d @ b'0'..=b'7') => {
                                v = v * 8 + u32::from(d - b'0');
                                i += 1;
                            }
                            _ => break,
                        }
                    }
                    // Three octal digits reach 511: the low byte, as in
                    // PostgreSQL.
                    (v & 0xff) as u8
                }
                b'x' if line.get(i).is_some_and(u8::is_ascii_hexdigit) => {
                    let mut v = 0u8;
                    for _ in 0..2 {
                        match line.get(i).and_then(|&d| char::from(d).to_digit(16)) {
                            Some(d) => {
                                v = v * 16 + d as u8;
                                i += 1;
                            }
                            None => break,
                        }
                    }
                    v
                }
                other => other,
            });
        }
    }

    /// The fields of a CSV line (CopyReadAttributesCSV): an unquoted
    /// field equal to the NULL text is NULL; quotes keep everything else.
    fn csv_fields(&self, line: &[u8]) -> Result<Record> {
        let f = &self.fmt;
        let null = f.null.as_bytes();
        let mut fields = Vec::new();
        let mut i = 0;
        loop {
            let start = i;
            let mut out = Vec::new();
            let mut quoted = false;
            let mut in_quote = false;
            let more = loop {
                let Some(&c) = line.get(i) else {
                    break false;
                };
                i += 1;
                if in_quote {
                    if c == f.escape
                        && let Some(&n) = line.get(i)
                        && (n == f.quote || n == f.escape)
                        && (f.escape != f.quote || n == f.quote)
                    {
                        out.push(n);
                        i += 1;
                    } else if c == f.quote {
                        in_quote = false;
                    } else {
                        out.push(c);
                    }
                } else if c == f.delimiter {
                    break true;
                } else if c == f.quote {
                    in_quote = true;
                    quoted = true;
                } else {
                    out.push(c);
                }
            };
            if in_quote {
                return Err(bad_format("unterminated CSV quoted field"));
            }
            let raw_end = if more { i - 1 } else { i };
            fields.push(if !quoted && &line[start..raw_end] == null {
                None
            } else {
                Some(utf8(out)?)
            });
            if !more {
                return Ok(fields);
            }
        }
    }
}

/// Appends one output line for `fields` (`None`: NULL), as COPY TO
/// writes it (CopyOneRowTo).
pub fn write_line(fmt: &CopyFormat, fields: &[Option<&str>], out: &mut Vec<u8>) {
    for (i, field) in fields.iter().enumerate() {
        if i > 0 {
            out.push(fmt.delimiter);
        }
        match field {
            None => out.extend_from_slice(fmt.null.as_bytes()),
            Some(v) if fmt.csv => write_csv(fmt, v, out),
            Some(v) => write_text(fmt, v, out),
        }
    }
    out.push(b'\n');
}

/// CopyAttributeOutText: backslash escapes for the bytes that would read
/// back differently.
fn write_text(fmt: &CopyFormat, v: &str, out: &mut Vec<u8>) {
    for &b in v.as_bytes() {
        match b {
            8 => out.extend_from_slice(b"\\b"),
            12 => out.extend_from_slice(b"\\f"),
            b'\n' => out.extend_from_slice(b"\\n"),
            b'\r' => out.extend_from_slice(b"\\r"),
            b'\t' => out.extend_from_slice(b"\\t"),
            11 => out.extend_from_slice(b"\\v"),
            b'\\' => out.extend_from_slice(b"\\\\"),
            _ if b == fmt.delimiter => {
                out.push(b'\\');
                out.push(b);
            }
            _ => out.push(b),
        }
    }
}

/// CopyAttributeOutCSV: quoted when it holds the delimiter, the quote, a
/// newline or carriage return, equals the NULL text, or starts the
/// end-of-data marker `\.`; quotes and escapes inside are escaped.
fn write_csv(fmt: &CopyFormat, v: &str, out: &mut Vec<u8>) {
    let b = v.as_bytes();
    let quote = v == fmt.null
        || v.starts_with("\\.")
        || b.iter()
            .any(|&c| c == fmt.delimiter || c == fmt.quote || c == b'\n' || c == b'\r');
    if !quote {
        out.extend_from_slice(b);
        return;
    }
    out.push(fmt.quote);
    for &c in b {
        if c == fmt.quote || c == fmt.escape {
            out.push(fmt.escape);
        }
        out.push(c);
    }
    out.push(fmt.quote);
}

/// A text-format field from its raw bytes and de-escaped bytes `out`
/// (taken). NULL is recognized on the raw bytes, as in PostgreSQL.
fn text_field(raw: &[u8], null: &[u8], out: &mut Vec<u8>) -> Result<Option<String>> {
    let bytes = std::mem::take(out);
    if raw == null {
        return Ok(None);
    }
    utf8(bytes).map(Some)
}

fn utf8(bytes: Vec<u8>) -> Result<String> {
    String::from_utf8(bytes).map_err(|e| {
        let at = e.utf8_error().valid_up_to();
        let b = e.as_bytes()[at];
        SqlError::new(
            code::CHARACTER_NOT_IN_REPERTOIRE,
            format!("invalid byte sequence for encoding \"UTF8\": 0x{b:02x}"),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlparser::dialect::PostgreSqlDialect;
    use sqlparser::parser::Parser;

    fn fmt_of(sql: &str) -> Result<CopyFormat> {
        let stmt = Parser::parse_sql(&PostgreSqlDialect {}, sql)
            .unwrap()
            .pop()
            .unwrap();
        let ast::Statement::Copy {
            options,
            legacy_options,
            ..
        } = stmt
        else {
            panic!("not COPY")
        };
        format(&options, &legacy_options)
    }

    fn read_all(fmt: CopyFormat, chunks: &[&[u8]]) -> Result<Vec<Record>> {
        let mut r = Reader::new(fmt);
        let mut out = Vec::new();
        for c in chunks {
            r.feed(c);
            while let Some(rec) = r.next_record(false)? {
                out.push(rec);
            }
        }
        while let Some(rec) = r.next_record(true)? {
            out.push(rec);
        }
        Ok(out)
    }

    fn s(v: &str) -> Option<String> {
        Some(v.to_owned())
    }

    #[test]
    fn options_follow_postgres() {
        let t = fmt_of("COPY t FROM STDIN").unwrap();
        assert_eq!((t.csv, t.delimiter, t.null.as_str()), (false, b'\t', "\\N"));
        let c = fmt_of("COPY t FROM STDIN WITH (FORMAT csv, HEADER)").unwrap();
        assert_eq!(
            (
                c.csv,
                c.delimiter,
                c.null.as_str(),
                c.header,
                c.quote,
                c.escape
            ),
            (true, b',', "", true, b'"', b'"')
        );
        let l = fmt_of("COPY t FROM STDIN CSV QUOTE '''' DELIMITER ';'").unwrap();
        assert_eq!((l.csv, l.delimiter, l.quote), (true, b';', b'\''));
        let e = |sql| fmt_of(sql).unwrap_err().code;
        assert_eq!(
            e("COPY t FROM STDIN WITH (FORMAT binary)"),
            code::FEATURE_NOT_SUPPORTED
        );
        assert_eq!(
            e("COPY t FROM STDIN WITH (FORMAT xml)"),
            code::INVALID_PARAMETER_VALUE
        );
        assert_eq!(
            e("COPY t FROM STDIN WITH (QUOTE '\"')"),
            code::FEATURE_NOT_SUPPORTED
        );
        assert_eq!(
            e("COPY t FROM STDIN WITH (DELIMITER 'a')"),
            code::INVALID_PARAMETER_VALUE
        );
        assert_eq!(
            e("COPY t FROM STDIN WITH (FORMAT csv, FORMAT text)"),
            code::SYNTAX_ERROR
        );
        assert_eq!(
            e("COPY t FROM STDIN WITH (FORMAT csv, DELIMITER '\"')"),
            code::INVALID_PARAMETER_VALUE
        );
    }

    #[test]
    fn text_fields_and_escapes() {
        let f = fmt_of("COPY t FROM STDIN").unwrap();
        let input: &[u8] = b"1\tab\\tc\t\\N\n2\t\\\\N\t\\101\\x42\\.\r\n3\t\\\ttab\t\n";
        assert_eq!(
            read_all(f, &[input]).unwrap(),
            vec![
                vec![s("1"), s("ab\tc"), None],
                vec![s("2"), s("\\N"), s("AB.")],
                vec![s("3"), s("\ttab"), s("")],
            ]
        );
    }

    #[test]
    fn records_span_chunks_and_stop_at_the_end_marker() {
        let f = fmt_of("COPY t FROM STDIN").unwrap();
        let chunks: [&[u8]; 4] = [b"1\tone\n2\t", b"tw", b"o\\", b"\n\n\n\\.\nignored\n"];
        assert_eq!(
            read_all(f.clone(), &chunks).unwrap(),
            vec![
                vec![s("1"), s("one")],
                vec![s("2"), s("two\n")],
                vec![s("")]
            ]
        );
        // The last line needs no newline.
        assert_eq!(read_all(f, &[b"7"]).unwrap(), vec![vec![s("7")]]);
    }

    #[test]
    fn csv_quotes_nulls_and_header() {
        let f = fmt_of("COPY t FROM STDIN WITH (FORMAT csv, HEADER true)").unwrap();
        let chunks: [&[u8]; 3] = [
            b"a,b,c\r\n1,\"x,\"\"y\"\"\",\n2,\"\",\"multi",
            b"\nline\"\n",
            b"3, sp ,\"\\.\"\n\\.\n",
        ];
        assert_eq!(
            read_all(f, &chunks).unwrap(),
            vec![
                vec![s("1"), s("x,\"y\""), None],
                vec![s("2"), s(""), s("multi\nline")],
                vec![s("3"), s(" sp "), s("\\.")],
            ]
        );
        let e = fmt_of("COPY t FROM STDIN CSV ESCAPE '\\' NULL 'NULL'").unwrap();
        assert_eq!(
            read_all(e, &[b"\"a\\\"b\",NULL,\"NULL\"\n"]).unwrap(),
            vec![vec![s("a\"b"), None, s("NULL")]]
        );
    }

    #[test]
    fn output_reads_back() {
        let line = |f: &CopyFormat, fields: &[Option<&str>]| {
            let mut out = Vec::new();
            write_line(f, fields, &mut out);
            String::from_utf8(out).unwrap()
        };
        let text = fmt_of("COPY t TO STDOUT").unwrap();
        let fields = [Some("a\tb\\c\nd"), None, Some(""), Some("\\N")];
        let l = line(&text, &fields);
        assert_eq!(l, "a\\tb\\\\c\\nd\t\\N\t\t\\\\N\n");
        let back = read_all(text, &[l.as_bytes()]).unwrap();
        assert_eq!(
            back,
            vec![
                fields
                    .iter()
                    .map(|f| f.map(str::to_owned))
                    .collect::<Vec<_>>()
            ]
        );

        let csv = fmt_of("COPY t TO STDOUT CSV").unwrap();
        let fields = [
            Some("x,y"),
            Some("say \"hi\""),
            None,
            Some(""),
            Some("\\."),
            Some("plain"),
        ];
        let l = line(&csv, &fields);
        assert_eq!(l, "\"x,y\",\"say \"\"hi\"\"\",,\"\",\"\\.\",plain\n");
        let back = read_all(csv, &[l.as_bytes()]).unwrap();
        assert_eq!(
            back,
            vec![
                fields
                    .iter()
                    .map(|f| f.map(str::to_owned))
                    .collect::<Vec<_>>()
            ]
        );
    }

    #[test]
    fn malformed_input_fails() {
        let csv = fmt_of("COPY t FROM STDIN CSV").unwrap();
        let e = read_all(csv, &[b"1,\"open\n"]).unwrap_err();
        assert_eq!(e.code, code::BAD_COPY_FILE_FORMAT);
        let text = fmt_of("COPY t FROM STDIN").unwrap();
        let e = read_all(text.clone(), &[b"a\rb\n"]).unwrap_err();
        assert_eq!(e.code, code::BAD_COPY_FILE_FORMAT);
        let e = read_all(text, &[b"\\xff\n"]).unwrap_err();
        assert_eq!(e.code, code::CHARACTER_NOT_IN_REPERTOIRE);
    }
}
