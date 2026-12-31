//! Session settings for SET / SHOW / RESET (DESIGN r15): a fixed list of
//! PostgreSQL parameters. Settings take effect immediately and are not
//! undone by ROLLBACK (unlike PostgreSQL). SET LOCAL lasts until the
//! transaction ends.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use super::error::{Result, SqlError, code};
use super::spill::{Limits, MIN_WORK_MEM};
use crate::txn::Isolation;
use crate::types::zone::{self, Zone};

/// What the server reports as its version.
pub const SERVER_VERSION: &str = "18.0";

/// `version()`.
pub fn version_string() -> String {
    format!(
        "PostgreSQL {SERVER_VERSION} (tidemark {})",
        env!("CARGO_PKG_VERSION")
    )
}

/// One setting of the server (tm_settings).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerSetting {
    pub name: &'static str,
    /// The value in effect.
    pub value: String,
    pub default: String,
    /// Whether a change takes effect at a reload (else at a restart).
    pub reload: bool,
    /// Changed in the configuration, waiting for a restart.
    pub pending_restart: bool,
}

/// One session's settings.
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub application_name: String,
    /// `None`: wait forever.
    pub lock_timeout: Option<Duration>,
    pub deadlock_timeout: Duration,
    /// `None`: no timeout.
    pub statement_timeout: Option<Duration>,
    /// How long the session may sit idle in an open transaction before
    /// its connection is closed (`None`: forever).
    pub idle_in_transaction_session_timeout: Option<Duration>,
    pub default_isolation: Isolation,
    pub default_read_only: bool,
    pub extra_float_digits: i32,
    pub search_path: String,
    /// The second half of DateStyle (MDY, DMY, YMD); output is always ISO.
    pub date_order: String,
    pub time_zone: Arc<Zone>,
    /// Bytes of memory from which on a statement uses the disk.
    pub work_mem: usize,
    /// Parameters this session has SET: a reload of the server's settings
    /// does not change them.
    explicit: BTreeSet<&'static str>,
}

impl Settings {
    pub fn new(lock_timeout: Option<Duration>, deadlock_timeout: Duration) -> Self {
        Self {
            application_name: String::new(),
            lock_timeout,
            deadlock_timeout,
            statement_timeout: None,
            idle_in_transaction_session_timeout: None,
            default_isolation: Isolation::ReadCommitted,
            default_read_only: false,
            extra_float_digits: 1,
            search_path: "\"$user\", public".to_owned(),
            date_order: "MDY".to_owned(),
            time_zone: zone::utc(),
            work_mem: Limits::default().work_mem,
            explicit: BTreeSet::new(),
        }
    }

    /// Takes the server's new defaults for what the session has not SET.
    pub fn adopt(&mut self, defaults: &Settings) {
        let own = |n: &str| self.explicit.contains(n);
        if !own("TimeZone") {
            self.time_zone = defaults.time_zone.clone();
        }
        if !own("work_mem") {
            self.work_mem = defaults.work_mem;
        }
        let (lock, statement, idle) = (
            own("lock_timeout"),
            own("statement_timeout"),
            own("idle_in_transaction_session_timeout"),
        );
        self.deadlock_timeout = defaults.deadlock_timeout;
        if !lock {
            self.lock_timeout = defaults.lock_timeout;
        }
        if !statement {
            self.statement_timeout = defaults.statement_timeout;
        }
        if !idle {
            self.idle_in_transaction_session_timeout = defaults.idle_in_transaction_session_timeout;
        }
    }
}

/// A parameter whose change is reported to the client (ParameterStatus,
/// PostgreSQL's GUC_REPORT).
pub fn is_reported(name: &str) -> bool {
    matches!(
        name,
        "application_name"
            | "client_encoding"
            | "DateStyle"
            | "TimeZone"
            | "default_transaction_read_only"
    )
}

