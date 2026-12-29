//! Sequences against PostgreSQL 18's answers (each expected value was
//! printed by `psql -At` for the same statement), and across crashes,
//! checkpoints and sessions.

use std::sync::Arc;
use std::time::Duration;

use super::error::code;
use super::func_tests::check;
use super::tests::{
    cfg, db, fails, ok, q, reader_attached, reader_caught_up, rows, writer_and_reader,
};
use super::{Database, Session};
use crate::buffer::SingleModeFlush;
use crate::lock::WaitPolicy;
use crate::storage::backend::FenceToken;
use crate::storage::mem::MemBackend;
use crate::wal::Engine;

#[test]
fn sequences_answer_as_postgres() {
    check(
        "create sequence s; create sequence d increment -2 minvalue -5 cycle; create sequence m as smallint start 32766; create sequence c minvalue 3 maxvalue 5 cycle; create table t (a int, b int); insert into t values (3,30),(1,10),(2,20); create table u (id bigint default nextval('s'), v text);",
        &[
            (
                "select currval('s')",
                "!55000: currval of sequence \"s\" is not yet defined in this session",
            ),
            (
                "select lastval()",
                "!55000: lastval is not yet defined in this session",
            ),
            ("select * from s", "1|0|f"),
            ("select nextval('s'), nextval('s')", "1|2"),
            ("select * from s", "2|31|t"),
            ("select currval('s'), lastval()", "2|2"),
            (
                "select nextval('d'), nextval('d'), nextval('d'), nextval('d')",
                "-1|-3|-5|-1",
            ),
            ("select nextval('m'), nextval('m')", "32766|32767"),
            (
                "select nextval('m')",
                "!2200H: nextval: reached maximum value of sequence \"m\" (32767)",
            ),
            (
                "select nextval('m')",
                "!2200H: nextval: reached maximum value of sequence \"m\" (32767)",
            ),
            (
                "select nextval('c'), nextval('c'), nextval('c'), nextval('c')",
                "3|4|5|3",
            ),
            ("select last_value, is_called from c", "3|t"),
            (
                "select setval('s', 10), nextval('s'), currval('s')",
                "10|11|11",
            ),
            ("select setval('s', 20, false), currval('s')", "20|11"),
            (
                "select nextval('S'), nextval('public.s'), nextval('s'::regclass), nextval('\"s\"')",
                "20|21|22|23",
            ),
            (
                "select setval('s', 0)",
                "!22003: setval: value 0 is out of bounds for sequence \"s\" (1..9223372036854775807)",
            ),
            (
                "select setval('m', 40000)",
                "!22003: setval: value 40000 is out of bounds for sequence \"m\" (1..32767)",
            ),
            (
                "select setval('s', null), setval('s', (select max(b) from t))",
                "NULL|30",
            ),
            ("select nextval('s')", "31"),
            (
                "insert into u (v) values ('a'), ('b') returning *",
                "32|a\n33|b",
            ),
            (
                "insert into u values (default, 'c'), (7, 'd') returning id",
                "34\n7",
            ),
            (
                "insert into u (v) select a from t order by a returning *",
                "35|1\n36|2\n37|3",
            ),
            ("insert into u default values returning id", "38"),
            (
                "update u set id = nextval('s') where v = 'a' returning id",
                "39",
            ),
            (
                "select nextval('s') - currval('s'), a from t order by b desc",
                "0|3\n0|2\n0|1",
            ),
            ("select setval('s', 100, false)", "100"),
            (
                "select a, nextval('s') as n from t order by b desc",
                "3|100\n2|101\n1|102",
            ),
            ("select a, nextval('s') from t order by a limit 1", "1|103"),
            ("select currval('s')", "103"),
            (
                "select n, n from (select nextval('s') as n from t) x where n > 0",
                "104|104\n105|105\n106|106",
            ),
            ("select currval('s')", "106"),
            (
                "select count(*) from t where nextval('s') > 0 and a > 1",
                "2",
            ),
            (
                "with w as (select nextval('s') as n) select n > 0 from w",
                "t",
            ),
            (
                "select (select nextval('s')) - (select nextval('s')) < 0",
                "t",
            ),
            ("begin", ""),
            ("select setval('s', 500)", "500"),
            ("rollback", ""),
            ("select nextval('s'), currval('s')", "501|501"),
            (
                "select nextval('nope')",
                "!42P01: relation \"nope\" does not exist",
            ),
            ("select nextval('')", "!42602: invalid name syntax"),
            (
                "select nextval()",
                "!42883: function nextval() does not exist",
            ),
            (
                "select setval('s')",
                "!42883: function setval(unknown) does not exist",
            ),
            ("select * from u, s where false", ""),
            (
                "select nope from s",
                "!42703: column \"nope\" does not exist",
            ),
            (
                "create table s (a int)",
                "!42P07: relation \"s\" already exists",
            ),
            ("create sequence s", "!42P07: relation \"s\" already exists"),
            ("create sequence if not exists s", ""),
            (
                "create sequence x increment 0",
                "!22023: INCREMENT must not be zero",
            ),
            (
                "create sequence x minvalue 5 maxvalue 5",
                "!22023: MINVALUE (5) must be less than MAXVALUE (5)",
            ),
            (
                "create sequence x minvalue 5 start 4",
                "!22023: START value (4) cannot be less than MINVALUE (5)",
            ),
            (
                "create sequence x maxvalue 5 start 6",
                "!22023: START value (6) cannot be greater than MAXVALUE (5)",
            ),
            (
                "create sequence x as smallint maxvalue 40000",
                "!22023: MAXVALUE (40000) is out of range for sequence data type smallint",
            ),
            (
                "create sequence x as text",
                "!22023: sequence type must be smallint, integer, or bigint",
            ),
            (
                "create sequence x cache 0",
                "!22023: CACHE (0) must be greater than zero",
            ),
            (
                "create sequence x maxvalue 9223372036854775808",
                "!22003: value \"9223372036854775808\" is out of range for type bigint",
            ),
            (
                "create sequence x increment 9223372036854775807 cache 5 no cycle",
                "",
            ),
            (
                "select nextval('x'), nextval('x')",
                "!2200H: nextval: reached maximum value of sequence \"x\" (9223372036854775807)",
            ),
            (
                "create sequence y minvalue -9223372036854775808 maxvalue 9223372036854775807 start -9223372036854775808 increment -1",
                "",
            ),
            ("select nextval('y')", "-9223372036854775808"),
            (
                "select nextval('y')",
                "!2200H: nextval: reached minimum value of sequence \"y\" (-9223372036854775808)",
            ),
            (
                "drop sequence nope",
                "!42P01: sequence \"nope\" does not exist",
            ),
            ("drop sequence if exists nope, x", ""),
            (
                "drop sequence s",
                "!2BP01: cannot drop sequence s because other objects depend on it",
            ),
            ("drop sequence t", "!42809: \"t\" is not a sequence"),
            ("drop table y", "!42809: \"y\" is not a table"),
            ("alter table u alter id drop default", ""),
            ("drop sequence s, d", ""),
            (
                "select currval('s')",
                "!42P01: relation \"s\" does not exist",
            ),
            (
                "create table w (a int default nextval('nope'))",
                "!42P01: relation \"nope\" does not exist",
            ),
            ("create table w (a text default nextval('c'))", ""),
            ("insert into w values (default) returning *", "4"),
            ("alter table t add n bigint default nextval('c')", ""),
            ("select n from t order by n", "3\n4\n5"),
            ("create table g (a int check (a > nextval('c')))", ""),
            (
                "select nextval('c') over ()",
                "!42809: OVER specified, but nextval is not a window function nor an aggregate function",
            ),
            (
                "select a, count(*), nextval('c') > 0 from t group by a order by a",
                "1|1|t\n2|1|t\n3|1|t",
            ),
        ],
    );
}

