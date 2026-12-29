//! RIGHT, FULL, USING and NATURAL joins.
//! Each expected value was printed by PostgreSQL 18's `psql -At` for the
//! same statement.

use super::func_tests::check;

#[test]
fn joins_answer_as_postgres() {
    check(
        "create table a (id int, x text); create table b (id int, y text); create table c (id int, z text, x text); create table d (q int); create table t (id text); create table big (id bigint); \
         insert into a values (1,'one'),(2,'two'),(2,'deux'),(null,'nil'),(3,'three'); \
         insert into b values (2,'p'),(3,'q'),(3,'r'),(4,'s'),(null,'n'); \
         insert into c values (3,'zz','three'),(4,'yy','four'),(5,'vv','five'); \
         insert into d values (7),(8); insert into big values (1),(9);",
        &[
            (
                "select * from a join b using (id) order by 1,2,3",
                "2|deux|p\n2|two|p\n3|three|q\n3|three|r",
            ),
            (
                "select * from a left join b using (id) order by 1,2,3",
                "1|one|NULL\n2|deux|p\n2|two|p\n3|three|q\n3|three|r\nNULL|nil|NULL",
            ),
            (
                "select * from a right join b using (id) order by 1,2,3",
                "2|deux|p\n2|two|p\n3|three|q\n3|three|r\n4|NULL|s\nNULL|NULL|n",
            ),
            (
                "select * from a full join b using (id) order by 1,2,3",
                "1|one|NULL\n2|deux|p\n2|two|p\n3|three|q\n3|three|r\n4|NULL|s\nNULL|nil|NULL\nNULL|NULL|n",
            ),
            (
                "select id, a.id, b.id from a full join b using (id) order by 1,2,3",
                "1|1|NULL\n2|2|2\n2|2|2\n3|3|3\n3|3|3\n4|NULL|4\nNULL|NULL|NULL\nNULL|NULL|NULL",
            ),
            (
                "select a.*, b.* from a full join b using (id) order by 1,2,3,4,5",
                "!42P10: ORDER BY position 5 is not in select list",
            ),
            (
                "select * from a natural join b order by 1,2,3",
                "2|deux|p\n2|two|p\n3|three|q\n3|three|r",
            ),
            (
                "select * from a natural full join c order by 1,2,3,4",
                "!42P10: ORDER BY position 4 is not in select list",
            ),
            (
                "select * from a natural join d order by 1,2,3,4",
                "!42P10: ORDER BY position 4 is not in select list",
            ),
            (
                "select * from a full join b on a.id = b.id order by 1,2,3,4",
                "1|one|NULL|NULL\n2|deux|2|p\n2|two|2|p\n3|three|3|q\n3|three|3|r\nNULL|nil|NULL|NULL\nNULL|NULL|4|s\nNULL|NULL|NULL|n",
            ),
            (
                "select * from a right join b on a.id = b.id and a.x <> 'two' order by 1,2,3,4",
                "2|deux|2|p\n3|three|3|q\n3|three|3|r\nNULL|NULL|4|s\nNULL|NULL|NULL|n",
            ),
            (
                "select * from a right join b on a.id < b.id order by 1,2,3,4",
                "1|one|2|p\n1|one|3|q\n1|one|3|r\n1|one|4|s\n2|deux|3|q\n2|deux|3|r\n2|deux|4|s\n2|two|3|q\n2|two|3|r\n2|two|4|s\n3|three|4|s\nNULL|NULL|NULL|n",
            ),
            (
                "select * from a right join b on a.id = b.id where a.id is null order by 3,4",
                "NULL|NULL|4|s\nNULL|NULL|NULL|n",
            ),
            (
                "select * from a right join b on a.id = b.id where b.id > 2 order by 3,4",
                "3|three|3|q\n3|three|3|r\nNULL|NULL|4|s",
            ),
            (
                "select * from a full join b on a.id = b.id where a.id > 1 order by 1,2,3,4",
                "2|deux|2|p\n2|two|2|p\n3|three|3|q\n3|three|3|r",
            ),
            (
                "select * from a full join b on a.id = b.id where a.id is null or b.id is null order by 1,2,3,4",
                "1|one|NULL|NULL\nNULL|nil|NULL|NULL\nNULL|NULL|4|s\nNULL|NULL|NULL|n",
            ),
            (
                "select * from a full join b on a.id = b.id and a.id > 1 order by 1,2,3,4",
                "1|one|NULL|NULL\n2|deux|2|p\n2|two|2|p\n3|three|3|q\n3|three|3|r\nNULL|nil|NULL|NULL\nNULL|NULL|4|s\nNULL|NULL|NULL|n",
            ),
            (
                "select * from a full join b on false order by 1,2,3,4",
                "1|one|NULL|NULL\n2|deux|NULL|NULL\n2|two|NULL|NULL\n3|three|NULL|NULL\nNULL|nil|NULL|NULL\nNULL|NULL|2|p\nNULL|NULL|3|q\nNULL|NULL|3|r\nNULL|NULL|4|s\nNULL|NULL|NULL|n",
            ),
            (
                "select id, count(*) from a full join b using (id) group by id order by id",
                "1|1\n2|2\n3|2\n4|1\nNULL|2",
            ),
            (
                "select a.id, count(*) from a join b using (id) group by id, a.id order by 1",
                "2|2\n3|2",
            ),
            (
                "select id, x, y, z from a join b using (id) left join c using (id) order by 1,2,3,4",
                "!42702: column reference \"x\" is ambiguous",
            ),
            (
                "select * from a full join b using (id) full join c using (id) order by 1,2,3,4,5",
                "1|one|NULL|NULL|NULL\n2|deux|p|NULL|NULL\n2|two|p|NULL|NULL\n3|three|q|zz|three\n3|three|r|zz|three\n4|NULL|s|yy|four\n5|NULL|NULL|vv|five\nNULL|nil|NULL|NULL|NULL\nNULL|NULL|n|NULL|NULL",
            ),
            (
                "select id from a full join b using (id) where id = 4 order by 1",
                "4",
            ),
            (
                "select * from a left join (b join c using (id)) using (id) order by 1,2,3,4",
                "1|one|NULL|NULL|NULL\n2|deux|NULL|NULL|NULL\n2|two|NULL|NULL|NULL\n3|three|q|zz|three\n3|three|r|zz|three\nNULL|nil|NULL|NULL|NULL",
            ),
            (
                "select count(*) from (a join b on a.id = b.id) cross join c",
                "12",
            ),
            (
                "select x from a where exists (select 1 from b full join c using (id) where id = a.id) order by 1",
                "deux\nthree\ntwo",
            ),
            (
                "select (select count(*) from c where c.id = id) from a full join b using (id) order by 1",
                "3\n3\n3\n3\n3\n3\n3\n3",
            ),
            (
                "select * from a join b using (nope)",
                "!42703: column \"nope\" specified in USING clause does not exist in left table",
            ),
            (
                "select * from a join b using (x)",
                "!42703: column \"x\" specified in USING clause does not exist in right table",
            ),
            (
                "select * from a join b using (y)",
                "!42703: column \"y\" specified in USING clause does not exist in left table",
            ),
            (
                "select * from a join b using (id, id)",
                "!42701: column name \"id\" appears more than once in USING clause",
            ),
            (
                "select * from (a cross join b) join c using (id)",
                "!42702: common column name \"id\" appears more than once in left table",
            ),
            (
                "select id from a join b on a.id = b.id",
                "!42702: column reference \"id\" is ambiguous",
            ),
            (
                "select * from a join t using (id)",
                "!42883: operator does not exist: integer = text",
            ),
            (
                "select x from a join b using (id) group by y",
                "!42803: column \"a.x\" must appear in the GROUP BY clause or be used in an aggregate function",
            ),
            (
                "select id from a natural join b natural join c order by 1",
                "3\n3",
            ),
            (
                "select * from a right join b on b.id = 3 order by 1,2,3,4",
                "1|one|3|q\n1|one|3|r\n2|deux|3|q\n2|deux|3|r\n2|two|3|q\n2|two|3|r\n3|three|3|q\n3|three|3|r\nNULL|nil|3|q\nNULL|nil|3|r\nNULL|NULL|2|p\nNULL|NULL|4|s\nNULL|NULL|NULL|n",
            ),
            (
                "select * from a left join b using (id) where id > 1 and y is null order by 1,2",
                "",
            ),
            ("select max(id) from a full join b using (id)", "4"),
            (
                "select l.id, r.id from big l join a r using (id) order by 1",
                "1|1",
            ),
            (
                "select id, x from big full join a using (id) order by 1, 2",
                "1|one\n2|deux\n2|two\n3|three\n9|NULL\nNULL|nil",
            ),
        ],
    );
}

/// PostgreSQL refuses a full join whose condition has no equality.
#[test]
fn full_join_on_any_condition() {
    check(
        "create table a (id int); create table b (id int); \
         insert into a values (1), (5); insert into b values (2), (0)",
        &[(
            "select * from a full join b on a.id < b.id order by 1, 2",
            "1|2\n5|NULL\nNULL|0",
        )],
    );
}
