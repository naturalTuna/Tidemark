//! Subqueries in FROM and common table expressions (WITH).

use super::error::code;
use super::tests::{db, fails, ok, q, rows};

fn setup(s: &mut super::Session) {
    ok(s, "CREATE TABLE a (id int PRIMARY KEY, x int, name text)");
    ok(s, "CREATE TABLE b (id int PRIMARY KEY, a_id int, y int)");
    ok(
        s,
        "INSERT INTO a VALUES (1, 10, 'one'), (2, 20, 'two'), (3, 30, 'three')",
    );
    ok(s, "INSERT INTO b VALUES (1, 1, 5), (2, 1, 6), (3, 3, 7)");
}

fn plan(s: &mut super::Session, sql: &str) -> Vec<String> {
    q(s, sql).into_iter().map(|mut r| r.remove(0)).collect()
}

#[test]
fn subqueries_in_from() {
    let db = db();
    let mut s = db.session();
    setup(&mut s);
    assert_eq!(
        q(
            &mut s,
            "SELECT s.n, s.total FROM (SELECT name AS n, x * 2 AS total FROM a) AS s \
             WHERE s.total > 20 ORDER BY s.n"
        ),
        rows(&[&["three", "60"], &["two", "40"]])
    );
    // Column aliases, aggregates inside, a join with a table outside.
    assert_eq!(
        q(
            &mut s,
            "SELECT a.name, c.k FROM a JOIN (SELECT a_id, count(*) FROM b GROUP BY a_id) \
             AS c (aid, k) ON c.aid = a.id ORDER BY a.id"
        ),
        rows(&[&["one", "2"], &["three", "1"]])
    );
    // Unaliased (PostgreSQL 16), nested, and ORDER BY/LIMIT inside.
    assert_eq!(
        q(
            &mut s,
            "SELECT id FROM (SELECT id FROM (SELECT * FROM a ORDER BY x DESC LIMIT 2) t) \
             ORDER BY id"
        ),
        rows(&[&["2"], &["3"]])
    );
    assert_eq!(
        q(&mut s, "SELECT * FROM (VALUES (1, 'x')) v (n, t)"),
        rows(&[&["1", "x"]])
    );
    // An outer filter does not cross a LIMIT.
    assert_eq!(
        q(
            &mut s,
            "SELECT id FROM (SELECT id FROM a ORDER BY id LIMIT 1) t WHERE id > 1"
        ),
        Vec::<Vec<String>>::new()
    );
    assert_eq!(
        fails(&mut s, "SELECT nope FROM (SELECT id FROM a) t").code,
        code::UNDEFINED_COLUMN
    );
    assert_eq!(
        fails(&mut s, "SELECT * FROM (SELECT 1) t (p, q)").code,
        code::INVALID_COLUMN_REFERENCE
    );
    assert_eq!(
        fails(&mut s, "SELECT * FROM a, LATERAL (SELECT a.x) t").code,
        code::FEATURE_NOT_SUPPORTED
    );
}

#[test]
fn outer_filters_reach_the_scans_of_subqueries() {
    let db = db();
    let mut s = db.session();
    setup(&mut s);
    assert_eq!(
        plan(
            &mut s,
            "EXPLAIN SELECT * FROM (SELECT id, x + 1 AS x1 FROM a ORDER BY x) t \
             WHERE t.id = 2 AND t.x1 > 0"
        ),
        [
            "Sort",
            "  Sort Key: x",
            "  ->  Index Scan using a_pkey on a",
            "        Index Cond: (id = 2)",
            "        Filter: ((x + 1) > 0)",
        ]
    );
    // Above an aggregate the filter stays where it is.
    assert_eq!(
        plan(
            &mut s,
            "EXPLAIN SELECT * FROM (SELECT a_id, count(*) AS c FROM b GROUP BY a_id) t \
             WHERE c > 1"
        ),
        [
            "Filter",
            "  Filter: (count(*) > 1)",
            "  ->  HashAggregate",
            "        Group Key: a_id",
            "        ->  Seq Scan on b",
        ]
    );
}

