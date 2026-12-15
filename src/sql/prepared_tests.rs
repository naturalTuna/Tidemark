//! Prepared statements bound once and reused (params::PlanCache).

use std::time::Duration;

use super::error::code;
use super::params::{ParamType, PlanCache};
use super::session::parse;
use super::tests::{db, ok, q, rows};
use super::{QueryResult, Session, SqlError};
use crate::sql::datum::format_value;

/// One prepared statement: its AST, parameter types and plan cache.
struct Stmt {
    stmt: sqlparser::ast::Statement,
    types: Vec<ParamType>,
    cache: PlanCache,
}

fn prepare(sql: &str, oids: &[u32]) -> Stmt {
    Stmt {
        stmt: parse(sql).unwrap().remove(0),
        types: oids.iter().map(|&o| ParamType::from_oid(o)).collect(),
        cache: PlanCache::default(),
    }
}

/// Bind + Execute + Sync.
fn exec(s: &mut Session, p: &mut Stmt, values: &[Option<&str>]) -> Result<QueryResult, SqlError> {
    let raw = values.iter().map(|v| v.map(str::to_owned)).collect();
    s.begin_group(false);
    let r = s.run_prepared(&p.stmt, &p.types, raw, &mut p.cache);
    s.end_group(r.is_ok()).unwrap();
    r
}

fn text_rows(r: &QueryResult) -> Vec<Vec<String>> {
    r.rows
        .iter()
        .map(|row| {
            row.iter()
                .map(|v| format_value(v).unwrap_or_else(|| "NULL".to_owned()))
                .collect()
        })
        .collect()
}

fn run(s: &mut Session, p: &mut Stmt, values: &[Option<&str>]) -> Vec<Vec<String>> {
    let r = exec(s, p, values).unwrap_or_else(|e| panic!("{e} ({})", e.code));
    text_rows(&r)
}

#[test]
fn plans_are_reused_with_new_values() {
    let db = db();
    let mut s = db.session();
    ok(
        &mut s,
        "CREATE TABLE t (a int PRIMARY KEY, b text, c varchar(3))",
    );
    ok(&mut s, "INSERT INTO t VALUES (1, 'x', 'p'), (2, 'y', 'q')");

    // Unspecified types take the type of the column they meet.
    let mut sel = prepare("SELECT b FROM t WHERE a = $1", &[0]);
    assert_eq!(run(&mut s, &mut sel, &[Some("1")]), rows(&[&["x"]]));
    assert!(sel.cache.entry.is_some());
    assert_eq!(run(&mut s, &mut sel, &[Some("2")]), rows(&[&["y"]]));
    assert_eq!(run(&mut s, &mut sel, &[None]), rows(&[]));
    let e = exec(&mut s, &mut sel, &[Some("one")]).unwrap_err();
    assert_eq!(e.code, code::INVALID_TEXT_REPRESENTATION);
    assert_eq!(run(&mut s, &mut sel, &[Some("1")]), rows(&[&["x"]]));

    // Declared types, and a parameter used twice.
    let mut sel8 = prepare("SELECT a FROM t WHERE a = $1 OR a = $1 + 1", &[20]);
    assert_eq!(
        run(&mut s, &mut sel8, &[Some("1")]),
        rows(&[&["1"], &["2"]])
    );
    assert_eq!(run(&mut s, &mut sel8, &[Some("2")]), rows(&[&["2"]]));

    // DML: assignment rules apply to each execution's values.
    let mut ins = prepare("INSERT INTO t VALUES ($1, $2, $3)", &[0, 0, 0]);
    run(&mut s, &mut ins, &[Some("3"), Some("z"), Some("abc")]);
    assert!(ins.cache.entry.is_some());
    let e = exec(&mut s, &mut ins, &[Some("4"), Some("w"), Some("abcd")]).unwrap_err();
    assert_eq!(e.code, code::STRING_DATA_RIGHT_TRUNCATION);
    let e = exec(&mut s, &mut ins, &[Some("3"), None, None]).unwrap_err();
    assert_eq!(e.code, code::UNIQUE_VIOLATION);
    let mut upd = prepare("UPDATE t SET b = $2 WHERE a = $1", &[0, 0]);
    run(&mut s, &mut upd, &[Some("3"), Some("zz")]);
    run(&mut s, &mut upd, &[Some("1"), Some("xx")]);
    let mut del = prepare("DELETE FROM t WHERE a = $1", &[23]);
    run(&mut s, &mut del, &[Some("2")]);
    assert_eq!(
        q(&mut s, "SELECT a, b, c FROM t ORDER BY a"),
        rows(&[&["1", "xx", "p"], &["3", "zz", "abc"]])
    );

    // An index scan is chosen for each execution's value.
    let mut idx = prepare("SELECT b FROM t WHERE a >= $1 ORDER BY a", &[0]);
    assert_eq!(run(&mut s, &mut idx, &[Some("2")]), rows(&[&["zz"]]));
    assert_eq!(
        run(&mut s, &mut idx, &[Some("0")]),
        rows(&[&["xx"], &["zz"]])
    );
}

