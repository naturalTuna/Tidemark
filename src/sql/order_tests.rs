//! ORDER BY answered by the order of an index instead of a sort.

use super::Session;
use super::func_tests::{answer, check};
use super::tests::{db, ok, q, rows};

fn plan(s: &mut Session, sql: &str) -> Vec<String> {
    let sql = format!("EXPLAIN {sql}");
    q(s, &sql).into_iter().map(|mut r| r.remove(0)).collect()
}

fn sorts(s: &mut Session, sql: &str) -> bool {
    plan(s, sql)
        .iter()
        .any(|l| l.trim_start().starts_with("Sort") || l.contains("->  Sort"))
}

const DATA: &str = "INSERT INTO {t} SELECT 1, 1 UNION ALL VALUES (1, 2), (1, NULL), (2, 1), \
                    (2, 5), (2, 9), (3, 0), (3, 5), (NULL, 5), (NULL, NULL), (3, -7), (2, 5), \
                    (NULL, 1), (2, NULL)";

/// Whatever the order of the index and the one asked for, the rows come as a
/// sort of the table without an index gives them, and a sort is left out
/// exactly where the orders agree.
#[test]
fn every_order_gives_the_rows_a_sort_gives() {
    let db = db();
    let mut s = db.session();
    ok(&mut s, "CREATE TABLE plain (a int, b int)");
    ok(&mut s, &DATA.replace("{t}", "plain"));
    let orders = ["ASC", "DESC", "ASC NULLS FIRST", "DESC NULLS LAST"];
    let reverse = |o: &str| match o {
        "ASC" => "DESC",
        "DESC" => "ASC",
        "ASC NULLS FIRST" => "DESC NULLS LAST",
        _ => "ASC NULLS FIRST",
    };
    let pairs: Vec<(&str, &str)> = orders
        .iter()
        .flat_map(|x| orders.iter().map(move |y| (*x, *y)))
        .collect();
    for (n, (x, y)) in pairs.iter().enumerate() {
        let t = format!("t{n}");
        ok(
            &mut s,
            &format!("CREATE TABLE {t} (a int, b int); CREATE INDEX ON {t} (a {x}, b {y})"),
        );
        ok(&mut s, &DATA.replace("{t}", &t));
        for (ox, oy) in &pairs {
            let agree = (ox, oy) == (x, y) || (*ox, *oy) == (reverse(x), reverse(y));
            for tail in ["LIMIT 5", "LIMIT 4 OFFSET 3", "LIMIT 100"] {
                let sql = |t: &str| format!("SELECT a, b FROM {t} ORDER BY a {ox}, b {oy} {tail}");
                assert_eq!(sorts(&mut s, &sql(&t)), !agree, "({x}, {y}) {}", sql(&t));
                assert_eq!(
                    answer(&mut s, &sql(&t)),
                    answer(&mut s, &sql("plain")),
                    "({x}, {y}) {}",
                    sql(&t)
                );
            }
        }
        // With conditions, with and without LIMIT. An equality leaves the
        // order to the next column, and a range drops the NULLs.
        for (cond, order) in [
            ("a = 2", "b"),
            ("a = 2", "b DESC"),
            ("a = 2", "a DESC, b"),
            ("a = 2 AND b > 1", "b DESC"),
            ("a = 2 AND b IS NOT NULL", "b"),
            ("a > 1", "a"),
            ("a > 1", "a DESC"),
            ("a <= 2", "a DESC"),
            ("a IN (3, 1)", "a"),
            ("a IN (3, 1, 7)", "a DESC"),
            ("a IN (3, 1)", "b"),
            ("a > 1 AND b <> 5", "a DESC"),
        ] {
            for tail in ["", "LIMIT 3"] {
                let cols = if order.contains('b') { "b" } else { "a" };
                let sql = |t: &str| {
                    format!("SELECT {cols} FROM {t} WHERE {cond} ORDER BY {order} {tail}")
                };
                assert_eq!(
                    answer(&mut s, &sql(&t)),
                    answer(&mut s, &sql("plain")),
                    "({x}, {y}) {}",
                    sql(&t)
                );
            }
        }
        for sql in [
            format!("SELECT a FROM {t} WHERE a > 1 ORDER BY a"),
            format!("SELECT a FROM {t} WHERE a > 1 ORDER BY a DESC"),
        ] {
            assert!(!sorts(&mut s, &sql), "({x}, {y}) {sql}");
        }
        let sql = format!("SELECT b FROM {t} WHERE a IN (1, 3) ORDER BY b");
        assert!(sorts(&mut s, &sql), "({x}, {y}) {sql}");
    }
}

