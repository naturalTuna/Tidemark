//! ALTER TABLE against PostgreSQL 18's answers (each expected value was
//! printed by `psql -At` for the same statement), and between sessions.

use super::func_tests::{answer, check};
use super::tests::db;

#[test]
fn renames_and_column_changes_answer_as_postgres() {
    check(
        "create table t (a int primary key, b text default 'x', c int check (c > 0), check (a <> c), constraint q check (t.a < 100)); insert into t values (1,'p',2),(2,null,3); create index ti on t (b);",
        &[
            ("alter table t rename to u", ""),
            (
                "select count(*) from t",
                "!42P01: relation \"t\" does not exist",
            ),
            (
                "insert into u values (3,'r',3)",
                "!23514: new row for relation \"u\" violates check constraint \"t_check\"",
            ),
            ("insert into u values (3,'r',4)", ""),
            ("alter table u rename column c to \"Order\"", ""),
            (
                "insert into u values (4,'r',-1)",
                "!23514: new row for relation \"u\" violates check constraint \"t_c_check\"",
            ),
            (
                "insert into u values (4,'r',4)",
                "!23514: new row for relation \"u\" violates check constraint \"t_check\"",
            ),
            (
                "insert into u values (400,'r',4)",
                "!23514: new row for relation \"u\" violates check constraint \"q\"",
            ),
            ("insert into u values (4,'r',5) returning *", "4|r|5"),
            ("alter table u rename a to id", ""),
            (
                "alter table u rename column nope to z",
                "!42703: column \"nope\" does not exist",
            ),
            (
                "alter table u rename column b to id",
                "!42701: column \"id\" of relation \"u\" already exists",
            ),
            (
                "alter table u rename to u",
                "!42P07: relation \"u\" already exists",
            ),
            (
                "create table v (id int primary key, uid int references u)",
                "",
            ),
            (
                "alter table v rename to u",
                "!42P07: relation \"u\" already exists",
            ),
            ("select id, b, \"Order\" from u where b = 'p'", "1|p|2"),
            (
                "insert into v values (1, 9)",
                "!23503: insert or update on table \"v\" violates foreign key constraint \"v_uid_fkey\"",
            ),
            ("insert into v values (1, 3)", ""),
            (
                "delete from u where id = 3",
                "!23503: update or delete on table \"u\" violates foreign key constraint \"v_uid_fkey\" on table \"v\"",
            ),
            (
                "alter table u alter column b set not null",
                "!23502: column \"b\" of relation \"u\" contains null values",
            ),
            ("update u set b = 'z' where b is null", ""),
            ("alter table u alter column b set not null", ""),
            (
                "insert into u values (7, null, 8)",
                "!23502: null value in column \"b\" of relation \"u\" violates not-null constraint",
            ),
            (
                "insert into u (id, \"Order\") values (7, 8) returning b",
                "x",
            ),
            (
                "alter table u alter b set default 'dd', alter \"Order\" set default 1 + 1",
                "",
            ),
            ("insert into u (id) values (8) returning *", "8|dd|2"),
            ("alter table u alter b drop default", ""),
            (
                "insert into u (id) values (9)",
                "!23502: null value in column \"b\" of relation \"u\" violates not-null constraint",
            ),
            ("alter table u alter b drop not null", ""),
            ("insert into u (id) values (9) returning *", "9|NULL|2"),
            (
                "alter table u alter id drop not null",
                "!42P16: column \"id\" is in a primary key",
            ),
            (
                "alter table u alter nope drop not null",
                "!42703: column \"nope\" of relation \"u\" does not exist",
            ),
            (
                "alter table u alter \"Order\" set default 'abc'",
                "!22P02: invalid input syntax for type integer: \"abc\"",
            ),
            (
                "alter table u alter \"Order\" set default true",
                "!42804: column \"Order\" is of type integer but default expression is of type boolean",
            ),
            (
                "alter table nope rename to z",
                "!42P01: relation \"nope\" does not exist",
            ),
            ("alter table if exists nope rename to z", ""),
            (
                "alter table u alter b set not null, alter b set default 'k'",
                "!23502: column \"b\" of relation \"u\" contains null values",
            ),
            ("begin", ""),
            ("alter table u rename to w", ""),
            ("select count(*) from w", "7"),
            ("rollback", ""),
            ("select count(*) from u", "7"),
            (
                "select count(*) from w",
                "!42P01: relation \"w\" does not exist",
            ),
        ],
    );
}