/// The parameters SET, SHOW and RESET know, as SHOW ALL describes them.
const PARAMETERS: &[(&str, &str)] = &[
    (
        "application_name",
        "Name of the client application, shown in pg_stat_activity.",
    ),
    ("client_encoding", "Character encoding of the client."),
    ("DateStyle", "Display format of dates and times."),
    (
        "deadlock_timeout",
        "Time a lock wait lasts before deadlocks are looked for.",
    ),
    (
        "default_transaction_isolation",
        "Isolation level of new transactions.",
    ),
    (
        "default_transaction_read_only",
        "Whether new transactions refuse to write.",
    ),
    (
        "extra_float_digits",
        "Accepted for clients; floats always print their shortest exact form.",
    ),
    (
        "idle_in_transaction_session_timeout",
        "Time a session may be idle in a transaction before it is closed (0: no limit).",
    ),
    (
        "integer_datetimes",
        "Whether dates and times are stored as integers.",
    ),
    ("IntervalStyle", "Display format of intervals."),
    ("is_superuser", "Whether the user is a superuser."),
    ("jit", "Accepted for clients; nothing is compiled."),
    ("lock_timeout", "Longest wait for a lock (0: no limit)."),
    ("max_connections", "Most connections at a time."),
    ("max_identifier_length", "Longest name, in bytes."),
    ("max_index_keys", "Most columns of an index."),
    ("search_path", "Accepted for clients; there are no schemas."),
    ("server_encoding", "Character encoding of the database."),
    (
        "server_version",
        "The PostgreSQL version the server behaves as.",
    ),
    ("server_version_num", "The same version as a number."),
    (
        "standard_conforming_strings",
        "Whether backslashes in '...' are ordinary characters.",
    ),
    (
        "statement_timeout",
        "Longest time a statement may run (0: no limit).",
    ),
    ("TimeZone", "Time zone of the session."),
    (
        "transaction_isolation",
        "Isolation level of the current transaction.",
    ),
    (
        "transaction_read_only",
        "Whether the current transaction refuses to write.",
    ),
    (
        "work_mem",
        "Memory a statement uses before its sorts and hash tables go to disk.",
    ),
];

/// The canonical spelling of parameter `name` (case-insensitive), or
/// 42704.
pub fn canonical_name(name: &str) -> Result<&'static str> {
    PARAMETERS
        .iter()
        .map(|(n, _)| *n)
        .find(|n| n.eq_ignore_ascii_case(name))
        .ok_or_else(|| {
            SqlError::new(
                code::UNDEFINED_OBJECT,
                format!("unrecognized configuration parameter \"{name}\""),
            )
        })
}

/// A parameter's value as pg_settings shows it, its type, and its unit.
pub fn describe(name: &str, shown: &str) -> (String, &'static str, Option<&'static str>) {
    if name.ends_with("_timeout") {
        // What `format_ms` wrote is always read back.
        let ms = parse_ms(name, shown).map_or(0, |d| d.as_millis());
        return (ms.to_string(), "integer", Some("ms"));
    }
    if name == "work_mem" {
        let kb = parse_kb(name, shown).unwrap_or_default();
        return (kb.to_string(), "integer", Some("kB"));
    }
    let kind = match shown {
        "on" | "off" => "bool",
        s if s.parse::<i64>().is_ok() => "integer",
        _ => "string",
    };
    (shown.to_owned(), kind, None)
}

/// Whether SET may change parameter `name`.
pub fn can_set(name: &str) -> bool {
    !matches!(
        name,
        "deadlock_timeout"
            | "integer_datetimes"
            | "is_superuser"
            | "max_connections"
            | "max_identifier_length"
            | "max_index_keys"
            | "server_encoding"
            | "server_version"
            | "server_version_num"
            | "standard_conforming_strings"
            | "transaction_isolation"
            | "transaction_read_only"
    )
}

