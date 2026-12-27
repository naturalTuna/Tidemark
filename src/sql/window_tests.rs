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

#[test]
fn aggregates_over_windows_answer_as_postgres() {
    check(
        EMP,
        &[
            (
                "select id, sum(sal) over (order by id), count(*) over (), avg(bonus) over (partition by dept) from emp order by id",
                "1|100|8|1.8750000000000000\n2|300|8|1.8750000000000000\n3|500|8|1.8750000000000000\n4|550|8|1.5000000000000000\n5|625|8|1.5000000000000000\n6|700|8|1.00000000000000000000\n7|700|8|1.00000000000000000000\n8|710|8|5.0000000000000000",
            ),
            (
                "select id, sum(sal) over (order by sal), max(dept) over (order by sal) from emp order by id",
                "1|310|c\n2|710|c\n3|710|c\n4|60|c\n5|210|c\n6|210|c\n7|710|c\n8|10|c",
            ),
            (
                "select id, count(*) filter (where sal > 60) over (order by id), min(sal) over (partition by dept order by id desc) from emp order by id",
                "1|1|100\n2|2|200\n3|3|200\n4|3|50\n5|4|75\n6|5|75\n7|5|NULL\n8|5|10",
            ),
            (
                "select id, string_agg(dept, '-') over (order by id), bool_or(sal > 150) over (order by id) from emp order by id",
                "1|a|f\n2|a-a|t\n3|a-a-a|t\n4|a-a-a-b|t\n5|a-a-a-b-b|t\n6|a-a-a-b-b|t\n7|a-a-a-b-b|t\n8|a-a-a-b-b-c|t",
            ),
            (
                "select dept, sum(sal), sum(sum(sal)) over (order by dept), round(100.0 * sum(sal) / sum(sum(sal)) over (), 1) from emp group by dept order by dept",
                "a|500|500|70.4\nb|125|625|17.6\nc|10|635|1.4\nNULL|75|710|10.6",
            ),
            (
                "select id, sal - avg(sal) over (partition by dept) from emp order by id",
                "1|-66.6666666666666667\n2|33.3333333333333333\n3|33.3333333333333333\n4|-12.5000000000000000\n5|12.5000000000000000\n6|0.0000000000000000\n7|NULL\n8|0.0000000000000000",
            ),
            (
                "select sum(sal) over (order by id), sum(sal) from emp",
                "!42803: column \"emp.sal\" must appear in the GROUP BY clause or be used in an aggregate function",
            ),
            (
                "select sum(sum(sal)) from emp",
                "!42803: aggregate function calls cannot be nested",
            ),
            (
                "select sum(sum(sal) over ()) from emp",
                "!42803: aggregate function calls cannot contain window function calls",
            ),
            (
                "select sum(sal) filter (where count(*) > 1) over () from emp",
                "!42803: aggregate functions are not allowed in FILTER",
            ),
            (
                "select count(*) over (partition by sal > 60), id from emp order by id",
                "5|1\n5|2\n5|3\n2|4\n5|5\n5|6\n1|7\n2|8",
            ),
            (
                "select id, sum(id) over (partition by dept), sum(id) over (partition by dept order by id), sum(id) over (order by id) from emp order by id",
                "1|6|1|1\n2|6|3|3\n3|6|6|6\n4|9|4|10\n5|9|9|15\n6|13|6|21\n7|13|13|28\n8|8|8|36",
            ),
            (
                "select sum(2147483647) over (order by id) from emp order by id",
                "2147483647\n4294967294\n6442450941\n8589934588\n10737418235\n12884901882\n15032385529\n17179869176",
            ),
            ("select count(*) over () from emp where false", ""),
            (
                "select distinct dept, count(*) over (partition by dept) from emp order by 1",
                "a|3\nb|2\nc|1\nNULL|2",
            ),
            (
                "insert into emp select id + 100, dept, sum(sal) over (partition by dept), 0 from emp where id < 4 returning id, sal",
                "101|500\n102|500\n103|500",
            ),
            (
                "delete from emp where id in (select id from (select id, row_number() over (order by id desc) r from emp) x where r <= 3) returning id",
                "101\n102\n103",
            ),
        ],
    );
}

#[test]
fn what_windows_refuse() {
    check(
        EMP,
        &[
            (
                "select count(distinct sal) over () from emp",
                "!0A000: DISTINCT for window functions is not supported",
            ),
            (
                "select string_agg(dept, ',' order by id) over () from emp",
                "!0A000: aggregate ORDER BY for window functions is not supported",
            ),
            (
                "select rank() filter (where id > 1) over () from emp",
                "!0A000: FILTER for non-aggregate window functions is not supported",
            ),
        ],
    );
}

