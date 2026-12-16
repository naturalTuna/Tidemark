//! SAVEPOINT, RELEASE and ROLLBACK TO through sessions (DESIGN r37).

use super::error::code;
use super::tests::{db, fails, ok, q, rows};

#[test]
fn rollback_to_undoes_the_changes_since_the_savepoint() {
    let db = db();
    let mut s = db.session();
    let mut other = db.session();
    ok(&mut s, "CREATE TABLE t (id INT PRIMARY KEY, v INT)");
    ok(&mut s, "INSERT INTO t VALUES (1, 10), (2, 20)");
    ok(&mut s, "BEGIN");
    ok(&mut s, "INSERT INTO t VALUES (3, 30)");
    assert_eq!(ok(&mut s, "SAVEPOINT a"), "SAVEPOINT");
    ok(&mut s, "INSERT INTO t VALUES (4, 40)");
    ok(&mut s, "UPDATE t SET v = v + 1");
    ok(&mut s, "DELETE FROM t WHERE id = 2");
    assert_eq!(
        q(&mut s, "SELECT id, v FROM t ORDER BY id"),
        rows(&[&["1", "11"], &["3", "31"], &["4", "41"]])
    );
    assert_eq!(ok(&mut s, "ROLLBACK TO SAVEPOINT a"), "ROLLBACK");
    assert_eq!(s.status(), 'T');
    assert_eq!(
        q(&mut s, "SELECT id, v FROM t ORDER BY id"),
        rows(&[&["1", "10"], &["2", "20"], &["3", "30"]])
    );
    // Index scans see the same; an undone key can be inserted again.
    assert_eq!(q(&mut s, "SELECT v FROM t WHERE id = 4"), rows(&[]));
    assert_eq!(q(&mut s, "SELECT v FROM t WHERE id = 1"), rows(&[&["10"]]));
    ok(&mut s, "INSERT INTO t VALUES (4, 44)");
    // The savepoint stays open after ROLLBACK TO.
    ok(&mut s, "UPDATE t SET v = 0 WHERE id = 1");
    ok(&mut s, "ROLLBACK TO a");
    assert_eq!(ok(&mut s, "COMMIT"), "COMMIT");
    assert_eq!(
        q(&mut other, "SELECT id, v FROM t ORDER BY id"),
        rows(&[&["1", "10"], &["2", "20"], &["3", "30"]])
    );
}

#[test]
fn nested_and_released_savepoints() {
    let db = db();
    let mut s = db.session();
    ok(&mut s, "CREATE TABLE t (id INT)");
    ok(&mut s, "BEGIN");
    ok(&mut s, "SAVEPOINT a");
    ok(&mut s, "INSERT INTO t VALUES (1)");
    ok(&mut s, "SAVEPOINT b");
    ok(&mut s, "INSERT INTO t VALUES (2)");
    // A second savepoint of the same name hides the first.
    ok(&mut s, "SAVEPOINT a");
    ok(&mut s, "INSERT INTO t VALUES (3)");
    ok(&mut s, "ROLLBACK TO a");
    assert_eq!(
        q(&mut s, "SELECT id FROM t ORDER BY id"),
        rows(&[&["1"], &["2"]])
    );
    ok(&mut s, "ROLLBACK TO b");
    assert_eq!(q(&mut s, "SELECT id FROM t"), rows(&[&["1"]]));
    // Rolling back to b released the inner a: the outer one remains.
    ok(&mut s, "INSERT INTO t VALUES (4)");
    assert_eq!(ok(&mut s, "RELEASE SAVEPOINT b"), "RELEASE");
    assert_eq!(fails(&mut s, "ROLLBACK TO b").code, "3B001");
    // No savepoint was left after b, so the block failed outright.
    assert_eq!(s.status(), 'E');
    ok(&mut s, "ROLLBACK");

    // Names fold like identifiers; RELEASE drops the later ones too.
    ok(&mut s, "BEGIN");
    ok(&mut s, "SAVEPOINT One");
    ok(&mut s, "SAVEPOINT \"Two\"");
    ok(&mut s, "INSERT INTO t VALUES (5)");
    ok(&mut s, "RELEASE one");
    let e = fails(&mut s, "RELEASE \"Two\"");
    assert_eq!(e.code, code::INVALID_SAVEPOINT_SPECIFICATION);
    assert_eq!(e.message, "savepoint \"Two\" does not exist");
    ok(&mut s, "ROLLBACK");
    assert_eq!(q(&mut s, "SELECT count(*) FROM t"), rows(&[&["0"]]));
}

