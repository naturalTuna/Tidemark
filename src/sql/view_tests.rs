//! Views: definitions, dependencies, and the rights they read with.

use super::Session;
use super::error::code;
use super::func_tests::check;
use super::tests::{db, fails, ok, q, rows};

#[test]
fn views_answer_as_postgres() {
    check(
        "create table t (id int primary key, a text, \"Odd Name\" int); insert into t values (1,'x',10),(2,'y',20),(3,'x',30); create table u (id int primary key, n numeric(6,2)); insert into u values (1,1.50),(2,2.50);",
        &[
            ("create view v as select * from t where id > 1", ""),
            ("select * from v order by id", "2|y|20\n3|x|30"),
            (
                "select a, \"Odd Name\" from v order by 2 desc",
                "x|30\ny|20",
            ),
            ("alter table t add column z int default 5", ""),
            ("select * from v order by id", "2|y|20\n3|x|30"),
            (
                "create view w (k, total) as select a, sum(\"Odd Name\") from t group by a",
                "",
            ),
            ("select * from w order by k", "x|40\ny|20"),
            (
                "select w.total, v.id from w join v on v.a = w.k order by v.id",
                "20|2\n40|3",
            ),
            (
                "create view v as select 1",
                "!42P07: relation \"v\" already exists",
            ),
            (
                "create or replace view v as select id from t",
                "!42P16: cannot drop columns from view",
            ),
            (
                "create or replace view v as select id, a as b, \"Odd Name\" from t",
                "!42P16: cannot change name of view column \"a\" to \"b\"",
            ),
            (
                "create or replace view v as select id, a, id::bigint as \"Odd Name\" from t",
                "!42P16: cannot change data type of view column \"Odd Name\" from integer to bigint",
            ),
            (
                "create or replace view v as select id, a, \"Odd Name\", z + 1 as z1 from t where id > 1",
                "",
            ),
            ("select * from v order by id", "2|y|20|6\n3|x|30|6"),
            (
                "create view c as with v as (select 7 as q) select * from v",
                "",
            ),
            (
                "with t as (select 100 as id) select * from c, v order by 2",
                "7|2|y|20|6\n7|3|x|30|6",
            ),
            ("with t as (select 100 as id) select count(*) from v", "2"),
            (
                "create view bad as select 1 as x, 2 as x",
                "!42701: column \"x\" specified more than once",
            ),
            (
                "create view bad (a, b) as select 1",
                "!42601: CREATE VIEW specifies more column names than columns",
            ),
            (
                "create view bad as select nosuch from t",
                "!42703: column \"nosuch\" does not exist",
            ),
            (
                "create view bad as select * from nosuch",
                "!42P01: relation \"nosuch\" does not exist",
            ),
            ("create view uj as select * from t join u using (id)", ""),
            (
                "select * from uj order by id",
                "1|x|10|5|1.50\n2|y|20|5|2.50",
            ),
            ("create view vv as select id from v", ""),
            ("create view self as select 1 as x", ""),
            // PostgreSQL finds this when the view is read.
            (
                "create or replace view self as select x from self",
                "!42P17: infinite recursion detected in rules for relation \"self\"",
            ),
            ("select * from self", "1"),
            (
                "drop table t",
                "!2BP01: cannot drop table t because other objects depend on it",
            ),
            (
                "drop view v",
                "!2BP01: cannot drop view v because other objects depend on it",
            ),
            ("drop view nosuch", "!42P01: view \"nosuch\" does not exist"),
            ("drop view if exists nosuch", ""),
            ("drop view t", "!42809: \"t\" is not a view"),
            ("drop table v", "!42809: \"v\" is not a table"),
            ("drop view v, vv", ""),
            ("drop view uj", ""),
            ("create view vu as select n from u", ""),
            (
                "alter table u alter n type numeric(10,4)",
                "!0A000: cannot alter type of a column used by a view or rule",
            ),
            (
                "alter table u drop column n",
                "!2BP01: cannot drop column n of table u because other objects depend on it",
            ),
            ("alter table u drop column n cascade", ""),
            ("select * from vu", "!42P01: relation \"vu\" does not exist"),
            ("create view v1 as select id from u", ""),
            ("create view v2 as select id from v1", ""),
            ("drop view v1 cascade", ""),
            ("select * from v2", "!42P01: relation \"v2\" does not exist"),
            (
                "create view v3 as select id from u where exists (select * from t where t.id = u.id)",
                "",
            ),
            ("select * from v3 order by id", "1\n2"),
            (
                "select (select max(id) from v3) as m, a from t where id in (select id from v3) order by a",
                "2|x\n2|y",
            ),
            ("drop table u cascade", ""),
            ("select * from v3", "!42P01: relation \"v3\" does not exist"),
            ("create table p (id int primary key)", ""),
            ("create table f (p int references p)", ""),
            (
                "drop table p",
                "!2BP01: cannot drop table p because other objects depend on it",
            ),
            ("drop table p cascade", ""),
            ("insert into f values (99)", ""),
            (
                "create view e as select a, count(*) as n, row_number() over (order by a) as r from t group by a union all select 'z', 0, 0 order by 1 limit 5",
                "",
            ),
            ("select * from e", "x|2|1\ny|1|2\nz|0|0"),
            ("select n from e where a = 'x'", "2"),
            (
                "create index on e (a)",
                "!42809: cannot create index on relation \"e\"",
            ),
            (
                "create view s as select 'abc' as txt, 1.5 as num, null as nothing",
                "",
            ),
            ("select * from s", "abc|1.5|NULL"),
            ("truncate e", "!42809: \"e\" is not a table"),
            ("create view one as select id from t where id = 1", ""),
            (
                "create table one (a int)",
                "!42P07: relation \"one\" already exists",
            ),
            ("create sequence sq", ""),
            ("create view nx as select nextval('sq') as n", ""),
            (
                "drop sequence sq",
                "!2BP01: cannot drop sequence sq because other objects depend on it",
            ),
            ("drop view nx, one", ""),
            ("drop sequence sq", ""),
        ],
    );
}

