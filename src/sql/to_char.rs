//! to_char(): dates, times and numbers in the form a pattern gives.
//!
//! The number patterns interact in many small ways, so [`Digits::digit`] and what
//! it needs follow PostgreSQL's NUM_numpart_to_char step by step. Names of
//! months and days are English, and the separators those of the C locale.

use super::error::{Result, SqlError, code};
use crate::types::zone::{self, days_from_civil};
use crate::types::{Numeric, Value};

const DAY: i64 = 86_400_000_000;

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

const DAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];

/// A part of a pattern.
#[derive(Debug, Clone, PartialEq)]
enum Part {
    /// A keyword as the pattern wrote it.
    Key(&'static str, Marks),
    Text(char),
}

/// What may stand around a keyword of dates.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Marks {
    /// FM or TM: without padding.
    bare: bool,
    /// The ordinal suffix, TH (`true`) or th.
    ordinal: Option<bool>,
}

/// Those that are followed by a longer one start like it.
const DATE_KEYS: &[&str] = &[
    "Y,YYY", "y,yyy", "SSSSS", "sssss", "MONTH", "Month", "month", "A.D.", "a.d.", "B.C.", "b.c.",
    "A.M.", "a.m.", "P.M.", "p.m.", "HH24", "hh24", "HH12", "hh12", "IDDD", "iddd", "IYYY", "iyyy",
    "YYYY", "yyyy", "SSSS", "ssss", "DAY", "Day", "day", "DDD", "ddd", "FF1", "ff1", "FF2", "ff2",
    "FF3", "ff3", "FF4", "ff4", "FF5", "ff5", "FF6", "ff6", "IYY", "iyy", "MON", "Mon", "mon",
    "TZH", "tzh", "TZM", "tzm", "YYY", "yyy", "AD", "ad", "BC", "bc", "AM", "am", "PM", "pm", "CC",
    "cc", "DD", "dd", "DY", "Dy", "dy", "HH", "hh", "ID", "id", "IW", "iw", "IY", "iy", "MI", "mi",
    "MM", "mm", "MS", "ms", "OF", "of", "RM", "rm", "SS", "ss", "TZ", "tz", "US", "us", "WW", "ww",
    "YY", "yy", "D", "d", "I", "i", "J", "j", "Q", "q", "W", "w", "Y", "y",
];

const NUMBER_KEYS: &[&str] = &[
    "EEEE", "eeee", "FM", "fm", "MI", "mi", "PL", "pl", "PR", "pr", "RN", "rn", "SG", "sg", "SP",
    "sp", "TH", "th", ",", ".", "0", "9", "B", "b", "C", "c", "D", "d", "G", "g", "L", "l", "S",
    "s", "V", "v",
];