#[test]
fn a_failed_block_with_a_savepoint_recovers_with_rollback_to() {
    let db = db();
    let mut s = db.session();
    ok(&mut s, "CREATE TABLE t (id INT PRIMARY KEY)");
    ok(&mut s, "BEGIN");
    ok(&mut s, "INSERT INTO t VALUES (1)");
    ok(&mut s, "SAVEPOINT a");
    ok(&mut s, "INSERT INTO t VALUES (2)");
    // Fails halfway: rows 3 and 4 are in the heap before the duplicate.
    let e = fails(&mut s, "INSERT INTO t VALUES (3), (4), (1)");
    assert_eq!(e.code, code::UNIQUE_VIOLATION);
    assert_eq!(s.status(), 'E');
    for sql in ["SELECT 1", "SAVEPOINT b", "RELEASE a"] {
        assert_eq!(fails(&mut s, sql).code, code::IN_FAILED_SQL_TRANSACTION);
    }
    assert_eq!(
        fails(&mut s, "ROLLBACK TO nope").code,
        code::INVALID_SAVEPOINT_SPECIFICATION
    );
    assert_eq!(s.status(), 'E');
    assert_eq!(ok(&mut s, "ROLLBACK TO a"), "ROLLBACK");
    assert_eq!(s.status(), 'T');
    assert_eq!(q(&mut s, "SELECT id FROM t"), rows(&[&["1"]]));
    ok(&mut s, "INSERT INTO t VALUES (2), (3)");
    assert_eq!(ok(&mut s, "COMMIT"), "COMMIT");
    assert_eq!(
        q(&mut s, "SELECT id FROM t ORDER BY id"),
        rows(&[&["1"], &["2"], &["3"]])
    );

    // COMMIT of a failed block rolls everything back, savepoint or not.
    ok(&mut s, "BEGIN");
    ok(&mut s, "INSERT INTO t VALUES (10)");
    ok(&mut s, "SAVEPOINT a");
    fails(&mut s, "SELECT 1/0");
    assert_eq!(ok(&mut s, "COMMIT"), "ROLLBACK");
    assert_eq!(s.status(), 'I');
    assert_eq!(q(&mut s, "SELECT count(*) FROM t"), rows(&[&["3"]]));

    // Without a savepoint the transaction is gone: ROLLBACK TO finds none.
    ok(&mut s, "BEGIN");
    fails(&mut s, "SELECT 1/0");
    assert_eq!(
        fails(&mut s, "ROLLBACK TO a").code,
        code::INVALID_SAVEPOINT_SPECIFICATION
    );
    assert_eq!(s.status(), 'E');
    assert_eq!(ok(&mut s, "ROLLBACK"), "ROLLBACK");
}

