//! SET LOCAL and SHOW ALL through sessions. What SET LOCAL leaves behind
//! was compared with PostgreSQL 18.

use super::Session;
use super::error::code;
use super::tests::{db, fails, ok, q};

fn app(s: &mut Session) -> String {
    q(s, "SHOW application_name")[0][0].clone()
}

#[test]
fn set_local_lasts_until_the_transaction_ends() {
    let db = db();
    let mut s = db.session();
    let r = s.execute("SET LOCAL application_name = 'x'").unwrap();
    assert_eq!(
        r[0].notices,
        ["WARNING: SET LOCAL can only be used in transaction blocks"]
    );
    assert_eq!(app(&mut s), "");
    for (statements, inside, after) in [
        ("SET LOCAL application_name = 'a'", "a", ""),
        // SET ends the local value, and lasts.
        (
            "SET LOCAL application_name = 'a'; SET application_name = 'b'",
            "b",
            "b",
        ),
        (
            "SET application_name = 'c'; SET LOCAL application_name = 'd'",
            "d",
            "c",
        ),
        (
            "SAVEPOINT p; SET LOCAL application_name = 'e'; ROLLBACK TO p",
            "c",
            "c",
        ),
        (
            "SET LOCAL application_name = 'f'; SAVEPOINT p; SET LOCAL application_name = 'g'; ROLLBACK TO p",
            "f",
            "c",
        ),
        (
            "SAVEPOINT p; SAVEPOINT q; SET LOCAL application_name = 'h'; RELEASE q; ROLLBACK TO p",
            "c",
            "c",
        ),
        (
            "SAVEPOINT p; SET LOCAL application_name = 'i'; RELEASE p; SAVEPOINT q; ROLLBACK TO q",
            "i",
            "c",
        ),
        ("SET LOCAL application_name TO DEFAULT", "", "c"),
        ("SET LOCAL application_name = 'x'; RESET ALL", "", ""),
    ] {
        for end in ["COMMIT", "ROLLBACK"] {
            let before = app(&mut s);
            ok(&mut s, "BEGIN");
            ok(&mut s, statements);
            assert_eq!(app(&mut s), inside, "{statements}");
            ok(&mut s, end);
            assert_eq!(app(&mut s), after, "{statements}");
            if end == "COMMIT" {
                ok(&mut s, &format!("SET application_name = '{before}'"));
            }
        }
    }
}

#[test]
fn set_local_in_failed_blocks_and_implicit_transactions() {
    let db = db();
    let mut s = db.session();
    ok(&mut s, "BEGIN");
    ok(&mut s, "SET LOCAL statement_timeout = '7s'");
    assert_eq!(q(&mut s, "SHOW statement_timeout"), [["7s"]]);
    assert_eq!(fails(&mut s, "SELECT 1 / 0").code, code::DIVISION_BY_ZERO);
    ok(&mut s, "ROLLBACK");
    assert_eq!(q(&mut s, "SHOW statement_timeout"), [["0"]]);
    ok(&mut s, "BEGIN");
    assert_eq!(
        fails(&mut s, "SET LOCAL nope = 1").code,
        code::UNDEFINED_OBJECT
    );
    ok(&mut s, "ROLLBACK");
    // The statements of one message are a transaction.
    let r = s
        .execute("SET LOCAL application_name = 'm'; SHOW application_name")
        .unwrap();
    assert_eq!(r[0].notices, [""; 0]);
    assert_eq!(r[1].rows[0][0], crate::types::Value::Text("m".into()));
    assert_eq!(app(&mut s), "");
    assert_eq!(
        s.take_reports(),
        [("application_name".to_owned(), String::new())]
    );
}

#[test]
fn show_all_lists_every_parameter() {
    let db = db();
    let mut s = db.session();
    ok(&mut s, "SET application_name = 'me'");
    let r = s.execute("SHOW ALL").unwrap();
    let names: Vec<&str> = r[0].columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["name", "setting", "description"]);
    let rows = q(&mut s, "SHOW ALL");
    assert_eq!(rows[0][..2], ["application_name", "me"]);
    let mut sorted = rows.clone();
    sorted.sort_by_key(|r| r[0].to_lowercase());
    assert_eq!(rows, sorted);
    for r in rows {
        assert_eq!(q(&mut s, &format!("SHOW {}", r[0])), [[r[1].clone()]]);
        assert!(r[2].ends_with('.'));
    }
}

