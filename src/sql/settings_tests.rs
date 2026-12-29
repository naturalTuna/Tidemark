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