#[test]
fn common_table_expressions() {
    let db = db();
    let mut s = db.session();
    setup(&mut s);
    // A later CTE sees an earlier one; a CTE may be referenced twice.
    assert_eq!(
        q(
            &mut s,
            "WITH big AS (SELECT id, x FROM a WHERE x >= 20), \
                  pairs (l, r) AS (SELECT p.id, q.id FROM big p, big q WHERE p.id < q.id) \
             SELECT * FROM pairs"
        ),
        rows(&[&["2", "3"]])
    );
    // A CTE hides a table of the same name; a nested WITH hides an outer one.
    assert_eq!(
        q(
            &mut s,
            "WITH a AS (SELECT 7 AS id) \
             SELECT a.id, t.v FROM a, (WITH a AS (SELECT 8 AS v) SELECT v FROM a) t"
        ),
        rows(&[&["7", "8"]])
    );
    // Outside its query the CTE is gone.
    assert_eq!(
        q(
            &mut s,
            "SELECT count(*) FROM (WITH a AS (SELECT 1) SELECT * FROM a) t, a"
        ),
        rows(&[&["3"]])
    );
    // MATERIALIZED is accepted; the CTE is inlined all the same.
    assert_eq!(
        q(
            &mut s,
            "WITH m AS MATERIALIZED (SELECT * FROM a) SELECT name FROM m WHERE id = 1"
        ),
        rows(&[&["one"]])
    );
    // An unreferenced CTE is still checked.
    assert_eq!(
        fails(&mut s, "WITH u AS (SELECT nope FROM a) SELECT 1").code,
        code::UNDEFINED_COLUMN
    );
    assert_eq!(
        fails(
            &mut s,
            "WITH c AS (SELECT 1), c AS (SELECT 2) SELECT * FROM c"
        )
        .code,
        code::DUPLICATE_ALIAS
    );
    // A CTE cannot see itself without RECURSIVE.
    assert_eq!(
        fails(&mut s, "WITH c AS (SELECT * FROM c) SELECT * FROM c").code,
        code::UNDEFINED_TABLE
    );
    assert_eq!(
        fails(
            &mut s,
            "WITH RECURSIVE r AS (SELECT 1 UNION ALL SELECT 1 FROM r) SELECT * FROM r"
        )
        .code,
        code::FEATURE_NOT_SUPPORTED
    );
}

#[test]
fn prepared_statements_with_subqueries_take_new_values() {
    let db = db();
    let mut s = db.session();
    setup(&mut s);
    let stmt = super::session::parse(
        "WITH t AS (SELECT * FROM a WHERE id = $1) \
         SELECT name FROM (SELECT * FROM t) u",
    )
    .unwrap()
    .remove(0);
    let types = [super::params::ParamType::from_oid(23)];
    let mut cache = super::params::PlanCache::default();
    for (v, want) in [("2", "two"), ("3", "three")] {
        s.begin_group(false);
        let r = s.run_prepared(&stmt, &types, vec![Some(v.to_owned())], &mut cache);
        s.end_group(r.is_ok()).unwrap();
        let r = r.unwrap();
        assert_eq!(r.rows, [[crate::types::Value::Text(want.to_owned())]]);
    }
}

#[test]
fn scalar_subqueries() {
    let db = db();
    let mut s = db.session();
    setup(&mut s);
    assert_eq!(
        q(
            &mut s,
            "SELECT name, (SELECT max(y) FROM b) FROM a WHERE x > (SELECT min(x) FROM a) \
             ORDER BY id"
        ),
        rows(&[&["two", "7"], &["three", "7"]])
    );
    // No row: NULL. Nested, and in an aggregated query and HAVING.
    assert_eq!(
        q(&mut s, "SELECT (SELECT id FROM a WHERE id > 9) IS NULL"),
        rows(&[&["t"]])
    );
    assert_eq!(
        q(
            &mut s,
            "SELECT count(*), (SELECT (SELECT 40) + 2) FROM a \
             HAVING count(*) > (SELECT count(*) FROM b WHERE y > 5)"
        ),
        rows(&[&["3", "42"]])
    );
    assert_eq!(
        fails(&mut s, "SELECT (SELECT id FROM a)").code,
        code::CARDINALITY_VIOLATION
    );
    assert_eq!(
        fails(&mut s, "SELECT (SELECT id, x FROM a WHERE id = 1)").code,
        code::SYNTAX_ERROR
    );
}

