use super::error::code;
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
        "EXPLAIN ANALYZE SELECT * FROM a",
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
