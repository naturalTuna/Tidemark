//! Time zones: the system's tzdata files (TZif, RFC 8536) and POSIX TZ
//! strings.
//!
//! Instants are seconds since 1970-01-01 UTC and offsets seconds east of
//! UTC. The rules for local times that a change of the clocks skips or
//! repeats are PostgreSQL's (`DetermineTimeZoneOffset`).
//!
//! The zone of a session is that of its thread ([`current`]), as
//! PostgreSQL's is that of its process: a session runs on one thread and
//! enters its zone before each statement ([`enter`]).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use parking_lot::Mutex;

/// Where distributions keep tzdata.
const DIRECTORY: &str = "/usr/share/zoneinfo";

const DAY: i64 = 86_400;

/// The clock in force during some time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Clock {
    /// Seconds east of UTC.
    pub offset: i32,
    pub abbreviation: String,
}

/// A day of the year on which a rule changes the clocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RuleDay {
    /// `Jn`: day 1 to 365, February 29 never counted.
    Julian(i64),
    /// `n`: day 0 to 365, February 29 counted.
    Ordinal(i64),
    /// `Mm.w.d`: weekday d of week w of month m; week 5 is the last.
    Weekday { month: u32, week: i64, day: i64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RuleChange {
    day: RuleDay,
    /// Seconds after local midnight, by the clock in force before.
    time: i64,
}

/// A POSIX TZ string.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Rule {
    standard: Clock,
    /// The summer clock, and when it starts and ends.
    summer: Option<(Clock, RuleChange, RuleChange)>,
}

/// A change of the clocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Change {
    at: i64,
    before: i32,
    after: i32,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Zone {
    /// As SHOW TimeZone gives it.
    name: String,
    clocks: Vec<Clock>,
    /// The instants of the changes, ascending, and the clock (an index of
    /// `clocks`) from each on. Clock 0 is in force before the first.
    changes: Vec<(i64, usize)>,
    /// What holds after the last change; `None`: its clock stays.
    rule: Option<Rule>,
}

static UTC: LazyLock<Arc<Zone>> = LazyLock::new(|| Arc::new(Zone::fixed("UTC", 0, "UTC")));

/// The zones read from files, by name.
static CACHE: LazyLock<Mutex<HashMap<String, Arc<Zone>>>> = LazyLock::new(Mutex::default);

thread_local! {
    static CURRENT: RefCell<Arc<Zone>> = RefCell::new(utc());
    /// Whether text stored in the catalog is being read.
    static STORED: Cell<bool> = const { Cell::new(false) };
    static AMBIGUOUS: Cell<bool> = const { Cell::new(false) };
}

pub fn utc() -> Arc<Zone> {
    UTC.clone()
}

/// The zone of the session this thread runs.
pub fn current() -> Arc<Zone> {
    CURRENT.with_borrow(Arc::clone)
}

/// Makes `zone` the one of this thread until the guard is dropped.
pub fn enter(zone: Arc<Zone>) -> Entered {
    Entered(CURRENT.replace(zone))
}

/// Puts back the zone that was current before [`enter`].
#[must_use]
pub struct Entered(Arc<Zone>);

impl Drop for Entered {
    fn drop(&mut self) {
        CURRENT.set(self.0.clone());
    }
}

/// Until the guard is dropped, times written without a zone are UTC on this
/// thread: the expressions stored in the catalog (DEFAULT, CHECK, views)
/// mean the same in every session.
pub fn read_stored() -> Stored {
    Stored(STORED.replace(true))
}

#[must_use]
pub struct Stored(bool);

impl Drop for Stored {
    fn drop(&mut self) {
        STORED.set(self.0);
    }
}

/// What `f` returns, and whether it read a stored time without a zone that
/// means another instant in the session's zone.
pub fn ambiguous<T>(f: impl FnOnce() -> T) -> (T, bool) {
    let before = AMBIGUOUS.replace(false);
    let r = f();
    (r, AMBIGUOUS.replace(before))
}

/// The offset of a time written without a zone ([`Zone::offset_of_local`]).
pub fn offset_of_literal(local: i64) -> i32 {
    let offset = current().offset_of_local(local);
    if STORED.get() {
        AMBIGUOUS.set(AMBIGUOUS.get() || offset != 0);
        return 0;
    }
    offset
}

/// The zone a setting names: as [`find`], or a number of hours to the east.
pub fn setting(value: &str) -> Option<Arc<Zone>> {
    match value.trim().parse::<f64>() {
        Ok(hours) if hours.abs() <= 167.0 => Some(offset((hours * 3600.0) as i32)),
        Ok(_) => None,
        Err(_) => find(value),
    }
}