#[test]
fn exists_and_in_subqueries() {
    let db = db();
    let mut s = db.session();
    setup(&mut s);
    assert_eq!(
        q(
            &mut s,
            "SELECT id FROM a WHERE id IN (SELECT a_id FROM b) ORDER BY id"
        ),
        rows(&[&["1"], &["3"]])
    );
    assert_eq!(
        q(
            &mut s,
            "SELECT id FROM a WHERE id NOT IN (SELECT a_id FROM b)"
        ),
        rows(&[&["2"]])
    );
    // A NULL in the subquery makes NOT IN unknown for every other value.
    ok(&mut s, "INSERT INTO b VALUES (4, NULL, 8)");
    assert_eq!(
        q(
            &mut s,
            "SELECT count(*) FROM a WHERE id NOT IN (SELECT a_id FROM b)"
        ),
        rows(&[&["0"]])
    );
    assert_eq!(
        q(
            &mut s,
            "SELECT 1 IN (SELECT a_id FROM b), 2 IN (SELECT a_id FROM b), \
             NULL::int IN (SELECT 1 WHERE false), 2 IN (SELECT 1 WHERE false)"
        ),
        rows(&[&["t", "NULL", "f", "f"]])
    );
    // The two sides are brought to a common type.
    assert_eq!(
        q(
            &mut s,
            "SELECT id FROM a WHERE x::bigint IN (SELECT 20::bigint) \
             OR id IN (SELECT 3.0)"
        ),
        rows(&[&["2"], &["3"]])
    );
    assert_eq!(
        q(
            &mut s,
            "SELECT EXISTS (SELECT 1 FROM b WHERE y > 7), NOT EXISTS (SELECT * FROM b WHERE y > 8)"
        ),
        rows(&[&["t", "t"]])
    );
    // References to the enclosing query come with the next unit.
    assert_eq!(
        fails(
            &mut s,
            "SELECT id FROM a WHERE EXISTS (SELECT 1 FROM b WHERE b.a_id = a.id)"
        )
        .code,
        code::FEATURE_NOT_SUPPORTED
    );
    assert_eq!(
        fails(&mut s, "CREATE TABLE c (v int CHECK (v IN (SELECT 1)))").code,
        code::FEATURE_NOT_SUPPORTED
    );
}

#[test]
fn subqueries_in_dml() {
    let db = db();
    let mut s = db.session();
    setup(&mut s);
    assert_eq!(
        ok(
            &mut s,
            "UPDATE a SET x = (SELECT max(y) FROM b) WHERE id IN (SELECT a_id FROM b)"
        ),
        "UPDATE 2"
    );
    assert_eq!(
        q(&mut s, "SELECT id, x FROM a ORDER BY id"),
        rows(&[&["1", "7"], &["2", "20"], &["3", "7"]])
    );
    assert_eq!(
        ok(
            &mut s,
            "INSERT INTO a VALUES ((SELECT max(id) + 1 FROM a), 0, 'four')"
        ),
        "INSERT 0 1"
    );
    assert_eq!(
        ok(
            &mut s,
            "DELETE FROM b WHERE a_id NOT IN (SELECT id FROM a WHERE x > 10) \
             AND EXISTS (SELECT 1 FROM a WHERE id = 4)"
        ),
        "DELETE 3"
    );
}

#[test]
fn explain_lists_init_plans() {
    let db = db();
    let mut s = db.session();
    setup(&mut s);
    assert_eq!(
        plan(
            &mut s,
            "EXPLAIN SELECT (SELECT max(y) FROM b) FROM a WHERE id IN (SELECT a_id FROM b)"
        ),
        [
            "Seq Scan on a",
            "  Filter: (id IN (InitPlan 1))",
            "  InitPlan 1",
            "    ->  Seq Scan on b",
            "  InitPlan 2",
            "    ->  Aggregate",
            "          ->  Seq Scan on b",
        ]
    );
    assert_eq!(
        plan(
            &mut s,
            "EXPLAIN UPDATE a SET x = (SELECT 1) WHERE EXISTS (SELECT 1 FROM b)"
        ),
        [
            "Update on a",
            "  InitPlan 1",
            "    ->  Result",
            "  ->  Seq Scan on a",
            "        Filter: EXISTS(InitPlan 2)",
            "        InitPlan 2",
            "          ->  Seq Scan on b",
        ]
    );
    // ANALYZE: the subquery's nodes ran (before the scan).
    let lines = plan(
        &mut s,
        "EXPLAIN ANALYZE SELECT * FROM a WHERE x = (SELECT max(y) FROM b)",
    );
    assert!(
        lines[0].starts_with("Seq Scan on a (actual time="),
        "{lines:?}"
    );
    assert!(lines[0].ends_with("rows=0)"), "{lines:?}");
    assert_eq!(lines[1], "  Filter: (x = (InitPlan 1))");
    assert!(lines[3].starts_with("    ->  Aggregate (actual") && lines[3].ends_with("rows=1)"));
}

#[test]
fn prepared_subqueries_use_each_executions_values() {
    let db = db();
    let mut s = db.session();
    setup(&mut s);
    let stmt = super::session::parse(
        "SELECT count(*) FROM a WHERE id IN (SELECT a_id FROM b WHERE y >= $1)",
    )
    .unwrap()
    .remove(0);
    let types = [super::params::ParamType::from_oid(23)];
    let mut cache = super::params::PlanCache::default();
    for (v, want) in [("5", 2i64), ("7", 1), ("9", 0)] {
        s.begin_group(false);
        let r = s.run_prepared(&stmt, &types, vec![Some(v.to_owned())], &mut cache);
        s.end_group(r.is_ok()).unwrap();
        assert_eq!(r.unwrap().rows, [[crate::types::Value::Int8(want)]]);
    }
}
