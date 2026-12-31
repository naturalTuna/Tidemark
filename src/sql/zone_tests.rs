//! TimeZone: the answers are PostgreSQL 18.3's.

use super::func_tests::answer;

fn check(zone: &str, cases: &[(&str, &str)]) {
    let db = super::tests::db();
    let mut s = db.session();
    s.execute(&format!("SET TimeZone = '{zone}'")).unwrap();
    for (sql, expected) in cases {
        assert_eq!(answer(&mut s, sql), *expected, "{zone}: {sql}");
    }
}

#[test]
fn values_in_seoul() {
    check(
        "asia/seoul",
        &[
            ("show timezone", "Asia/Seoul"),
            (
                "select '2020-01-01 00:00'::timestamptz",
                "2020-01-01 00:00:00+09",
            ),
            (
                "select '1988-07-01 12:00'::timestamptz",
                "1988-07-01 12:00:00+10",
            ),
            (
                "select '1900-01-01'::timestamptz",
                "1900-01-01 00:00:00+08:27:52",
            ),
            (
                "select '2020-01-01 00:00 KST'::timestamptz",
                "2020-01-01 00:00:00+09",
            ),
            (
                "select '2020-01-01 00:00 America/New_York'::timestamptz",
                "2020-01-01 14:00:00+09",
            ),
            (
                "select '2020-01-01 00:00 America/New_York'::timestamp",
                "2020-01-01 00:00:00",
            ),
            (
                "select '2020-01-01 foo/bar'::timestamptz",
                "!22023: time zone \"foo/bar\" not recognized",
            ),
            (
                "select '2020-01-01 xyz'::timestamptz",
                "!22007: invalid input syntax for type timestamp with time zone: \"2020-01-01 xyz\"",
            ),
            (
                "select timestamptz '2020-01-01 20:00+00'::date",
                "2020-01-02",
            ),
            (
                "select timestamptz '2020-01-01 20:00+00'::timestamp",
                "2020-01-02 05:00:00",
            ),
            (
                "select date '2020-01-01'::timestamptz",
                "2020-01-01 00:00:00+09",
            ),
            (
                "select (timestamp '2020-01-01 05:00')::timestamptz at time zone 'utc'",
                "2019-12-31 20:00:00",
            ),
            (
                "select date_trunc('day', timestamptz '2020-01-01 20:00+00')",
                "2020-01-02 00:00:00+09",
            ),
            (
                "select date_trunc('day', timestamptz '2020-01-01 20:00+00', 'America/New_York')",
                "2020-01-01 14:00:00+09",
            ),
            (
                "select extract(timezone from timestamptz '2020-01-01')",
                "32400",
            ),
            (
                "select extract(timezone_hour from timestamptz '2020-01-01')",
                "9",
            ),
            (
                "select extract(epoch from timestamptz '2020-01-01 00:00+09')",
                "1577804400.000000",
            ),
            (
                "select extract(hour from timestamptz '2020-01-01 00:30+00')",
                "9",
            ),
            (
                "select timestamptz '2020-01-01 00:00+00' at time zone '+09'",
                "2019-12-31 15:00:00",
            ),
            (
                "select timestamptz '2020-01-01 00:00+00' at time zone 'KST-9'",
                "2020-01-01 09:00:00",
            ),
            (
                "select timestamptz '2020-01-01 00:00+00' at time zone 'kst'",
                "2020-01-01 09:00:00",
            ),
            (
                "select timestamp '2020-01-01 00:00' at time zone 'America/New_York'",
                "2020-01-01 14:00:00+09",
            ),
            (
                "select date '2020-01-01' at time zone 'utc'",
                "2019-12-31 15:00:00",
            ),
            (
                "select now() at time zone 'nope'",
                "!22023: time zone \"nope\" not recognized",
            ),
            (
                "select localtimestamp = now()::timestamp, current_date = now()::date",
                "t|t",
            ),
        ],
    );
}