#[test]
fn read_only_transactions_refuse_to_write() {
    let db = db();
    let mut s = db.session();
    ok(
        &mut s,
        "CREATE TABLE t (a int PRIMARY KEY); INSERT INTO t VALUES (1)",
    );
    ok(&mut s, "CREATE SEQUENCE sq");
    let refused = |s: &mut Session, sql: &str| {
        let e = s.execute(sql).unwrap_err();
        assert_eq!(e.code, code::READ_ONLY_SQL_TRANSACTION, "{sql}: {e}");
    };
    for write in [
        "INSERT INTO t VALUES (2)",
        "UPDATE t SET a = 2",
        "DELETE FROM t",
        "CREATE TABLE u (a int)",
        "DROP TABLE t",
        "SELECT nextval('sq')",
        "SELECT a FROM t FOR UPDATE",
    ] {
        ok(&mut s, "BEGIN READ ONLY");
        assert_eq!(q(&mut s, "SELECT a FROM t"), [["1"]]);
        refused(&mut s, write);
        ok(&mut s, "ROLLBACK");
    }
    // In any order with the isolation level, and seen by SHOW.
    ok(&mut s, "BEGIN");
    ok(
        &mut s,
        "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY",
    );
    assert_eq!(q(&mut s, "SHOW transaction_read_only"), [["on"]]);
    assert_eq!(
        q(&mut s, "SHOW transaction_isolation"),
        [["repeatable read"]]
    );
    q(&mut s, "SELECT a FROM t");
    // Too late to write now.
    let e = s.execute("SET TRANSACTION READ WRITE").unwrap_err();
    assert_eq!(e.code, code::ACTIVE_SQL_TRANSACTION);
    ok(&mut s, "ROLLBACK");

    // The next transaction is as the session's default says.
    ok(&mut s, "INSERT INTO t VALUES (2)");
    ok(
        &mut s,
        "SET SESSION CHARACTERISTICS AS TRANSACTION READ ONLY",
    );
    refused(&mut s, "INSERT INTO t VALUES (3)");
    ok(&mut s, "BEGIN READ WRITE");
    ok(&mut s, "INSERT INTO t VALUES (3)");
    ok(&mut s, "COMMIT");
    ok(&mut s, "SET default_transaction_read_only = off");
    ok(&mut s, "INSERT INTO t VALUES (4)");
    assert_eq!(q(&mut s, "SELECT count(*) FROM t"), [["4"]]);
}

#[test]
fn settings_can_be_read_by_queries() {
    let db = db();
    let mut s = db.session();
    ok(&mut s, "SET statement_timeout = '30s'");
    assert_eq!(
        q(
            &mut s,
            "SELECT current_setting('server_version_num'), current_setting('no.such', true), \
             current_setting('Statement_Timeout')"
        ),
        [["180000", "NULL", "30s"]]
    );
    let e = s.execute("SELECT current_setting('nope')").unwrap_err();
    assert_eq!(e.code, code::UNDEFINED_OBJECT);
    assert_eq!(
        q(
            &mut s,
            "SELECT setting, unit, vartype, context, reset_val FROM pg_settings \
             WHERE name = 'statement_timeout'"
        ),
        [["30000", "ms", "integer", "user", "0"]]
    );
    assert_eq!(
        q(&mut s, "SELECT count(*) FROM pg_settings"),
        [[q(&mut s, "SHOW ALL").len().to_string()]]
    );
    assert_eq!(q(&mut s, "SELECT pg_is_in_recovery()"), [["f"]]);
    assert_eq!(
        q(
            &mut s,
            "SELECT to_regtype('int4'), to_regtype('nope'), to_regclass('nope'), \
             to_regnamespace('public')"
        ),
        [["integer", "NULL", "NULL", "public"]]
    );
}

#[test]
fn discard_all_resets_the_session() {
    let db = db();
    let mut s = db.session();
    ok(&mut s, "CREATE SEQUENCE sq");
    q(&mut s, "SELECT nextval('sq')");
    ok(
        &mut s,
        "SET application_name = 'x'; SET lock_timeout = '1s'",
    );
    ok(&mut s, "BEGIN");
    let e = s.execute("DISCARD ALL").unwrap_err();
    assert_eq!(e.code, code::ACTIVE_SQL_TRANSACTION);
    ok(&mut s, "ROLLBACK");
    ok(&mut s, "DISCARD ALL");
    assert_eq!(q(&mut s, "SHOW lock_timeout"), [["10s"]]);
    assert_eq!(q(&mut s, "SHOW application_name"), [[""]]);
    let e = s.execute("SELECT currval('sq')").unwrap_err();
    assert_eq!(e.code, code::OBJECT_NOT_IN_PREREQUISITE_STATE);
}