#[test]
fn added_columns_answer_as_postgres() {
    check(
        "create table t (a int primary key, b text); insert into t values (1,'p'),(2,null),(3,'q'); create index ti on t (b); create table e (x int);",
        &[
            ("alter table t add column c int", ""),
            (
                "select * from t order by a",
                "1|p|NULL\n2|NULL|NULL\n3|q|NULL",
            ),
            ("insert into t values (4,'r',44)", ""),
            ("update t set c = 11 where a = 1", ""),
            (
                "select a, c from t where c is null or c > 40 order by a",
                "2|NULL\n3|NULL\n4|44",
            ),
            ("create index tc on t (c)", ""),
            ("select a from t where c = 44", "4"),
            (
                "alter table t add d numeric(6,2) default 1.5 not null, add e varchar(3) default 'xyz'",
                "",
            ),
            (
                "select * from t order by a",
                "1|p|11|1.50|xyz\n2|NULL|NULL|1.50|xyz\n3|q|NULL|1.50|xyz\n4|r|44|1.50|xyz",
            ),
            ("select a from t where b = 'q'", "3"),
            ("select a from t where c = 11", "1"),
            (
                "insert into t (a) values (1)",
                "!23505: duplicate key value violates unique constraint \"t_pkey\"",
            ),
            (
                "insert into t (a) values (5) returning *",
                "5|NULL|NULL|1.50|xyz",
            ),
            (
                "alter table t add column c int",
                "!42701: column \"c\" of relation \"t\" already exists",
            ),
            ("alter table t add column if not exists c text", ""),
            (
                "alter table t add column f int not null",
                "!23502: column \"f\" of relation \"t\" contains null values",
            ),
            (
                "alter table t add column f int not null default null",
                "!23502: column \"f\" of relation \"t\" contains null values",
            ),
            ("alter table e add column f int not null", ""),
            (
                "insert into e values (1)",
                "!23502: null value in column \"f\" of relation \"e\" violates not-null constraint",
            ),
            (
                "alter table t add column f varchar(2) default 'xyz'",
                "!22001: value too long for type character varying(2)",
            ),
            (
                "alter table e add column g varchar(2) default 'xyz'",
                "!22001: value too long for type character varying(2)",
            ),
            (
                "alter table t add f int default 7, alter f set not null",
                "",
            ),
            ("begin", ""),
            ("alter table t add h int default 9", ""),
            ("insert into t values (6,'s',66,2,'h',8,9)", ""),
            (
                "select a, h from t order by a",
                "1|9\n2|9\n3|9\n4|9\n5|9\n6|9",
            ),
            ("savepoint s", ""),
            ("alter table t add i int default 10", ""),
            ("insert into t values (7,'s',66,2,'h',8,9,1)", ""),
            (
                "select a, i from t order by a",
                "1|10\n2|10\n3|10\n4|10\n5|10\n6|10\n7|1",
            ),
            ("rollback to s", ""),
            ("insert into t values (7,'s',66,2,'h',8,9)", ""),
            (
                "select a, h from t order by a",
                "1|9\n2|9\n3|9\n4|9\n5|9\n6|9\n7|9",
            ),
            ("rollback", ""),
            (
                "select * from t order by a",
                "1|p|11|1.50|xyz|7\n2|NULL|NULL|1.50|xyz|7\n3|q|NULL|1.50|xyz|7\n4|r|44|1.50|xyz|7\n5|NULL|NULL|1.50|xyz|7",
            ),
            ("delete from t where c is null", ""),
            ("select count(*) from t", "2"),
        ],
    );
}

