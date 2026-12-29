//! The smallint, date, timestamptz, uuid and bytea types.
//! Each expected value was printed by PostgreSQL 18's `psql -At` for the
//! same statement.

use super::func_tests::check;
use super::tests::{db, ok, plan_nodes, q};

#[test]
fn smallint_answers_as_postgres() {
    check(
        "create table s (id smallserial primary key, a smallint, b int); create table w (id int primary key, r smallint references s); \
         insert into s (a, b) values (1, 1), (-32768, 2), (32767, 3), (null, 4), (2, 70000); \
         create index s_a on s (a);",
        &[
            (
                "select * from s order by id",
                "1|1|1\n2|-32768|2\n3|32767|3\n4|NULL|4\n5|2|70000",
            ),
            (
                "select a + 1, a + a, a * 2::smallint, -a, abs(a) from s where a = 2",
                "3|4|4|-2|2",
            ),
            (
                "select a + 1::smallint from s where a = 32767",
                "!22003: smallint out of range",
            ),
            (
                "select -a from s where a = -32768",
                "!22003: smallint out of range",
            ),
            (
                "select abs(a) from s where a = -32768",
                "!22003: smallint out of range",
            ),
            ("select a from s where a = 32767", "32767"),
            (
                "select a from s where a > 1 and a < 100000 order by 1",
                "2\n32767",
            ),
            ("select a from s where a = 100000", ""),
            (
                "select a from s where a in (1, 2, 99999) order by 1",
                "1\n2",
            ),
            (
                "select a from s where a >= -99999 order by 1",
                "-32768\n1\n2\n32767",
            ),
            ("select a from s where a = 1.0", "1"),
            ("select a from s where a = 2::bigint", "2"),
            ("select a from s where 2 = a", "2"),
            (
                "select sum(a), avg(a), min(a), max(a), count(a) from s",
                "2|0.50000000000000000000|-32768|32767|4",
            ),
            ("select 32768::smallint", "!22003: smallint out of range"),
            (
                "select (-32768)::smallint, '-32768'::smallint, 7.5::smallint, 2.5::float8::smallint, 5::bigint::int2",
                "-32768|-32768|8|2|5",
            ),
            (
                "select '40000'::smallint",
                "!22003: value \"40000\" is out of range for type smallint",
            ),
            (
                "select 'x'::smallint",
                "!22P02: invalid input syntax for type smallint: \"x\"",
            ),
            ("select 40000.0::smallint", "!22003: smallint out of range"),
            (
                "select 1e10::float8::smallint",
                "!22003: smallint out of range",
            ),
            (
                "select true::smallint",
                "!42846: cannot cast type boolean to smallint",
            ),
            (
                "select 1::smallint::bool",
                "!42846: cannot cast type smallint to boolean",
            ),
            (
                "select 1::smallint::text || 'x', 3::smallint::numeric(5,2), 3::smallint::float8",
                "1x|3.00|3",
            ),
            (
                "insert into s (a) values (32768)",
                "!22003: smallint out of range",
            ),
            (
                "insert into s (a) values (32768.4)",
                "!22003: smallint out of range",
            ),
            ("insert into s (a, b) values (7.4, 9) returning a", "7"),
            (
                "insert into w values (1, 1), (2, 3) returning *",
                "1|1\n2|3",
            ),
            (
                "insert into w values (3, 77)",
                "!23503: insert or update on table \"w\" violates foreign key constraint \"w_r_fkey\"",
            ),
            (
                "select w.id, s.a from w join s on w.r = s.id order by 1",
                "1|1\n2|32767",
            ),
            (
                "select s.id from s join w on s.id = w.id order by 1",
                "1\n2",
            ),
            (
                "select mod(7::smallint, 4::smallint), 7::smallint / 2::smallint, 7::smallint % 4::smallint",
                "3|3|3",
            ),
            (
                "select 1::smallint / 0::smallint",
                "!22012: division by zero",
            ),
            (
                "select coalesce(null, 3::smallint), greatest(1::smallint, 2), round(7::smallint), round(1.255, 2::smallint)",
                "3|2|7|1.26",
            ),
            (
                "select case when true then 1::smallint else 100000 end",
                "1",
            ),
            (
                "select a, count(*) from s group by a order by a",
                "-32768|1\n1|1\n2|1\n7|1\n32767|1\nNULL|1",
            ),
            ("select 1::smallint union select 1 order by 1", "1"),
            (
                "select lag(b, 1::smallint) over (order by id) from s order by id limit 2",
                "NULL\n1",
            ),
            ("select nextval('s_id_seq')", "7"),
            ("select left('hello', 2::smallint)", "he"),
            ("select 1::int2 as x, cast(2 as int2)", "1|2"),
        ],
    );
}

