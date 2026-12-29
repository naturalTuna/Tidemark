//! Indexes with descending columns, and partial ones.

use super::func_tests::{answer, check};
use super::tests::{db, ok, q, rows};

/// Every range condition gives the rows a sequential scan gives, whatever
/// the order of the index.
#[test]
fn a_descending_index_finds_the_same_rows() {
    let db = db();
    let mut s = db.session();
    let data = "INSERT INTO {t} SELECT 1, 1 UNION ALL VALUES (1, 2), (1, NULL), (2, 1), (2, 5), \
                (2, 9), (3, 0), (3, 5), (NULL, 5), (NULL, NULL), (3, -7), (2, 5)";
    ok(&mut s, "CREATE TABLE plain (a int, b int)");
    ok(&mut s, &data.replace("{t}", "plain"));
    let orders = ["ASC", "DESC", "ASC NULLS FIRST", "DESC NULLS LAST"];
    for (n, (x, y)) in orders
        .iter()
        .flat_map(|x| orders.iter().map(move |y| (x, y)))
        .enumerate()
    {
        let t = format!("t{n}");
        ok(
            &mut s,
            &format!("CREATE TABLE {t} (a int, b int); CREATE INDEX ON {t} (a {x}, b {y})"),
        );
        ok(&mut s, &data.replace("{t}", &t));
        for cond in [
            "a = 2",
            "a > 1",
            "a >= 2",
            "a < 3",
            "a <= 2",
            "a > 1 AND a < 3",
            "a = 2 AND b > 1",
            "a = 2 AND b >= 5",
            "a = 2 AND b < 5",
            "a = 2 AND b <= 5 AND b > 0",
            "a = 3 AND b = 5",
            "a IN (1, 3) AND b < 2",
            "a IN (1, 3) AND b >= 0",
        ] {
            let sql = |t: &str| format!("SELECT a, b FROM {t} WHERE {cond} ORDER BY a, b");
            let plan = q(&mut s, &format!("EXPLAIN {}", sql(&t)));
            assert!(
                plan.iter().any(|r| r[0].contains("Index Scan")),
                "{cond}: {plan:?}"
            );
            assert_eq!(
                answer(&mut s, &sql(&t)),
                answer(&mut s, &sql("plain")),
                "({x}, {y}) {cond}"
            );
        }
    }
}