fn invalid(name: &str, value: &str) -> SqlError {
    SqlError::new(
        code::INVALID_PARAMETER_VALUE,
        format!("invalid value for parameter \"{name}\": \"{value}\""),
    )
}

fn cannot_change(name: &str) -> SqlError {
    SqlError::new(
        code::CANT_CHANGE_RUNTIME_PARAM,
        format!("parameter \"{name}\" cannot be changed now"),
    )
}

/// Parses an isolation level name as SET default_transaction_isolation
/// takes it.
pub fn parse_isolation(v: &str) -> Option<Isolation> {
    match v.to_ascii_lowercase().as_str() {
        "read committed" | "read uncommitted" => Some(Isolation::ReadCommitted),
        "repeatable read" => Some(Isolation::SnapshotIsolation),
        _ => None,
    }
}

pub fn isolation_name(i: Isolation) -> &'static str {
    match i {
        Isolation::ReadCommitted => "read committed",
        Isolation::SnapshotIsolation => "repeatable read",
    }
}

fn parse_bool(v: &str) -> Option<bool> {
    match v.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "yes" | "1" => Some(true),
        "off" | "false" | "no" | "0" => Some(false),
        _ => None,
    }
}

fn on_off(on: bool) -> String {
    if on { "on" } else { "off" }.to_owned()
}

/// The version as current_setting('server_version_num') gives it.
const SERVER_VERSION_NUM: &str = "180000";

/// The modes of the open transaction, which SHOW and current_setting()
/// tell.
#[derive(Debug, Clone, Copy)]
pub struct Current {
    pub isolation: Isolation,
    pub read_only: bool,
}

impl Current {
    pub fn of(t: &crate::txn::Transaction) -> Self {
        Self {
            isolation: t.isolation(),
            read_only: t.read_only(),
        }
    }
}

/// A duration as PostgreSQL shows it: the largest unit that divides it.
pub fn format_ms(d: Option<Duration>) -> String {
    let Some(d) = d else {
        return "0".to_owned();
    };
    let ms = d.as_millis();
    for (unit, n) in [
        ("d", 86_400_000),
        ("h", 3_600_000),
        ("min", 60_000),
        ("s", 1000),
    ] {
        if ms % n == 0 {
            return format!("{}{unit}", ms / n);
        }
    }
    format!("{ms}ms")
}

/// A time setting: a bare number is milliseconds.
fn parse_ms(name: &str, v: &str) -> Result<Duration> {
    let v = v.trim();
    let end = v.find(|c: char| !c.is_ascii_digit()).unwrap_or(v.len());
    let n: u64 = v[..end].parse().map_err(|_| invalid(name, v))?;
    let ms = match v[end..].trim() {
        "" | "ms" => Some(n),
        "s" => n.checked_mul(1000),
        "min" => n.checked_mul(60_000),
        "h" => n.checked_mul(3_600_000),
        "d" => n.checked_mul(86_400_000),
        _ => None,
    };
    ms.map(Duration::from_millis)
        .ok_or_else(|| invalid(name, v))
}

/// A memory setting as PostgreSQL shows it.
fn format_kb(bytes: usize) -> String {
    let kb = bytes >> 10;
    match kb {
        _ if kb.is_multiple_of(1 << 20) => format!("{}GB", kb >> 20),
        _ if kb.is_multiple_of(1 << 10) => format!("{}MB", kb >> 10),
        _ => format!("{kb}kB"),
    }
}

/// The kilobytes of a memory setting: a bare number is that.
fn parse_kb(name: &str, v: &str) -> Result<usize> {
    let v = v.trim();
    let end = v.find(|c: char| !c.is_ascii_digit()).unwrap_or(v.len());
    let n: usize = v[..end].parse().map_err(|_| invalid(name, v))?;
    let kb = match v[end..].trim() {
        "B" => Some(n >> 10),
        "" | "kB" => Some(n),
        "MB" => n.checked_mul(1 << 10),
        "GB" => n.checked_mul(1 << 20),
        "TB" => n.checked_mul(1 << 30),
        _ => None,
    };
    kb.filter(|kb| kb.checked_mul(1 << 10).is_some())
        .ok_or_else(|| invalid(name, v))
}