/// An index on an integer column serves a comparison with a wider integer,
/// also one known only at execution.
#[test]
fn a_wider_integer_still_uses_the_index() {
    let db = db();
    let mut s = db.session();
    ok(&mut s, "CREATE TABLE t (a SMALLINT, b INT, c TEXT)");
    ok(&mut s, "CREATE INDEX t_a ON t (a)");
    ok(&mut s, "CREATE INDEX t_b ON t (b)");
    ok(&mut s, "CREATE INDEX t_c ON t (c)");
    ok(&mut s, "INSERT INTO t VALUES (1, 1, '1'), (2, 2, '2')");
    for (cond, index) in [
        ("a = 1", "t_a"),
        ("a IN (1, 70000)", "t_a"),
        ("a < 2::bigint", "t_a"),
        ("b = 1::bigint", "t_b"),
        ("b > 1::bigint", "t_b"),
    ] {
        let n = plan_nodes(&mut s, &format!("SELECT * FROM t WHERE {cond}"));
        assert!(n.contains(&format!("IndexScan {index}")), "{cond}: {n:?}");
    }
    // A bound beyond the column's type cuts nothing off.
    for (cond, rows) in [
        ("a < 70000", 2),
        ("a > 70000", 0),
        ("b < 5000000000", 2),
        ("b = 5000000000", 0),
    ] {
        let got = q(&mut s, &format!("SELECT a FROM t WHERE {cond}"));
        assert_eq!(got.len(), rows, "{cond}");
    }
    // Text order is not number order.
    let n = plan_nodes(&mut s, "SELECT * FROM t WHERE c::int = 1");
    assert!(n.contains(&"Scan t".to_owned()), "{n:?}");
    assert_eq!(q(&mut s, "SELECT a FROM t WHERE c::int = 1"), [["1"]]);
    assert_eq!(
        q(&mut s, "SELECT a FROM t WHERE b < 5000000000 AND b > 1"),
        [["2"]]
    );
}