/// The zone called `name`: one of tzdata (in any case), or a POSIX TZ
/// string.
pub fn find(name: &str) -> Option<Arc<Zone>> {
    if matches!(name.to_ascii_uppercase().as_str(), "UTC" | "GMT") {
        // Without tzdata, too.
        return Some(if name.eq_ignore_ascii_case("utc") {
            utc()
        } else {
            Arc::new(Zone::fixed("GMT", 0, "GMT"))
        });
    }
    from_files(name).or_else(|| {
        let name = name.to_ascii_uppercase();
        let rule = Rule::parse(&name)?;
        Some(Arc::new(Zone {
            name,
            clocks: vec![rule.standard.clone()],
            changes: Vec::new(),
            rule: Some(rule),
        }))
    })
}

/// The zone `seconds` east of UTC, named as PostgreSQL names it
/// (`<+09>-09`).
pub fn offset(seconds: i32) -> Arc<Zone> {
    let (east, west) = (offset_text(seconds), offset_text(-seconds));
    // POSIX counts hours to the west.
    let name = format!("<{east}>{west}");
    Arc::new(Zone::fixed(&name, seconds, &east))
}

/// `+HH[:MM[:SS]]`
pub fn offset_text(seconds: i32) -> String {
    let s = seconds.unsigned_abs();
    let mut out = format!("{}{:02}", if seconds < 0 { '-' } else { '+' }, s / 3600);
    if !s.is_multiple_of(3600) {
        out.push_str(&format!(":{:02}", s / 60 % 60));
    }
    if !s.is_multiple_of(60) {
        out.push_str(&format!(":{:02}", s % 60));
    }
    out
}

fn from_files(name: &str) -> Option<Arc<Zone>> {
    let (path, name) = locate(Path::new(DIRECTORY), name)?;
    if let Some(z) = CACHE.lock().get(&name) {
        return Some(z.clone());
    }
    let zone = Arc::new(Zone::parse(&name, &std::fs::read(path).ok()?)?);
    CACHE.lock().insert(name, zone.clone());
    Some(zone)
}

/// The file of zone `name` in `dir` and the name as spelled there.
fn locate(dir: &Path, name: &str) -> Option<(PathBuf, String)> {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '-');
    let mut path = dir.to_owned();
    let mut spelled = String::new();
    for part in name.split('/') {
        // Leaves out `..`, too.
        if part.is_empty() || !part.chars().all(plain) {
            return None;
        }
        let found = if path.join(part).exists() {
            part.to_owned()
        } else {
            std::fs::read_dir(&path)
                .ok()?
                .filter_map(|e| e.ok()?.file_name().into_string().ok())
                .find(|n| n.eq_ignore_ascii_case(part))?
        };
        if !spelled.is_empty() {
            spelled.push('/');
        }
        spelled.push_str(&found);
        path.push(found);
    }
    path.is_file().then_some((path, spelled))
}

