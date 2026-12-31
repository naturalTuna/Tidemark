//! Statements that do not fit in work_mem give the answers they give in
//! memory.

use super::error::code;
use super::spill::Limits;
use super::tests::{db, fails, ok, q};
use super::*;

/// 4000 rows of `a` and 3000 of `b`, several times the smallest work_mem:
/// keys with few and with many rows, some of them NULL.
fn setup(s: &mut Session) {
    ok(
        s,
        "CREATE TABLE a (id int PRIMARY KEY, k int, t text, n numeric, f float8, pad text);
         CREATE TABLE b (id int PRIMARY KEY, k int, u text, pad text);
         INSERT INTO a SELECT i, CASE WHEN i % 11 = 0 THEN NULL WHEN i % 3 = 0 THEN 7
             ELSE i * 7919 % 2003 END, 'text ' || i * 31 % 997, i * 13 % 101 / 4.0, i % 17, repeat('p', 200)
             FROM generate_series(1, 4000) i;
         INSERT INTO b SELECT i, CASE WHEN i % 13 = 0 THEN NULL WHEN i % 50 = 0 THEN 7
             ELSE i * 104729 % 2503 END, repeat('u', i % 40) || i, repeat('q', 200)
             FROM generate_series(1, 3000) i;",
    );
}

/// The kilobytes written to disk according to EXPLAIN ANALYZE.
fn disk(s: &mut Session, sql: &str) -> u64 {
    let lines = q(s, &format!("EXPLAIN ANALYZE {sql}"));
    (lines.iter())
        .filter_map(|l| {
            l[0].split("Disk: ")
                .nth(1)?
                .strip_suffix("kB")?
                .parse::<u64>()
                .ok()
        })
        .sum()
}

#[test]
fn answers_do_not_depend_on_work_mem() {
    if spill::always_full() {
        return; // work_mem makes no difference then
    }
    let db = db();
    let mut s = db.session();
    setup(&mut s);
    // Whether the order of the rows is part of the answer.
    let (ordered, any) = (true, false);
    for (order, sql) in [
        // Sorts: ties keep their order, so a unique last key is not needed.
        (ordered, "SELECT * FROM a ORDER BY t"),
        (ordered, "SELECT t, k, id FROM a ORDER BY k DESC NULLS LAST, n"),
        (ordered, "SELECT id FROM a ORDER BY abs(id - 2000), t || 'x' DESC"),
        (ordered, "SELECT id, t FROM a ORDER BY n, f LIMIT 1500 OFFSET 700"),
        (ordered, "SELECT id, t FROM a ORDER BY n, f LIMIT 3"),
        (ordered, "SELECT x FROM (SELECT repeat('z', 50) || id % 7 AS x FROM a) q ORDER BY x"),
        // Joins of every kind, with keys that have many rows on both sides.
        (any, "SELECT a.id, b.id, u FROM a JOIN b ON a.k = b.k"),
        (any, "SELECT a.id, b.id, u FROM a LEFT JOIN b ON a.k = b.k AND a.id < b.id"),
        (any, "SELECT a.id, b.id, t FROM a RIGHT JOIN b ON a.k = b.k AND a.id > b.id + 3000"),
        (any, "SELECT a.id, b.id, t, u FROM a FULL JOIN b ON a.k = b.k AND a.id % 5 = 1"),
        (any, "SELECT count(*), sum(a.id) FROM a JOIN b ON a.k = b.k JOIN a c ON c.id = b.id"),
        // Nested loops.
        (any, "SELECT a.id, b.id, u FROM (SELECT * FROM b WHERE id < 60) b LEFT JOIN a ON a.id > b.id + 3950"),
        (any, "SELECT a.id, b.id FROM (SELECT * FROM a WHERE id < 5) a FULL JOIN b ON true"),
        // Aggregates.
        (any, "SELECT k, count(*), sum(n), avg(f), min(t), max(id) FROM a GROUP BY k"),
        (any, "SELECT t, k, count(*) FROM a GROUP BY t, k HAVING count(*) > 1"),
        (any, "SELECT count(DISTINCT t), count(DISTINCT k), sum(DISTINCT n), count(*) FROM a"),
        (any, "SELECT k, count(DISTINCT t), string_agg(DISTINCT t, ','), max(id) FROM a GROUP BY k"),
        (any, "SELECT k, string_agg(t, '-' ORDER BY id DESC), array_agg(id) FROM a GROUP BY k"),
        (any, "SELECT array_agg(DISTINCT k), string_agg(DISTINCT t, ',' ORDER BY t DESC) FROM a"),
        (any, "SELECT count(*) FROM a WHERE id < 0"),
        (any, "SELECT k, count(*) FROM a WHERE id < 0 GROUP BY k"),
        // Sets.
        (any, "SELECT DISTINCT t, k FROM a"),
        (any, "SELECT DISTINCT k FROM a ORDER BY k"),
        (any, "SELECT k FROM a UNION SELECT k FROM b"),
        (any, "SELECT k FROM a INTERSECT SELECT k FROM b"),
        (any, "SELECT k FROM a INTERSECT ALL SELECT k FROM b"),
        (any, "SELECT id, t FROM a EXCEPT SELECT id, 'text ' || id * 31 % 997 FROM b"),
        (any, "SELECT k FROM a EXCEPT ALL SELECT k FROM b"),
        // Windows: a large partition, and many small ones.
        (
            any,
            "SELECT id, row_number() OVER w, rank() OVER w, dense_rank() OVER w, ntile(7) OVER w,
                 lag(t) OVER w, lead(id, 900, -1) OVER w, first_value(id) OVER w,
                 last_value(t) OVER w, percent_rank() OVER w, cume_dist() OVER w,
                 sum(n) OVER w, nth_value(id, 1200) OVER w
             FROM a WINDOW w AS (PARTITION BY k = 7 ORDER BY n)",
        ),
        (
            any,
            "SELECT id, count(*) OVER (PARTITION BY t), sum(id) OVER (ORDER BY id
                 ROWS BETWEEN 3 PRECEDING AND 2 FOLLOWING), max(t) OVER () FROM a",
        ),
        // Subqueries and recursion.
        (any, "SELECT id FROM a WHERE k IN (SELECT k FROM b) AND id % 2 = 0"),
        (
            any,
            "WITH RECURSIVE r (i, t) AS (SELECT id, t FROM a UNION ALL
                 SELECT i - 1500, t FROM r WHERE i > 1500) SELECT i, count(*), min(t) FROM r GROUP BY i",
        ),
        (
            any,
            "WITH RECURSIVE r (i) AS (SELECT 1 UNION SELECT i * 5 % 4001 FROM r)
             SELECT count(*), sum(i) FROM r",
        ),
    ] {
        ok(&mut s, "SET work_mem = '1GB'");
        let mut want = q(&mut s, sql);
        ok(&mut s, "SET work_mem = '64kB'");
        let mut got = q(&mut s, sql);
        if !order {
            want.sort();
            got.sort();
        }
        assert_eq!(got.len(), want.len(), "{sql}");
        let differ = got.iter().zip(&want).find(|(g, w)| g != w);
        assert_eq!(differ, None, "{sql}");
    }
}