#[test]
fn date_answers_as_postgres() {
    check(
        "create table e (id int primary key, d date, ts timestamp, tz timestamptz); \
         insert into e values (1, '2024-02-29', '2024-02-29 13:45:06.789', '2024-02-29 13:45:06.789+09'), (2, '1999-12-31', '1999-12-31', '1999-12-31 00:00:00Z'), (3, null, null, null), (4, '2024-03-01', '2024-03-01 00:00', '2024-03-01 00:00-05:30'); \
         create index e_d on e (d); create index e_tz on e (tz);",
        &[
            (
                "select id, d from e order by d, id",
                "2|1999-12-31\n1|2024-02-29\n4|2024-03-01\n3|NULL",
            ),
            ("select id from e where d = '2024-02-29'", "1"),
            (
                "select id from e where d >= '2024-01-01' and d < '2024-03-01'",
                "1",
            ),
            (
                "select id from e where d in ('2024-03-01', '1999-12-31') order by id",
                "2\n4",
            ),
            (
                "select d + 1, d - 1, 1 + d, d - date '2024-01-01' from e where id = 1",
                "2024-03-01|2024-02-28|2024-03-01|59",
            ),
            (
                "select date '2024-02-28' + 2, date '2024-01-01' - date '2025-01-01'",
                "2024-03-01|-366",
            ),
            ("select d + 1::smallint from e where id = 1", "2024-03-01"),
            (
                "select d + 1::bigint from e where id = 1",
                "!42883: operator does not exist: date + bigint",
            ),
            (
                "select d + d from e",
                "!42883: operator does not exist: date + date",
            ),
            (
                "select d * 2 from e",
                "!42883: operator does not exist: date * integer",
            ),
            (
                "select 1 - d from e",
                "!42883: operator does not exist: integer - date",
            ),
            (
                "select date '2024-02-30'",
                "!22008: date/time field value out of range: \"2024-02-30\"",
            ),
            (
                "select date 'abc'",
                "!22007: invalid input syntax for type date: \"abc\"",
            ),
            (
                "select date '2024-13-01'",
                "!22008: date/time field value out of range: \"2024-13-01\"",
            ),
            (
                "select '2024-01-05 10:20:30'::date, '2024-01-05T10:20:30'::date, ' 2024-1-5 '::date",
                "2024-01-05|2024-01-05|2024-01-05",
            ),
            (
                "select ts::date, d::timestamp, d::text from e where id = 1",
                "2024-02-29|2024-02-29 00:00:00|2024-02-29",
            ),
            ("select id from e where d = ts order by id", "2\n4"),
            ("select id from e where d < ts order by id", "1"),
            ("select id from e where ts = date '1999-12-31'", "2"),
            (
                "select id from e where d < timestamp '2024-02-29 00:00:01' order by id",
                "1\n2",
            ),
            (
                "select min(d), max(d), count(d), count(distinct d) from e",
                "1999-12-31|2024-03-01|3|3",
            ),
            (
                "select extract(year from d), extract(month from d), extract(day from d), extract(dow from d), extract(epoch from d) from e where id = 1",
                "2024|2|29|4|1709164800",
            ),
            (
                "select extract(hour from d) from e where id = 1",
                "!0A000: unit \"hour\" not supported for type date",
            ),
            (
                "select extract(nope from d) from e where id = 1",
                "!22023: unit \"nope\" not recognized for type date",
            ),
            (
                "select extract(isodow from d), extract(week from d), extract(quarter from d), extract(doy from d), extract(century from d), extract(isoyear from d), extract(decade from d), extract(millennium from d) from e where id = 1",
                "4|9|1|60|21|2024|202|3",
            ),
            (
                "select date_part('year', d), date_part('hour', d) from e where id = 1",
                "2024|0",
            ),
            (
                "select date_trunc('month', d) from e where id = 1",
                "2024-02-01 00:00:00+00",
            ),
            (
                "select sum(d) from e",
                "!42883: function sum(date) does not exist",
            ),
            (
                "select avg(d) from e",
                "!42883: function avg(date) does not exist",
            ),
            (
                "select d::int from e",
                "!42846: cannot cast type date to integer",
            ),
            ("select 1::date", "!42846: cannot cast type integer to date"),
            (
                "select -d from e",
                "!42883: operator does not exist: - date",
            ),
            (
                "select coalesce(d, '2000-01-01') from e order by id",
                "2024-02-29\n1999-12-31\n2000-01-01\n2024-03-01",
            ),
            (
                "select coalesce(d, ts) from e order by id",
                "2024-02-29 00:00:00\n1999-12-31 00:00:00\nNULL\n2024-03-01 00:00:00",
            ),
            (
                "select case when id = 1 then d else tz end from e order by id",
                "2024-02-29 00:00:00+00\n1999-12-31 00:00:00+00\nNULL\n2024-03-01 05:30:00+00",
            ),
            (
                "select d from e union select ts from e order by 1",
                "1999-12-31 00:00:00\n2024-02-29 00:00:00\n2024-02-29 13:45:06.789\n2024-03-01 00:00:00\nNULL",
            ),
            (
                "select greatest(d, '2024-02-29'), least(d, ts) from e order by id",
                "2024-02-29|2024-02-29 00:00:00\n2024-02-29|1999-12-31 00:00:00\n2024-02-29|NULL\n2024-03-01|2024-03-01 00:00:00",
            ),
            ("select '9999-12-31'::date + 1", "10000-01-01"),
            ("select date '5874897-12-31'", "5874897-12-31"),
            (
                "select date '294277-01-01'::timestamp",
                "!22008: date out of range for timestamp",
            ),
            (
                "select date '2024-01-01' + 2147483647",
                "!22008: date out of range",
            ),
            ("select d || 'x' from e where id = 1", "2024-02-29x"),
            (
                "insert into e (id, d) values (10, '2024-01-01 23:59') returning d",
                "2024-01-01",
            ),
            (
                "insert into e (id, d) values (11, timestamp '2024-01-01 23:59') returning d",
                "2024-01-01",
            ),
            (
                "insert into e (id, ts, tz) values (12, date '2024-01-01', date '2024-01-01') returning ts, tz",
                "2024-01-01 00:00:00|2024-01-01 00:00:00+00",
            ),
            (
                "insert into e (id, d) values (13, 5)",
                "!42804: column \"d\" is of type date but expression is of type integer",
            ),
            (
                "select d, count(*) from e group by d order by d",
                "1999-12-31|1\n2024-01-01|2\n2024-02-29|1\n2024-03-01|1\nNULL|2",
            ),
            (
                "select current_date = now()::date, current_date - 1 < now()",
                "t|t",
            ),
            (
                "select a.id, b.id from e a join e b on a.d = b.ts order by 1, 2",
                "2|2\n4|4\n10|12\n11|12",
            ),
            (
                "select generate from (select date '0001-01-01' as generate) x",
                "0001-01-01",
            ),
            ("select date '0001-01-01' - 1", "0001-12-31 BC"),
            (
                "select date '2000-01-01' is null, cast('2024-05-06' as date) as d",
                "f|2024-05-06",
            ),
        ],
    );
}

