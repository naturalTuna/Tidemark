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
            &["t", "t", "rawdDx"],
            &["u", "t", "rawdDx"]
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
        ("GRANT TRUNCATE (a) ON t TO alice", code::SYNTAX_ERROR),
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

/// `t` and `u` of the superuser, and sessions of alice and bob.
fn shop() -> (Session, Session, Session) {
    let db = db();
    let mut s = db.session();
    ok(
        &mut s,
        "CREATE USER alice; CREATE USER bob; \
         CREATE TABLE t (a int PRIMARY KEY, b int); INSERT INTO t VALUES (1, 10), (2, 20); \
         CREATE TABLE u (a int); INSERT INTO u VALUES (1)",
    );
    let (alice, bob) = (as_user(&db, "alice"), as_user(&db, "bob"));
    (s, alice, bob)
}

#[test]
fn each_statement_needs_its_privilege() {
    let (mut s, mut alice, mut bob) = shop();
    for sql in [
        "SELECT * FROM t",
        "SELECT count(*) FROM t",
        "INSERT INTO t VALUES (3, 30)",
        "UPDATE t SET b = 1",
        "DELETE FROM t",
        "EXPLAIN SELECT * FROM t",
        "EXPLAIN ANALYZE DELETE FROM t",
        "COPY t TO STDOUT",
        "COPY t FROM STDIN",
    ] {
        assert_eq!(
            denied(&mut alice, sql),
            "permission denied for table t",
            "{sql}"
        );
    }
    // Reading a table anywhere in the statement counts.
    for sql in [
        "SELECT (SELECT max(a) FROM t)",
        "SELECT 1 WHERE EXISTS (SELECT 1 FROM t)",
        "WITH w AS (SELECT * FROM t) SELECT 1",
        "SELECT * FROM (SELECT a FROM t) x",
        "SELECT 1 UNION SELECT a FROM t",
        "COPY (SELECT a FROM t) TO STDOUT",
    ] {
        denied(&mut alice, sql);
    }

    ok(&mut s, "GRANT INSERT ON t TO alice");
    ok(&mut alice, "INSERT INTO t VALUES (3, 30)");
    denied(&mut alice, "SELECT a FROM t");
    denied(&mut alice, "INSERT INTO t SELECT a + 10, a FROM u");

    // UPDATE and DELETE read their table only if they name its columns.
    ok(&mut s, "GRANT UPDATE, DELETE ON t TO alice");
    ok(&mut alice, "UPDATE t SET b = 0");
    denied(&mut alice, "UPDATE t SET b = b + 1");
    denied(&mut alice, "UPDATE t SET b = 1 WHERE a = 1");
    denied(&mut alice, "DELETE FROM t WHERE a = 1");
    ok(&mut s, "GRANT SELECT ON u TO alice");
    // ... or a subquery does.
    denied(
        &mut alice,
        "UPDATE t SET b = (SELECT max(u.a) FROM u WHERE u.a = t.a)",
    );
    ok(&mut alice, "UPDATE t SET b = (SELECT max(u.a) FROM u)");
    ok(&mut s, "GRANT SELECT ON t TO alice");
    ok(&mut alice, "UPDATE t SET b = b + 1 WHERE a = 1");
    ok(&mut alice, "DELETE FROM t WHERE a = 1");

    // PUBLIC is everyone, and a revoke from alice leaves PUBLIC's.
    denied(&mut bob, "SELECT * FROM u");
    ok(&mut s, "GRANT SELECT ON u TO PUBLIC");
    ok(&mut s, "REVOKE SELECT ON u FROM alice");
    assert_eq!(q(&mut bob, "SELECT * FROM u"), rows(&[&["1"]]));
    assert_eq!(q(&mut alice, "SELECT * FROM u"), rows(&[&["1"]]));
    // The system tables and views stay readable, sys_user does not.
    ok(&mut bob, "SELECT * FROM sys_class");
    ok(&mut bob, "SELECT * FROM tm_tables");
    denied(&mut bob, "SELECT * FROM sys_user");
    // A superuser needs no grant.
    ok(&mut s, "ALTER ROLE bob SUPERUSER");
    ok(&mut bob, "DELETE FROM t");
}