/// A session of `user`.
fn as_user(db: &std::sync::Arc<super::Database>, user: &str) -> Session {
    let mut s = db.session();
    s.set_identity(user, "tidemark");
    s
}

#[test]
fn a_view_reads_with_the_rights_of_its_owner() {
    let db = db();
    let mut root = db.session();
    ok(
        &mut root,
        "CREATE USER alice; CREATE USER bob; CREATE TABLE t (a int, secret int); \
         INSERT INTO t VALUES (1, 2)",
    );
    ok(&mut root, "CREATE VIEW v AS SELECT a FROM t");
    ok(&mut root, "GRANT SELECT ON v TO alice");
    let mut alice = as_user(&db, "alice");
    assert_eq!(q(&mut alice, "SELECT * FROM v"), rows(&[&["1"]]));
    assert_eq!(
        fails(&mut alice, "SELECT * FROM t").code,
        code::INSUFFICIENT_PRIVILEGE
    );
    let mut bob = as_user(&db, "bob");
    assert_eq!(
        fails(&mut bob, "SELECT * FROM v").message,
        "permission denied for view v"
    );
    // A view of one's own gives no more than its owner has.
    ok(&mut alice, "CREATE VIEW mine AS SELECT a FROM v");
    ok(&mut alice, "GRANT SELECT ON mine TO bob");
    assert_eq!(q(&mut bob, "SELECT * FROM mine"), rows(&[&["1"]]));
    ok(&mut root, "REVOKE SELECT ON v FROM alice");
    assert_eq!(
        fails(&mut bob, "SELECT * FROM mine").message,
        "permission denied for view v"
    );
    assert_eq!(
        fails(&mut bob, "DROP VIEW mine").message,
        "must be owner of view mine"
    );
    assert_eq!(
        fails(&mut bob, "CREATE OR REPLACE VIEW mine AS SELECT 1 AS a").message,
        "must be owner of view mine"
    );
    assert!(
        fails(&mut root, "DROP ROLE alice")
            .to_string()
            .contains("cannot be dropped")
    );
    ok(&mut root, "DROP VIEW v CASCADE; DROP ROLE alice");
}

#[test]
fn views_are_read_only_and_listed() {
    let db = db();
    let mut s = db.session();
    ok(
        &mut s,
        "CREATE TABLE t (a int, b text); CREATE VIEW v AS SELECT * FROM t",
    );
    for sql in [
        "INSERT INTO v VALUES (1)",
        "UPDATE v SET a = 1",
        "DELETE FROM v",
        "COPY v FROM STDIN",
    ] {
        let e = fails(&mut s, sql);
        assert!(e.message.contains("view"), "{sql}: {e}");
    }
    assert_eq!(
        q(&mut s, "SELECT view_name, owner, definition FROM tm_views"),
        rows(&[&["v", "tidemark", "SELECT t.a, t.b FROM t"]])
    );
    assert_eq!(
        q(
            &mut s,
            "SELECT column_name, data_type FROM tm_columns WHERE table_name = 'v'"
        ),
        rows(&[&["a", "integer"], &["b", "text"]])
    );
    assert_eq!(q(&mut s, "DESCRIBE v").len(), 2);
    ok(&mut s, "VACUUM");
}

#[test]
fn a_change_that_breaks_a_view_is_refused() {
    let db = db();
    let mut s = db.session();
    ok(
        &mut s,
        "CREATE TABLE t (a int, b int); INSERT INTO t VALUES (1, 2); \
         CREATE VIEW v AS SELECT a FROM t",
    );
    for sql in [
        "ALTER TABLE t RENAME COLUMN a TO c",
        "ALTER TABLE t RENAME TO u",
        "ALTER TABLE t ALTER a TYPE text",
        "ALTER TABLE t DROP COLUMN a",
    ] {
        fails(&mut s, sql);
        assert_eq!(q(&mut s, "SELECT * FROM v"), rows(&[&["1"]]), "{sql}");
    }
    // Columns the view does not name may change.
    ok(&mut s, "ALTER TABLE t RENAME COLUMN b TO c");
    ok(&mut s, "ALTER TABLE t ALTER c TYPE text");
    ok(&mut s, "ALTER TABLE t DROP COLUMN c");
    // Undone with the transaction.
    ok(&mut s, "BEGIN; DROP TABLE t CASCADE");
    ok(&mut s, "ROLLBACK");
    assert_eq!(q(&mut s, "SELECT * FROM v"), rows(&[&["1"]]));
}