#[test]
fn statements_that_depend_on_the_execution_are_not_cached() {
    let db = db();
    let mut s = db.session();
    ok(&mut s, "CREATE TABLE t (a int)");
    ok(&mut s, "INSERT INTO t VALUES (1), (2), (3)");
    let mut lim = prepare("SELECT a FROM t ORDER BY a LIMIT $1", &[0]);
    assert_eq!(run(&mut s, &mut lim, &[Some("1")]), rows(&[&["1"]]));
    assert!(lim.cache.entry.is_none());
    assert_eq!(run(&mut s, &mut lim, &[Some("2")]), rows(&[&["1"], &["2"]]));
    let mut view = prepare("SELECT count(*) FROM pg_stat_activity WHERE pid > $1", &[0]);
    run(&mut s, &mut view, &[Some("0")]);
    assert!(view.cache.entry.is_none());
}

#[test]
fn catalog_changes_rebind_cached_statements() {
    let db = db();
    let mut s = db.session();
    let mut other = db.session();
    ok(&mut s, "CREATE TABLE t (a int, b int)");
    ok(&mut s, "INSERT INTO t VALUES (1, 10)");
    let mut sel = prepare("SELECT * FROM t WHERE a = $1", &[0]);
    assert_eq!(run(&mut s, &mut sel, &[Some("1")]), rows(&[&["1", "10"]]));

    // Another session replaces the table: the next execution sees it.
    ok(&mut other, "DROP TABLE t");
    ok(&mut other, "CREATE TABLE t (a text, b text, c text)");
    ok(&mut other, "INSERT INTO t VALUES ('1', 'x', 'y')");
    assert_eq!(
        run(&mut s, &mut sel, &[Some("1")]),
        rows(&[&["1", "x", "y"]])
    );
    ok(&mut other, "DROP TABLE t");
    let e = exec(&mut s, &mut sel, &[Some("1")]).unwrap_err();
    assert_eq!(e.code, code::UNDEFINED_TABLE);

    // Within a transaction that changed the catalogs, its own DDL counts.
    ok(&mut s, "CREATE TABLE t (a int)");
    ok(&mut s, "INSERT INTO t VALUES (1)");
    assert_eq!(run(&mut s, &mut sel, &[Some("1")]), rows(&[&["1"]]));
    ok(&mut s, "BEGIN");
    ok(&mut s, "DROP TABLE t");
    ok(&mut s, "CREATE TABLE t (a int, d int)");
    ok(&mut s, "INSERT INTO t VALUES (1, NULL)");
    assert_eq!(run(&mut s, &mut sel, &[Some("1")]), rows(&[&["1", "NULL"]]));
    ok(&mut s, "ROLLBACK");
    assert_eq!(run(&mut s, &mut sel, &[Some("1")]), rows(&[&["1"]]));
    assert!(sel.cache.entry.is_some());
    let cols = s
        .describe_prepared(&sel.cache, || unreachable!("described from the cache"))
        .unwrap()
        .unwrap();
    assert_eq!(cols.len(), 1);
}