/// The settings of a transaction that ran SET LOCAL.
#[derive(Debug)]
pub struct LocalSettings {
    /// What the session goes back to when the transaction ends.
    base: Settings,
    /// In the order they were set.
    overrides: Vec<Override>,
}

#[derive(Debug)]
struct Override {
    name: &'static str,
    value: Option<String>,
    /// The number of savepoints open when it was set.
    depth: usize,
}

impl LocalSettings {
    pub fn new(base: Settings) -> Self {
        Self {
            base,
            overrides: Vec::new(),
        }
    }

    pub fn into_base(self) -> Settings {
        self.base
    }

    /// The settings in effect.
    fn effective(&self, defaults: &Settings) -> Result<Settings> {
        let mut s = self.base.clone();
        for o in &self.overrides {
            s.set(o.name, o.value.as_deref(), defaults)?;
        }
        Ok(s)
    }

    /// SET LOCAL with `depth` savepoints open.
    pub fn set_local(
        &mut self,
        name: &str,
        value: Option<&str>,
        depth: usize,
        defaults: &Settings,
    ) -> Result<Settings> {
        // Checked first: an invalid value must not stay.
        let name = self.base.clone().set(name, value, defaults)?;
        self.overrides.push(Override {
            name,
            value: value.map(str::to_owned),
            depth,
        });
        self.effective(defaults)
    }

    /// SET or RESET, which also ends what SET LOCAL did to the parameter.
    pub fn set(
        &mut self,
        name: &str,
        value: Option<&str>,
        defaults: &Settings,
    ) -> Result<Settings> {
        let name = self.base.set(name, value, defaults)?;
        self.overrides.retain(|o| o.name != name);
        self.effective(defaults)
    }

    /// Undoes the SET LOCALs since the savepoint that ROLLBACK TO went back
    /// to; `depth` savepoints are open, with that one.
    pub fn roll_back(&mut self, depth: usize, defaults: &Settings) -> Result<Settings> {
        self.overrides.retain(|o| o.depth < depth);
        self.effective(defaults)
    }

    /// RELEASE left `depth` savepoints open.
    pub fn release(&mut self, depth: usize) {
        for o in &mut self.overrides {
            o.depth = o.depth.min(depth);
        }
    }

    pub fn adopt(&mut self, defaults: &Settings) {
        self.base.adopt(defaults);
    }
}

impl Settings {
    /// The name, value and description of every parameter (SHOW ALL).
    pub fn show_all(
        &self,
        current: Option<Current>,
        max_connections: usize,
    ) -> Result<Vec<[String; 3]>> {
        PARAMETERS
            .iter()
            .map(|(n, description)| {
                let (n, v) = self.show(n, current, max_connections)?;
                Ok([n.to_owned(), v, (*description).to_owned()])
            })
            .collect()
    }