#[test]
fn every_operator_uses_the_disk() {
    if spill::always_full() {
        return;
    }
    let db = db();
    let mut s = db.session();
    setup(&mut s);
    for sql in [
        "SELECT * FROM a ORDER BY t",
        "SELECT id, t FROM a ORDER BY n LIMIT 3500",
        "SELECT max(b.pad) FROM a JOIN b ON a.k = b.k",
        "SELECT max(b.pad) FROM (SELECT * FROM a WHERE id < 3) x JOIN b ON x.id < b.id",
        "SELECT t, k, max(pad) FROM a GROUP BY t, k",
        "SELECT count(DISTINCT id || pad) FROM a",
        "SELECT count(*) FROM (SELECT DISTINCT id, pad FROM a) x",
        "SELECT count(*) FROM (SELECT id, pad FROM a INTERSECT SELECT id, pad FROM b) x",
        "SELECT max(pad) OVER () FROM a",
        "WITH RECURSIVE r (i, t) AS (SELECT id, pad FROM a UNION ALL
             SELECT i - 4000, t FROM r WHERE i > 4000) SELECT count(*) FROM r",
    ] {
        ok(&mut s, "SET work_mem = '64MB'");
        assert_eq!(disk(&mut s, sql), 0, "in memory: {sql}");
        ok(&mut s, "SET work_mem = '64kB'");
        assert!(disk(&mut s, sql) > 0, "on disk: {sql}");
    }
}

