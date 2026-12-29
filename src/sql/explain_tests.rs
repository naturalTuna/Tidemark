use super::error::code;
use super::func_tests::answer;
use super::tests::{db, fails, ok, q};

fn plan(s: &mut super::Session, sql: &str) -> Vec<String> {
    q(s, sql).into_iter().map(|mut r| r.remove(0)).collect()
}

fn setup(s: &mut super::Session) {
    ok(s, "CREATE TABLE a (id int PRIMARY KEY, x int, name text)");
    ok(s, "CREATE TABLE b (id int PRIMARY KEY, a_id int, y int)");
    ok(s, "CREATE INDEX b_a_id_y ON b (a_id, y)");
    ok(s, "INSERT INTO a VALUES (1, 10, 'one'), (2, 20, 'two')");
}

#[test]
fn explain_shows_scans_with_index_conditions_and_filters() {
    let db = db();
    let mut s = db.session();
    setup(&mut s);
    assert_eq!(
        plan(&mut s, "EXPLAIN SELECT * FROM a WHERE x > 5"),
        ["Seq Scan on a", "  Filter: (x > 5)"]
    );
    assert_eq!(
        plan(&mut s, "EXPLAIN SELECT name FROM a WHERE id = 1 AND x <> 3"),
        [
            "Index Scan using a_pkey on a",
            "  Index Cond: (id = 1)",
            "  Filter: (x <> 3)",
        ]
    );
    // Equality on the first column, range on the second.
    assert_eq!(
        plan(
            &mut s,
            "EXPLAIN SELECT * FROM b WHERE y >= 3 AND a_id = 1 AND y < 9"
        ),
        [
            "Index Scan using b_a_id_y on b",
            "  Index Cond: ((a_id = 1) AND (y >= 3) AND (y < 9))",
        ]
    );
    assert_eq!(plan(&mut s, "EXPLAIN SELECT 1"), ["Result"]);
}

#[test]
fn explain_shows_joins_aggregates_sort_and_limit() {
    let db = db();
    let mut s = db.session();
    setup(&mut s);
    assert_eq!(
        plan(
            &mut s,
            "EXPLAIN SELECT a.name, count(*) FROM a LEFT JOIN b ON b.a_id = a.id \
             WHERE a.x > 1 GROUP BY a.name ORDER BY a.name DESC LIMIT 5 OFFSET 1"
        ),
        [
            "Limit",
            "  Count: 5",
            "  Offset: 1",
            "  ->  Sort",
            "        Sort Key: a.name DESC",
            "        Top-N: 6",
            "        ->  HashAggregate",
            "              Group Key: a.name",
            "              ->  Hash Left Join",
            "                    Hash Cond: (a.id = b.a_id)",
            "                    ->  Seq Scan on a",
            "                          Filter: (a.x > 1)",
            "                    ->  Seq Scan on b",
        ]
    );
    assert_eq!(
        plan(&mut s, "EXPLAIN SELECT * FROM a, b WHERE a.x < b.y"),
        [
            "Nested Loop",
            "  Join Filter: (a.x < b.y)",
            "  ->  Seq Scan on a",
            "  ->  Seq Scan on b",
        ]
    );
}

#[test]
fn explain_of_dml_does_not_run_it() {
    let db = db();
    let mut s = db.session();
    setup(&mut s);
    assert_eq!(
        plan(&mut s, "EXPLAIN UPDATE a SET x = x + 1 WHERE id = 2"),
        [
            "Update on a",
            "  ->  Index Scan using a_pkey on a",
            "        Index Cond: (id = 2)",
        ]
    );
    assert_eq!(
        plan(&mut s, "EXPLAIN DELETE FROM a"),
        ["Delete on a", "  ->  Seq Scan on a"]
    );
    assert_eq!(
        plan(&mut s, "EXPLAIN INSERT INTO a VALUES (3, 30, 'three')"),
        ["Insert on a", "  ->  Values Scan", "        Rows: 1"]
    );
    assert_eq!(
        q(&mut s, "SELECT id, x FROM a ORDER BY id"),
        [["1", "10"], ["2", "20"]]
    );
    let r = s.execute("EXPLAIN SELECT 1").unwrap();
    assert_eq!(r[0].tag, "EXPLAIN");
    assert_eq!(r[0].columns[0].name, "QUERY PLAN");
}

#[test]
fn explain_options_other_than_the_plain_form_are_unsupported() {
    let db = db();
    let mut s = db.session();
    setup(&mut s);
    for sql in [
        "EXPLAIN VERBOSE SELECT * FROM a",
        "EXPLAIN (FORMAT JSON) SELECT * FROM a",
        "EXPLAIN CREATE TABLE c (id int)",
    ] {
        assert_eq!(
            fails(&mut s, sql).code,
            code::FEATURE_NOT_SUPPORTED,
            "{sql}"
        );
    }
    assert_eq!(
        fails(&mut s, "EXPLAIN SELECT * FROM nope").code,
        code::UNDEFINED_TABLE
    );
}