fn int(s: &mut Session, sql: &str) -> i64 {
    q(s, sql)[0][0].parse().unwrap()
}

/// The database on `mem`, recovered if it was running before.
fn open(mem: &Arc<MemBackend>) -> (Arc<Engine>, Arc<Database>) {
    let flush = Arc::new(SingleModeFlush::new(FenceToken::new(1)));
    let engine = Arc::new(Engine::start(mem.clone(), flush, cfg(), 32).unwrap());
    let policy = WaitPolicy {
        lock_timeout: Some(Duration::from_secs(10)),
        deadlock_timeout: Duration::from_millis(100),
    };
    (engine.clone(), Database::new(engine, policy).unwrap())
}

#[test]
fn values_never_come_back_after_a_crash() {
    let mem = Arc::new(MemBackend::default());
    let flush = Arc::new(SingleModeFlush::new(FenceToken::new(1)));
    crate::catalog::initdb(mem.clone(), flush, cfg()).unwrap();
    {
        let (_, db) = open(&mem);
        let mut s = db.session();
        ok(&mut s, "CREATE SEQUENCE s");
        ok(&mut s, "CREATE SEQUENCE d INCREMENT -3");
    }
    let (mut up, mut down) = (0, 0);
    // A checkpoint or a write of the pages before call k, or neither, and
    // calls up to and past what one record covers.
    for round in 0..12 {
        let (engine, db) = open(&mem);
        let mut s = db.session();
        for k in 0..[3, 40, 1, 33, 70, 34][round % 6] {
            if k == 2 && round % 3 == 0 {
                engine.checkpoint().unwrap();
            }
            if k % 5 == 1 && round % 2 == 0 {
                engine.pool().write_all().unwrap();
            }
            let n = int(&mut s, "SELECT nextval('s')");
            assert!(n > up && n <= up + 34, "round {round}: {n} after {up}");
            up = n;
            let n = int(&mut s, "SELECT nextval('d')");
            assert!(n < down, "round {round}: {n} after {down}");
            down = n;
        }
        // No shutdown: what the WAL does not have is lost.
    }
    let (_, db) = open(&mem);
    let mut s = db.session();
    ok(&mut s, "SELECT setval('s', 7)");
    drop(s);
    drop(db);
    let (_, db) = open(&mem);
    assert_eq!(int(&mut db.session(), "SELECT nextval('s')"), 8);
}