#[test]
fn cached_statements_take_their_locks() {
    let db = db();
    let mut s = db.session();
    let mut other = db.session();
    ok(&mut s, "CREATE TABLE t (a int)");
    ok(&mut s, "INSERT INTO t VALUES (1)");
    let mut sel = prepare("SELECT a FROM t WHERE a = $1", &[0]);
    assert_eq!(run(&mut s, &mut sel, &[Some("1")]), rows(&[&["1"]]));
    assert!(sel.cache.entry.is_some());

    // A DROP in progress holds the table's lock: the cached statement
    // waits for it, then finds the table gone.
    ok(&mut other, "BEGIN");
    ok(&mut other, "DROP TABLE t");
    let r = std::thread::scope(|sc| {
        let h = sc.spawn(|| exec(&mut s, &mut sel, &[Some("1")]));
        std::thread::sleep(Duration::from_millis(200));
        assert!(!h.is_finished(), "the cached statement should wait");
        ok(&mut other, "COMMIT");
        h.join().unwrap()
    });
    assert_eq!(r.unwrap_err().code, code::UNDEFINED_TABLE);
}

#[test]
fn cached_statements_take_each_transactions_start() {
    let db = db();
    let mut s = db.session();
    ok(&mut s, "CREATE TABLE h (n int, t timestamp)");
    let mut ins = prepare("INSERT INTO h VALUES ($1, CURRENT_TIMESTAMP)", &[0]);
    let mut now = prepare(
        "SELECT now() = transaction_timestamp(), now() > $1",
        &[1114],
    );
    assert_eq!(
        run(&mut s, &mut now, &[Some("2000-01-01 00:00:00")]),
        rows(&[&["t", "t"]])
    );
    assert!(now.cache.entry.is_some());
    run(&mut s, &mut ins, &[Some("1")]);
    assert!(ins.cache.entry.is_some());
    std::thread::sleep(Duration::from_millis(5));
    run(&mut s, &mut ins, &[Some("2")]);

    // Each implicit transaction stored its own start.
    let t = q(&mut s, "SELECT t FROM h ORDER BY n");
    assert_eq!(t.len(), 2);
    assert_ne!(t[0], t[1]);
    // Within one transaction, every execution gets the same start.
    ok(&mut s, "BEGIN");
    run(&mut s, &mut ins, &[Some("3")]);
    std::thread::sleep(Duration::from_millis(5));
    run(&mut s, &mut ins, &[Some("4")]);
    assert_eq!(
        q(&mut s, "SELECT count(*) FROM h WHERE t = now()"),
        rows(&[&["2"]])
    );
    ok(&mut s, "COMMIT");
}

#[test]
fn explain_shows_each_executions_parameter_values() {
    let db = db();
    let mut s = db.session();
    ok(&mut s, "CREATE TABLE t (a int PRIMARY KEY, b text)");
    let mut p = prepare("EXPLAIN SELECT b FROM t WHERE a = $1", &[23]);
    assert_eq!(
        run(&mut s, &mut p, &[Some("7")]),
        rows(&[
            &["Index Scan using t_pkey on t"],
            &["  Index Cond: (a = 7)"]
        ])
    );
    assert!(p.cache.entry.is_some());
    assert_eq!(
        run(&mut s, &mut p, &[Some("8")]),
        rows(&[
            &["Index Scan using t_pkey on t"],
            &["  Index Cond: (a = 8)"]
        ])
    );
    let cols = s
        .describe_prepared(&p.cache, || unreachable!())
        .unwrap()
        .unwrap();
    assert_eq!(cols[0].name, "QUERY PLAN");
}