impl Zone {
    fn fixed(name: &str, offset: i32, abbreviation: &str) -> Self {
        Self {
            name: name.to_owned(),
            clocks: vec![Clock {
                offset,
                abbreviation: abbreviation.to_owned(),
            }],
            changes: Vec::new(),
            rule: None,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// The offset, if the clocks never change.
    pub fn fixed_offset(&self) -> Option<i32> {
        let no_rule = self.rule.as_ref().is_none_or(|r| r.summer.is_none());
        (self.changes.is_empty() && no_rule).then(|| self.clocks[0].offset)
    }

    /// The clock in force at instant `t`.
    pub fn at(&self, t: i64) -> &Clock {
        let n = self.changes.partition_point(|(at, _)| *at <= t);
        if n == self.changes.len()
            && let Some(r) = &self.rule
        {
            return r.at(t);
        }
        match n {
            0 => &self.clocks[0],
            n => &self.clocks[self.changes[n - 1].1],
        }
    }

    /// The offset of a local time, in seconds since 1970-01-01 of the local
    /// clock. One that the clocks skip is read by the clock before the
    /// change, one that they show twice by the clock after it.
    pub fn offset_of_local(&self, local: i64) -> i32 {
        let from = local - DAY;
        let Some(c) = self.next_change(from) else {
            return self.at(from).offset;
        };
        let before = local - i64::from(c.before);
        let after = local - i64::from(c.after);
        if before < c.at && after < c.at {
            c.before
        } else if before > c.at && after >= c.at {
            c.after
        } else if before > after {
            c.before
        } else {
            c.after
        }
    }

    /// The offset of the clock called `abbreviation` in this zone: the one
    /// of its latest use.
    pub fn abbreviation(&self, abbreviation: &str) -> Option<i32> {
        let of_rule = self.rule.iter().flat_map(|r| {
            let summer = r.summer.as_ref().map(|(c, ..)| c);
            [Some(&r.standard), summer].into_iter().flatten()
        });
        let of_changes = self.changes.iter().rev().map(|(_, i)| &self.clocks[*i]);
        of_rule
            .chain(of_changes)
            .chain(self.clocks.first())
            .find(|c| c.abbreviation.eq_ignore_ascii_case(abbreviation))
            .map(|c| c.offset)
    }

    /// The first change after instant `t`.
    fn next_change(&self, t: i64) -> Option<Change> {
        let n = self.changes.partition_point(|(at, _)| *at <= t);
        if let Some(&(at, clock)) = self.changes.get(n) {
            let before = match n {
                0 => 0,
                n => self.changes[n - 1].1,
            };
            return Some(Change {
                at,
                before: self.clocks[before].offset,
                after: self.clocks[clock].offset,
            });
        }
        self.rule.as_ref()?.next_change(t)
    }

    /// Reads a TZif file. `None`: not one, or one that counts leap seconds.
    fn parse(name: &str, data: &[u8]) -> Option<Self> {
        let (header, rest) = Header::read(data)?;
        // Version 1 has 32-bit times; the later ones repeat it with 64.
        let (header, rest, width) = if data[4] == 0 {
            (header, rest, 4)
        } else {
            let (h, r) = Header::read(rest.get(header.len(4)..)?)?;
            (h, r, 8)
        };
        if header.leaps != 0 || header.types == 0 {
            return None;
        }
        let (body, footer) = rest.split_at_checked(header.len(width))?;
        let (times, body) = body.split_at_checked(header.times * width)?;
        let (kinds, body) = body.split_at_checked(header.times)?;
        let (types, body) = body.split_at_checked(header.types * 6)?;
        let names = body.get(..header.chars)?;
        let clocks = types
            .as_chunks::<6>()
            .0
            .iter()
            .map(|t| {
                let (offset, rest) = t.split_first_chunk::<4>()?;
                let s = names.get(usize::from(rest[1])..)?;
                let end = s.iter().position(|b| *b == 0)?;
                Some(Clock {
                    offset: i32::from_be_bytes(*offset),
                    abbreviation: std::str::from_utf8(&s[..end]).ok()?.to_owned(),
                })
            })
            .collect::<Option<Vec<_>>>()?;
        let changes = times
            .chunks_exact(width)
            .zip(kinds)
            .map(|(t, kind)| {
                let at = match width {
                    4 => i64::from(i32::from_be_bytes(*t.first_chunk()?)),
                    _ => i64::from_be_bytes(*t.first_chunk()?),
                };
                (usize::from(*kind) < clocks.len()).then_some((at, usize::from(*kind)))
            })
            .collect::<Option<Vec<_>>>()?;
        if !changes.is_sorted_by_key(|c| c.0) {
            return None;
        }
        let rule = match std::str::from_utf8(footer).ok()?.trim_matches('\n') {
            "" => None,
            s => Some(Rule::parse(s)?),
        };
        Some(Self {
            name: name.to_owned(),
            clocks,
            changes,
            rule,
        })
    }
}

struct Header {
    is_ut: usize,
    is_std: usize,
    leaps: usize,
    times: usize,
    types: usize,
    chars: usize,
}

impl Header {
    fn read(data: &[u8]) -> Option<(Self, &[u8])> {
        let rest = data.strip_prefix(b"TZif")?.get(16..)?;
        let (counts, rest) = rest.split_at_checked(24)?;
        let n = |i: usize| {
            let c = counts[i * 4..].first_chunk()?;
            usize::try_from(u32::from_be_bytes(*c)).ok()
        };
        let h = Self {
            is_ut: n(0)?,
            is_std: n(1)?,
            leaps: n(2)?,
            times: n(3)?,
            types: n(4)?,
            chars: n(5)?,
        };
        Some((h, rest))
    }

    /// The bytes of the data block with times of `width` bytes.
    fn len(&self, width: usize) -> usize {
        self.times * (width + 1)
            + self.types * 6
            + self.chars
            + self.leaps * (width + 4)
            + self.is_std
            + self.is_ut
    }
}

impl Rule {
    /// `std offset [dst [offset] [,start[/time],end[/time]]]`
    fn parse(s: &str) -> Option<Self> {
        let mut p = Posix(s);
        // PostgreSQL takes an offset alone, too.
        let abbreviation = match s.starts_with(['+', '-']) {
            true => String::new(),
            false => p.name()?,
        };
        let standard = Clock {
            offset: i32::try_from(-p.time()?).ok()?,
            abbreviation,
        };
        if p.0.is_empty() {
            return Some(Self {
                standard,
                summer: None,
            });
        }
        let abbreviation = p.name()?;
        let offset = match p.0.starts_with([',', ';']) || p.0.is_empty() {
            true => standard.offset + 3600,
            false => i32::try_from(-p.time()?).ok()?,
        };
        if p.0.is_empty() {
            // The United States since 2007, as in PostgreSQL.
            p.0 = ",M3.2.0,M11.1.0";
        }
        let start = p.change()?;
        let end = p.change()?;
        let summer = Clock {
            offset,
            abbreviation,
        };
        p.0.is_empty().then_some(Self {
            standard,
            summer: Some((summer, start, end)),
        })
    }

    /// The changes in the years around instant `t`, ascending.
    fn around(&self, t: i64) -> Vec<(Change, &Clock)> {
        let Some((summer, start, end)) = &self.summer else {
            return Vec::new();
        };
        let (year, ..) = civil_from_days(t.div_euclid(DAY));
        let (std, dst) = (self.standard.offset, summer.offset);
        let mut all = Vec::with_capacity(6);
        for y in year - 1..=year + 1 {
            let change = |c: &RuleChange, before: i32, after: i32| Change {
                at: c.local(y) - i64::from(before),
                before,
                after,
            };
            all.push((change(start, std, dst), summer));
            all.push((change(end, dst, std), &self.standard));
        }
        all.sort_by_key(|(c, _)| c.at);
        all
    }

    fn at(&self, t: i64) -> &Clock {
        let all = self.around(t);
        let last = all.iter().rfind(|(c, _)| c.at <= t);
        last.map_or(&self.standard, |(_, clock)| clock)
    }

    fn next_change(&self, t: i64) -> Option<Change> {
        let mut all = self.around(t).into_iter().map(|(c, _)| c);
        all.find(|c| c.at > t)
    }
}

impl RuleChange {
    /// When it happens in year `y`, by the local clock before it.
    fn local(&self, y: i64) -> i64 {
        let first = days_from_civil(y, 1, 1);
        let leap = days_in_month(y, 2) == 29;
        let day = match self.day {
            RuleDay::Julian(n) => first + n - 1 + i64::from(leap && n >= 60),
            RuleDay::Ordinal(n) => first + n,
            RuleDay::Weekday { month, week, day } => {
                let first = days_from_civil(y, month, 1);
                // 1970-01-01 was a Thursday.
                let weekday = (first + 4).rem_euclid(7);
                let mut d = first + (day - weekday).rem_euclid(7) + (week - 1) * 7;
                if d >= first + i64::from(days_in_month(y, month)) {
                    d -= 7;
                }
                d
            }
        };
        day * DAY + self.time
    }
}

/// What is left to read of a POSIX TZ string.
struct Posix<'a>(&'a str);

impl Posix<'_> {
    fn take(&mut self, c: char) -> bool {
        let rest = self.0.strip_prefix(c);
        self.0 = rest.unwrap_or(self.0);
        rest.is_some()
    }