#[test]
fn clocks_that_change() {
    check(
        "America/New_York",
        &[
            (
                "select '2026-03-08 02:30'::timestamptz",
                "2026-03-08 03:30:00-04",
            ),
            (
                "select '2026-11-01 01:30'::timestamptz",
                "2026-11-01 01:30:00-05",
            ),
            (
                "select '2026-11-01 01:30 EDT'::timestamptz",
                "2026-11-01 01:30:00-04",
            ),
            // The hour that comes twice keeps its clock.
            (
                "select date_trunc('hour', '2026-11-01 01:30 EDT'::timestamptz)",
                "2026-11-01 01:00:00-04",
            ),
            (
                "select date_trunc('day', '2026-11-01 12:00'::timestamptz)",
                "2026-11-01 00:00:00-04",
            ),
            (
                "select date_trunc('year', '2050-07-01 12:00'::timestamptz)",
                "2050-01-01 00:00:00-05",
            ),
        ],
    );
}

#[test]
fn setting_the_zone() {
    let db = super::tests::db();
    let mut s = db.session();
    for (set, shown) in [
        ("SET timezone = 9", "<+09>-09"),
        ("SET TIME ZONE '-3.5'", "<-03:30>+03:30"),
        ("SET TIME ZONE LOCAL", "UTC"),
        ("SET timezone = 'EST5EDT'", "EST5EDT"),
        ("SET timezone = 'foo+3'", "FOO+3"),
        ("RESET timezone", "UTC"),
        ("SET timezone = 'gmt'", "GMT"),
        ("SET timezone TO DEFAULT", "UTC"),
    ] {
        s.execute(set).unwrap();
        assert_eq!(answer(&mut s, "SHOW timezone"), shown, "{set}");
    }
    assert_eq!(s.execute("SET timezone = 'kst'").unwrap_err().code, "22023");
    s.execute("BEGIN; SET LOCAL timezone = 'Asia/Seoul'")
        .unwrap();
    assert_eq!(
        answer(&mut s, "SELECT timestamptz '2020-01-01 00:00Z'"),
        "2020-01-01 09:00:00+09"
    );
    s.execute("ROLLBACK").unwrap();
    assert_eq!(
        s.take_reports(),
        [("TimeZone".to_owned(), "UTC".to_owned())]
    );
    assert_eq!(
        answer(&mut s, "SELECT timestamptz '2020-01-01 00:00Z'"),
        "2020-01-01 00:00:00+00"
    );
}

/// An index on a timestamp column finds what a scan finds when the column is
/// compared with a timestamptz, also where the clocks change.
#[test]
fn an_index_bounded_by_the_other_type() {
    let db = super::tests::db();
    let mut s = db.session();
    s.execute(
        "SET timezone = 'America/New_York'; \
         CREATE TABLE a (i int, l timestamp, z timestamptz); \
         CREATE TABLE b (i int, l timestamp, z timestamptz); \
         CREATE INDEX bl ON b (l); CREATE INDEX bz ON b (z DESC)",
    )
    .unwrap();
    let mut rows = Vec::new();
    for (day, first) in [("2026-03-08", 0), ("2026-11-01", 100)] {
        for q in 0..24 {
            let l = format!("{day} {:02}:{:02}", q / 4, q % 4 * 15);
            rows.push(format!("({}, '{l}', '{l}+00')", first + q));
            rows.push(format!("({}, '{l}', '{l}-05')", first + 50 + q));
        }
    }
    for t in ["a", "b"] {
        s.execute(&format!("INSERT INTO {t} VALUES {}", rows.join(", ")))
            .unwrap();
    }
    let times = [
        "2026-03-08 01:59-05",
        "2026-03-08 03:30-04",
        "2026-11-01 01:30-04",
        "2026-11-01 01:30-05",
    ];
    for zone in ["America/New_York", "UTC", "-4"] {
        s.execute(&format!("SET timezone = '{zone}'")).unwrap();
        for t in times {
            for op in ["=", "<", "<=", ">", ">="] {
                for (index, cond) in [
                    ("bl", format!("l {op} timestamptz '{t}'")),
                    (
                        "bz",
                        format!("z::timestamp {op} (timestamptz '{t}')::timestamp"),
                    ),
                ] {
                    let sql =
                        |table| format!("SELECT i FROM {table} WHERE {cond} ORDER BY l, z, i");
                    let plan = answer(&mut s, &format!("EXPLAIN {}", sql("b")));
                    assert!(
                        plan.contains(&format!("using {index} on b")),
                        "{zone} {cond}: {plan}"
                    );
                    assert_eq!(
                        answer(&mut s, &sql("a")),
                        answer(&mut s, &sql("b")),
                        "{zone} {cond}"
                    );
                }
            }
        }
    }
}