#[test]
fn dropped_columns_answer_as_postgres() {
    check(
        "create table p (junk int, a int primary key, b int, c text, u int unique, check (b > 0), constraint ab check (a > b)); insert into p values (0,10,1,'x',100),(0,20,2,'y',200),(0,30,3,null,300); create index pbc on p (b, c); create index pc on p (c); create table k (id int primary key, z int, pa int references p on delete cascade, pu int references p (u)); insert into k values (1,0,10,100),(2,0,20,null);",
        &[
            ("alter table p drop column junk", ""),
            (
                "select * from p order by a",
                "10|1|x|100\n20|2|y|200\n30|3|NULL|300",
            ),
            ("select a from p where c = 'y'", "20"),
            ("select a from p where u = 300", "30"),
            (
                "insert into k values (3,0,99,null)",
                "!23503: insert or update on table \"k\" violates foreign key constraint \"k_pa_fkey\"",
            ),
            ("insert into k values (3,0,30,300)", ""),
            (
                "insert into p values (10,1,'x',1)",
                "!23505: duplicate key value violates unique constraint \"p_pkey\"",
            ),
            (
                "insert into p values (40,1,'x',100)",
                "!23505: duplicate key value violates unique constraint \"p_u_key\"",
            ),
            (
                "insert into p values (40,-1,'x',400)",
                "!23514: new row for relation \"p\" violates check constraint \"p_b_check\"",
            ),
            (
                "insert into p values (40,41,'x',400)",
                "!23514: new row for relation \"p\" violates check constraint \"ab\"",
            ),
            ("alter table p drop b", ""),
            ("insert into p values (40,'z',400) returning *", "40|z|400"),
            ("insert into p values (1,'z',401) returning *", "1|z|401"),
            ("alter table k drop column z", ""),
            (
                "select * from k order by id",
                "1|10|100\n2|20|NULL\n3|30|300",
            ),
            ("delete from p where a = 20", ""),
            ("select * from k order by id", "1|10|100\n3|30|300"),
            ("delete from p where a = 30", ""),
            (
                "alter table p drop column a",
                "!2BP01: cannot drop column a of table p because other objects depend on it",
            ),
            (
                "alter table p drop column u restrict",
                "!2BP01: cannot drop column u of table p because other objects depend on it",
            ),
            (
                "alter table p drop column nope",
                "!42703: column \"nope\" of relation \"p\" does not exist",
            ),
            ("alter table p drop column if exists nope", ""),
            ("alter table p drop column a cascade", ""),
            ("insert into k values (4,999,null)", ""),
            (
                "insert into k values (5,null,999)",
                "!23503: insert or update on table \"k\" violates foreign key constraint \"k_pu_fkey\"",
            ),
            ("select * from p order by u", "x|100\nz|400\nz|401"),
            (
                "insert into p values (null, 100)",
                "!23505: duplicate key value violates unique constraint \"p_u_key\"",
            ),
            ("alter table k drop column pu, drop column pa", ""),
            ("select * from k order by id", "1\n4"),
            ("alter table p drop column u", ""),
            ("select count(*) from p", "3"),
            (
                "create table self (id int primary key, up int references self, x int)",
                "",
            ),
            ("insert into self values (1,null,5),(2,1,6)", ""),
            ("alter table self drop column x", ""),
            (
                "insert into self values (3,9)",
                "!23503: insert or update on table \"self\" violates foreign key constraint \"self_up_fkey\"",
            ),
            (
                "alter table self drop column id",
                "!2BP01: cannot drop column id of table self because other objects depend on it",
            ),
            ("alter table self drop column id cascade", ""),
            ("select * from self order by up nulls first", "NULL\n1"),
            (
                "create table two (a int, b int, c int, primary key (a, b), unique (b, c))",
                "",
            ),
            ("insert into two values (1,2,3)", ""),
            ("begin", ""),
            ("alter table two drop column a", ""),
            (
                "insert into two values (null, 3)",
                "!23502: null value in column \"b\" of relation \"two\" violates not-null constraint",
            ),
            ("rollback", ""),
            ("select * from two", "1|2|3"),
            (
                "insert into two values (1,2,4)",
                "!23505: duplicate key value violates unique constraint \"two_pkey\"",
            ),
            ("alter table two drop column a", ""),
            (
                "insert into two values (2,3)",
                "!23505: duplicate key value violates unique constraint \"two_b_c_key\"",
            ),
            (
                "insert into two values (null,3)",
                "!23502: null value in column \"b\" of relation \"two\" violates not-null constraint",
            ),
        ],
    );
}