    fn name(&mut self) -> Option<String> {
        let (name, rest) = if let Some(s) = self.0.strip_prefix('<') {
            s.split_once('>')?
        } else {
            let end = self.0.find(|c: char| !c.is_ascii_alphabetic());
            self.0.split_at(end.unwrap_or(self.0.len()))
        };
        self.0 = rest;
        let ok = |c: char| c.is_ascii_alphanumeric() || matches!(c, '+' | '-');
        (name.len() >= 3 && name.chars().all(ok)).then(|| name.to_owned())
    }

    fn number(&mut self, max: i64) -> Option<i64> {
        let end = self.0.find(|c: char| !c.is_ascii_digit());
        let (digits, rest) = self.0.split_at(end.unwrap_or(self.0.len()));
        self.0 = rest;
        digits.parse().ok().filter(|n| *n <= max)
    }

    /// `[+-]hh[:mm[:ss]]` in seconds.
    fn time(&mut self) -> Option<i64> {
        let negative = self.take('-');
        if !negative {
            self.take('+');
        }
        let mut t = self.number(167)? * 3600;
        if self.take(':') {
            t += self.number(59)? * 60;
            if self.take(':') {
                t += self.number(60)?;
            }
        }
        Some(if negative { -t } else { t })
    }

    /// `,date[/time]`
    fn change(&mut self) -> Option<RuleChange> {
        if !self.take(',') && !self.take(';') {
            return None;
        }
        let day = if self.take('J') {
            RuleDay::Julian(self.number(365).filter(|n| *n > 0)?)
        } else if self.take('M') {
            let month = self.number(12).filter(|n| *n > 0)? as u32;
            let week = self.take('.').then(|| self.number(5))??;
            let day = self.take('.').then(|| self.number(6))??;
            if week == 0 {
                return None;
            }
            RuleDay::Weekday { month, week, day }
        } else {
            RuleDay::Ordinal(self.number(365)?)
        };
        let time = match self.take('/') {
            true => self.time()?,
            false => 2 * 3600,
        };
        Some(RuleChange { day, time })
    }
}