#[test]
fn a_value_taken_inside_a_rolled_back_transaction_stays_taken() {
    let db = db();
    let (mut a, mut b) = (db.session(), db.session());
    ok(&mut a, "CREATE SEQUENCE s");
    ok(&mut a, "BEGIN");
    assert_eq!(int(&mut a, "SELECT nextval('s')"), 1);
    // Nobody waits for the open transaction, and sees its value gone.
    assert_eq!(int(&mut b, "SELECT nextval('s')"), 2);
    ok(&mut a, "ROLLBACK");
    assert_eq!(int(&mut a, "SELECT nextval('s')"), 3);
    assert_eq!(int(&mut b, "SELECT currval('s')"), 2);
    // The sequence itself is transactional.
    ok(&mut a, "BEGIN; CREATE SEQUENCE x; SELECT nextval('x')");
    ok(&mut a, "ROLLBACK");
    assert_eq!(
        fails(&mut a, "SELECT nextval('x')").code,
        code::UNDEFINED_TABLE
    );
    ok(&mut a, "BEGIN; DROP SEQUENCE s; ROLLBACK");
    assert_eq!(int(&mut a, "SELECT nextval('s')"), 4);
}

#[test]
fn concurrent_sessions_get_distinct_values() {
    let db = db();
    ok(&mut db.session(), "CREATE SEQUENCE s");
    let threads: Vec<_> = (0..4)
        .map(|_| {
            let db = db.clone();
            std::thread::spawn(move || {
                let mut s = db.session();
                (0..100)
                    .map(|_| int(&mut s, "SELECT nextval('s')"))
                    .collect::<Vec<_>>()
            })
        })
        .collect();
    let mut all: Vec<i64> = threads
        .into_iter()
        .flat_map(|t| {
            let v = t.join().unwrap();
            assert!(v.is_sorted());
            v
        })
        .collect();
    all.sort_unstable();
    assert_eq!(all, (1..=400).collect::<Vec<i64>>());
}

