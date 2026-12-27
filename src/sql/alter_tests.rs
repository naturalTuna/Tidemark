//! ALTER TABLE against PostgreSQL 18's answers (each expected value was
//! printed by `psql -At` for the same statement), and between sessions.

use super::func_tests::check;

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