#[test]
fn tz_answers_as_postgres() {
    check(
        "create table e (id int primary key, d date, ts timestamp, tz timestamptz); \
         insert into e values (1, '2024-02-29', '2024-02-29 13:45:06.789', '2024-02-29 13:45:06.789+09'), (2, '1999-12-31', '1999-12-31', '1999-12-31 00:00:00Z'), (3, null, null, null), (4, '2024-03-01', '2024-03-01 00:00', '2024-03-01 00:00-05:30'); \
         create index e_d on e (d); create index e_tz on e (tz);",
        &[
            (
                "select id, tz from e order by tz, id",
                "2|1999-12-31 00:00:00+00\n1|2024-02-29 04:45:06.789+00\n4|2024-03-01 05:30:00+00\n3|NULL",
            ),
            (
                "select id from e where tz = '2024-02-29 04:45:06.789+00'",
                "1",
            ),
            (
                "select id from e where tz = '2024-02-29 13:45:06.789+09'",
                "1",
            ),
            (
                "select id from e where tz >= '2024-01-01' order by id",
                "1\n4",
            ),
            ("select id from e where tz > ts order by id", "4"),
            ("select id from e where tz = d order by id", "2"),
            ("select id from e where tz = timestamp '1999-12-31'", "2"),
            (
                "select tz::timestamp, tz::date, tz::text, ts::timestamptz from e where id = 1",
                "2024-02-29 04:45:06.789|2024-02-29|2024-02-29 04:45:06.789+00|2024-02-29 13:45:06.789+00",
            ),
            (
                "select timestamptz '2024-01-01 12:00+09:30', timestamptz '2024-01-01 12:00-0800', timestamptz '2024-01-01 12:00 +03', timestamptz '2024-01-01T12:00:00.5Z', timestamptz '2024-01-01'",
                "2024-01-01 02:30:00+00|2024-01-01 20:00:00+00|2024-01-01 09:00:00+00|2024-01-01 12:00:00.5+00|2024-01-01 00:00:00+00",
            ),
            (
                "select timestamptz '2024-01-01 12:00 UTC', timestamptz '2024-01-01 12:00:00 gmt', timestamptz '2024-01-01 12:00z'",
                "2024-01-01 12:00:00+00|2024-01-01 12:00:00+00|2024-01-01 12:00:00+00",
            ),
            (
                "select timestamp '2024-01-01 12:00+09', timestamp with time zone '2024-01-01 12:00+09'",
                "2024-01-01 12:00:00|2024-01-01 03:00:00+00",
            ),
            ("select '2024-01-01 12:00+09'::date", "2024-01-01"),
            (
                "select timestamptz '2024-01-01 12:00+16'",
                "!22009: time zone displacement out of range: \"2024-01-01 12:00+16\"",
            ),
            (
                "select timestamptz '2024-01-01 12:00+09:60'",
                "!22009: time zone displacement out of range: \"2024-01-01 12:00+09:60\"",
            ),
            (
                "select timestamptz '2024-01-01 12:00+'",
                "!22007: invalid input syntax for type timestamp with time zone: \"2024-01-01 12:00+\"",
            ),
            (
                "select timestamptz '2024-01-01 12:00 nowhere/land'",
                "!22023: time zone \"nowhere/land\" not recognized",
            ),
            (
                "select timestamptz 'x'",
                "!22007: invalid input syntax for type timestamp with time zone: \"x\"",
            ),
            (
                "select timestamptz '2024-01-01 25:00+00'",
                "!22008: date/time field value out of range: \"2024-01-01 25:00+00\"",
            ),
            (
                "select timestamptz '2024-01-01 12:00+09:30:15', timestamptz '2024-01-01 12:00-05:30:15'",
                "2024-01-01 02:29:45+00|2024-01-01 17:30:15+00",
            ),
            (
                "select timestamptz '2024-01-01+09'",
                "2023-12-31 15:00:00+00",
            ),
            (
                "select timestamptz '2024-01-01 12:00:00.123456+09'",
                "2024-01-01 03:00:00.123456+00",
            ),
            (
                "select min(tz), max(tz), count(tz) from e",
                "1999-12-31 00:00:00+00|2024-03-01 05:30:00+00|3",
            ),
            (
                "select sum(tz) from e",
                "!42883: function sum(timestamp with time zone) does not exist",
            ),
            (
                "select extract(epoch from tz), extract(hour from tz), extract(timezone from tz), extract(timezone_hour from tz), extract(timezone_minute from tz) from e where id = 1",
                "1709181906.789000|4|0|0|0",
            ),
            (
                "select extract(timezone from ts) from e where id = 1",
                "!0A000: unit \"timezone\" not supported for type timestamp without time zone",
            ),
            (
                "select extract(nope from tz) from e where id = 1",
                "!22023: unit \"nope\" not recognized for type timestamp with time zone",
            ),
            (
                "select date_part('hour', tz), date_trunc('day', tz), date_trunc('month', tz), date_trunc('hour', ts) from e where id = 1",
                "4|2024-02-29 00:00:00+00|2024-02-01 00:00:00+00|2024-02-29 13:00:00",
            ),
            (
                "select coalesce(tz, ts) from e order by id",
                "2024-02-29 04:45:06.789+00\n1999-12-31 00:00:00+00\nNULL\n2024-03-01 05:30:00+00",
            ),
            (
                "select tz from e union select ts from e order by 1",
                "1999-12-31 00:00:00+00\n2024-02-29 04:45:06.789+00\n2024-02-29 13:45:06.789+00\n2024-03-01 00:00:00+00\n2024-03-01 05:30:00+00\nNULL",
            ),
            (
                "select tz + 1 from e",
                "!42883: operator does not exist: timestamp with time zone + integer",
            ),
            (
                "select tz::int from e",
                "!42846: cannot cast type timestamp with time zone to integer",
            ),
            (
                "select greatest(tz, ts) from e where id = 1",
                "2024-02-29 13:45:06.789+00",
            ),
            (
                "insert into e (id, tz) values (20, timestamp '2024-06-01 10:00') returning tz",
                "2024-06-01 10:00:00+00",
            ),
            (
                "insert into e (id, ts) values (21, timestamptz '2024-06-01 10:00+02') returning ts",
                "2024-06-01 08:00:00",
            ),
            (
                "insert into e (id, d) values (22, timestamptz '2024-06-01 01:00+02') returning d",
                "2024-05-31",
            ),
            (
                "select tz, count(*) from e group by tz order by tz",
                "1999-12-31 00:00:00+00|1\n2024-02-29 04:45:06.789+00|1\n2024-03-01 05:30:00+00|1\n2024-06-01 10:00:00+00|1\nNULL|3",
            ),
            (
                "select a.id, b.id from e a join e b on a.tz = b.ts order by 1, 2",
                "2|2",
            ),
            (
                "select timestamptz '2024-01-01' = now(), now() > timestamptz '2020-01-01'",
                "f|t",
            ),
            (
                "select tz || '' from e where id = 1",
                "2024-02-29 04:45:06.789+00",
            ),
        ],
    );
}