#[test]
fn sequence_privileges() {
    let db = db();
    let mut s = db.session();
    ok(
        &mut s,
        "CREATE USER alice; CREATE SEQUENCE s; \
         CREATE TABLE t (id bigint DEFAULT nextval('s'), v int); GRANT INSERT, SELECT ON t TO alice",
    );
    let mut a = db.session();
    a.set_identity("alice", "tidemark");
    let mut denied = |sql: &str| {
        let e = fails(&mut a, sql);
        assert_eq!(e.code, code::INSUFFICIENT_PRIVILEGE, "{sql}: {e}");
        assert!(e.message.ends_with("sequence s"), "{sql}: {e}");
    };
    denied("SELECT nextval('s')");
    denied("SELECT * FROM s");
    denied("INSERT INTO t (v) VALUES (1)");
    denied("DROP SEQUENCE s");
    // An unused default needs nothing.
    ok(&mut a, "INSERT INTO t VALUES (100, 1)");
    ok(&mut s, "GRANT USAGE ON SEQUENCE s TO alice");
    ok(&mut a, "INSERT INTO t (v) VALUES (1)");
    assert_eq!(int(&mut a, "SELECT currval('s')"), 1);
    let e = fails(&mut a, "SELECT setval('s', 5)");
    assert_eq!(e.code, code::INSUFFICIENT_PRIVILEGE);
    assert_eq!(
        q(&mut s, "SELECT * FROM tm_privileges WHERE table_name = 's'"),
        rows(&[&["s", "alice", "USAGE"]])
    );
    ok(
        &mut s,
        "REVOKE ALL ON SEQUENCE s FROM alice; GRANT ALL ON ALL SEQUENCES IN SCHEMA public TO alice",
    );
    assert_eq!(int(&mut a, "SELECT setval('s', 5)"), 5);
    assert_eq!(
        fails(&mut s, "GRANT USAGE ON t TO alice").message,
        "invalid privilege type USAGE for relation"
    );
    assert_eq!(
        fails(&mut s, "GRANT INSERT ON SEQUENCE s TO alice").message,
        "invalid privilege type INSERT for sequence"
    );
    assert!(
        fails(&mut s, "DROP USER alice")
            .message
            .contains("privileges for sequence s")
    );
}

#[test]
fn where_a_volatile_query_is_not_run_twice() {
    let db = db();
    let mut s = db.session();
    ok(&mut s, "CREATE SEQUENCE s");
    // A CTE is copied into each reference here.
    let sql = "WITH w AS (SELECT nextval('s') AS n) SELECT * FROM w a, w b";
    assert_eq!(fails(&mut s, sql).code, code::FEATURE_NOT_SUPPORTED);
    assert_eq!(int(&mut s, "SELECT nextval('s')"), 1);
    assert_eq!(
        q(&mut s, "SELECT * FROM tm_sequences"),
        rows(&[&[
            "s",
            "tidemark",
            "bigint",
            "1",
            "1",
            "9223372036854775807",
            "1",
            "f",
            "1",
            "NULL"
        ]])
    );
    // The condition is above the subquery that computes the value.
    ok(&mut s, "CREATE TABLE t (a int)");
    assert_eq!(
        q(
            &mut s,
            "EXPLAIN SELECT * FROM (SELECT a, nextval('s') AS n FROM t) x WHERE n > 5"
        ),
        rows(&[
            &["Filter"],
            &["  Filter: (nextval('s'::regclass) > 5)"],
            &["  ->  Seq Scan on t"]
        ])
    );
}