/// Days since 1970-01-01 of a proleptic Gregorian date (H. Hinnant).
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = i64::from((m + 9) % 12);
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

pub fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        4 | 6 | 9 | 11 => 30,
        2 if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        2 => 28,
        _ => 31,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(y: i64, m: u32, d: u32, h: i64, min: i64) -> i64 {
        days_from_civil(y, m, d) * DAY + h * 3600 + min * 60
    }

    /// A version 2 file with one 64-bit block.
    fn tzif(changes: &[(i64, u8)], clocks: &[(i32, u8)], names: &[u8], footer: &str) -> Vec<u8> {
        let header = |counts: [u32; 6]| {
            let mut h = b"TZif2".to_vec();
            h.resize(20, 0);
            counts.iter().for_each(|c| h.extend(c.to_be_bytes()));
            h
        };
        let mut out = header([0; 6]);
        let (times, types) = (changes.len() as u32, clocks.len() as u32);
        out.extend(header([0, 0, 0, times, types, names.len() as u32]));
        changes
            .iter()
            .for_each(|(t, _)| out.extend(t.to_be_bytes()));
        out.extend(changes.iter().map(|(_, k)| k));
        for (offset, name) in clocks {
            out.extend(offset.to_be_bytes());
            out.extend([0, *name]);
        }
        out.extend(names);
        out.extend(format!("\n{footer}\n").as_bytes());
        out
    }

    #[test]
    fn files() {
        let data = tzif(
            &[(1000, 1), (900_000, 2)],
            &[(30_472, 0), (30_600, 4), (32_400, 4)],
            b"LMT\0KST\0",
            "KST-9",
        );
        let z = Zone::parse("Test/Zone", &data).unwrap();
        assert_eq!(z.at(999).abbreviation, "LMT");
        assert_eq!(z.at(1000).offset, 30_600);
        assert_eq!(z.at(i64::MAX / 2_000_000).offset, 32_400);
        assert_eq!(z.fixed_offset(), None);
        assert_eq!(z.abbreviation("kst"), Some(32_400), "the latest");
        assert_eq!(z.abbreviation("LMT"), Some(30_472));
        assert_eq!(z.abbreviation("EST"), None);
        for cut in 0..data.len() - 8 {
            assert_eq!(Zone::parse("", &data[..cut]), None, "{cut}");
        }
        let unsorted = tzif(&[(5, 0), (4, 0)], &[(0, 0)], b"UTC\0", "");
        assert_eq!(Zone::parse("", &unsorted), None);
        let no_clock = tzif(&[(5, 1)], &[(0, 0)], b"UTC\0", "");
        assert_eq!(Zone::parse("", &no_clock), None);
    }

    #[test]
    fn rules() {
        let z = find("EST5EDT4,M3.2.0/2,M11.1.0").unwrap();
        // 2026: March 8 and November 1.
        let (spring, fall) = (at(2026, 3, 8, 7, 0), at(2026, 11, 1, 6, 0));
        assert_eq!(z.at(spring - 1).abbreviation, "EST");
        assert_eq!(z.at(spring).offset, -4 * 3600);
        assert_eq!(z.at(fall - 1).offset, -4 * 3600);
        assert_eq!(z.at(fall).offset, -5 * 3600);
        let local = |m, d, h, min| z.offset_of_local(at(2026, m, d, h, min)) / 3600;
        assert_eq!(local(3, 8, 1, 59), -5);
        assert_eq!(local(3, 8, 2, 30), -5, "skipped: the clock before");
        assert_eq!(local(3, 8, 3, 0), -4);
        assert_eq!(local(11, 1, 0, 59), -4);
        assert_eq!(local(11, 1, 1, 30), -5, "shown twice: the clock after");
        assert_eq!(local(11, 1, 2, 0), -5);
        // The southern summer spans the new year.
        let z = find("<+1030>-10:30<+11>-11,M10.1.0,M4.1.0").unwrap();
        assert_eq!(z.at(at(2026, 1, 1, 0, 0)).offset, 11 * 3600);
        assert_eq!(z.at(at(2026, 7, 1, 0, 0)).offset, 37_800);
        // Days of the year: J60 is March 1 always, 59 only in some years.
        let day = |day, y| RuleChange { day, time: 0 }.local(y) / DAY;
        assert_eq!(day(RuleDay::Julian(60), 2024), days_from_civil(2024, 3, 1));
        assert_eq!(day(RuleDay::Julian(60), 2025), days_from_civil(2025, 3, 1));
        assert_eq!(
            day(RuleDay::Ordinal(59), 2024),
            days_from_civil(2024, 2, 29)
        );
        for bad in [
            "",
            "EST",
            "E5",
            "EST5EDT,M3.2.0",
            "EST5EDT,M13.1.0,M1.1.0",
            "EST5x",
            "<EST5",
        ] {
            assert_eq!(Rule::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn names() {
        assert_eq!(find("utc").unwrap().name(), "UTC");
        assert_eq!(find("Gmt").unwrap().fixed_offset(), Some(0));
        for bad in [
            "../../../etc/passwd",
            "/etc/passwd",
            "Asia/",
            "Asia",
            "No/Such",
            "",
            "tzdata.zi",
        ] {
            assert!(find(bad).is_none(), "{bad}");
        }
        // West, as POSIX has it; and a number of hours east.
        assert_eq!(find("+09").unwrap().fixed_offset(), Some(-32_400));
        assert_eq!(setting("+09").unwrap().fixed_offset(), Some(32_400));
        assert_eq!(setting("-3.5").unwrap().name(), "<-03:30>+03:30");
        assert!(setting("nan").is_none() && setting("168").is_none());
        assert_eq!(find("foo+3").unwrap().name(), "FOO+3");
        assert_eq!(offset(32_400).name(), "<+09>-09");
        assert_eq!(offset(-12_600).name(), "<-03:30>+03:30");
        assert_eq!(Rule::parse("<+09>-09").unwrap().standard.offset, 32_400);
        assert_eq!(offset_text(30_472), "+08:27:52");
    }

    #[test]
    fn the_zone_of_a_thread() {
        assert_eq!(current().name(), "UTC");
        {
            let _outer = enter(offset(3600));
            {
                let _inner = enter(offset(7200));
                assert_eq!(current().fixed_offset(), Some(7200));
            }
            assert_eq!(current().fixed_offset(), Some(3600));
        }
        assert_eq!(current().name(), "UTC");
    }

    #[test]
    fn stored_text_is_utc() {
        let _zone = enter(offset(3600));
        assert_eq!(offset_of_literal(0), 3600);
        let (offset, ambiguous_) = ambiguous(|| {
            let _stored = read_stored();
            offset_of_literal(0)
        });
        assert_eq!((offset, ambiguous_), (0, true));
        assert_eq!(ambiguous(|| offset_of_literal(0)), (3600, false));
        let _zone = enter(utc());
        let read = || {
            let _stored = read_stored();
            offset_of_literal(0)
        };
        assert_eq!(ambiguous(read), (0, false));
    }

    #[test]
    fn system_files() {
        if !Path::new(DIRECTORY).join("Asia/Seoul").exists() {
            eprintln!("skipped: no tzdata");
            return;
        }
        let z = find("asia/SEOUL").unwrap();
        assert_eq!(z.name(), "Asia/Seoul");
        assert!(Arc::ptr_eq(&z, &find("Asia/Seoul").unwrap()));
        assert_eq!(z.at(at(2026, 1, 1, 0, 0)).offset, 32_400);
        assert_eq!(z.at(at(1988, 7, 1, 0, 0)).offset, 36_000);
        let z = find("America/New_York").unwrap();
        assert_eq!(z.at(at(2050, 7, 1, 0, 0)).abbreviation, "EDT");
        assert_eq!(z.at(at(2050, 1, 1, 0, 0)).abbreviation, "EST");
    }
}
