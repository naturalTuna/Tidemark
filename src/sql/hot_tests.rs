//! HOT updates seen through SQL: index scans, statistics, index builds
//! over HOT chains and foreign keys.

use super::Session;
use super::error::code;
use super::tests::{db, fails, ok, plan_nodes, q, rows, table_oid};

fn size(s: &mut Session, view: &str, column: &str, name: &str) -> String {
    q(
        s,
        &format!("SELECT size_bytes FROM {view} WHERE {column} = '{name}'"),
    )[0][0]
        .clone()
}

fn uses_index(s: &mut Session, sql: &str) -> bool {
    plan_nodes(s, sql)
        .iter()
        .any(|n| n.starts_with("IndexScan"))
}

#[test]
fn updates_that_keep_index_keys_are_hot() {
    let db = db();
    let mut s = db.session();
    ok(&mut s, "CREATE TABLE t (a int PRIMARY KEY, b int, c int)");
    ok(&mut s, "CREATE INDEX t_c ON t (c)");
    ok(&mut s, "INSERT INTO t VALUES (1, 0, 0), (2, 0, 0)");
    let pkey = size(&mut s, "tm_indexes", "index_name", "t_pkey");
    let by_c = size(&mut s, "tm_indexes", "index_name", "t_c");
    for i in 1..=500 {
        ok(&mut s, &format!("UPDATE t SET b = {i} WHERE a = 1"));
    }
    let st = db.stats().get(table_oid(&db, "t"));
    assert_eq!((st.n_tup_upd, st.n_tup_hot_upd), (500, 500));
    // Pruned on the way, chain by chain: one heap page, no index growth.
    assert_eq!(size(&mut s, "tm_tables", "table_name", "t"), "8192");
    assert_eq!(size(&mut s, "tm_indexes", "index_name", "t_pkey"), pkey);
    assert_eq!(size(&mut s, "tm_indexes", "index_name", "t_c"), by_c);
    assert_eq!(
        q(
            &mut s,
            "SELECT n_tup_upd, n_tup_hot_upd FROM pg_stat_user_tables"
        ),
        rows(&[&["500", "500"]])
    );

    // Index scans find the version each snapshot sees through the chain.
    let sql = "SELECT a, b FROM t WHERE a = 1";
    assert!(uses_index(&mut s, sql));
    assert_eq!(q(&mut s, sql), rows(&[&["1", "500"]]));
    let mut old = db.session();
    ok(&mut old, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    assert_eq!(q(&mut old, sql), rows(&[&["1", "500"]]));
    for i in 501..=520 {
        ok(&mut s, &format!("UPDATE t SET b = {i} WHERE a = 1"));
    }
    assert_eq!(q(&mut old, sql), rows(&[&["1", "500"]]));
    assert_eq!(
        q(&mut old, "SELECT a, b FROM t WHERE c = 0 ORDER BY a"),
        rows(&[&["1", "500"], &["2", "0"]])
    );
    assert_eq!(q(&mut s, sql), rows(&[&["1", "520"]]));
    ok(&mut old, "COMMIT");

    // Changing an indexed column is not HOT: the new key is indexed.
    ok(&mut s, "UPDATE t SET c = 5 WHERE a = 2");
    let st = db.stats().get(table_oid(&db, "t"));
    assert_eq!((st.n_tup_upd, st.n_tup_hot_upd), (521, 520));
    assert_eq!(q(&mut s, "SELECT a FROM t WHERE c = 5"), rows(&[&["2"]]));
    assert_eq!(q(&mut s, "SELECT a FROM t WHERE c = 0"), rows(&[&["1"]]));

    // The unique index still sees the row behind its chain.
    let e = fails(&mut s, "INSERT INTO t VALUES (1, 0, 0)");
    assert_eq!(e.code, code::UNIQUE_VIOLATION);
    ok(&mut s, "VACUUM t");
    assert_eq!(q(&mut s, sql), rows(&[&["1", "520"]]));
    assert_eq!(
        q(&mut s, "SELECT a, b, c FROM t ORDER BY a"),
        rows(&[&["1", "520", "0"], &["2", "0", "5"]])
    );
}

#[test]
fn an_index_built_over_hot_chains_serves_every_snapshot() {
    let db = db();
    let mut s = db.session();
    ok(&mut s, "CREATE TABLE t (a int PRIMARY KEY, b int)");
    ok(&mut s, "INSERT INTO t VALUES (1, 10), (2, 20)");
    let mut old = db.session();
    ok(&mut old, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    q(&mut old, "SELECT * FROM t");
    // HOT (b is not indexed yet): the chain's versions differ in b.
    ok(&mut s, "UPDATE t SET b = 11 WHERE a = 1");
    ok(&mut s, "CREATE INDEX t_b ON t (b)");
    ok(&mut s, "CREATE UNIQUE INDEX t_bu ON t (b)");

    let at = |b: i64| format!("SELECT a, b FROM t WHERE b = {b}");
    assert!(uses_index(&mut old, &at(10)));
    assert_eq!(q(&mut old, &at(10)), rows(&[&["1", "10"]]));
    assert_eq!(q(&mut old, &at(11)), rows(&[]));
    assert_eq!(q(&mut s, &at(10)), rows(&[]));
    assert_eq!(q(&mut s, &at(11)), rows(&[&["1", "11"]]));
    // Both keys lead to the chain: the row comes back once.
    let range = "SELECT a, b FROM t WHERE b >= 10 AND b <= 11";
    assert!(uses_index(&mut s, range));
    assert_eq!(q(&mut s, range), rows(&[&["1", "11"]]));
    assert_eq!(q(&mut old, range), rows(&[&["1", "10"]]));

    // The unique index counts a version only under its own key.
    ok(&mut s, "INSERT INTO t VALUES (3, 10)");
    let e = fails(&mut s, "INSERT INTO t VALUES (4, 11)");
    assert_eq!(e.code, code::UNIQUE_VIOLATION);
    ok(&mut old, "COMMIT");
    ok(&mut s, "VACUUM t");
    assert_eq!(
        q(&mut s, "SELECT a, b FROM t WHERE b >= 10 ORDER BY b"),
        rows(&[&["3", "10"], &["1", "11"], &["2", "20"]])
    );
}

#[test]
fn foreign_keys_follow_hot_chains() {
    let db = db();
    let mut s = db.session();
    ok(&mut s, "CREATE TABLE p (id int PRIMARY KEY, name text)");
    ok(&mut s, "CREATE TABLE c (id int, pid int REFERENCES p)");
    ok(&mut s, "CREATE INDEX c_pid ON c (pid)");
    ok(&mut s, "INSERT INTO p VALUES (1, 'one'), (2, 'two')");
    for i in 0..20 {
        ok(&mut s, &format!("UPDATE p SET name = 'n{i}' WHERE id = 1"));
    }
    // The parent key is found behind the chain.
    ok(&mut s, "INSERT INTO c VALUES (1, 1)");
    for i in 0..20 {
        ok(&mut s, &format!("UPDATE c SET id = {i} WHERE pid = 1"));
    }
    let st = db.stats().get(table_oid(&db, "c"));
    assert_eq!(st.n_tup_hot_upd, 20);
    // ... and so is the child row.
    let e = fails(&mut s, "DELETE FROM p WHERE id = 1");
    assert_eq!(e.code, code::FOREIGN_KEY_VIOLATION);
    ok(&mut s, "DELETE FROM p WHERE id = 2");
    let e = fails(&mut s, "INSERT INTO c VALUES (9, 2)");
    assert_eq!(e.code, code::FOREIGN_KEY_VIOLATION);
    ok(&mut s, "DELETE FROM c");
    ok(&mut s, "DELETE FROM p WHERE id = 1");
}
