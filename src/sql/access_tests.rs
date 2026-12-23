//! Table owners and privileges (DESIGN r42).

use super::Session;
use super::error::code;
use super::tests::{db, fails, ok, q, rows};

/// A session of `user`.
fn as_user(db: &std::sync::Arc<super::Database>, user: &str) -> Session {
    let mut s = db.session();
    s.set_identity(user, "tidemark");
    s
}

fn denied(s: &mut Session, sql: &str) -> String {
    let e = fails(s, sql);
    assert_eq!(e.code, code::INSUFFICIENT_PRIVILEGE, "{sql}: {e}");
    e.message
}

/// sys_privilege as (table, grantee oid is PUBLIC's, letters).
fn grants(s: &mut Session) -> Vec<Vec<String>> {
    q(
        s,
        "SELECT c.relname, p.grantee = 0, p.privileges FROM sys_privilege p \
         JOIN sys_class c ON c.oid = p.relid ORDER BY 1, 2, 3",
    )
}

#[test]
fn grant_and_revoke_change_sys_privilege() {
    let db = db();
    let mut s = db.session();
    ok(
        &mut s,
        "CREATE USER alice; CREATE TABLE t (a int); CREATE TABLE u (a int)",
    );
    assert_eq!(ok(&mut s, "GRANT SELECT, INSERT ON t TO alice"), "GRANT");
    ok(&mut s, "GRANT ALL PRIVILEGES ON TABLE t, u TO PUBLIC");
    assert_eq!(
        grants(&mut s),
        rows(&[
            &["t", "f", "ra"],
            &["t", "t", "rawdx"],
            &["u", "t", "rawdx"]
        ])
    );
    assert_eq!(
        ok(
            &mut s,
            "REVOKE ALL ON ALL TABLES IN SCHEMA public FROM PUBLIC CASCADE"
        ),
        "REVOKE"
    );
    ok(&mut s, "REVOKE INSERT ON t FROM alice");
    assert_eq!(grants(&mut s), rows(&[&["t", "f", "r"]]));
    // Transactional, like any statement.
    ok(&mut s, "BEGIN; GRANT DELETE ON t TO alice; ROLLBACK");
    assert_eq!(grants(&mut s), rows(&[&["t", "f", "r"]]));
    // An owner's rights are not grants.
    ok(&mut s, "GRANT SELECT ON t TO CURRENT_USER");
    let r = s.execute("REVOKE SELECT ON t FROM tidemark").unwrap();
    assert_eq!(
        r[0].notices,
        ["WARNING: the owner of table t keeps all privileges on it"]
    );
    assert_eq!(grants(&mut s), rows(&[&["t", "f", "r"]]));

    for (sql, want) in [
        ("GRANT SELECT ON nope TO alice", code::UNDEFINED_TABLE),
        ("GRANT SELECT ON t TO nobody", code::UNDEFINED_OBJECT),
        (
            "GRANT SELECT ON ALL TABLES IN SCHEMA x TO alice",
            code::INVALID_SCHEMA_NAME,
        ),
        ("CREATE ROLE public", code::RESERVED_NAME),
        (
            "GRANT SELECT ON sys_class TO alice",
            code::INSUFFICIENT_PRIVILEGE,
        ),
        (
            "GRANT SELECT (a) ON t TO alice",
            code::FEATURE_NOT_SUPPORTED,
        ),
        (
            "GRANT SELECT ON t TO alice WITH GRANT OPTION",
            code::FEATURE_NOT_SUPPORTED,
        ),
        (
            "REVOKE GRANT OPTION FOR SELECT ON t FROM alice",
            code::FEATURE_NOT_SUPPORTED,
        ),
        ("GRANT TRUNCATE ON t TO alice", code::FEATURE_NOT_SUPPORTED),
        ("GRANT alice TO tidemark", code::FEATURE_NOT_SUPPORTED),
    ] {
        assert_eq!(fails(&mut s, sql).code, want, "{sql}");
    }
}

#[test]
fn owners_grant_and_superusers_give_tables_away() {
    let db = db();
    let mut s = db.session();
    ok(&mut s, "CREATE USER alice; CREATE USER bob");
    let mut alice = as_user(&db, "alice");
    let mut bob = as_user(&db, "bob");
    ok(&mut alice, "CREATE TABLE t (a int)");
    assert_eq!(
        denied(&mut bob, "GRANT SELECT ON t TO bob"),
        "must be owner of table t"
    );
    ok(&mut alice, "GRANT SELECT ON t TO bob");

    let e = fails(&mut s, "DROP ROLE alice");
    assert_eq!(e.code, code::DEPENDENT_OBJECTS_STILL_EXIST);
    assert_eq!(
        e.message,
        "role \"alice\" cannot be dropped because some objects depend on it: owner of table t"
    );
    assert_eq!(
        fails(&mut s, "DROP ROLE bob").code,
        code::DEPENDENT_OBJECTS_STILL_EXIST
    );

    denied(&mut bob, "ALTER TABLE t OWNER TO bob");
    denied(&mut alice, "ALTER TABLE t OWNER TO bob");
    ok(&mut alice, "ALTER TABLE t OWNER TO CURRENT_USER");
    assert_eq!(ok(&mut s, "ALTER TABLE t OWNER TO bob"), "ALTER TABLE");
    // Alice is free; bob owns the table and needs no grant.
    assert_eq!(grants(&mut s), rows(&[]));
    ok(&mut s, "DROP ROLE alice");
    ok(&mut bob, "GRANT SELECT ON t TO tidemark");
    ok(&mut s, "DROP TABLE t; DROP ROLE bob");

    // A dropped role's session creates nothing.
    assert_eq!(
        fails(&mut alice, "CREATE TABLE x (a int)").code,
        code::UNDEFINED_OBJECT
    );
    assert_eq!(
        fails(&mut s, "ALTER TABLE nope OWNER TO tidemark").code,
        code::UNDEFINED_TABLE
    );
    let r = s
        .execute("ALTER TABLE IF EXISTS nope OWNER TO tidemark")
        .unwrap();
    assert_eq!(r[0].notices.len(), 1);
}