#[test]
fn serial_and_identity_answer_as_postgres() {
    check(
        "create table t (id serial primary key, v text); create table b (a int, \"Big\" bigserial); create table i (id int generated always as identity, d bigint generated by default as identity (start 10 increment 5), v text); create role bob;",
        &[
            ("insert into t (v) values ('a'), ('b') returning id", "1\n2"),
            (
                "insert into t values (default, 'c'), (9, 'd') returning id",
                "3\n9",
            ),
            ("insert into b (a) values (1), (2) returning *", "1|1\n2|2"),
            (
                "select nextval('b_Big_seq')",
                "!42P01: relation \"b_big_seq\" does not exist",
            ),
            ("select nextval('\"b_Big_seq\"')", "3"),
            (
                "insert into i (v) values ('x'), ('y') returning *",
                "1|10|x\n2|15|y",
            ),
            (
                "insert into i values (default, default, 'z') returning *",
                "3|20|z",
            ),
            (
                "insert into i (id) values (5)",
                "!428C9: cannot insert a non-DEFAULT value into column \"id\"",
            ),
            (
                "insert into i (id) select 5",
                "!428C9: cannot insert a non-DEFAULT value into column \"id\"",
            ),
            (
                "insert into i (id, v) values (default, 'p'), (7, 'q')",
                "!428C9: cannot insert a non-DEFAULT value into column \"id\"",
            ),
            (
                "insert into i (id, d) overriding system value values (100, 200) returning *",
                "100|200|NULL",
            ),
            (
                "insert into i (id, d) overriding user value values (100, 200) returning *",
                "4|25|NULL",
            ),
            (
                "insert into i (id, d) overriding user value select 100, 200 returning *",
                "5|30|NULL",
            ),
            ("insert into i (d) values (77) returning *", "6|77|NULL"),
            (
                "update i set id = 5 where d = 77",
                "!428C9: column \"id\" can only be updated to DEFAULT",
            ),
            (
                "update i set id = default, d = 78 where d = 77 returning *",
                "7|78|NULL",
            ),
            (
                "insert into i values (null, 1)",
                "!428C9: cannot insert a non-DEFAULT value into column \"id\"",
            ),
            (
                "insert into i (d) values (null)",
                "!23502: null value in column \"d\" of relation \"i\" violates not-null constraint",
            ),
            (
                "alter table i alter id set default 5",
                "!42601: column \"id\" of relation \"i\" is an identity column",
            ),
            (
                "alter table i alter id drop default",
                "!42601: column \"id\" of relation \"i\" is an identity column",
            ),
            (
                "alter table i alter id drop not null",
                "!42601: column \"id\" of relation \"i\" is an identity column",
            ),
            (
                "drop sequence t_id_seq",
                "!2BP01: cannot drop sequence t_id_seq because other objects depend on it",
            ),
            (
                "drop sequence i_id_seq",
                "!2BP01: cannot drop sequence i_id_seq because column id of table i requires it",
            ),
            ("create table u (a int default nextval('t_id_seq'))", ""),
            (
                "drop table t",
                "!2BP01: cannot drop table t because other objects depend on it",
            ),
            (
                "alter table t drop column id",
                "!2BP01: cannot drop column id of table t because other objects depend on it",
            ),
            ("alter table u alter a drop default", ""),
            ("insert into u default values returning a is null", "t"),
            ("truncate t restart identity", ""),
            ("insert into t (v) values ('again') returning id", "1"),
            ("truncate t", ""),
            ("insert into t (v) values ('again') returning id", "2"),
            ("begin", ""),
            ("truncate t restart identity", ""),
            ("insert into t (v) values ('again') returning id", "1"),
            ("rollback", ""),
            ("insert into t (v) values ('again') returning id", "3"),
            ("alter table t add n serial", ""),
            ("select * from t order by id", "2|again|1\n3|again|2"),
            (
                "alter table t add m bigint generated always as identity (start 100)",
                "",
            ),
            (
                "select * from t order by id",
                "2|again|1|100\n3|again|2|101",
            ),
            ("alter table t drop column n", ""),
            (
                "select nextval('t_n_seq')",
                "!42P01: relation \"t_n_seq\" does not exist",
            ),
            ("insert into t (v) values ('w') returning *", "4|w|102"),
            ("alter table t drop column v", ""),
            ("insert into t default values returning *", "5|103"),
            ("alter table t rename to t2", ""),
            ("alter table t2 rename column id to key", ""),
            ("insert into t2 default values returning *", "6|104"),
            ("create table t (id serial)", ""),
            ("insert into t default values returning id", "1"),
            ("select nextval('t_id_seq1'), nextval('t_id_seq')", "2|7"),
            ("drop table t2", ""),
            (
                "select nextval('t_id_seq')",
                "!42P01: relation \"t_id_seq\" does not exist",
            ),
            (
                "select nextval('t_m_seq')",
                "!42P01: relation \"t_m_seq\" does not exist",
            ),
            ("select nextval('t_id_seq1')", "3"),
            (
                "create table x (a serial default 5)",
                "!42601: multiple default values specified for column \"a\" of table \"x\"",
            ),
            (
                "create table x (a int default 5 generated always as identity)",
                "!42601: both default and identity specified for column \"a\" of table \"x\"",
            ),
            (
                "create table x (a int generated always as identity default 5)",
                "!42601: both default and identity specified for column \"a\" of table \"x\"",
            ),
            (
                "create table x (a serial generated always as identity)",
                "!42601: both default and identity specified for column \"a\" of table \"x\"",
            ),
            (
                "create table x (a text generated always as identity)",
                "!22023: identity column type must be smallint, integer, or bigint",
            ),
            (
                "create table x (a int generated always as identity (increment 0))",
                "!22023: INCREMENT must not be zero",
            ),
            (
                "create table x (a int generated always as identity generated by default as identity)",
                "!42601: multiple identity specifications for column \"a\" of table \"x\"",
            ),
            (
                "create table x (a serial null)",
                "!42601: conflicting NULL/NOT NULL declarations for column \"a\" of table \"x\"",
            ),
            (
                "create table x (a int generated always as identity (maxvalue 3000000000))",
                "!22023: MAXVALUE (3000000000) is out of range for sequence data type integer",
            ),
            (
                "create table x (a int generated by default as identity (minvalue 1 maxvalue 2))",
                "",
            ),
            ("insert into x default values", ""),
            ("insert into x default values", ""),
            (
                "insert into x default values",
                "!2200H: nextval: reached maximum value of sequence \"x_a_seq\" (2)",
            ),
            (
                "create table y (a int, b int not null, c int not null default 3, d text not null)",
                "",
            ),
            (
                "alter table y alter a add generated always as identity",
                "!55000: column \"a\" of relation \"y\" must be declared NOT NULL before identity can be added",
            ),
            (
                "alter table y alter b add generated always as identity (start 5)",
                "",
            ),
            (
                "alter table y alter b add generated always as identity",
                "!55000: column \"b\" of relation \"y\" is already an identity column",
            ),
            (
                "alter table y alter c add generated always as identity",
                "!55000: column \"c\" of relation \"y\" already has a default value",
            ),
            (
                "alter table y alter d add generated always as identity",
                "!22023: identity column type must be smallint, integer, or bigint",
            ),
            ("insert into y (d) values ('k') returning *", "NULL|5|3|k"),
            ("create table if not exists y (z serial)", ""),
            (
                "select nextval('y_z_seq')",
                "!42P01: relation \"y_z_seq\" does not exist",
            ),
            ("drop table y, x, i, b", ""),
            ("create sequence y_b_seq", ""),
        ],
    );
}