#[test]
fn foreign_keys_need_references_and_check_without_select() {
    let (mut s, mut alice, _) = shop();
    let create = "CREATE TABLE c (a int REFERENCES t (a))";
    denied(&mut alice, create);
    assert_eq!(
        fails(&mut alice, "SELECT * FROM c").code,
        code::UNDEFINED_TABLE
    );
    ok(&mut s, "GRANT REFERENCES ON t TO alice");
    ok(&mut alice, create);
    // The checks run for the constraint, not for alice.
    ok(&mut alice, "INSERT INTO c VALUES (1)");
    assert_eq!(
        fails(&mut alice, "INSERT INTO c VALUES (9)").code,
        code::FOREIGN_KEY_VIOLATION
    );
    ok(
        &mut alice,
        "CREATE TABLE tree (a int PRIMARY KEY, up int REFERENCES tree)",
    );
}

#[test]
fn a_prepared_statement_loses_a_revoked_privilege() {
    use super::params::PlanCache;
    let (mut s, mut alice, _) = shop();
    let stmt = super::session::parse("SELECT b FROM t WHERE a = 1")
        .unwrap()
        .remove(0);
    let mut cache = PlanCache::default();
    let mut run = |s: &mut Session| {
        s.begin_group(false);
        let r = s.run_prepared(&stmt, &[], Vec::new(), &mut cache);
        s.end_group(r.is_ok()).unwrap();
        r.map(|r| r.rows.len()).map_err(|e| e.code)
    };
    assert_eq!(run(&mut alice), Err(code::INSUFFICIENT_PRIVILEGE));
    ok(&mut s, "GRANT SELECT ON t TO alice");
    assert_eq!((run(&mut alice), run(&mut alice)), (Ok(1), Ok(1)));
    ok(&mut s, "REVOKE SELECT ON t FROM alice");
    assert_eq!(run(&mut alice), Err(code::INSUFFICIENT_PRIVILEGE));
    ok(&mut s, "ALTER ROLE alice SUPERUSER");
    assert_eq!(run(&mut alice), Ok(1));
    ok(&mut s, "ALTER ROLE alice NOSUPERUSER");
    assert_eq!(run(&mut alice), Err(code::INSUFFICIENT_PRIVILEGE));
}

#[test]
fn only_owners_change_and_vacuum_a_table() {
    let (mut s, mut alice, mut bob) = shop();
    ok(&mut s, "GRANT ALL ON t TO alice; CREATE INDEX t_b ON t (b)");
    for sql in ["DROP TABLE t", "CREATE INDEX ON t (b)"] {
        assert_eq!(denied(&mut alice, sql), "must be owner of table t", "{sql}");
    }
    assert_eq!(
        denied(&mut alice, "DROP INDEX t_b"),
        "must be owner of index t_b"
    );
    let skipped = |s: &mut Session, sql: &str| s.execute(sql).unwrap()[0].notices.clone();
    assert_eq!(
        skipped(&mut alice, "VACUUM t"),
        ["WARNING: permission denied to vacuum \"t\", skipping it"]
    );
    ok(&mut alice, "CREATE TABLE mine (a int)");
    // Without a table: a warning for each of others' tables, none for the
    // system tables.
    assert_eq!(skipped(&mut alice, "VACUUM").len(), 2);
    assert_eq!(skipped(&mut s, "VACUUM").len(), 0);
    assert_eq!(skipped(&mut alice, "VACUUM mine").len(), 0);

    ok(&mut alice, "CREATE INDEX mine_a ON mine (a)");
    denied(&mut bob, "DROP TABLE IF EXISTS mine");
    ok(&mut alice, "DROP INDEX mine_a; DROP TABLE mine");
    ok(&mut s, "ALTER TABLE t OWNER TO alice");
    ok(&mut alice, "DROP INDEX t_b; CREATE INDEX t_b ON t (b)");
    ok(&mut alice, "DROP TABLE t");
}

/// Ownership counts when the lock is granted, not when it was asked for.
#[test]
fn a_waiting_drop_sees_the_new_owner() {
    let db = db();
    let mut s = db.session();
    ok(&mut s, "CREATE USER alice; CREATE USER bob");
    let mut alice = as_user(&db, "alice");
    ok(&mut alice, "CREATE TABLE t (a int)");
    ok(&mut s, "BEGIN; ALTER TABLE t OWNER TO bob");
    std::thread::scope(|scope| {
        let h = scope.spawn(|| denied(&mut alice, "DROP TABLE t"));
        while q(&mut s, "SELECT count(*) FROM pg_locks WHERE NOT granted") != rows(&[&["1"]]) {
            std::thread::yield_now();
        }
        ok(&mut s, "COMMIT");
        assert_eq!(h.join().unwrap(), "must be owner of table t");
    });
}