#[test]
fn value_functions_and_named_windows_answer_as_postgres() {
    check(
        EMP,
        &[
            (
                "select id, lag(sal) over (order by id), lead(sal) over (order by id), lag(id, 2, -1) over (order by id), lead(id, 0) over (order by id) from emp order by id",
                "1|NULL|200|-1|1\n2|100|200|-1|2\n3|200|50|1|3\n4|200|75|2|4\n5|50|75|3|5\n6|75|NULL|4|6\n7|75|10|5|7\n8|NULL|NULL|6|8",
            ),
            (
                "select id, lag(id, -2) over (order by id), lead(sal, null) over (order by id), lag(id, id - 3, id * 10) over (order by id) from emp order by id",
                "1|3|NULL|3\n2|4|NULL|3\n3|5|NULL|3\n4|6|NULL|3\n5|7|NULL|3\n6|8|NULL|3\n7|NULL|NULL|3\n8|NULL|NULL|3",
            ),
            (
                "select id, lag(bonus, 1, 0) over (order by id), lag(sal, 1, 0.5) over (order by id) from emp order by id",
                "1|0|0.5\n2|1.50|100\n3|NULL|200\n4|2.25|200\n5|0.00|50\n6|3.00|75\n7|1.00|75\n8|NULL|NULL",
            ),
            (
                "select id, ntile(3) over (order by id), ntile(20) over (order by id), ntile(1) over (order by id), ntile(null) over () from emp order by id",
                "1|1|1|1|NULL\n2|1|2|1|NULL\n3|1|3|1|NULL\n4|2|4|1|NULL\n5|2|5|1|NULL\n6|2|6|1|NULL\n7|3|7|1|NULL\n8|3|8|1|NULL",
            ),
            (
                "select ntile(0) over () from emp",
                "!22014: argument of ntile must be greater than zero",
            ),
            (
                "select ntile(id - 2) over (order by id) from emp",
                "!22014: argument of ntile must be greater than zero",
            ),
            (
                "select id, first_value(sal) over (partition by dept order by id), last_value(id) over (partition by dept order by sal), nth_value(id, 2) over (partition by dept order by id) from emp order by id",
                "1|100|1|NULL\n2|100|3|2\n3|100|3|2\n4|50|4|NULL\n5|50|5|5\n6|75|6|NULL\n7|75|7|7\n8|10|8|NULL",
            ),
            (
                "select nth_value(id, 0) over () from emp",
                "!22016: argument of nth_value must be greater than zero",
            ),
            (
                "select id, nth_value(id, null) over (), nth_value(id, 100) over (), nth_value(id, id) over (order by id desc) from emp order by id",
                "1|NULL|NULL|8\n2|NULL|NULL|7\n3|NULL|NULL|6\n4|NULL|NULL|5\n5|NULL|NULL|NULL\n6|NULL|NULL|NULL\n7|NULL|NULL|NULL\n8|NULL|NULL|NULL",
            ),
            (
                "select id, round(percent_rank() over (order by sal)::numeric, 4), round(cume_dist() over (order by sal)::numeric, 4), percent_rank() over (partition by id) from emp order by id",
                "1|0.5714|0.6250|0\n2|0.7143|0.8750|0\n3|0.7143|0.8750|0\n4|0.1429|0.2500|0\n5|0.2857|0.5000|0\n6|0.2857|0.5000|0\n7|1.0000|1.0000|0\n8|0.0000|0.1250|0",
            ),
            (
                "select id, sum(sal) over w, rank() over w, count(*) over (w order by id) from emp window w as (partition by dept) order by id",
                "1|500|1|1\n2|500|1|2\n3|500|1|3\n4|125|1|1\n5|125|1|2\n6|75|1|1\n7|75|1|2\n8|10|1|1",
            ),
            (
                "select id, rank() over (w2 order by sal) from emp window w as (), w2 as (w partition by dept) order by id",
                "!42P20: cannot override PARTITION BY clause of window \"w\"",
            ),
            (
                "select id, rank() over w2 from emp window w as (partition by dept), w2 as (w order by sal) order by id",
                "1|1\n2|2\n3|2\n4|1\n5|2\n6|1\n7|2\n8|1",
            ),
            (
                "select rank() over (w partition by id) from emp window w as (partition by dept)",
                "!42P20: cannot override PARTITION BY clause of window \"w\"",
            ),
            (
                "select rank() over (w order by id) from emp window w as (order by dept)",
                "!42P20: cannot override ORDER BY clause of window \"w\"",
            ),
            (
                "select rank() over w from emp",
                "!42704: window \"w\" does not exist",
            ),
            (
                "select rank() over (w) from emp",
                "!42704: window \"w\" does not exist",
            ),
            (
                "select rank() over w from emp window w as (), w as ()",
                "!42P20: window \"w\" is already defined",
            ),
            (
                "select id from emp window w as (order by rank() over ())",
                "!42P20: window functions are not allowed in window definitions",
            ),
            (
                "select lag() over () from emp",
                "!42883: function lag() does not exist",
            ),
            (
                "select lag(id, 1::bigint) over () from emp",
                "!42883: function lag(integer, bigint) does not exist",
            ),
            (
                "select lag(sal, 1, 'x') over () from emp",
                "!22P02: invalid input syntax for type integer: \"x\"",
            ),
            (
                "select lag(sal, 1, dept) over () from emp",
                "!42883: function lag(integer, integer, text) does not exist",
            ),
            (
                "select first_value('x') over () from emp limit 1",
                "!42804: could not determine polymorphic type because input has type unknown",
            ),
            (
                "select dept, lag(sum(sal)) over (order by dept) from emp group by dept order by dept",
                "a|NULL\nb|500\nc|125\nNULL|10",
            ),
        ],
    );
}