#[test]
fn an_index_gives_the_order_only_where_the_rule_allows() {
    let db = db();
    let mut s = db.session();
    ok(
        &mut s,
        "CREATE TABLE t (id int PRIMARY KEY, a int, b int, c text); CREATE INDEX t_ab ON t (a, b); \
         CREATE INDEX t_c ON t (c) WHERE b > 0; CREATE TABLE u (id int PRIMARY KEY, t_id int)",
    );
    let pk = "->  Index Scan using t_pkey on t";
    assert_eq!(
        plan(&mut s, "SELECT * FROM t ORDER BY id LIMIT 3"),
        ["Limit", "  Count: 3", &format!("  {pk}")]
    );
    assert_eq!(
        plan(&mut s, "SELECT c, id + 1 FROM t ORDER BY id DESC LIMIT 3"),
        [
            "Limit",
            "  Count: 3",
            "  ->  Index Scan Backward using t_pkey on t"
        ]
    );
    assert_eq!(
        plan(
            &mut s,
            "SELECT * FROM t WHERE a = 1 AND c <> 'x' ORDER BY b DESC"
        ),
        [
            "Index Scan Backward using t_ab on t",
            "  Index Cond: (a = 1)",
            "  Filter: (c <> 'x')",
        ]
    );
    assert_eq!(
        plan(
            &mut s,
            "SELECT * FROM t WHERE a IS NOT NULL ORDER BY a LIMIT 1"
        ),
        [
            "Limit",
            "  Count: 1",
            "  ->  Index Scan using t_ab on t",
            "        Index Cond: (a IS NOT NULL)",
        ]
    );
    for (sql, sort) in [
        // The whole table is wanted: reading it through an index is slower.
        ("SELECT * FROM t ORDER BY id", true),
        ("SELECT * FROM t ORDER BY id OFFSET 5", true),
        // How many rows the condition drops is unknown.
        ("SELECT * FROM t WHERE b = 1 ORDER BY id LIMIT 3", true),
        ("SELECT * FROM t WHERE a = 1 ORDER BY id LIMIT 3", true),
        ("SELECT * FROM t WHERE a = 1 ORDER BY b, id LIMIT 3", true),
        ("SELECT * FROM t ORDER BY b LIMIT 3", true),
        ("SELECT * FROM t ORDER BY a, b DESC LIMIT 3", true),
        ("SELECT * FROM t ORDER BY id + 1 LIMIT 3", true),
        ("SELECT * FROM t ORDER BY c LIMIT 3", true),
        ("SELECT DISTINCT a FROM t ORDER BY a LIMIT 3", true),
        ("SELECT * FROM t WHERE b > 0 ORDER BY c LIMIT 3", false),
        ("SELECT * FROM t WHERE a = 1 AND b = 2 ORDER BY b, a", false),
        (
            "SELECT * FROM t WHERE a = 1 ORDER BY a, b, a LIMIT 3",
            false,
        ),
        (
            "SELECT * FROM (SELECT id AS x FROM t) q ORDER BY x LIMIT 3",
            false,
        ),
        ("SELECT * FROM t ORDER BY id LIMIT 3 FOR UPDATE", false),
        (
            "SELECT row_number() OVER (PARTITION BY a ORDER BY b) FROM t WHERE a > 3",
            false,
        ),
    ] {
        assert_eq!(sorts(&mut s, sql), sort, "{sql}: {:?}", plan(&mut s, sql));
    }
}