#[test]
fn results_larger_than_work_mem() {
    let db = db();
    let mut s = db.session();
    ok(&mut s, "SET work_mem = '64kB'");
    let big = "SELECT i, repeat('x', 100) FROM generate_series(1, 3000) i";
    let stmt = session::parse(big).unwrap().remove(0);
    let mut r = s.run(&stmt).unwrap();
    assert_eq!(r.tag, "SELECT 3000");
    assert!(r.rows.len() < 1000 && r.spilled.is_some());
    r.load().unwrap();
    let ids: Vec<_> = r.rows.iter().map(|r| r[0].clone()).collect();
    let want: Vec<_> = (1..=3000).map(crate::types::Value::Int4).collect();
    assert_eq!(ids, want);

    // Rows on their way into a table and out of RETURNING.
    ok(&mut s, "CREATE TABLE t (i int, x text)");
    let returned = q(&mut s, &format!("INSERT INTO t {big} RETURNING i, x"));
    assert_eq!(returned.len(), 3000);
    assert_eq!(
        q(&mut s, "SELECT count(*), sum(i) FROM t"),
        [["3000", "4501500"]]
    );
    assert_eq!(q(&mut s, "UPDATE t SET i = i + 1 RETURNING i").len(), 3000);

    // Cursors: what is left at the commit, and moving back.
    ok(
        &mut s,
        "BEGIN; DECLARE c SCROLL CURSOR WITH HOLD FOR SELECT i, x FROM t; COMMIT",
    );
    assert_eq!(q(&mut s, "FETCH ALL FROM c").len(), 3000);
    assert_eq!(q(&mut s, "FETCH ABSOLUTE 2900 FROM c")[0][0], "2901");
    assert_eq!(q(&mut s, "FETCH ABSOLUTE 2 FROM c")[0][0], "3");
    assert_eq!(
        q(&mut s, "FETCH BACKWARD ALL FROM c"),
        [["2".to_owned(), "x".repeat(100)]]
    );
    assert_eq!(ok(&mut s, "MOVE FORWARD ALL FROM c"), "MOVE 3000");
    assert_eq!(q(&mut s, "FETCH BACKWARD 3000 FROM c").len(), 3000);

    let r = s.execute("COPY t TO STDOUT").unwrap().remove(0);
    let mut lines = 0;
    let out = r.copy_out.unwrap();
    out.for_each_line(|_| {
        lines += 1;
        Ok::<_, SqlError>(())
    })
    .unwrap();
    assert_eq!((lines, r.tag.as_str()), (3000, "COPY 3000"));
}

pub(super) fn db_with(limits: Limits) -> std::sync::Arc<Database> {
    let db = db();
    let s = db.default_settings();
    db.set_defaults(SessionDefaults {
        policy: crate::lock::WaitPolicy {
            lock_timeout: s.lock_timeout,
            deadlock_timeout: s.deadlock_timeout,
        },
        statement_timeout: None,
        time_zone: crate::types::zone::utc(),
        idle_in_transaction_session_timeout: None,
        limits,
    });
    db
}

/// What cannot go to disk fails the statement, and only that.
#[test]
fn a_statement_fails_at_its_limits() {
    let db = db_with(Limits {
        work_mem: 1 << 20,
        statement: 2 << 20,
        temp_file: Some(4 << 20),
        ..Limits::default()
    });
    let mut s = db.session();
    let many = "generate_series(1, 100000) i";
    for sql in [
        format!("SELECT array_agg(i) FROM {many}"),
        format!("SELECT 1 WHERE 5 IN (SELECT i FROM {many})"),
        format!("SELECT ARRAY(SELECT i FROM {many})"),
        "WITH RECURSIVE r (i) AS (SELECT 1 UNION SELECT i + 1 FROM r) SELECT count(*) FROM r"
            .to_owned(),
    ] {
        // SET does not get around it.
        ok(&mut s, "SET work_mem = '1GB'");
        let e = fails(&mut s, &sql);
        assert_eq!(e.code, code::OUT_OF_MEMORY, "{sql}: {e}");
        assert_eq!(q(&mut s, "SELECT 1"), [["1"]]);
    }
    // The disk, too: also an endless recursion ends.
    for sql in [
        format!("SELECT i FROM {many} ORDER BY repeat('x', 100) || i"),
        "WITH RECURSIVE r (i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM r) SELECT i FROM r"
            .to_owned(),
    ] {
        let e = fails(&mut s, &sql);
        assert_eq!(e.code, code::CONFIGURATION_LIMIT_EXCEEDED, "{sql}: {e}");
        assert_eq!(q(&mut s, "SELECT 1"), [["1"]]);
    }
    // Distinct values can go to disk.
    let count = format!("SELECT count(DISTINCT i) FROM {many}");
    assert_eq!(q(&mut s, &count), [["100000"]]);
}

#[test]
fn work_mem_is_a_setting() {
    let db = db();
    let mut s = db.session();
    assert_eq!(q(&mut s, "SHOW work_mem"), [["32MB"]]);
    ok(&mut s, "BEGIN; SET LOCAL work_mem = 128");
    assert_eq!(q(&mut s, "SHOW work_mem"), [["128kB"]]);
    ok(&mut s, "COMMIT");
    assert_eq!(q(&mut s, "SHOW work_mem"), [["32MB"]]);
    let e = fails(&mut s, "SET work_mem = '1kB'");
    assert_eq!(e.code, code::INVALID_PARAMETER_VALUE);
}