#[test]
fn owned_sequences_follow_their_table() {
    let db = db();
    let mut s = db.session();
    ok(
        &mut s,
        "CREATE USER alice; CREATE TABLE t (id serial, i int GENERATED ALWAYS AS IDENTITY, v int)",
    );
    let mut a = db.session();
    a.set_identity("alice", "tidemark");
    ok(&mut s, "GRANT INSERT ON t TO alice");
    // SERIAL needs a privilege on its sequence, IDENTITY does not.
    let e = fails(&mut a, "INSERT INTO t (v) VALUES (1)");
    assert_eq!(e.message, "permission denied for sequence t_id_seq");
    ok(&mut a, "INSERT INTO t (id, v) VALUES (1, 1)");
    ok(&mut s, "ALTER TABLE t OWNER TO alice");
    ok(&mut a, "INSERT INTO t (v) VALUES (1)");
    let owners = "SELECT sequence_name, owner, last_value, owned_by FROM tm_sequences";
    assert_eq!(
        q(&mut s, owners),
        rows(&[
            &["t_i_seq", "alice", "2", "t.i"],
            &["t_id_seq", "alice", "1", "t.id"]
        ])
    );
    // The columns after a dropped one move, and their sequences with them.
    ok(&mut a, "ALTER TABLE t DROP COLUMN id");
    assert_eq!(
        q(&mut s, owners),
        rows(&[&["t_i_seq", "alice", "2", "t.i"]])
    );
    let mut p = db.session();
    ok(&mut p, "BEGIN; TRUNCATE t RESTART IDENTITY; ROLLBACK");
    ok(&mut a, "INSERT INTO t (v) VALUES (5)");
    assert_eq!(q(&mut a, "SELECT i FROM t WHERE v = 5"), rows(&[&["3"]]));
    ok(&mut a, "DROP TABLE t");
    assert!(q(&mut s, owners).is_empty());
}