#[test]
fn added_and_dropped_constraints_answer_as_postgres() {
    check(
        "create table p (a int, b int, c text); insert into p values (1,10,'x'),(2,20,null),(3,20,'z'); create table k (id int, pa int, v int); insert into k values (1,1,5),(2,2,6),(3,null,7);",
        &[
            (
                "alter table p add constraint pos check (a > 1)",
                "!23514: check constraint \"pos\" of relation \"p\" is violated by some row",
            ),
            ("alter table p add constraint pos check (a > 0)", ""),
            ("alter table p add check (b > 0), add check (c <> 'q')", ""),
            (
                "insert into p values (4,-1,'x')",
                "!23514: new row for relation \"p\" violates check constraint \"p_b_check\"",
            ),
            (
                "insert into p values (4,1,'q')",
                "!23514: new row for relation \"p\" violates check constraint \"p_c_check\"",
            ),
            (
                "alter table p add constraint pos check (b > 0)",
                "!42710: constraint \"pos\" for relation \"p\" already exists",
            ),
            (
                "alter table p add unique (b)",
                "!23505: could not create unique index \"p_b_key\"",
            ),
            (
                "alter table p add primary key (c)",
                "!23502: column \"c\" of relation \"p\" contains null values",
            ),
            (
                "alter table p add primary key (nope)",
                "!42703: column \"nope\" of relation \"p\" does not exist",
            ),
            ("alter table p add primary key (a)", ""),
            (
                "alter table p add primary key (b)",
                "!42P16: multiple primary keys for table \"p\" are not allowed",
            ),
            (
                "insert into p values (1,1,'d')",
                "!23505: duplicate key value violates unique constraint \"p_pkey\"",
            ),
            (
                "insert into p values (null,1,'d')",
                "!23502: null value in column \"a\" of relation \"p\" violates not-null constraint",
            ),
            (
                "alter table k add constraint fk foreign key (pa) references p on delete set null",
                "",
            ),
            (
                "alter table k add constraint fk foreign key (v) references p",
                "!42710: constraint \"fk\" for relation \"k\" already exists",
            ),
            (
                "alter table k add foreign key (v) references p (a)",
                "!23503: insert or update on table \"k\" violates foreign key constraint \"k_v_fkey\"",
            ),
            (
                "alter table k add foreign key (v) references p (b)",
                "!42830: there is no unique constraint matching given keys for referenced table \"p\"",
            ),
            (
                "insert into k values (4, 77, 1)",
                "!23503: insert or update on table \"k\" violates foreign key constraint \"fk\"",
            ),
            ("delete from p where a = 2", ""),
            ("select * from k order by id", "1|1|5\n2|NULL|6\n3|NULL|7"),
            (
                "alter table p drop constraint p_pkey",
                "!2BP01: cannot drop constraint p_pkey on table p because other objects depend on it",
            ),
            ("alter table p drop constraint p_pkey cascade", ""),
            ("insert into k values (4, 77, 1)", ""),
            ("insert into p values (1,1,'dup')", ""),
            (
                "insert into p values (null,1,'d')",
                "!23502: null value in column \"a\" of relation \"p\" violates not-null constraint",
            ),
            (
                "alter table p drop constraint nope",
                "!42704: constraint \"nope\" of relation \"p\" does not exist",
            ),
            ("alter table p drop constraint if exists nope", ""),
            ("alter table p drop constraint pos", ""),
            ("insert into p values (-1,1,'neg')", ""),
            ("delete from p where a = 1 and b = 1", ""),
            (
                "alter table p add column u int unique, add column ck int default 3 check (ck > 2)",
                "",
            ),
            ("insert into p (a, b, u) values (50, 50, 7)", ""),
            (
                "insert into p (a, b, u) values (51, 50, 7)",
                "!23505: duplicate key value violates unique constraint \"p_u_key\"",
            ),
            (
                "insert into p (a, b, ck) values (51, 50, 1)",
                "!23514: new row for relation \"p\" violates check constraint \"p_ck_check\"",
            ),
            (
                "alter table p add column bad int default 1 unique",
                "!23505: could not create unique index \"p_bad_key\"",
            ),
            (
                "alter table p add column bad int default 1 check (bad > 1)",
                "!23514: check constraint \"p_bad_check\" of relation \"p\" is violated by some row",
            ),
            (
                "alter table p add column ref int default 9 references p (u)",
                "!23503: insert or update on table \"p\" violates foreign key constraint \"p_ref_fkey\"",
            ),
            (
                "alter table p add column ref int default 7 references p (u)",
                "",
            ),
            (
                "alter table p add column id int primary key",
                "!23502: column \"id\" of relation \"p\" contains null values",
            ),
            (
                "select a, u, ck, ref from p order by a, b",
                "-1|NULL|3|7\n1|NULL|3|7\n3|NULL|3|7\n50|7|3|7",
            ),
            (
                "alter table p drop constraint p_u_key",
                "!2BP01: cannot drop constraint p_u_key on table p because other objects depend on it",
            ),
            ("alter table p drop constraint p_u_key cascade", ""),
            ("begin", ""),
            ("alter table p add constraint uab unique (a, b)", ""),
            (
                "insert into p (a, b) values (50, 50)",
                "!23505: duplicate key value violates unique constraint \"uab\"",
            ),
            ("rollback", ""),
            ("insert into p (a, b) values (50, 50)", ""),
            ("select count(*) from p", "5"),
            ("create table m (x int, y int)", ""),
            ("insert into m values (1,1),(2,1),(3,9)", ""),
            (
                "alter table m add primary key (x), add foreign key (y) references m",
                "!23503: insert or update on table \"m\" violates foreign key constraint \"m_y_fkey\"",
            ),
            ("alter table m add primary key (x)", ""),
            ("delete from m where x = 3", ""),
            ("alter table m add foreign key (y) references m", ""),
            (
                "delete from m where x = 1",
                "!23503: update or delete on table \"m\" violates foreign key constraint \"m_y_fkey\" on table \"m\"",
            ),
            (
                "insert into m values (5, 5), (6, 7)",
                "!23503: insert or update on table \"m\" violates foreign key constraint \"m_y_fkey\"",
            ),
        ],
    );
}