    /// SET `name` = `value` (`None`: DEFAULT / RESET to `defaults`).
    /// Returns the parameter's canonical name.
    pub fn set(
        &mut self,
        name: &str,
        value: Option<&str>,
        defaults: &Settings,
    ) -> Result<&'static str> {
        let name = self.apply(name, value, defaults)?;
        match value {
            Some(_) => self.explicit.insert(name),
            None => self.explicit.remove(name),
        };
        Ok(name)
    }

    fn apply(
        &mut self,
        name: &str,
        value: Option<&str>,
        defaults: &Settings,
    ) -> Result<&'static str> {
        let name = canonical_name(name)?;
        let Some(v) = value else {
            match name {
                "application_name" => self.application_name = defaults.application_name.clone(),
                "lock_timeout" => self.lock_timeout = defaults.lock_timeout,
                "default_transaction_isolation" => {
                    self.default_isolation = defaults.default_isolation;
                }
                "default_transaction_read_only" => {
                    self.default_read_only = defaults.default_read_only;
                }
                "extra_float_digits" => self.extra_float_digits = defaults.extra_float_digits,
                "search_path" => self.search_path = defaults.search_path.clone(),
                "DateStyle" => self.date_order = defaults.date_order.clone(),
                "statement_timeout" => self.statement_timeout = defaults.statement_timeout,
                "idle_in_transaction_session_timeout" => {
                    self.idle_in_transaction_session_timeout =
                        defaults.idle_in_transaction_session_timeout;
                }
                "TimeZone" => self.time_zone = defaults.time_zone.clone(),
                "work_mem" => self.work_mem = defaults.work_mem,
                "client_encoding" | "IntervalStyle" => {}
                _ => return Err(cannot_change(name)),
            }
            return Ok(name);
        };
        match name {
            "application_name" => self.application_name = v.to_owned(),
            "lock_timeout" => {
                let d = parse_ms(name, v)?;
                self.lock_timeout = (!d.is_zero()).then_some(d);
            }
            "statement_timeout" => {
                let d = parse_ms(name, v)?;
                self.statement_timeout = (!d.is_zero()).then_some(d);
            }
            "idle_in_transaction_session_timeout" => {
                let d = parse_ms(name, v)?;
                self.idle_in_transaction_session_timeout = (!d.is_zero()).then_some(d);
            }
            "default_transaction_isolation" => {
                self.default_isolation = parse_isolation(v).ok_or_else(|| invalid(name, v))?;
            }
            "default_transaction_read_only" => {
                self.default_read_only = parse_bool(v).ok_or_else(|| invalid(name, v))?;
            }
            "extra_float_digits" => {
                self.extra_float_digits = v
                    .trim()
                    .parse()
                    .ok()
                    .filter(|d| (-15..=3).contains(d))
                    .ok_or_else(|| invalid(name, v))?;
            }
            "search_path" => self.search_path = v.to_owned(),
            "work_mem" => {
                let bytes = parse_kb(name, v)? << 10;
                if bytes < MIN_WORK_MEM {
                    return Err(SqlError::new(
                        code::INVALID_PARAMETER_VALUE,
                        format!(
                            "{} kB is outside the valid range for parameter \"work_mem\" (at least {} kB)",
                            bytes >> 10,
                            MIN_WORK_MEM >> 10
                        ),
                    ));
                }
                self.work_mem = bytes;
            }
            "client_encoding" => {
                // PostgreSQL ignores all but letters and digits, too: some
                // clients (asyncpg) send the name in quotes.
                let mut norm: String = v.chars().filter(char::is_ascii_alphanumeric).collect();
                norm.make_ascii_lowercase();
                if norm != "utf8" && norm != "unicode" {
                    return Err(invalid(name, v));
                }
            }
            "TimeZone" => {
                self.time_zone = zone::setting(v).ok_or_else(|| invalid(name, v))?;
            }
            "DateStyle" => {
                let mut order = None;
                for part in v.split(',').map(|p| p.trim().to_ascii_uppercase()) {
                    match part.as_str() {
                        "ISO" => {}
                        "MDY" | "DMY" | "YMD" => order = Some(part),
                        "US" | "NONEURO" | "NONEUROPEAN" => order = Some("MDY".to_owned()),
                        "EURO" | "EUROPEAN" => order = Some("DMY".to_owned()),
                        _ => return Err(invalid(name, v)),
                    }
                }
                if let Some(o) = order {
                    self.date_order = o;
                }
            }
            "IntervalStyle" => {
                if !v.eq_ignore_ascii_case("postgres") {
                    return Err(invalid(name, v));
                }
            }
            // asyncpg turns it off around its questions about types.
            "jit" => {
                parse_bool(v).ok_or_else(|| invalid(name, v))?;
            }
            _ => return Err(cannot_change(name)),
        }
        Ok(name)
    }

    /// SHOW `name` (`current`: the open transaction's modes, if any). Returns the canonical name and the value.
    pub fn show(
        &self,
        name: &str,
        current: Option<Current>,
        max_connections: usize,
    ) -> Result<(&'static str, String)> {
        let name = canonical_name(name)?;
        let v = match name {
            "application_name" => self.application_name.clone(),
            "client_encoding" | "server_encoding" => "UTF8".to_owned(),
            "DateStyle" => format!("ISO, {}", self.date_order),
            "deadlock_timeout" => format_ms(Some(self.deadlock_timeout)),
            "default_transaction_isolation" => isolation_name(self.default_isolation).to_owned(),
            "extra_float_digits" => self.extra_float_digits.to_string(),
            "jit" => "off".to_owned(),
            "integer_datetimes" | "is_superuser" | "standard_conforming_strings" => "on".to_owned(),
            "IntervalStyle" => "postgres".to_owned(),
            "lock_timeout" => format_ms(self.lock_timeout),
            "max_connections" => max_connections.to_string(),
            "search_path" => self.search_path.clone(),
            "server_version" => SERVER_VERSION.to_owned(),
            "statement_timeout" => format_ms(self.statement_timeout),
            "idle_in_transaction_session_timeout" => {
                format_ms(self.idle_in_transaction_session_timeout)
            }
            "TimeZone" => self.time_zone.name().to_owned(),
            "work_mem" => format_kb(self.work_mem),
            "server_version_num" => SERVER_VERSION_NUM.to_owned(),
            "max_identifier_length" => "63".to_owned(),
            "max_index_keys" => "32".to_owned(),
            "default_transaction_read_only" => on_off(self.default_read_only),
            "transaction_read_only" => {
                on_off(current.map_or(self.default_read_only, |c| c.read_only))
            }
            "transaction_isolation" => {
                isolation_name(current.map_or(self.default_isolation, |c| c.isolation)).to_owned()
            }
            _ => return Err(SqlError::internal("parameter without a value")),
        };
        Ok((name, v))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_show_reset() {
        let d = Settings::new(None, Duration::from_secs(1));
        let mut s = d.clone();
        assert_eq!(
            s.set("LOCK_TIMEOUT", Some("1500"), &d).unwrap(),
            "lock_timeout"
        );
        assert_eq!(s.show("lock_timeout", None, 100).unwrap().1, "1500ms");
        s.set("lock_timeout", Some("2min"), &d).unwrap();
        assert_eq!(s.show("lock_timeout", None, 100).unwrap().1, "2min");
        s.set("lock_timeout", None, &d).unwrap();
        assert_eq!(s.show("lock_timeout", None, 100).unwrap().1, "0");
        s.set("datestyle", Some("ISO, DMY"), &d).unwrap();
        assert_eq!(
            s.show("DateStyle", None, 100).unwrap(),
            ("DateStyle", "ISO, DMY".into())
        );
        s.set("client_encoding", Some("utf-8"), &d).unwrap();
        s.set("timezone", Some("9"), &d).unwrap();
        assert_eq!(s.show("TimeZone", None, 100).unwrap().1, "<+09>-09");
        s.set("timezone", None, &d).unwrap();
        assert_eq!(s.show("TimeZone", None, 100).unwrap().1, "UTC");
        s.set("default_transaction_isolation", Some("repeatable read"), &d)
            .unwrap();
        let rc = Current {
            isolation: Isolation::ReadCommitted,
            read_only: true,
        };
        s.set("client_encoding", Some("'utf-8'"), &d).unwrap();
        assert_eq!(
            s.show("transaction_read_only", Some(rc), 100).unwrap().1,
            "on"
        );
        assert_eq!(
            s.show("transaction_isolation", None, 100).unwrap().1,
            "repeatable read"
        );
        assert_eq!(
            s.show("transaction_isolation", Some(rc), 100).unwrap().1,
            "read committed"
        );
        s.set("statement_timeout", Some("30s"), &d).unwrap();
        assert_eq!(s.statement_timeout, Some(Duration::from_secs(30)));
        assert_eq!(s.show("statement_timeout", None, 100).unwrap().1, "30s");
        s.set("statement_timeout", Some("0"), &d).unwrap();
        assert_eq!(s.statement_timeout, None);
        assert_eq!(format_ms(Some(Duration::from_secs(1))), "1s");
        for (v, shown) in [("64", "64kB"), ("2048", "2MB"), (" 3 GB", "3GB")] {
            s.set("work_mem", Some(v), &d).unwrap();
            assert_eq!(s.show("work_mem", None, 100).unwrap().1, shown);
        }
        assert_eq!(s.work_mem, 3 << 30);
        assert_eq!(
            describe("work_mem", "2MB"),
            ("2048".into(), "integer", Some("kB"))
        );
        s.set("work_mem", None, &d).unwrap();
        assert_eq!(s.show("work_mem", None, 100).unwrap().1, "32MB");
    }

    #[test]
    fn new_defaults_leave_what_the_session_set() {
        let secs = |n| Some(Duration::from_secs(n));
        let mut d = Settings::new(None, Duration::from_secs(1));
        let mut s = d.clone();
        // SET to the default's own value counts as set.
        s.set("lock_timeout", Some("0"), &d).unwrap();
        s.set("statement_timeout", Some("5s"), &d).unwrap();
        s.set("statement_timeout", None, &d).unwrap();
        d.lock_timeout = secs(7);
        d.statement_timeout = secs(8);
        d.idle_in_transaction_session_timeout = secs(9);
        d.deadlock_timeout = Duration::from_secs(2);
        d.work_mem = 1 << 20;
        s.adopt(&d);
        assert_eq!(s.lock_timeout, None);
        assert_eq!(s.statement_timeout, secs(8));
        assert_eq!(s.idle_in_transaction_session_timeout, secs(9));
        assert_eq!(s.deadlock_timeout, Duration::from_secs(2));
        assert_eq!(s.work_mem, 1 << 20);
        s.set("lock_timeout", None, &d).unwrap();
        assert_eq!(s, d, "RESET follows the server again");
    }

    #[test]
    fn errors() {
        let d = Settings::new(None, Duration::from_secs(1));
        let mut s = d.clone();
        let c = |r: Result<&str>| r.unwrap_err().code;
        assert_eq!(c(s.set("nope", Some("1"), &d)), code::UNDEFINED_OBJECT);
        assert_eq!(
            c(s.set("client_encoding", Some("LATIN1"), &d)),
            code::INVALID_PARAMETER_VALUE
        );
        assert_eq!(
            c(s.set("TimeZone", Some("Asia/Nowhere"), &d)),
            code::INVALID_PARAMETER_VALUE
        );
        assert_eq!(
            c(s.set("lock_timeout", Some("-1"), &d)),
            code::INVALID_PARAMETER_VALUE
        );
        assert_eq!(
            c(s.set("server_version", Some("1"), &d)),
            code::CANT_CHANGE_RUNTIME_PARAM
        );
        assert_eq!(
            c(s.set("deadlock_timeout", Some("5s"), &d)),
            code::CANT_CHANGE_RUNTIME_PARAM
        );
        assert_eq!(
            c(s.set("statement_timeout", Some("5x"), &d)),
            code::INVALID_PARAMETER_VALUE
        );
        assert_eq!(
            c(s.set("extra_float_digits", Some("4"), &d)),
            code::INVALID_PARAMETER_VALUE
        );
        for v in ["63", "1mb", "-1", "99999999999TB"] {
            assert_eq!(
                c(s.set("work_mem", Some(v), &d)),
                code::INVALID_PARAMETER_VALUE
            );
        }
        assert_eq!(s, d);
    }
}