/// Reads a pattern with the keywords `keys`.
fn parse(pattern: &str, keys: &[&'static str], dates: bool) -> Vec<Part> {
    let mut out = Vec::new();
    let mut rest = pattern;
    while let Some(first) = rest.chars().next() {
        let mut marks = Marks::default();
        if dates && let Some(p) = rest.get(..2) {
            match p {
                "FM" | "fm" | "TM" | "tm" => marks.bare = true,
                "FX" | "fx" => {}
                _ => {}
            }
            if marks.bare || matches!(p, "FX" | "fx") {
                rest = &rest[2..];
            }
        }
        if let Some(k) = keys.iter().find(|k| rest.starts_with(**k)) {
            rest = &rest[k.len()..];
            if dates {
                match rest.get(..2) {
                    Some("TH") => marks.ordinal = Some(true),
                    Some("th") => marks.ordinal = Some(false),
                    _ => {}
                }
                if marks.ordinal.is_some() || matches!(rest.get(..2), Some("SP" | "sp")) {
                    rest = &rest[2..];
                }
            }
            out.push(Part::Key(k, marks));
            continue;
        }
        let Some(c) = (if marks.bare {
            rest.chars().next()
        } else {
            Some(first)
        }) else {
            break;
        };
        if c == '"' {
            let mut chars = rest[1..].char_indices();
            let mut end = rest.len();
            while let Some((i, c)) = chars.next() {
                match c {
                    '"' => {
                        end = i + 2;
                        break;
                    }
                    '\\' => out.extend(chars.next().map(|(_, c)| Part::Text(c))),
                    c => out.push(Part::Text(c)),
                }
            }
            rest = &rest[end..];
            continue;
        }
        if c == '\\' && rest[1..].starts_with('"') {
            out.push(Part::Text('"'));
            rest = &rest[2..];
            continue;
        }
        let c = rest.chars().next().unwrap_or(c);
        out.push(Part::Text(c));
        rest = &rest[c.len_utf8()..];
    }
    out
}

/// The ordinal suffix of the number `s` ends with.
fn ordinal(s: &str, upper: bool) -> &'static str {
    let b = s.as_bytes();
    let teen = b.len() > 1 && b[b.len() - 2] == b'1';
    let i = match b.last() {
        Some(b'1') if !teen => 0,
        Some(b'2') if !teen => 1,
        Some(b'3') if !teen => 2,
        _ => 3,
    };
    match upper {
        true => ["ST", "ND", "RD", "TH"][i],
        false => ["st", "nd", "rd", "th"][i],
    }
}

fn roman(n: i64) -> String {
    const PARTS: [(i64, &str); 13] = [
        (1000, "M"),
        (900, "CM"),
        (500, "D"),
        (400, "CD"),
        (100, "C"),
        (90, "XC"),
        (50, "L"),
        (40, "XL"),
        (10, "X"),
        (9, "IX"),
        (5, "V"),
        (4, "IV"),
        (1, "I"),
    ];
    let mut n = n;
    let mut out = String::new();
    for (v, s) in PARTS {
        while n >= v {
            out.push_str(s);
            n -= v;
        }
    }
    out
}

/// `name` in the case that keyword `key` is written in.
fn cased(name: &str, key: &str) -> String {
    let upper = |c: Option<char>| c.is_some_and(char::is_uppercase);
    match (upper(key.chars().next()), upper(key.chars().nth(1))) {
        (true, true) => name.to_uppercase(),
        (true, false) => name.to_owned(),
        _ => name.to_lowercase(),
    }
}