/// A foreign key added to many rows takes no lock per row.
#[test]
fn a_foreign_key_over_many_rows_needs_no_key_locks() {
    let db = db();
    let mut s = db.session();
    s.execute(
        "create table p (a int primary key); create table k (pa int); \
         create table ten (n int); insert into ten values (0),(1),(2),(3),(4),(5),(6),(7),(8),(9); \
         insert into p select a.n * 100 + b.n * 10 + c.n from ten a, ten b, ten c; \
         insert into k select a from p; begin; alter table k add foreign key (pa) references p",
    )
    .unwrap();
    assert_eq!(
        answer(
            &mut s,
            "select count(*) from pg_locks where locktype = 'key'"
        ),
        "0"
    );
    s.execute("commit").unwrap();
    assert!(answer(&mut s, "insert into k values (1000)").starts_with("!23503"));
}

/// An ALTER waits for a transaction using the table; one waiting for the
/// ALTER goes on with the new definition.
#[test]
fn altering_waits_and_is_waited_for() {
    let db = db();
    let mut a = db.session();
    a.execute("create table t (a int primary key, b int); insert into t values (1, 1)")
        .unwrap();
    a.execute("begin; alter table t drop column b, add column c int default 7")
        .unwrap();
    let other = db.clone();
    let waiting = std::thread::spawn(move || {
        let mut s = other.session();
        answer(&mut s, "insert into t values (2, 2) returning *")
            + ";"
            + &answer(&mut s, "select * from t order by a")
    });
    while answer(&mut a, "select count(*) from pg_locks where not granted") == "0" {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    a.execute("commit").unwrap();
    assert_eq!(waiting.join().unwrap(), "2|2;1|7\n2|2");
}

/// A Snapshot Isolation transaction cannot change a table that was altered
/// after its snapshot.
#[test]
fn altering_from_an_older_snapshot_fails() {
    let db = db();
    let (mut a, mut b) = (db.session(), db.session());
    a.execute("create table t (a int); create table o (x int)")
        .unwrap();
    a.execute("begin isolation level repeatable read; select * from o")
        .unwrap();
    b.execute("alter table t add column b int").unwrap();
    assert!(answer(&mut a, "alter table t add column c int").starts_with("!40001"));
    a.execute("rollback; alter table t add column c int")
        .unwrap();
    assert_eq!(
        answer(&mut a, "insert into t values (1, 2, 3) returning *"),
        "1|2|3"
    );
}
#[test]
fn alter_type_answers_as_postgres() {
    check(
        "create table t (id int primary key, a int, b varchar(5), c text default '5', d numeric(6,2), e timestamp, f serial, g int check (g > 0), h int not null default 7); create table p (k int primary key, u int unique); create table f (id int, k int references p, u bigint references p (u)); insert into t (id, a, b, c, d, e, g) values (1, 10, 'x', '1', 1.25, '2024-01-02 03:04:05', 1), (2, null, 'yy', '2', 2.5, null, 2), (3, 30, null, '3', null, null, null); insert into p values (1, 10), (2, 20); insert into f values (1, 1, 10), (2, null, 20); create index t_a on t (a); create index t_b on t (b); create table i (id int generated always as identity, v text); insert into i (v) values ('a'), ('b');",
        &[
            ("alter table t alter column a type bigint", ""),
            ("select a from t where a = 30", "30"),
            ("select a + 3000000000 from t where id = 1", "3000000010"),
            ("alter table t alter a type smallint", ""),
            ("alter table t alter a set data type text", ""),
            ("select id from t where a = '10'", "1"),
            (
                "alter table t alter a type int",
                "!42804: column \"a\" cannot be cast automatically to type integer",
            ),
            ("alter table t alter a type int using a::int + 1", ""),
            ("select id, a from t order by id", "1|11\n2|NULL\n3|31"),
            ("select id from t where a = 31", "3"),
            (
                "alter table t alter a type date",
                "!42804: column \"a\" cannot be cast automatically to type date",
            ),
            (
                "alter table t alter a type date using a",
                "!42804: result of USING clause for column \"a\" cannot be cast automatically to type date",
            ),
            (
                "alter table t alter b type varchar(1)",
                "!22001: value too long for type character varying(1)",
            ),
            (
                "alter table t alter b type varchar(1) using substr(b, 1, 1)",
                "",
            ),
            ("select id, b from t order by id", "1|x\n2|y\n3|NULL"),
            (
                "insert into t (id, b) values (9, 'xx')",
                "!22001: value too long for type character varying(1)",
            ),
            ("alter table t alter b type text", ""),
            ("select id from t where b = 'y'", "2"),
            (
                "alter table t alter c type int",
                "!42804: column \"c\" cannot be cast automatically to type integer",
            ),
            (
                "alter table t alter c drop default, alter c type int using c::int",
                "",
            ),
            ("select sum(c) from t", "6"),
            (
                "alter table t alter d type numeric(8,4), alter e type date",
                "",
            ),
            (
                "select d, e from t order by id",
                "1.2500|2024-01-02\n2.5000|NULL\nNULL|NULL",
            ),
            ("alter table t alter d type int", ""),
            ("select d from t order by id", "1\n3\nNULL"),
            ("alter table t alter f type bigint", ""),
            ("insert into t (id) values (4) returning f, h", "4|7"),
            (
                "alter table t alter g type text",
                "!42883: operator does not exist: text > integer",
            ),
            ("select g from t order by id", "1\n2\nNULL\nNULL"),
            ("alter table t alter g type bigint", ""),
            (
                "insert into t (id, g) values (5, -1)",
                "!23514: new row for relation \"t\" violates check constraint \"t_g_check\"",
            ),
            (
                "alter table t alter h type bigint using null",
                "!23502: column \"h\" of relation \"t\" contains null values",
            ),
            ("alter table t alter h type numeric(5,1)", ""),
            ("insert into t (id) values (6) returning h", "7.0"),
            (
                "alter table t alter id type bigint using 1",
                "!23505: could not create unique index \"t_pkey\"",
            ),
            ("alter table t alter id type text", ""),
            ("select id from t where id = '2'", "2"),
            (
                "alter table t alter nosuch type int",
                "!42703: column \"nosuch\" of relation \"t\" does not exist",
            ),
            (
                "alter table t alter a type int using nosuch",
                "!42703: column \"nosuch\" does not exist",
            ),
            (
                "alter table t alter a type int using count(a)",
                "!42803: aggregate functions are not allowed in transform expressions",
            ),
            (
                "alter table t alter a type int using (select 1)",
                "!0A000: cannot use subquery in transform expression",
            ),
            ("alter table p alter k type bigint", ""),
            (
                "insert into f values (3, 3, null)",
                "!23503: insert or update on table \"f\" violates foreign key constraint \"f_k_fkey\"",
            ),
            (
                "alter table p alter k type text",
                "!42804: foreign key constraint \"f_k_fkey\" cannot be implemented: key columns \"k\" and \"k\" are of incompatible types: integer and text",
            ),
            (
                "alter table f alter k type text",
                "!42804: foreign key constraint \"f_k_fkey\" cannot be implemented: key columns \"k\" and \"k\" are of incompatible types: text and bigint",
            ),
            ("alter table f alter u type int", ""),
            (
                "alter table p alter u type int using u + 1",
                "!23503: insert or update on table \"f\" violates foreign key constraint \"f_u_fkey\"",
            ),
            (
                "alter table f alter k type bigint using k + 5",
                "!23503: insert or update on table \"f\" violates foreign key constraint \"f_k_fkey\"",
            ),
            ("select * from f order by id", "1|1|10\n2|NULL|20"),
            ("alter table i alter id type smallint", ""),
            ("insert into i (v) values ('c') returning id", "3"),
            (
                "alter table i alter id type text",
                "!22023: identity column type must be smallint, integer, or bigint",
            ),
            ("alter table i alter id type bigint", ""),
            ("insert into i (v) values ('d') returning id", "4"),
            ("alter table t alter c type varchar(3) using c || 'z'", ""),
            (
                "select c from t where c is not null order by id",
                "1z\n2z\n3z",
            ),
            ("alter table t alter c type char(6)", ""),
            (
                "select c, octet_length(c) from t where c is not null order by id",
                "1z    |6\n2z    |6\n3z    |6",
            ),
        ],
    );
}