/// The plan with each `time=a..b` and the execution time replaced by `T`.
fn analyzed(s: &mut super::Session, sql: &str) -> Vec<String> {
    plan(s, sql)
        .into_iter()
        .map(|l| {
            if let Some(rest) = l.strip_prefix("Execution Time: ") {
                assert!(rest.ends_with(" ms"), "{l}");
                return "Execution Time: T ms".to_owned();
            }
            let Some(at) = l.find("time=") else {
                return l;
            };
            let end = at + l[at..].find(' ').unwrap();
            let times = &l[at + 5..end];
            let (first, total) = times.split_once("..").unwrap();
            let (first, total): (f64, f64) = (first.parse().unwrap(), total.parse().unwrap());
            assert!(first <= total, "{l}");
            format!("{}time=T..T{}", &l[..at], &l[end..])
        })
        .collect()
}

#[test]
fn explain_analyze_reports_actual_rows_per_node() {
    let db = db();
    let mut s = db.session();
    setup(&mut s);
    ok(
        &mut s,
        "INSERT INTO b VALUES (1, 1, 5), (2, 1, 6), (3, 2, 7)",
    );
    assert_eq!(
        analyzed(
            &mut s,
            "EXPLAIN ANALYZE SELECT a.name, count(*) FROM a JOIN b ON b.a_id = a.id \
             GROUP BY a.name ORDER BY count(*) DESC LIMIT 1"
        ),
        [
            "Limit (actual time=T..T rows=1)",
            "  Count: 1",
            "  ->  Sort (actual time=T..T rows=1)",
            "        Sort Key: count(*) DESC",
            "        Top-N: 1",
            "        ->  HashAggregate (actual time=T..T rows=2)",
            "              Group Key: a.name",
            "              ->  Hash Join (actual time=T..T rows=3)",
            "                    Hash Cond: (a.id = b.a_id)",
            "                    ->  Seq Scan on a (actual time=T..T rows=2)",
            "                    ->  Seq Scan on b (actual time=T..T rows=3)",
            "Execution Time: T ms",
        ]
    );
    assert_eq!(
        analyzed(&mut s, "EXPLAIN ANALYZE SELECT * FROM a LIMIT 0"),
        [
            "Limit (actual time=T..T rows=0)",
            "  Count: 0",
            "  ->  Seq Scan on a (never executed)",
            "Execution Time: T ms",
        ]
    );
}

#[test]
fn explain_analyze_runs_changes() {
    let db = db();
    let mut s = db.session();
    setup(&mut s);
    ok(&mut s, "BEGIN");
    assert_eq!(
        analyzed(
            &mut s,
            "EXPLAIN ANALYZE UPDATE a SET x = x + 1 WHERE x >= 10"
        ),
        [
            "Update on a (actual time=T..T rows=2)",
            "  ->  Seq Scan on a (actual time=T..T rows=2)",
            "        Filter: (x >= 10)",
            "Execution Time: T ms",
        ]
    );
    assert_eq!(
        analyzed(&mut s, "EXPLAIN ANALYZE DELETE FROM a WHERE id = 1"),
        [
            "Delete on a (actual time=T..T rows=1)",
            "  ->  Index Scan using a_pkey on a (actual time=T..T rows=1)",
            "        Index Cond: (id = 1)",
            "Execution Time: T ms",
        ]
    );
    assert_eq!(
        analyzed(
            &mut s,
            "EXPLAIN ANALYZE INSERT INTO a SELECT id + 10, x, name FROM a"
        ),
        [
            "Insert on a (actual time=T..T rows=1)",
            "  ->  Seq Scan on a (actual time=T..T rows=1)",
            "Execution Time: T ms",
        ]
    );
    assert_eq!(
        q(&mut s, "SELECT id, x FROM a ORDER BY id"),
        [["2", "21"], ["12", "21"]]
    );
    ok(&mut s, "ROLLBACK");
    assert_eq!(
        q(&mut s, "SELECT id, x FROM a ORDER BY id"),
        [["1", "10"], ["2", "20"]]
    );
}

#[test]
fn explain_shows_an_in_list_as_an_index_condition() {
    let db = db();
    let mut s = db.session();
    s.execute("CREATE TABLE t (a INT, b INT); CREATE INDEX t_a_b ON t (a, b)")
        .unwrap();
    let mut plan = |cond: &str| {
        answer(&mut s, &format!("EXPLAIN SELECT 1 FROM t WHERE {cond}"))
            .lines()
            .map(str::trim)
            .collect::<Vec<_>>()
            .join("; ")
    };
    assert_eq!(
        plan("a IN (1, 2) AND b > 3"),
        "Index Scan using t_a_b on t; Index Cond: ((a IN (1, 2)) AND (b > 3))"
    );
    assert_eq!(
        plan("a IN (1, 2) AND b IN (3, 4)"),
        "Index Scan using t_a_b on t; Index Cond: (a IN (1, 2)); Filter: (b IN (3, 4))"
    );
    assert_eq!(
        plan("a IN (1, 2) AND a = 2 AND b < 9 AND b > 3"),
        "Index Scan using t_a_b on t; \
         Index Cond: ((a = 2) AND (b < 9) AND (b > 3)); Filter: (a IN (1, 2))"
    );
}