#[test]
fn savepoints_need_an_explicit_block() {
    let db = db();
    let mut s = db.session();
    ok(&mut s, "CREATE TABLE t (id INT)");
    for (sql, what) in [
        ("SAVEPOINT a", "SAVEPOINT"),
        ("RELEASE a", "RELEASE SAVEPOINT"),
        ("ROLLBACK TO a", "ROLLBACK TO SAVEPOINT"),
    ] {
        let e = fails(&mut s, sql);
        assert_eq!(e.code, code::NO_ACTIVE_SQL_TRANSACTION);
        assert_eq!(
            e.message,
            format!("{what} can only be used in transaction blocks")
        );
        assert_eq!(s.status(), 'I');
    }
    // An implicit transaction does not count, and the error rolls it back.
    let e = fails(&mut s, "INSERT INTO t VALUES (1); SAVEPOINT a");
    assert_eq!(e.code, code::NO_ACTIVE_SQL_TRANSACTION);
    assert_eq!(s.status(), 'I');
    assert_eq!(q(&mut s, "SELECT count(*) FROM t"), rows(&[&["0"]]));
    // A message may open the block itself.
    let r = s
        .execute("BEGIN; INSERT INTO t VALUES (1); SAVEPOINT a; INSERT INTO t VALUES (2); ROLLBACK TO a; COMMIT")
        .unwrap();
    let tags: Vec<_> = r.iter().map(|r| r.tag.as_str()).collect();
    assert_eq!(
        tags,
        [
            "BEGIN",
            "INSERT 0 1",
            "SAVEPOINT",
            "INSERT 0 1",
            "ROLLBACK",
            "COMMIT"
        ]
    );
    assert_eq!(q(&mut s, "SELECT id FROM t"), rows(&[&["1"]]));
}

#[test]
fn rollback_to_undoes_ddl() {
    let db = db();
    let mut s = db.session();
    ok(&mut s, "CREATE TABLE keep (id INT)");
    ok(&mut s, "INSERT INTO keep VALUES (1)");
    ok(&mut s, "BEGIN");
    ok(&mut s, "SAVEPOINT a");
    ok(&mut s, "CREATE TABLE gone (id INT PRIMARY KEY)");
    ok(&mut s, "INSERT INTO gone VALUES (1)");
    ok(&mut s, "DROP TABLE keep");
    ok(&mut s, "ROLLBACK TO a");
    assert_eq!(
        fails(&mut s, "SELECT * FROM gone").code,
        code::UNDEFINED_TABLE
    );
    // The savepoint is still open: the failed block recovers.
    ok(&mut s, "ROLLBACK TO a");
    assert_eq!(q(&mut s, "SELECT id FROM keep"), rows(&[&["1"]]));
    // The undone name is free again.
    ok(&mut s, "CREATE TABLE gone (x INT)");
    ok(&mut s, "COMMIT");
    assert_eq!(q(&mut s, "SELECT id FROM keep"), rows(&[&["1"]]));
    assert_eq!(q(&mut s, "SELECT count(*) FROM gone"), rows(&[&["0"]]));
}

#[test]
fn table_locks_outlive_rollback_to_but_undone_rows_are_free() {
    let db = db();
    let mut s = db.session();
    let mut other = db.session();
    ok(&mut s, "CREATE TABLE t (id INT, v INT)");
    ok(&mut s, "INSERT INTO t VALUES (1, 0)");
    ok(&mut other, "SET lock_timeout = '50ms'");
    ok(&mut s, "BEGIN");
    ok(&mut s, "SAVEPOINT a");
    ok(&mut s, "UPDATE t SET v = 1 WHERE id = 1");
    ok(&mut s, "ROLLBACK TO a");
    // The undone version has no xmax left: nothing to wait for (as after
    // PostgreSQL's subtransaction abort).
    ok(&mut other, "UPDATE t SET v = 2 WHERE id = 1");
    ok(&mut s, "SAVEPOINT b");
    ok(&mut s, "DROP TABLE t");
    ok(&mut s, "ROLLBACK TO b");
    // The AccessExclusive lock of the undone DROP is kept until the
    // transaction ends (InnoDB keeps locks too; PostgreSQL releases them).
    assert_eq!(
        fails(&mut other, "SELECT v FROM t").code,
        code::LOCK_NOT_AVAILABLE
    );
    ok(&mut s, "COMMIT");
    assert_eq!(q(&mut other, "SELECT v FROM t"), rows(&[&["2"]]));
}