/// An index built over a HOT chain leads to the current version from the
/// keys of the older ones, too.
#[test]
fn a_row_comes_at_the_place_of_its_own_key() {
    let db = db();
    let mut s = db.session();
    ok(&mut s, "CREATE TABLE t (id int PRIMARY KEY, v int)");
    ok(&mut s, "INSERT INTO t VALUES (1, 5), (2, 7), (3, 9)");
    let mut old = db.session();
    ok(&mut old, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    q(&mut old, "SELECT * FROM t");
    ok(&mut s, "UPDATE t SET v = 10 WHERE id = 1");
    ok(&mut s, "CREATE INDEX t_v ON t (v)");
    let asc = "SELECT id, v FROM t ORDER BY v LIMIT 9";
    let desc = "SELECT id, v FROM t WHERE v > 0 ORDER BY v DESC";
    for s in [&mut s, &mut old] {
        assert!(!sorts(s, asc) && !sorts(s, desc));
    }
    let new: &[&[&str]] = &[&["2", "7"], &["3", "9"], &["1", "10"]];
    let before: &[&[&str]] = &[&["1", "5"], &["2", "7"], &["3", "9"]];
    for (s, want) in [(&mut s, new), (&mut old, before)] {
        let mut want = rows(want);
        assert_eq!(q(s, asc), want);
        want.reverse();
        assert_eq!(q(s, desc), want);
    }
}

#[test]
fn a_limit_stops_the_scan() {
    let db = db();
    let mut s = db.session();
    ok(&mut s, "CREATE TABLE t (id int PRIMARY KEY, a int)");
    ok(
        &mut s,
        "INSERT INTO t WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 3000) \
         SELECT i, i % 7 FROM n",
    );
    for (sql, want, scanned) in [
        ("SELECT id FROM t ORDER BY id LIMIT 3", "1\n2\n3", 3),
        (
            "SELECT id FROM t ORDER BY id DESC LIMIT 2 OFFSET 2",
            "2998\n2997",
            4,
        ),
        (
            "SELECT id FROM t WHERE id > 1500 ORDER BY id LIMIT 1",
            "1501",
            1,
        ),
        (
            "SELECT id FROM t WHERE id < 1500 ORDER BY id DESC LIMIT 1",
            "1499",
            1,
        ),
    ] {
        assert_eq!(answer(&mut s, sql), want, "{sql}");
        let p = q(&mut s, &format!("EXPLAIN ANALYZE {sql}"));
        let scan = p.iter().find(|r| r[0].contains("Index Scan")).unwrap();
        assert!(scan[0].contains(&format!("rows={scanned})")), "{scan:?}");
    }
    // The whole index, both ways.
    let all = |s: &mut Session, sql: &str| -> Vec<i64> {
        q(s, sql).iter().map(|r| r[0].parse().unwrap()).collect()
    };
    let up = all(&mut s, "SELECT id FROM t ORDER BY id LIMIT 5000");
    assert_eq!(up, (1..=3000).collect::<Vec<_>>());
    let down = all(&mut s, "SELECT id FROM t ORDER BY id DESC LIMIT 5000");
    assert_eq!(down, (1..=3000).rev().collect::<Vec<_>>());
}

#[test]
fn values_known_at_run_time_and_row_locks_keep_the_order() {
    let db = db();
    let mut s = db.session();
    ok(
        &mut s,
        "CREATE TABLE p (id int PRIMARY KEY); CREATE TABLE c (p_id int, n int); \
         CREATE INDEX c_pn ON c (p_id, n); INSERT INTO p VALUES (1), (2), (3); \
         INSERT INTO c VALUES (1, 4), (1, 9), (1, NULL), (2, 3), (2, 1)",
    );
    let sql = "SELECT id, (SELECT n FROM c WHERE p_id = p.id AND n IS NOT NULL \
               ORDER BY n DESC LIMIT 1) FROM p ORDER BY id";
    assert_eq!(answer(&mut s, sql), "1|9\n2|3\n3|NULL");
    let p = plan(&mut s, sql).join("\n");
    assert!(p.contains("Index Scan Backward using c_pn on c"), "{p}");
    let sql = "SELECT id FROM p ORDER BY id DESC LIMIT 1 FOR UPDATE SKIP LOCKED";
    ok(&mut s, "BEGIN");
    assert_eq!(answer(&mut s, sql), "3");
    let mut other = db.session();
    assert_eq!(answer(&mut other, sql), "2");
    ok(&mut s, "COMMIT");
}

/// A sort for LIMIT keeps only the first rows, and they are the ones a full
/// sort puts first, equal ones included.
#[test]
fn a_limited_sort_gives_the_first_rows_of_a_full_one() {
    let db = db();
    let mut s = db.session();
    ok(&mut s, "CREATE TABLE t (id int, a int, b text)");
    ok(
        &mut s,
        "INSERT INTO t WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1000) \
         SELECT i, nullif(i * 7919 % 101, 5), 'x' || (i % 3) FROM n",
    );
    for order in [
        "a",
        "a DESC",
        "b, a DESC NULLS LAST",
        "a * -1, b",
        "id DESC",
    ] {
        let sql = format!("SELECT id, a, b FROM t ORDER BY {order}");
        let all = q(&mut s, &sql);
        for (n, skip) in [
            (0, 0),
            (1, 0),
            (10, 0),
            (31, 2),
            (40, 200),
            (500, 0),
            (999, 0),
            (2000, 7),
        ] {
            let got = q(&mut s, &format!("{sql} LIMIT {n} OFFSET {skip}"));
            let want: Vec<_> = all.iter().skip(skip).take(n).cloned().collect();
            assert_eq!(got, want, "{order} LIMIT {n} OFFSET {skip}");
        }
    }
    assert_eq!(
        plan(&mut s, "SELECT id FROM t ORDER BY a LIMIT 10 OFFSET 5"),
        [
            "Limit",
            "  Count: 10",
            "  Offset: 5",
            "  ->  Sort",
            "        Sort Key: a",
            "        Top-N: 15",
            "        ->  Seq Scan on t",
        ]
    );
    // Rows may be skipped between the sort and LIMIT.
    ok(&mut s, "CREATE TABLE k (id int PRIMARY KEY, a int)");
    ok(&mut s, "INSERT INTO k VALUES (1, 3), (2, 2), (3, 1)");
    let sql = "SELECT id FROM k ORDER BY a LIMIT 1 FOR UPDATE SKIP LOCKED";
    let p = plan(&mut s, sql).join("\n");
    assert!(p.contains("Sort Key") && !p.contains("Top-N"), "{p}");
    ok(&mut s, "BEGIN");
    assert_eq!(answer(&mut s, sql), "3");
    assert_eq!(answer(&mut db.session(), sql), "2");
}

#[test]
fn min_and_max_read_the_ends_of_an_index() {
    let db = db();
    let mut s = db.session();
    ok(&mut s, "CREATE TABLE plain (a int, b int)");
    ok(&mut s, &DATA.replace("{t}", "plain"));
    for (n, x) in ["ASC", "DESC", "ASC NULLS FIRST", "DESC NULLS LAST"]
        .iter()
        .enumerate()
    {
        let t = format!("t{n}");
        ok(
            &mut s,
            &format!(
                "CREATE TABLE {t} (a int, b int); CREATE INDEX ON {t} (a, b {x}); CREATE INDEX ON {t} (b {x})"
            ),
        );
        // An empty table, one with only NULLs, and one with values.
        for fill in ["", "INSERT INTO {t} VALUES (NULL, NULL), (1, NULL)", DATA] {
            ok(&mut s, "TRUNCATE plain");
            ok(&mut s, &format!("TRUNCATE {t}"));
            if !fill.is_empty() {
                ok(&mut s, &fill.replace("{t}", "plain"));
                ok(&mut s, &fill.replace("{t}", &t));
            }
            for (sql, ends) in [
                ("SELECT min(a) FROM {t}", 1),
                ("SELECT max(b), min(b), max(b) + 1 FROM {t}", 2),
                ("SELECT min(a), max(b) FROM {t}", 2),
                ("SELECT max(b) FROM {t} WHERE a = 2", 1),
                ("SELECT min(b), max(b) FROM {t} WHERE a = 1", 2),
                ("SELECT min(b) FROM {t} WHERE a = 2 AND b > 1", 1),
                ("SELECT max(a) FROM {t} WHERE a < 3", 1),
                (
                    "SELECT max(a) FROM {t} WHERE a IS NOT NULL HAVING max(a) > 1",
                    1,
                ),
                ("SELECT max(b) FROM {t} WHERE a = 77", 1),
                ("SELECT min(x) FROM (SELECT b AS x FROM {t}) q", 1),
                ("SELECT min(b) FROM {t} WHERE a > 1", 0),
                ("SELECT min(a), count(*) FROM {t}", 0),
                ("SELECT min(a), sum(b) FROM {t}", 0),
                ("SELECT min(a) FILTER (WHERE b > 1) FROM {t}", 0),
                ("SELECT min(a + 1) FROM {t}", 0),
                ("SELECT min(b) FROM {t} WHERE a <> 1", 0),
                ("SELECT max(b) FROM {t} GROUP BY a ORDER BY 1", 0),
            ] {
                let on = |t: &str| sql.replace("{t}", t);
                assert_eq!(
                    answer(&mut s, &on(&t)),
                    answer(&mut s, &on("plain")),
                    "{x} {sql}"
                );
                let p = plan(&mut s, &on(&t));
                let limits = p.iter().filter(|l| l.ends_with("Limit")).count();
                assert_eq!(limits, ends, "{sql}: {p:?}");
            }
        }
    }
    assert_eq!(
        plan(&mut s, "SELECT max(b) FROM t0 WHERE a = 2"),
        [
            "Aggregate",
            "  ->  Limit",
            "        Count: 1",
            "        ->  Index Scan Backward using t0_a_b_idx on t0",
            "              Index Cond: ((a = 2) AND (b IS NOT NULL))",
        ]
    );
}

/// Answers taken from PostgreSQL 18.3.
#[test]
fn ordered_reads_answer_as_postgres() {
    check(
        "create table o (id int primary key, cat int, name varchar(10), price numeric(8,2), at timestamptz, f float8, d date); insert into o values (1,1,'b',10.50,'2026-01-03 00:00+00',1.5,'2026-02-01'),(2,1,'a',null,'2026-01-01 00:00+00','NaN','2026-01-01'),(3,2,null,3.00,null,-0.0,null),(4,2,'B',10.5,'2026-01-02 00:00+00',null,'2025-12-31'),(5,null,'ab',-1,'2025-01-01 00:00+00','-Infinity','2026-02-01'),(6,1,'',99.99,'2026-01-04 00:00+00',0,'2024-02-29'),(7,3,'zz','NaN','2026-01-05 00:00+00','Infinity',null); create index o_cat_at on o (cat, at desc); create index o_name on o (name); create index o_price on o (price desc nulls last); create index o_f on o (f); create index o_d on o (d nulls first);",
        &[
            ("select id from o order by id desc limit 3", "7\n6\n5"),
            ("select id from o order by id limit 2 offset 5", "6\n7"),
            ("select id from o order by id desc limit 0", ""),
            (
                "select id from o where cat = 1 order by at desc limit 2",
                "6\n1",
            ),
            ("select id from o where cat = 1 order by at", "2\n1\n6"),
            ("select id from o where cat = 2 order by at desc", "3\n4"),
            (
                "select id from o where cat = 2 order by at desc nulls last",
                "4\n3",
            ),
            (
                "select id, name from o order by name limit 4",
                "6|\n4|B\n2|a\n5|ab",
            ),
            (
                "select id, name from o order by name desc limit 3",
                "3|NULL\n7|zz\n1|b",
            ),
            (
                "select id, name from o order by name desc nulls last limit 2",
                "7|zz\n1|b",
            ),
            (
                "select id, price from o order by price desc nulls last, id limit 4",
                "7|NaN\n6|99.99\n1|10.50\n4|10.50",
            ),
            (
                "select id, price from o where price < 50 order by price desc, id desc limit 2",
                "4|10.50\n1|10.50",
            ),
            (
                "select price from o order by price nulls first limit 3",
                "NULL\n-1.00\n3.00",
            ),
            (
                "select id, f from o order by f desc limit 3",
                "4|NULL\n2|NaN\n7|Infinity",
            ),
            (
                "select id, f from o where f is not null order by f desc limit 3",
                "2|NaN\n7|Infinity\n1|1.5",
            ),
            (
                "select id, f from o where f is not null order by f limit 1",
                "5|-Infinity",
            ),
            (
                "select d from o order by d nulls first limit 3",
                "NULL\nNULL\n2024-02-29",
            ),
            (
                "select d from o order by d desc nulls last limit 3",
                "2026-02-01\n2026-02-01\n2026-01-01",
            ),
            (
                "select d from o where d > '2025-01-01' order by d limit 2",
                "2025-12-31\n2026-01-01",
            ),
            ("select min(id), max(id) from o", "1|7"),
            ("select min(name), max(name) from o", "|zz"),
            ("select min(price), max(price) from o", "-1.00|NaN"),
            ("select min(f), max(f) from o", "-Infinity|NaN"),
            (
                "select min(at), max(at) from o where cat = 1",
                "2026-01-01 00:00:00+00|2026-01-04 00:00:00+00",
            ),
            ("select max(at) from o where cat = 9", "NULL"),
            (
                "select min(d), max(d), count(*) from o",
                "2024-02-29|2026-02-01|7",
            ),
            ("select min(d), max(d) from o", "2024-02-29|2026-02-01"),
            (
                "select cat, (select max(at) from o i where i.cat = o.cat) = max(at) from o group by cat order by cat",
                "1|t\n2|t\n3|t\nNULL|NULL",
            ),
            (
                "select id from o where cat in (2, 1) order by cat, at desc, id limit 4",
                "6\n1\n2\n3",
            ),
            (
                "select id from o where cat in (2, 1) order by cat desc, at, id limit 3",
                "4\n3\n2",
            ),
            ("select max(id) from o where id < 5", "4"),
            ("select max(id) + 1 from o having max(id) > 5", "8"),
            (
                "select (select id from o order by id desc limit 1), (select min(name) from o)",
                "7|",
            ),
            ("select distinct cat from o order by cat limit 2", "1\n2"),
            (
                "select id from (select * from o order by id desc limit 4) q order by id limit 2",
                "4\n5",
            ),
            (
                "select id from o where cat = 1 union all (select id from o order by id desc limit 1) order by 1",
                "1\n2\n6\n7",
            ),
        ],
    );
}

#[test]
fn offset_passes_over_the_rows_it_should() {
    let db = db();
    let mut s = db.session();
    ok(&mut s, "CREATE TABLE o (id int PRIMARY KEY, v int, t text)");
    ok(
        &mut s,
        "INSERT INTO o SELECT * FROM (WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL
             SELECT i + 1 FROM n WHERE i < 500) SELECT i, i % 7, 'row ' || i::text FROM n) r",
    );
    ok(&mut s, "DELETE FROM o WHERE id % 5 = 0");
    // By index, by scan, sorted, filtered, and with something to compute.
    for (select, all) in [
        ("SELECT id, t FROM o ORDER BY id", 400),
        ("SELECT id, t FROM o ORDER BY id DESC", 400),
        ("SELECT t, id FROM o WHERE v = 3 ORDER BY id", 57),
        ("SELECT t, v FROM o ORDER BY v, id", 400),
        ("SELECT id + 1, t || '!' FROM o ORDER BY id", 400),
        ("SELECT id, t FROM o", 400),
    ] {
        let every = q(&mut s, select);
        assert_eq!(every.len(), all, "{select}");
        for offset in [0, 1, 56, 57, 399, 400, 401] {
            for limit in [0, 1, 20, 1000] {
                let sql = format!("{select} LIMIT {limit} OFFSET {offset}");
                let from = offset.min(all);
                let to = (from + limit).min(all);
                assert_eq!(q(&mut s, &sql), every[from..to], "{sql}");
            }
        }
    }
    // An error in a row passed over is still one.
    let e = s.execute("SELECT 1 / (id - 1) FROM o ORDER BY id LIMIT 1 OFFSET 3");
    assert!(e.is_err());
}