/// A stored expression means the same in every session.
#[test]
fn stored_expressions() {
    let db = super::tests::db();
    let mut s = db.session();
    s.execute("SET timezone = 'Asia/Seoul'; CREATE TABLE t (id int, z timestamptz)")
        .unwrap();
    for sql in [
        "CREATE TABLE d (z timestamptz DEFAULT '2020-01-01')",
        "CREATE TABLE d (z timestamptz CHECK (z > '2020-01-01'))",
        "ALTER TABLE t ALTER COLUMN z SET DEFAULT '2020-01-01'",
        "CREATE VIEW v AS SELECT z FROM t WHERE z > '2020-01-01'",
        "CREATE INDEX i ON t (id) WHERE z > '2020-01-01'",
    ] {
        assert_eq!(s.execute(sql).unwrap_err().code, "0A000", "{sql}");
    }
    for cond in [
        "z::date > '2020-01-01'",
        "extract(hour from z) = 1",
        "z::text = 'a'",
        "z > z::timestamp",
    ] {
        let e = s
            .execute(&format!("CREATE INDEX i ON t (id) WHERE {cond}"))
            .unwrap_err();
        assert_eq!(e.code, "42P17", "{cond}");
    }
    s.execute(
        "CREATE INDEX i ON t (id) WHERE z > '2020-01-01 00:00+09'; \
         CREATE INDEX j ON t (id) WHERE (z AT TIME ZONE 'utc')::date > '2020-01-01'; \
         ALTER TABLE t ADD COLUMN d date DEFAULT current_date; \
         CREATE VIEW v AS SELECT id FROM t WHERE z > '2020-01-01 00:00+09'; \
         INSERT INTO t (id, z) VALUES (1, '2020-01-01 00:30'), (2, '2019-12-31 23:30')",
    )
    .unwrap();
    assert_eq!(
        answer(&mut s, "SELECT id FROM t WHERE d <> current_date"),
        ""
    );
    // The same index and view from another zone.
    let mut u = db.session();
    u.execute("SET timezone = 'America/New_York'").unwrap();
    assert_eq!(answer(&mut u, "SELECT id FROM v"), "1");
    let sql = "SELECT id FROM t WHERE z > '2020-01-01 00:00+09' AND id > 0";
    assert!(answer(&mut u, &format!("EXPLAIN {sql}")).contains("using i on t"));
    assert_eq!(answer(&mut u, sql), "1");
}

/// A cached plan is not used in another zone.
#[test]
fn prepared_plans_follow_the_zone() {
    let db = super::tests::db();
    let mut s = db.session();
    let stmt = super::session::parse("SELECT '2020-01-01'::timestamptz = $1")
        .unwrap()
        .remove(0);
    let types = [super::params::ParamType::from_oid(1184)];
    let mut cache = super::params::PlanCache::default();
    for (zone, expected) in [("UTC", true), ("9", false), ("UTC", true)] {
        s.execute(&format!("SET timezone = '{zone}'")).unwrap();
        let raw = vec![Some("2020-01-01 00:00+00".to_owned())];
        let r = s.run_prepared(&stmt, &types, raw, &mut cache).unwrap();
        assert_eq!(r.rows, [[crate::types::Value::Bool(expected)]], "{zone}");
    }
}

#[test]
fn changing_between_the_types_rewrites_the_times() {
    let db = super::tests::db();
    let mut s = db.session();
    s.execute(
        "SET timezone = 'Asia/Seoul'; CREATE TABLE t (l timestamp); CREATE INDEX i ON t (l); \
         INSERT INTO t VALUES ('2020-01-01 09:00'); ALTER TABLE t ALTER COLUMN l TYPE timestamptz",
    )
    .unwrap();
    assert_eq!(answer(&mut s, "SELECT l = '2020-01-01 00:00Z' FROM t"), "t");
    assert_eq!(
        answer(&mut s, "SELECT l FROM t WHERE l = '2020-01-01 00:00Z'"),
        "2020-01-01 09:00:00+09"
    );
}

#[test]
fn reset_time_zone() {
    let db = super::tests::db();
    let mut s = db.session();
    s.execute("set time zone 'Asia/Seoul'").unwrap();
    assert_eq!(answer(&mut s, "show time zone"), "Asia/Seoul");
    s.execute("reset time zone").unwrap();
    assert_eq!(answer(&mut s, "show timezone"), "UTC");
}