#[test]
fn a_reader_sees_a_sequence_but_takes_no_values() {
    let (w, r, rdb) = writer_and_reader();
    let mut ws = w.session();
    ok(&mut ws, "CREATE SEQUENCE s");
    assert_eq!(int(&mut ws, "SELECT nextval('s')"), 1);
    reader_attached(&w, &r);
    let mut rs = rdb.session();
    let seen = int(&mut rs, "SELECT last_value FROM s");
    // As after a crash, up to what the last record covers.
    assert!((1..=33).contains(&seen), "{seen}");
    for (call, sql) in [
        ("nextval", "SELECT nextval('s')"),
        ("setval", "SELECT setval('s', 1)"),
    ] {
        let e = fails(&mut rs, sql);
        assert_eq!(e.code, code::READ_ONLY_SQL_TRANSACTION);
        assert_eq!(
            e.message,
            format!("cannot execute {call}() in a read-only transaction")
        );
    }
    ok(&mut ws, "SELECT setval('s', 500)");
    reader_caught_up(&w, &r);
    assert_eq!(int(&mut rs, "SELECT last_value FROM s"), 500);
    ok(&mut ws, "DROP SEQUENCE s");
    reader_caught_up(&w, &r);
    assert_eq!(
        fails(&mut rs, "SELECT last_value FROM s").code,
        code::UNDEFINED_TABLE
    );
}

#[test]
fn alter_sequence_answers_as_postgres() {
    check(
        "create table t (id int primary key, n int, i int generated always as identity); create table o (a serial, b int); \
         create sequence s; create sequence d increment -1; create sequence m maxvalue 5 cycle;",
        &[
            ("select nextval('s'), nextval('s')", "1|2"),
            ("alter sequence s increment by 10", ""),
            ("select nextval('s'), nextval('s')", "12|22"),
            ("alter sequence s restart", ""),
            ("select nextval('s')", "1"),
            ("alter sequence s restart with 100 increment 5", ""),
            ("select nextval('s'), nextval('s')", "100|105"),
            ("alter sequence s start with 7", ""),
            ("select nextval('s')", "110"),
            ("alter sequence s restart", ""),
            ("select nextval('s')", "7"),
            ("alter sequence s maxvalue 20", ""),
            (
                "alter sequence s maxvalue 5",
                "!22023: START value (7) cannot be greater than MAXVALUE (5)",
            ),
            (
                "alter sequence s minvalue 8",
                "!22023: START value (7) cannot be less than MINVALUE (8)",
            ),
            (
                "alter sequence s restart 21",
                "!22023: RESTART value (21) cannot be greater than MAXVALUE (20)",
            ),
            (
                "alter sequence s restart 0",
                "!22023: RESTART value (0) cannot be less than MINVALUE (1)",
            ),
            ("alter sequence s no maxvalue", ""),
            ("alter sequence s as smallint", ""),
            (
                "alter sequence s maxvalue 40000",
                "!22023: MAXVALUE (40000) is out of range for sequence data type smallint",
            ),
            ("alter sequence s as integer", ""),
            ("alter sequence s maxvalue 40000", ""),
            (
                "alter sequence s as smallint",
                "!22023: MAXVALUE (40000) is out of range for sequence data type smallint",
            ),
            (
                "alter sequence s as text",
                "!22023: sequence type must be smallint, integer, or bigint",
            ),
            (
                "alter sequence s increment 0",
                "!22023: INCREMENT must not be zero",
            ),
            (
                "alter sequence s cache 0",
                "!22023: CACHE (0) must be greater than zero",
            ),
            ("alter sequence s cache 5", ""),
            ("alter sequence s cycle", ""),
            ("alter sequence s no cycle", ""),
            (
                "alter sequence s increment 1 increment 2",
                "!42601: conflicting or redundant options",
            ),
            (
                "alter sequence s restart restart",
                "!42601: conflicting or redundant options",
            ),
            (
                "alter sequence nope restart",
                "!42P01: relation \"nope\" does not exist",
            ),
            ("alter sequence if exists nope restart", ""),
            ("alter sequence s owned by t.n", ""),
            ("drop sequence s", ""),
            ("create sequence s owned by t.n", ""),
            ("alter sequence s owned by none", ""),
            (
                "alter sequence s owned by t.nope",
                "!42703: column \"nope\" of relation \"t\" does not exist",
            ),
            (
                "alter sequence s owned by nope.n",
                "!42P01: relation \"nope\" does not exist",
            ),
            (
                "alter sequence s owned by n",
                "!42601: invalid OWNED BY option",
            ),
            (
                "alter sequence s owned by t_pkey.id",
                "!42809: sequence cannot be owned by relation \"t_pkey\"",
            ),
            (
                "alter sequence s owned by s.n",
                "!42809: sequence cannot be owned by relation \"s\"",
            ),
            (
                "create sequence s2 owned by t.nope",
                "!42703: column \"nope\" of relation \"t\" does not exist",
            ),
            ("create sequence s2 owned by t.n", ""),
            ("select nextval('s2')", "1"),
            ("alter table t drop column n", ""),
            (
                "select nextval('s2')",
                "!42P01: relation \"s2\" does not exist",
            ),
            ("create sequence s3 owned by t.id", ""),
            ("drop table t", ""),
            (
                "select nextval('s3')",
                "!42P01: relation \"s3\" does not exist",
            ),
            ("alter sequence o_a_seq owned by none", ""),
            ("drop table o", ""),
            ("select nextval('o_a_seq')", "1"),
            ("alter sequence o_a_seq restart with 50", ""),
            ("select nextval('o_a_seq')", "50"),
            (
                "create table i (x int generated always as identity, y int)",
                "",
            ),
            (
                "alter sequence i_x_seq owned by none",
                "!0A000: cannot change ownership of identity sequence",
            ),
            (
                "alter sequence i_x_seq owned by i.y",
                "!0A000: cannot change ownership of identity sequence",
            ),
            ("alter sequence i_x_seq restart with 30", ""),
            ("insert into i (y) values (1) returning x", "30"),
            ("select nextval('d'), nextval('d')", "-1|-2"),
            ("alter sequence d increment 1", ""),
            (
                "alter sequence d increment 1 restart no maxvalue no minvalue",
                "!22023: START value (-1) cannot be less than MINVALUE (1)",
            ),
            ("alter sequence d as smallint", ""),
            ("select nextval('m'), nextval('m')", "1|2"),
            ("alter sequence m no maxvalue no cycle", ""),
            ("select nextval('m')", "3"),
        ],
    );
}