#[test]
fn a_descending_unique_index_serves_constraints() {
    let db = db();
    let mut s = db.session();
    ok(
        &mut s,
        "CREATE TABLE p (a int, b text); CREATE UNIQUE INDEX p_ab ON p (a DESC, b); \
         CREATE TABLE c (a int, b text, FOREIGN KEY (a, b) REFERENCES p (a, b) ON DELETE CASCADE); \
         CREATE INDEX c_ab ON c (a DESC NULLS LAST, b DESC); \
         INSERT INTO p VALUES (1, 'x'), (2, 'y'); INSERT INTO c VALUES (1, 'x'), (2, 'y'), (2, 'y')",
    );
    assert_eq!(
        answer(&mut s, "INSERT INTO p VALUES (2, 'y')"),
        "!23505: duplicate key value violates unique constraint \"p_ab\""
    );
    assert!(answer(&mut s, "INSERT INTO c VALUES (3, 'x')").starts_with("!23503"));
    ok(
        &mut s,
        "INSERT INTO p VALUES (2, 'y') ON CONFLICT (a, b) DO UPDATE SET b = 'z' WHERE p.b = 'no'",
    );
    ok(&mut s, "DELETE FROM p WHERE a = 2");
    assert_eq!(q(&mut s, "SELECT * FROM c"), rows(&[&["1", "x"]]));
    assert_eq!(
        q(
            &mut s,
            "SELECT index_name, columns FROM tm_indexes WHERE table_name IN ('c', 'p') ORDER BY 1"
        ),
        rows(&[
            &["c_ab", "a DESC NULLS LAST, b DESC"],
            &["p_ab", "a DESC, b"]
        ])
    );
    // The order survives a rewrite of the table.
    ok(&mut s, "ALTER TABLE c ADD COLUMN n int DEFAULT 1");
    ok(&mut s, "ALTER TABLE c DROP COLUMN n");
    assert_eq!(
        q(
            &mut s,
            "SELECT columns FROM tm_indexes WHERE index_name = 'c_ab'"
        ),
        rows(&[&["a DESC NULLS LAST, b DESC"]])
    );
    assert_eq!(q(&mut s, "SELECT b FROM c WHERE a = 1"), rows(&[&["x"]]));
}
#[test]
fn partial_indexes_answer_as_postgres() {
    check(
        "create table t (id int primary key, a int, b text, on_ boolean default true); insert into t values (1,1,'x',true),(2,1,'x',false),(3,2,'y',true),(4,3,null,null); create unique index tu on t (a) where on_;",
        &[
            ("insert into t values (5,1,'q',false)", ""),
            (
                "insert into t values (6,1,'q',true)",
                "!23505: duplicate key value violates unique constraint \"tu\"",
            ),
            ("insert into t values (6,1,'q',null)", ""),
            (
                "update t set on_ = true where id = 2",
                "!23505: duplicate key value violates unique constraint \"tu\"",
            ),
            ("update t set on_ = false where id = 1", ""),
            ("update t set on_ = true where id = 2", ""),
            ("select id from t where on_ and a = 1", "2"),
            ("select id from t where a = 1 order by id", "1\n2\n5\n6"),
            (
                "insert into t values (7,1,'q',true) on conflict (a) do nothing",
                "!42P10: there is no unique or exclusion constraint matching the ON CONFLICT specification",
            ),
            (
                "insert into t values (7,1,'q',true) on conflict (a) where on_ do nothing",
                "",
            ),
            (
                "insert into t values (7,1,'q',true) on conflict do nothing",
                "",
            ),
            (
                "insert into t values (7,1,'q',true) on conflict (a) where on_ do update set b = 'upd'",
                "",
            ),
            (
                "insert into t values (7,1,'q',false) on conflict (a) where on_ do update set b = 'upd'",
                "",
            ),
            (
                "insert into t values (7,1,'q',false) on conflict (id) where on_ do update set b = 'id'",
                "",
            ),
            (
                "select id, b from t order by id",
                "1|x\n2|upd\n3|y\n4|NULL\n5|q\n6|q\n7|id",
            ),
            ("delete from t where id = 2", ""),
            ("insert into t values (8,1,'z',true)", ""),
            (
                "create table r (a int references t (a))",
                "!42830: there is no unique constraint matching given keys for referenced table \"t\"",
            ),
            (
                "create index bad on t (a) where a",
                "!42804: argument of WHERE must be type boolean, not type integer",
            ),
            (
                "create index bad on t (a) where nosuch > 1",
                "!42703: column \"nosuch\" does not exist",
            ),
            (
                "create index bad on t (a) where id = (select 1)",
                "!0A000: cannot use subquery in index predicate",
            ),
            (
                "create index bad on t (a) where count(*) > 1",
                "!42803: aggregate functions are not allowed in index predicates",
            ),
            (
                "create index bad on t (a) where b = current_user",
                "!42P17: functions in index predicate must be marked IMMUTABLE",
            ),
            (
                "create index bad on t (a) where now() > '2020-01-01'",
                "!42P17: functions in index predicate must be marked IMMUTABLE",
            ),
            (
                "create unique index bad on t (a) where a = 1 and on_ is not true",
                "!23505: could not create unique index \"bad\"",
            ),
            (
                "create index late on t (id desc) where b is not null and a < 3",
                "",
            ),
            (
                "select id from t where b is not null and a < 3 order by id",
                "1\n3\n5\n6\n7\n8",
            ),
            (
                "select id from t where a < 3 and id > 3 and b is not null order by id",
                "5\n6\n7\n8",
            ),
            ("alter table t rename column on_ to active", ""),
            ("alter table t rename to tt", ""),
            (
                "insert into tt values (9,1,'z',true)",
                "!23505: duplicate key value violates unique constraint \"tu\"",
            ),
            ("alter table tt alter a type bigint", ""),
            (
                "insert into tt values (9,1,'z',true)",
                "!23505: duplicate key value violates unique constraint \"tu\"",
            ),
            ("update tt set active = not active where id = 8", ""),
            ("insert into tt values (9,1,'z',true)", ""),
            ("alter table tt drop column active", ""),
            ("insert into tt values (10,1,'z')", ""),
            (
                "select id from tt where a < 3 and b is not null order by id desc",
                "10\n9\n8\n7\n6\n5\n3\n1",
            ),
            ("create index div on tt (id) where 10 / a > 1", ""),
            (
                "insert into tt values (11, 0, 'z')",
                "!22012: division by zero",
            ),
            ("truncate tt", ""),
            ("create unique index hot on tt (a) where b = 'live'", ""),
            ("insert into tt values (1, 1, 'live')", ""),
            ("update tt set b = 'dead' where id = 1", ""),
            ("insert into tt values (2, 1, 'live')", ""),
            (
                "update tt set b = 'live' where id = 1",
                "!23505: duplicate key value violates unique constraint \"hot\"",
            ),
            ("select * from tt where b = 'live'", "2|1|live"),
            ("select * from tt where b = 'live' and a = 1", "2|1|live"),
        ],
    );
}