#[test]
fn views_show_owners_and_grants() {
    let (mut s, mut alice, mut bob) = shop();
    ok(&mut alice, "CREATE TABLE mine (a int)");
    ok(&mut alice, "GRANT SELECT, DELETE ON mine TO bob");
    ok(&mut s, "GRANT SELECT ON t TO PUBLIC");
    assert_eq!(
        q(&mut bob, "SELECT * FROM tm_privileges ORDER BY 1, 2, 3"),
        rows(&[
            &["mine", "bob", "DELETE"],
            &["mine", "bob", "SELECT"],
            &["t", "PUBLIC", "SELECT"],
        ])
    );
    assert_eq!(
        q(
            &mut bob,
            "SELECT table_name, owner FROM tm_tables \
             WHERE NOT system OR table_name = 'sys_privilege' ORDER BY 1"
        ),
        rows(&[
            &["mine", "alice"],
            &["sys_privilege", "tidemark"],
            &["t", "tidemark"],
            &["u", "tidemark"],
        ])
    );
}

#[test]
fn truncate_takes_its_own_privilege() {
    let db = db();
    let mut root = db.session();
    ok(
        &mut root,
        "CREATE USER alice; CREATE TABLE p (id serial PRIMARY KEY); \
         CREATE TABLE c (id int REFERENCES p); INSERT INTO p VALUES (DEFAULT); \
         INSERT INTO c VALUES (1); GRANT DELETE ON p, c TO alice",
    );
    let mut s = as_user(&db, "alice");
    assert_eq!(
        denied(&mut s, "TRUNCATE c"),
        "permission denied for table c"
    );
    ok(&mut root, "GRANT TRUNCATE ON c TO alice");
    ok(&mut s, "TRUNCATE c");
    assert_eq!(
        denied(&mut s, "TRUNCATE p CASCADE"),
        "permission denied for table p"
    );
    ok(
        &mut root,
        "REVOKE TRUNCATE ON c FROM alice; GRANT TRUNCATE ON p TO alice",
    );
    assert_eq!(
        denied(&mut s, "TRUNCATE p CASCADE"),
        "permission denied for table c"
    );
    ok(&mut root, "GRANT ALL ON c TO alice");
    assert_eq!(
        denied(&mut s, "TRUNCATE p RESTART IDENTITY CASCADE"),
        "must be owner of sequence p_id_seq"
    );
    ok(&mut s, "TRUNCATE p CASCADE");
    assert_eq!(q(&mut root, "SELECT count(*) FROM p"), rows(&[&["0"]]));
    assert_eq!(
        q(
            &mut root,
            "SELECT privilege FROM tm_privileges WHERE table_name = 'p' ORDER BY 1"
        ),
        rows(&[&["DELETE"], &["TRUNCATE"]])
    );
}

#[test]
fn connection_limits_and_expiry_are_a_superusers_to_set() {
    let db = db();
    let mut root = db.session();
    ok(
        &mut root,
        "CREATE USER alice CONNECTION LIMIT 2 VALID UNTIL '2030-01-01 00:00:00+09'; \
         CREATE USER bob VALID UNTIL 'infinity' CONNECTION LIMIT 0",
    );
    let limits = "SELECT user_name, connection_limit, valid_until FROM tm_users \
                  WHERE user_name <> 'tidemark' ORDER BY 1";
    assert_eq!(
        super::func_tests::answer(&mut root, limits),
        "alice|2|2029-12-31 15:00:00+00\nbob|0|NULL"
    );
    let mut alice = as_user(&db, "alice");
    for sql in [
        "ALTER USER alice VALID UNTIL 'infinity'",
        "ALTER USER alice CONNECTION LIMIT -1",
    ] {
        assert_eq!(denied(&mut alice, sql), "permission denied to alter role");
    }
    for (sql, want) in [
        ("ALTER USER bob CONNECTION LIMIT -2", "22023"),
        ("ALTER USER bob VALID UNTIL 'soon'", "22007"),
    ] {
        assert_eq!(fails(&mut root, sql).code, want, "{sql}");
    }
}