#[test]
fn alter_sequence_is_transactional_and_the_owners() {
    let db = db();
    let mut s = db.session();
    ok(&mut s, "CREATE SEQUENCE m");
    ok(&mut s, "CREATE TABLE t (a INT)");
    assert_eq!(q(&mut s, "SELECT nextval('m')"), [["1"]]);
    ok(&mut s, "BEGIN");
    ok(&mut s, "ALTER SEQUENCE m RESTART WITH 1000 INCREMENT 5");
    assert_eq!(q(&mut s, "SELECT nextval('m')"), [["1000"]]);
    assert_eq!(q(&mut s, "SELECT nextval('m')"), [["1005"]]);
    ok(&mut s, "ROLLBACK");
    assert_eq!(q(&mut s, "SELECT nextval('m')"), [["2"]]);
    let e = s.execute("ALTER SEQUENCE t RESTART").unwrap_err();
    assert_eq!(e.code, code::WRONG_OBJECT_TYPE);
    for sql in ["ALTER SEQUENCE m", "ALTER SEQUENCE m RESTART x"] {
        assert_eq!(
            s.execute(sql).unwrap_err().code,
            code::SYNTAX_ERROR,
            "{sql}"
        );
    }
    let e = s.execute("ALTER SEQUENCE m RENAME TO n").unwrap_err();
    assert_eq!(e.code, code::FEATURE_NOT_SUPPORTED);
    let r = s.execute("ALTER SEQUENCE IF EXISTS nope RESTART").unwrap();
    assert_eq!(
        r[0].notices,
        ["NOTICE: relation \"nope\" does not exist, skipping"]
    );
    ok(&mut s, "CREATE USER u");
    let mut u = db.session();
    u.set_identity("u", "db");
    let e = u.execute("ALTER SEQUENCE m RESTART").unwrap_err();
    assert_eq!(
        (e.code, e.message.as_str()),
        (code::INSUFFICIENT_PRIVILEGE, "must be owner of sequence m")
    );
    ok(&mut u, "CREATE SEQUENCE own");
    let e = u.execute("ALTER SEQUENCE own OWNED BY t.a").unwrap_err();
    assert_eq!(e.code, code::OBJECT_NOT_IN_PREREQUISITE_STATE);
}