/// Whether the plan of `sql` scans the index `index`.
fn uses(s: &mut super::Session, sql: &str, index: &str) -> bool {
    q(s, &format!("EXPLAIN {sql}"))
        .iter()
        .any(|r| r[0].contains(&format!("Index Scan using {index} ")))
}

#[test]
fn a_partial_index_serves_queries_with_its_condition() {
    let db = db();
    let mut s = db.session();
    ok(
        &mut s,
        "CREATE TABLE t (id int, state varchar(10), n int); \
         CREATE INDEX p ON t (n) WHERE state = 'new' AND id > 5; \
         INSERT INTO t VALUES (1, 'new', 1), (6, 'new', 2), (7, 'old', 2), (8, 'new', 3)",
    );
    for (cond, used, want) in [
        ("id > 5 AND state = 'new'", true, "6,8"),
        ("n = 2 AND id > 5 AND state = 'new'", true, "6"),
        ("t.state = 'new' AND t.id > 5 AND n > 2", true, "8"),
        ("n = 2", false, "6,7"),
        ("state = 'new'", false, "1,6,8"),
        ("n = 2 AND state = 'old' AND id > 5", false, "7"),
        ("n = 2 OR (state = 'new' AND id > 5)", false, "6,7,8"),
    ] {
        let sql = format!("SELECT id FROM t WHERE {cond} ORDER BY id");
        assert_eq!(uses(&mut s, &sql, "p"), used, "{cond}");
        assert_eq!(answer(&mut s, &sql).replace('\n', ","), want, "{cond}");
    }
    assert_eq!(
        q(
            &mut s,
            "SELECT columns, predicate FROM tm_indexes WHERE index_name = 'p'"
        ),
        rows(&[&["n", "state = 'new' AND id > 5"]])
    );
    // Rows are not locked, nor foreign keys checked, through one.
    ok(&mut s, "CREATE UNIQUE INDEX u ON t (id) WHERE n > 0");
    ok(&mut s, "ALTER TABLE t ALTER id SET NOT NULL");
    assert!(answer(&mut s, "SELECT * FROM t FOR UPDATE").starts_with("!0A000"));
}

/// An index built over a HOT chain only some versions of which it covers.
#[test]
fn a_partial_index_over_a_hot_chain() {
    let db = db();
    let mut s = db.session();
    let mut old = db.session();
    ok(
        &mut s,
        "CREATE TABLE t (id int primary key, a int, live boolean); \
         INSERT INTO t VALUES (1, 7, true)",
    );
    ok(&mut old, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    assert_eq!(q(&mut old, "SELECT count(*) FROM t"), rows(&[&["1"]]));
    ok(&mut s, "UPDATE t SET live = false WHERE id = 1");
    ok(&mut s, "CREATE UNIQUE INDEX u ON t (a) WHERE live");
    // The live version has the key, but is not in the index.
    ok(&mut s, "INSERT INTO t VALUES (2, 7, true)");
    assert_eq!(
        q(&mut s, "SELECT id FROM t WHERE live AND a = 7"),
        rows(&[&["2"]])
    );
    assert_eq!(
        q(&mut old, "SELECT id FROM t WHERE live AND a = 7"),
        rows(&[&["1"]])
    );
    ok(&mut old, "COMMIT");
    ok(&mut s, "VACUUM t");
    assert!(answer(&mut s, "UPDATE t SET live = true WHERE id = 1").starts_with("!23505"));
}
