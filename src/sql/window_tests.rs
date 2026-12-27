//! Window functions against PostgreSQL 18's answers: each expected value
//! was printed by `psql -At` for the same statement.

use super::func_tests::answer;
use super::tests::db;

const EMP: &str = "create table emp (id int primary key, dept text, sal int, bonus numeric(8,2));
insert into emp values (1,'a',100,1.50),(2,'a',200,null),(3,'a',200,2.25),(4,'b',50,0),(5,'b',75,3),(6,null,75,1),(7,null,null,null),(8,'c',10,5)";

/// Runs `setup`, then each statement, and compares the answers.
fn check(setup: &str, cases: &[(&str, &str)]) {
    let db = db();
    let mut s = db.session();
    s.execute(setup).unwrap();
    let wrong: Vec<String> = cases
        .iter()
        .filter_map(|(sql, want)| {
            let got = answer(&mut s, sql);
            (got != *want).then(|| format!("{sql}\n  got:  {got:?}\n  want: {want:?}"))
        })
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn ranking_functions_answer_as_postgres() {
    check(
        EMP,
        &[
            (
                "select id, row_number() over (order by id desc) from emp order by id",
                "1|8\n2|7\n3|6\n4|5\n5|4\n6|3\n7|2\n8|1",
            ),
            (
                "select id, rank() over (partition by dept order by sal), dense_rank() over (partition by dept order by sal desc nulls last) from emp order by id",
                "1|1|2\n2|2|1\n3|2|1\n4|1|2\n5|2|1\n6|1|1\n7|2|2\n8|1|1",
            ),
            (
                "select id, row_number() over (partition by dept order by id), rank() over () from emp order by id",
                "1|1|1\n2|2|1\n3|3|1\n4|1|1\n5|2|1\n6|1|1\n7|2|1\n8|1|1",
            ),
            (
                "select dept, count(*), rank() over (order by count(*) desc) from emp group by dept order by 1",
                "a|3|1\nb|2|2\nc|1|4\nNULL|2|2",
            ),
            (
                "select * from (select id, dept, row_number() over (partition by dept order by sal desc, id) as n from emp) t where n = 1 and dept = 'a'",
                "2|a|1",
            ),
            (
                "select id from emp order by row_number() over (order by sal desc, id) limit 3",
                "7\n2\n3",
            ),
            (
                "select distinct dense_rank() over (order by sal) from emp order by 1",
                "1\n2\n3\n4\n5\n6",
            ),
            (
                "select id, 10 * rank() over (order by sal) + id from emp order by id",
                "1|51\n2|62\n3|63\n4|24\n5|35\n6|36\n7|87\n8|18",
            ),
            (
                "select row_number() over (order by id) from emp where id > 100",
                "",
            ),
            (
                "select id from emp where row_number() over () = 1",
                "!42P20: window functions are not allowed in WHERE",
            ),
            (
                "select dept from emp group by dept having rank() over () = 1",
                "!42P20: window functions are not allowed in HAVING",
            ),
            (
                "select id from emp group by rank() over ()",
                "!42P20: window functions are not allowed in GROUP BY",
            ),
            (
                "select rank() from emp",
                "!42809: window function rank requires an OVER clause",
            ),
            (
                "select rank() over (order by row_number() over ()) from emp",
                "!42P20: window functions are not allowed in window definitions",
            ),
            (
                "select sum(rank() over ()) from emp",
                "!42803: aggregate function calls cannot contain window function calls",
            ),
            (
                "select lower(dept) over () from emp",
                "!42809: OVER specified, but lower is not a window function nor an aggregate function",
            ),
            (
                "select id, dept, rank() over (order by dept) from emp group by id, dept order by id limit 2",
                "1|a|1\n2|a|1",
            ),
            (
                "update emp set sal = rank() over ()",
                "!42P20: window functions are not allowed in UPDATE",
            ),
            (
                "select id, rank() over () from emp for update",
                "!0A000: FOR UPDATE is not allowed with window functions",
            ),
            (
                "select row_number() over (order by (select 5 - e.id)) as r, id from emp e where id < 4 order by id",
                "3|1\n2|2\n1|3",
            ),
            (
                "select id, (select max(q.r) from (select rank() over (order by x.id) as r from emp x where x.id <= e.id) q) from emp e order by id",
                "1|1\n2|2\n3|3\n4|4\n5|5\n6|6\n7|7\n8|8",
            ),
            (
                "with t as (select id, row_number() over (order by id) n from emp) select a.id, b.id from t a join t b on b.n = a.n + 1 order by 1",
                "1|2\n2|3\n3|4\n4|5\n5|6\n6|7\n7|8",
            ),
        ],
    );
}