/// The time `micros` since 2000 by the clocks of a place whose offset from
/// UTC is `offset` and whose abbreviation is `zone` (none: a timestamp
/// without time zone).
pub fn timestamp(micros: i64, offset: i32, zone: Option<&str>, pattern: &str) -> Value {
    if pattern.is_empty() {
        return Value::Null;
    }
    let days = micros.div_euclid(DAY);
    let us = micros.rem_euclid(DAY);
    // Days since 1970 of the start of 2000.
    let z = days + days_from_civil(2000, 1, 1);
    let (y, m, d) = zone::civil_from_days(z);
    let (m, d) = (i64::from(m), i64::from(d));
    let weekday = (z + 4).rem_euclid(7);
    let year_day = z - days_from_civil(y, 1, 1) + 1;
    // The ISO year is the one the week's Thursday is in.
    let thursday = z - (weekday + 6) % 7 + 3;
    let (iso_year, ..) = zone::civil_from_days(thursday);
    let iso_start = {
        let jan4 = days_from_civil(iso_year, 1, 4);
        jan4 - (jan4 + 3).rem_euclid(7)
    };
    let iso_day = z - iso_start + 1;
    let seconds = us / 1_000_000;
    let (hour, minute, second) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    let micro = us % 1_000_000;
    // The year before 1 is 1 BC.
    let shown = |y: i64| if y <= 0 { 1 - y } else { y };
    let mut out = String::new();
    for p in parse(pattern, DATE_KEYS, true) {
        let (key, marks) = match p {
            Part::Text(c) => {
                out.push(c);
                continue;
            }
            Part::Key(k, m) => (k, m),
        };
        let number = |n: i64, width: usize| match marks.bare {
            true => n.to_string(),
            false => format!("{n:0width$}"),
        };
        let name = |s: &str, width: usize| match marks.bare {
            true => cased(s, key),
            false => format!("{:width$}", cased(s, key)),
        };
        let half = |before: &str, after: &str, late: bool| {
            let s = if late { after } else { before };
            cased(s, key.trim_matches('.'))
        };
        let upper = key.to_uppercase();
        let year = |y: i64, digits: u32| number(shown(y) % 10i64.pow(digits), digits as usize);
        let s = match upper.as_str() {
            "A.M." | "P.M." => half("A.M.", "P.M.", hour >= 12).to_owned(),
            "AM" | "PM" => half("AM", "PM", hour >= 12),
            "A.D." | "B.C." => half("A.D.", "B.C.", y <= 0),
            "AD" | "BC" => half("AD", "BC", y <= 0),
            "HH" | "HH12" => number(if hour % 12 == 0 { 12 } else { hour % 12 }, 2),
            "HH24" => number(hour, 2),
            "MI" => number(minute, 2),
            "SS" => number(second, 2),
            "MS" | "FF3" => format!("{:03}", micro / 1000),
            "US" | "FF6" => format!("{micro:06}"),
            "FF1" => format!("{}", micro / 100_000),
            "FF2" => format!("{:02}", micro / 10_000),
            "FF4" => format!("{:04}", micro / 100),
            "FF5" => format!("{:05}", micro / 10),
            "SSSS" | "SSSSS" => seconds.to_string(),
            "TZ" => {
                let z = zone.unwrap_or_default();
                if key == "TZ" {
                    z.to_owned()
                } else {
                    z.to_lowercase()
                }
            }
            "OF" | "TZH" | "TZM" => {
                let (sign, o) = (if offset < 0 { '-' } else { '+' }, offset.abs());
                let (h, m) = (o / 3600, o / 60 % 60);
                match upper.as_str() {
                    "TZH" => format!("{sign}{h:02}"),
                    "TZM" => format!("{m:02}"),
                    _ => {
                        let mut t = format!("{sign}{}", number(i64::from(h), 2));
                        if m != 0 {
                            t.push_str(&format!(":{m:02}"));
                        }
                        t
                    }
                }
            }
            "MONTH" => name(MONTHS[index(m - 1, 12)], 9),
            "MON" => cased(&MONTHS[index(m - 1, 12)][..3], key),
            "MM" => number(m, 2),
            "DAY" => name(DAYS[index(weekday, 7)], 9),
            "DY" => cased(&DAYS[index(weekday, 7)][..3], key),
            "DDD" => number(year_day, 3),
            "IDDD" => number(iso_day, 3),
            "DD" => number(d, 2),
            "D" => (weekday + 1).to_string(),
            "ID" => (if weekday == 0 { 7 } else { weekday }).to_string(),
            "WW" => number((year_day - 1) / 7 + 1, 2),
            "IW" => number((iso_day - 1) / 7 + 1, 2),
            "W" => ((d - 1) / 7 + 1).to_string(),
            "Q" => ((m - 1) / 3 + 1).to_string(),
            "CC" => match y {
                1.. => number((y + 99) / 100, 2),
                _ if marks.bare => (-(shown(y) + 99) / 100).to_string(),
                _ => format!("{:03}", -(shown(y) + 99) / 100),
            },
            "Y,YYY" => format!("{},{:03}", shown(y) / 1000, shown(y) % 1000),
            "YYYY" => number(shown(y), 4),
            "IYYY" => number(shown(iso_year), 4),
            "YYY" => year(y, 3),
            "IYY" => year(iso_year, 3),
            "YY" => year(y, 2),
            "IY" => year(iso_year, 2),
            "Y" => year(y, 1),
            "I" => year(iso_year, 1),
            "RM" => name(&roman(m), 4),
            // Day 0 is in 4714 BC.
            "J" => (z + 2_440_588).to_string(),
            _ => String::new(),
        };
        let numeric = s.ends_with(|c: char| c.is_ascii_digit());
        out.push_str(&s);
        if let (Some(upper), true) = (marks.ordinal, numeric) {
            out.push_str(ordinal(&s, upper));
        }
    }
    Value::Text(out)
}

