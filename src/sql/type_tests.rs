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
