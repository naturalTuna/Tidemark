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