fn index(n: i64, of: usize) -> usize {
    usize::try_from(n).map_or(0, |n| n.min(of - 1))
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum LeadingSign {
    None,
    Before,
    After,
}

/// What a number pattern asks for (PostgreSQL's NUMDesc).
#[derive(Debug)]
struct Form {
    before: usize,
    after: usize,
    /// The digits after V.
    shift: usize,
    locale_sign: LeadingSign,
    /// The digits before the S.
    sign_at: usize,
    /// Of the first and the last 0.
    zero_start: usize,
    zero_end: usize,
    zero: bool,
    decimal: bool,
    fill: bool,
    minus: bool,
    plus: bool,
    bracket: bool,
    shifted: bool,
    roman: bool,
    exponent: bool,
}

fn wrong(msg: &str) -> SqlError {
    SqlError::new(code::SYNTAX_ERROR, msg)
}

impl Form {
    fn of(parts: &[Part]) -> Result<Self> {
        let mut f = Form {
            before: 0,
            after: 0,
            shift: 0,
            locale_sign: LeadingSign::None,
            sign_at: 0,
            zero_start: 0,
            zero_end: 0,
            zero: false,
            decimal: false,
            fill: false,
            minus: false,
            plus: false,
            bracket: false,
            shifted: false,
            roman: false,
            exponent: false,
        };
        for p in parts {
            let Part::Key(k, _) = p else { continue };
            let k = k.to_uppercase();
            if f.exponent {
                return Err(wrong("\"EEEE\" must be the last pattern used"));
            }
            let signs = f.plus || f.minus || f.bracket;
            match k.as_str() {
                "9" | "0" if f.bracket => {
                    return Err(wrong(&format!("\"{k}\" must be ahead of \"PR\"")));
                }
                "9" if f.shifted => f.shift += 1,
                "9" if f.decimal => f.after += 1,
                "9" => f.before += 1,
                "0" => {
                    if !f.zero && !f.decimal {
                        f.zero = true;
                        f.zero_start = f.before + 1;
                    }
                    if f.decimal {
                        f.after += 1;
                    } else {
                        f.before += 1;
                    }
                    f.zero_end = f.before + f.after;
                }
                "." | "D" => {
                    if f.decimal {
                        return Err(wrong("multiple decimal points"));
                    }
                    if f.shifted {
                        return Err(wrong("cannot use \"V\" and decimal point together"));
                    }
                    f.decimal = true;
                }
                "FM" => f.fill = true,
                "S" => {
                    if f.locale_sign != LeadingSign::None {
                        return Err(wrong("cannot use \"S\" twice"));
                    }
                    if signs {
                        return Err(wrong(
                            "cannot use \"S\" and \"PL\"/\"MI\"/\"SG\"/\"PR\" together",
                        ));
                    }
                    if f.decimal {
                        f.locale_sign = LeadingSign::After;
                    } else {
                        f.locale_sign = LeadingSign::Before;
                        f.sign_at = f.before;
                    }
                }
                "MI" | "PL" | "SG" => {
                    if f.locale_sign != LeadingSign::None {
                        return Err(wrong(&format!("cannot use \"S\" and \"{k}\" together")));
                    }
                    f.minus |= k != "PL";
                    f.plus |= k != "MI";
                }
                "PR" => {
                    if f.locale_sign != LeadingSign::None || signs {
                        return Err(wrong(
                            "cannot use \"PR\" and \"S\"/\"PL\"/\"MI\"/\"SG\" together",
                        ));
                    }
                    f.bracket = true;
                }
                "RN" => {
                    if f.roman {
                        return Err(wrong("cannot use \"RN\" twice"));
                    }
                    f.roman = true;
                }
                "V" => {
                    if f.decimal {
                        return Err(wrong("cannot use \"V\" and decimal point together"));
                    }
                    f.shifted = true;
                }
                "EEEE" => {
                    let other = f.fill
                        || signs
                        || f.locale_sign != LeadingSign::None
                        || f.roman
                        || f.shifted;
                    if other {
                        return Err(wrong("\"EEEE\" is incompatible with other formats"));
                    }
                    f.exponent = true;
                }
                _ => {}
            }
        }
        let other = f.zero || f.decimal || f.shifted || f.plus || f.minus || f.bracket;
        if f.roman && (other || f.locale_sign != LeadingSign::None) {
            return Err(wrong("\"RN\" is incompatible with other formats"));
        }
        Ok(f)
    }
}

/// A number being written (PostgreSQL's NUMProc).
struct Digits {
    form: Form,
    negative: bool,
    /// Without its sign.
    number: Vec<u8>,
    /// Of `number`, the next to write.
    next: usize,
    /// With FM: the last that is not a zero without meaning.
    last: Option<usize>,
    /// How many digits of the pattern the number does not have.
    spaces: usize,
    /// The digits of the pattern done.
    done: usize,
    count: usize,
    sign_done: bool,
    /// The digit before was one of the number.
    in_number: bool,
    out: String,
}

impl Digits {
    fn new(mut form: Form, negative: bool, number: String, spaces: usize) -> Self {
        form.zero_start = form.zero_start.saturating_sub(1);
        let sign_done = if form.plus || form.minus {
            form.minus
        } else {
            if !negative && form.fill {
                form.bracket = false;
            }
            if form.locale_sign == LeadingSign::Before && form.before == form.sign_at {
                form.locale_sign = LeadingSign::After;
            }
            !negative && form.fill && form.locale_sign == LeadingSign::None
        };
        let number = number.into_bytes();
        let mut last = None;
        if form.fill
            && form.decimal
            && let Some(point) = number.iter().position(|&b| b == b'.')
        {
            let end = number.iter().rposition(|&b| b != b'0').unwrap_or(point);
            let mut end = end.max(point);
            if form.zero_end > spaces {
                end = end.max((form.zero_end - spaces).min(number.len() - 1));
            }
            last = Some(end);
        }
        let mut count = (form.after + form.before).saturating_sub(1);
        if !sign_done && spaces == 0 {
            count += 1;
        }
        Self {
            form,
            negative,
            number,
            next: 0,
            last,
            spaces,
            done: 0,
            count,
            sign_done,
            in_number: false,
            out: String::new(),
        }
    }

    /// FM left nothing after the point.
    fn ends_at_point(&self) -> bool {
        self.last.is_some_and(|l| self.number.get(l) == Some(&b'.'))
    }

    /// The 0 before the point of a number less than 1, where the pattern
    /// has a 9 (`.1`).
    fn hidden_zero(&self) -> bool {
        !self.form.zero
            && self.next == 0
            && self.number.first() == Some(&b'0')
            && self.form.after != 0
    }

    fn sign(&self) -> char {
        if self.negative { '-' } else { '+' }
    }

    /// Writes for a 9, 0, D or point of the pattern.
    fn digit(&mut self, zero_key: bool) {
        self.in_number = false;
        let at_zero = self.form.zero && self.form.zero_start == self.done;
        if !self.sign_done
            && (self.done >= self.spaces || at_zero)
            && (!self.hidden_zero() || self.ends_at_point())
        {
            if self.form.locale_sign != LeadingSign::None {
                if self.form.locale_sign == LeadingSign::Before {
                    self.out.push(self.sign());
                    self.sign_done = true;
                }
            } else {
                if self.form.bracket {
                    self.out.push(if self.negative { '<' } else { ' ' });
                } else if self.negative {
                    self.out.push('-');
                } else if !self.form.fill {
                    self.out.push(' ');
                }
                self.sign_done = true;
            }
        }
        if self.done < self.spaces {
            if self.form.zero && self.form.zero_start <= self.done {
                self.out.push('0');
                self.in_number = true;
            } else if !self.form.fill {
                self.out.push(' ');
            }
        } else {
            match self.number.get(self.next) {
                Some(b'.') => self.out.push('.'),
                Some(&d) => {
                    if self.last.is_some_and(|l| self.next > l) && !zero_key {
                        // a zero that FM drops
                    } else if self.hidden_zero() {
                        if !self.form.fill {
                            self.out.push(' ');
                        } else if self.ends_at_point() {
                            self.out.push('0');
                        }
                    } else {
                        self.out.push(char::from(d));
                        self.in_number = true;
                    }
                }
                None => {}
            }
            if self.next < self.number.len() {
                self.next += 1;
            }
        }
        let mut end = self.count + usize::from(self.spaces > 0) + usize::from(self.form.decimal);
        if self.last == Some(self.next) {
            end = self.done;
        }
        if self.done + 1 == end {
            if self.sign_done && self.form.bracket {
                self.out.push(if self.negative { '>' } else { ' ' });
            } else if self.form.locale_sign == LeadingSign::After {
                self.out.push(self.sign());
            }
        }
        self.done += 1;
    }

    fn write(mut self, parts: &[Part]) -> String {
        for p in parts {
            let k = match p {
                Part::Text(c) => {
                    self.out.push(*c);
                    continue;
                }
                Part::Key(k, _) => *k,
            };
            let fill = self.form.fill;
            match k {
                "9" | "0" | "." | "D" | "d" if !self.form.roman => self.digit(k == "0"),
                "," | "G" | "g" => match self.in_number {
                    true => self.out.push(','),
                    false if fill => {}
                    false => self.out.push(' '),
                },
                "L" | "l" => self.out.push(' '),
                "RN" | "rn" => {
                    let s = String::from_utf8_lossy(&self.number).into_owned();
                    let s = if k == "rn" { s.to_lowercase() } else { s };
                    self.out.push_str(&match fill {
                        true => s,
                        false => format!("{s:>15}"),
                    });
                }
                "TH" | "th" => {
                    let whole = !self.form.roman && !self.form.decimal && !self.negative;
                    if whole && self.number.first() != Some(&b'#') {
                        let s = String::from_utf8_lossy(&self.number);
                        self.out.push_str(ordinal(&s, k == "TH"));
                    }
                }
                "MI" | "mi" if self.negative => self.out.push('-'),
                "PL" | "pl" if !self.negative => self.out.push('+'),
                "MI" | "mi" | "PL" | "pl" if !fill => self.out.push(' '),
                "SG" | "sg" => self.out.push(self.sign()),
                _ => {}
            }
        }
        self.out
    }
}

/// `digits` (one of them, a point and the rest) and the exponent.
fn exponential(v: &Value, after: usize) -> Result<String> {
    let (negative, text) = match v {
        Value::Float8(f) => (f.is_sign_negative(), format!("{:.after$e}", f.abs())),
        Value::Numeric(n) => {
            let abs = n.abs().to_string();
            let digits: String = abs.chars().filter(|c| *c != '.').collect();
            let point = abs.find('.').unwrap_or(abs.len());
            let Some(first) = digits.find(|c| c != '0') else {
                return Ok(format!(" {:.after$}e+00", 0.0));
            };
            let mut exponent =
                i64::try_from(point).unwrap_or(0) - i64::try_from(first).unwrap_or(0) - 1;
            // d.ddd..., rounded as numbers are.
            let mantissa = format!("{}.{}0", &digits[first..=first], &digits[first + 1..]);
            let scale = i32::try_from(after).unwrap_or(i32::MAX);
            let mut m = Numeric::parse(&mantissa)
                .and_then(|m| m.round(scale))
                .map(|m| m.to_string())
                .map_err(SqlError::from)?;
            if m.starts_with("10") {
                exponent += 1;
                m = format!("{:.after$}", 1.0);
            }
            (n.to_string().starts_with('-'), format!("{m}e{exponent}"))
        }
        _ => return Err(SqlError::internal("to_char of other than a number")),
    };
    let (m, e) = text.split_once('e').unwrap_or((&text, "0"));
    let e: i64 = e.parse().unwrap_or(0);
    let sign = if negative { '-' } else { ' ' };
    let e_sign = if e < 0 { '-' } else { '+' };
    Ok(format!("{sign}{m}e{e_sign}{:02}", e.unsigned_abs()))
}

/// to_char() of a number, which is a float or a numeric.
pub fn number(v: &Value, pattern: &str) -> Result<Value> {
    if pattern.is_empty() {
        return Ok(Value::Text(String::new()));
    }
    let parts = parse(pattern, NUMBER_KEYS, false);
    let mut form = Form::of(&parts)?;
    let finite = match v {
        Value::Float8(f) => f.is_finite(),
        Value::Numeric(n) => n.is_finite(),
        _ => false,
    };
    if form.exponent {
        return Ok(Value::Text(match finite {
            true => exponential(v, form.after)?,
            // As much room as a number takes.
            false => format!(
                " {}.{}####",
                "#".repeat(form.before),
                "#".repeat(form.after)
            ),
        }));
    }
    if form.roman {
        let n = match v {
            Value::Float8(f) if finite => {
                Numeric::from_f64(f.round_ties_even()).map_err(SqlError::from)?
            }
            Value::Numeric(n) if finite => n.round(0).map_err(SqlError::from)?,
            _ => Numeric::zero(),
        };
        let text = match n.to_i64() {
            Ok(n @ 1..=3999) => roman(n),
            _ => "#".repeat(15),
        };
        return Ok(Value::Text(Digits::new(form, false, text, 0).write(&parts)));
    }
    let shift = i32::try_from(form.shift).unwrap_or(i32::MAX);
    form.before += form.shift;
    let text = match v {
        Value::Float8(f) => {
            let f = f * 10f64.powi(shift);
            // No more digits than a float has.
            let whole = format!("{:.0}", f.abs()).len();
            const DIGITS: usize = 15;
            if whole + form.after > DIGITS {
                form.after = DIGITS.saturating_sub(whole);
            }
            match f.is_infinite() {
                true => format!("{}Infinity", if f < 0.0 { "-" } else { "" }),
                false => format!("{:.*}", form.after, f),
            }
        }
        Value::Numeric(n) => {
            let by =
                Numeric::parse(&format!("1{}", "0".repeat(form.shift))).map_err(SqlError::from)?;
            let scale = i32::try_from(form.after).unwrap_or(i32::MAX);
            (n.mul(&by).and_then(|n| n.round(scale)))
                .map_err(SqlError::from)?
                .to_string()
        }
        _ => return Err(SqlError::internal("to_char of other than a number")),
    };
    let (negative, mut text) = match text.strip_prefix('-') {
        Some(t) => (true, t.to_owned()),
        None => (false, text),
    };
    let whole = text.find('.').unwrap_or(text.len());
    if whole > form.before {
        // It does not fit.
        text = format!("{}.{}", "#".repeat(form.before), "#".repeat(form.after));
    }
    let spaces = form.before.saturating_sub(whole);
    Ok(Value::Text(
        Digits::new(form, negative, text, spaces).write(&parts),
    ))
}
