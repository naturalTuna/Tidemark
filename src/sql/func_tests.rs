//! Built-in functions against PostgreSQL 18's answers: each expected value
//! was printed by `psql -At` for the same statement.

use super::error::SqlError;
use super::session::Session;
use super::tests::db;

/// The last statement's rows as psql -At prints them, or
/// `!SQLSTATE: message`.
pub(super) fn answer(s: &mut Session, sql: &str) -> String {
    let r: Result<_, SqlError> = s.execute(sql);
    let _zone = s.enter_zone();
    match r {
        Err(e) => format!("!{}: {}", e.code, e.message),
        Ok(r) => r
            .last()
            .unwrap()
            .rows
            .iter()
            .map(|row| {
                row.iter()
                    .map(|v| super::datum::format_value(v).unwrap_or_else(|| "NULL".to_owned()))
                    .collect::<Vec<_>>()
                    .join("|")
            })
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

/// Runs `setup`, then each statement, and compares the answers.
pub(super) fn check(setup: &str, cases: &[(&str, &str)]) {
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
fn functions_answer_as_postgres() {
    let db = db();
    let mut s = db.session();
    let cases: &[(&str, &str)] = &[
        (
            "select replace('abcabc','b','xx'), replace('abc','','z')",
            "axxcaxxc|abc",
        ),
        (
            "select left('héllo',2), left('hello',-2), right('hello',2), right('hello',-2), left('ab',-5)",
            "hé|hel|lo|llo|",
        ),
        (
            "select substring('hello',2,3), substring('hello' from 2), substring('hello' for 2), substring('hello',-1,4), substr('hello',3), substring('hello',10,2)",
            "ell|ello|he|he|llo|",
        ),
        (
            "select position('l' in 'hello'), position('' in 'x'), strpos('hello','z')",
            "3|1|0",
        ),
        (
            "select trim('  a b '), trim(both 'x' from 'xxaxx'), trim(leading 'x' from 'xxa'), trim(trailing from 'a  '), btrim('xyaxy','yx'), ltrim(' a'), rtrim('abb','b')",
            "a b|a|a|a|a|a|a",
        ),
        (
            "select lpad('5',3,'0'), lpad('hello',3), rpad('a',4,'xy'), lpad('a',3,''), rpad('a',-1)",
            "005|hel|axyx|a|",
        ),
        (
            "select repeat('ab',3), repeat('ab',-1), reverse('héy'), initcap('hello wORLD-foo 2x')",
            "ababab||yéh|Hello World-Foo 2x",
        ),
        (
            "select split_part('a,b,c',',',2), split_part('a,b,c',',',-1), split_part('a,b,c',',',9), split_part('abc','',1), split_part('abc','',2)",
            "b|c||abc|",
        ),
        (
            "select starts_with('abc','ab'), ascii('é'), ascii(''), chr(233), char_length('é'), octet_length('é')",
            "t|233|0|é|1|2",
        ),
        (
            "select floor(-1.5), ceil(-1.5), floor(1.5::float8), ceil(2), ceiling(-0.5::float8), floor(-3.000), sign(-2.5), sign(3), sign(0)",
            "-2|-1|1|2|-0|-3|-1|1|0",
        ),
        (
            "select mod(-7,3), mod(7.5,2), mod(9000000000,7), sqrt(16), power(2,10), exp(0), ln(1), log(1000)",
            "-1|1.5|5|4|1024|1|0|3",
        ),
        (
            "select greatest(1,2.5,null), least(3,2), greatest('a','b'), least(null,null), greatest(null,1)",
            "2.5|2|b|NULL|1",
        ),
        (
            "select concat('a',null,1,true), concat_ws(',','a',null,2), concat_ws(null,'a','b')",
            "a1t|a,2|NULL",
        ),
        (
            "select extract(year from timestamp '2024-02-29 13:45:06.789'), extract(second from timestamp '2024-02-29 13:45:06.789'), extract(milliseconds from timestamp '2024-02-29 13:45:06.789'), extract(microseconds from timestamp '2024-02-29 13:45:06.789'), extract(epoch from timestamp '2024-02-29 13:45:06.789')",
            "2024|6.789000|6789.000|6789000|1709214306.789000",
        ),
        (
            "select extract(epoch from timestamp '1969-12-31 23:59:59.5'), extract(dow from timestamp '2024-03-03'), extract(isodow from timestamp '2024-03-03'), extract(doy from timestamp '2024-12-31'), extract(week from timestamp '2021-01-03'), extract(isoyear from timestamp '2021-01-03')",
            "-0.500000|0|7|366|53|2020",
        ),
        (
            "select extract(week from timestamp '2020-12-31'), extract(week from timestamp '2024-12-30'), extract(isoyear from timestamp '2024-12-30'), extract(quarter from timestamp '2024-05-01'), extract(century from timestamp '2000-12-31'), extract(century from timestamp '2001-01-01'), extract(decade from timestamp '1999-01-01'), extract(millennium from timestamp '2001-01-01')",
            "53|1|2025|2|20|21|199|3",
        ),
        (
            "select date_part('second', timestamp '2024-02-29 13:45:06.789'), date_part('hour', timestamp '2024-02-29 13:45:06')",
            "6.789|13",
        ),
        (
            "select date_trunc('week', timestamp '2024-03-03 10:00'), date_trunc('month', timestamp '2024-02-29 13:45'), date_trunc('quarter', timestamp '2024-05-05'), date_trunc('decade', timestamp '1999-05-05'), date_trunc('century', timestamp '2000-05-05'), date_trunc('millennium', timestamp '2001-05-05'), date_trunc('milliseconds', timestamp '1990-01-01 00:00:00.123456')",
            "2024-02-26 00:00:00|2024-02-01 00:00:00|2024-04-01 00:00:00|1990-01-01 00:00:00|1901-01-01 00:00:00|2001-01-01 00:00:00|1990-01-01 00:00:00.123",
        ),
        (
            "select substring('a',1,-1)",
            "!22011: negative substring length not allowed",
        ),
        (
            "select split_part('a','b',0)",
            "!22023: field position must not be zero",
        ),
        (
            "select sqrt(-1)",
            "!2201F: cannot take square root of a negative number",
        ),
        (
            "select power(0,-1)",
            "!2201F: zero raised to a negative power is undefined",
        ),
        (
            "select power(-8,0.5::float8)",
            "!2201F: a negative number raised to a non-integer power yields a complex result",
        ),
        ("select ln(0)", "!2201E: cannot take logarithm of zero"),
        ("select chr(0)", "!54000: null character not permitted"),
        (
            "select date_trunc('foo', now()::timestamp)",
            r#"!22023: unit "foo" not recognized for type timestamp without time zone"#,
        ),
        (
            "select extract(foo from timestamp '2020-01-01')",
            r#"!22023: unit "foo" not recognized for type timestamp without time zone"#,
        ),
        (
            "select replace(1,2,3)",
            "!42883: function replace(integer, integer, integer) does not exist",
        ),
        ("select exp(1000)", "!22003: value out of range: overflow"),
        (
            "select greatest(1,'a')",
            r#"!22P02: invalid input syntax for type integer: "a""#,
        ),
    ];
    for (sql, expected) in cases {
        assert_eq!(answer(&mut s, sql), *expected, "{sql}");
    }
}

#[test]
fn functions_over_columns_parameters_and_names() {
    let db = db();
    let mut s = db.session();
    s.execute("CREATE TABLE f (id INT PRIMARY KEY, s VARCHAR(20), t TIMESTAMP, n NUMERIC(6,2))")
        .unwrap();
    s.execute(
        "INSERT INTO f VALUES (1, 'Kim Lee', '2024-05-06 07:08:09', -1.25), (2, NULL, NULL, NULL)",
    )
    .unwrap();
    assert_eq!(
        answer(
            &mut s,
            "SELECT split_part(s, ' ', 1), date_trunc('month', t), floor(n), concat(s, id) FROM f ORDER BY id"
        ),
        "Kim|2024-05-01 00:00:00|-2|Kim Lee1\nNULL|NULL|NULL|2"
    );
    assert_eq!(
        answer(
            &mut s,
            "SELECT extract(month FROM t), count(*) FROM f GROUP BY extract(month FROM t) ORDER BY 1"
        ),
        "5|1\nNULL|1"
    );
    // The names PostgreSQL gives the columns.
    let r = s
        .execute("SELECT trim(s), substring(s, 1, 2), extract(day FROM t), greatest(1, 2) FROM f")
        .unwrap();
    let names: Vec<&str> = r[0].columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["btrim", "substring", "extract", "greatest"]);
    // Exact numeric results do not exist yet: refused, not approximated.
    assert!(answer(&mut s, "SELECT sqrt(n) FROM f").starts_with("!0A000"));
}

#[test]
fn aggregates_filter_order_and_join_strings_as_postgres() {
    let db = db();
    let mut s = db.session();
    s.execute(
        "create table g (id int primary key, a int, b text, f boolean);
insert into g values (1,10,'x',true),(2,20,'yy',false),(3,20,null,null),(4,null,'x',true),(5,10,'ab',false);
create table h (id int primary key, v text);
insert into h values (1,'one'),(2,'two'),(9,'nine');",
    ).unwrap();
    let cases: &[(&str, &str)] = &[
        (
            "select string_agg(b, ',' order by id), string_agg(b, ',' order by b desc, id), string_agg(distinct b, ','), string_agg(distinct b, ',' order by b desc) from g",
            "x,yy,x,ab|yy,x,x,ab|ab,x,yy|yy,x,ab",
        ),
        (
            "select string_agg(b, null order by id), string_agg(b, a::text order by id), string_agg(b,',') filter (where false) from g",
            "xyyxab|x20yyx10ab|NULL",
        ),
        (
            "select a, count(*) filter (where f), sum(id) filter (where b is not null), max(b) filter (where id > 2) from g group by a order by a",
            "10|1|6|ab
20|0|2|NULL
NULL|1|4|x",
        ),
        (
            "select count(*) filter (where a > 10), count(distinct a) filter (where id < 3), bool_and(f), bool_or(f), every(id > 0), bool_and(null) from g",
            "2|2|f|t|t|NULL",
        ),
        (
            "select a, string_agg(b, '-' order by id desc) from g group by a having string_agg(b, '-') is not null order by a",
            "10|ab-x
20|yy
NULL|x",
        ),
        (
            "select string_agg(distinct b, ',' order by id) from g",
            "!42P10: in an aggregate with DISTINCT, ORDER BY expressions must appear in argument list",
        ),
        (
            "select lower(b) filter (where true) from g",
            "!42809: FILTER specified, but lower is not an aggregate function",
        ),
        (
            "select count(*) filter (where count(*) > 1) from g",
            "!42803: aggregate functions are not allowed in FILTER",
        ),
        (
            "select sum(a) filter (where a) from g",
            "!42804: argument of FILTER must be type boolean, not type integer",
        ),
        ("select sum(id order by b) from g", "15"),
        (
            "select a, count(*) filter (where id > (select min(id) from h)) from g group by a order by a",
            "10|1
20|2
NULL|1",
        ),
        (
            "select string_agg(b, ',' order by id nulls first, b) || '!' from g",
            "x,yy,x,ab!",
        ),
        (
            "select (select string_agg(h.v, ',' order by h.id) from h where h.id <= g.id) from g order by id",
            "one
one,two
one,two
one,two
one,two",
        ),
        (
            "select bool_and(a) from g",
            "!42883: function bool_and(integer) does not exist",
        ),
    ];
    for (sql, expected) in cases {
        assert_eq!(answer(&mut s, sql), *expected, "{sql}");
    }
}

#[test]
fn set_operations_answer_as_postgres() {
    let db = db();
    let mut s = db.session();
    s.execute(
        "create table g (id int primary key, a int, b text, f boolean);
insert into g values (1,10,'x',true),(2,20,'yy',false),(3,20,null,null),(4,null,'x',true),(5,10,'ab',false);
create table h (id int primary key, v text);
insert into h values (1,'one'),(2,'two'),(9,'nine');",
    ).unwrap();
    let cases: &[(&str, &str)] = &[
        (
            "select a from g intersect select a from g where id > 1 order by 1;",
            "10
20
NULL",
        ),
        (
            "select a from g intersect all select a from g where id > 1 order by 1;",
            "10
20
20
NULL",
        ),
        (
            "select a from g except select 20 order by 1;",
            "10
NULL",
        ),
        (
            "select a from g except all select 20 order by 1;",
            "10
10
20
NULL",
        ),
        (
            "select a, b from g except all select a, b from g where id = 1 order by 1, 2;",
            "10|ab
20|yy
20|NULL
NULL|x",
        ),
        ("select null intersect select null;", "NULL"),
        (
            "select 1 union select 2 intersect select 2 order by 1;",
            "1
2",
        ),
        ("(select 1 union select 2) intersect select 2;", "2"),
        ("select 1 except select 1 union all select 3;", "3"),
        (
            "select id from g except select id from h order by id desc limit 2;",
            "5
4",
        ),
        ("select 1 intersect select 1.0;", "1"),
        (
            "select 1, 2 intersect select 1;",
            "!42601: each INTERSECT query must have the same number of columns",
        ),
        (
            "select 1 except select 'a';",
            r#"!22P02: invalid input syntax for type integer: "a""#,
        ),
        (
            "select id from g except select b from g;",
            "!42804: EXCEPT types integer and text cannot be matched",
        ),
        ("select '2' intersect select 2;", "2"),
        (
            "select * from (select id, a from g except select 1, 10) x where id < 4 order by id;",
            "2|20
3|20",
        ),
        (
            "select id from g where id in (select id from g intersect select id from h) order by id;",
            "1
2",
        ),
        (
            "select count(*) from (select a from g intersect select a from g) x;",
            "3",
        ),
        (
            "with recursive r(n) as (select 1 union all (select n + 1 from r where n < 3 except select 3)) select n from r order by n;",
            "1
2",
        ),
        (
            "with recursive r(n) as (select 1 union all (select 5 except select n from r)) select n from r;",
            r#"!42P19: recursive reference to query "r" must not appear within EXCEPT"#,
        ),
        (
            "with recursive r(n) as (select 1 union all (select n + 1 from r where n < 3 intersect all select 2)) select n from r;",
            r#"!42P19: recursive reference to query "r" must not appear within INTERSECT"#,
        ),
        (
            "select g.id, (select count(*) from (select id from h intersect select g.id) q) from g order by 1;",
            "1|1
2|1
3|0
4|0
5|0",
        ),
        (
            "values (1),(2),(2) except all values (2);",
            "1
2",
        ),
    ];
    for (sql, expected) in cases {
        assert_eq!(answer(&mut s, sql), *expected, "{sql}");
    }
}

#[test]
fn returning_answers_as_postgres() {
    let db = db();
    let mut s = db.session();
    s.execute(
        "create table g (id int primary key, a int, b text);
insert into g values (1,10,'x'),(2,20,'yy'),(3,20,null),(4,null,'x');
create table h (id int primary key, v text default 'dv', n numeric(6,2));
create table c (id int primary key, h int references h on delete cascade);",
    )
    .unwrap();
    let cases: &[(&str, &str)] = &[
        (
            "insert into h values (1,'one',1.5),(2,default,2.456) returning *;",
            "1|one|1.50
2|dv|2.46",
        ),
        (
            "insert into h (id) values (3) returning id, v || '!' as w, n, 'lit';",
            "3|dv!|NULL|lit",
        ),
        (
            "insert into h as t (id) values (4) returning t.id, upper(t.v);",
            "4|DV",
        ),
        (
            "insert into h select id + 10, b, a from g where id < 3 returning id, n;",
            "11|10.00
12|20.00",
        ),
        (
            "update h set v = v || '+', n = id where id < 3 returning id, v, n, (select max(id) from g);",
            "1|one+|1.00|4
2|dv+|2.00|4",
        ),
        ("update h x set v = 'q' where id = 99 returning x.*;", ""),
        (
            "update g set a = coalesce(a, 0) + 1 returning g.a, (select count(*) from h where h.id <= g.id);",
            "11|1
21|2
21|3
1|4",
        ),
        (
            "delete from h where id > 10 returning id, v;",
            "11|x
12|yy",
        ),
        (
            "insert into c values (1, 1), (2, 2) returning id;",
            "1
2",
        ),
        ("delete from h where id = 1 returning *;", "1|one+|1.00"),
        ("select * from c;", "2|2"),
        (
            "insert into h values (20) returning count(*);",
            "!42803: aggregate functions are not allowed in RETURNING",
        ),
        (
            "insert into h values (20) returning nope;",
            r#"!42703: column "nope" does not exist"#,
        ),
        (
            "insert into h default values returning id;",
            r#"!23502: null value in column "id" of relation "h" violates not-null constraint"#,
        ),
        (
            "insert into h values (2) returning id;",
            r#"!23505: duplicate key value violates unique constraint "h_pkey""#,
        ),
        (
            "delete from g where a = 11 returning id in (select id from h), b;",
            "f|x",
        ),
        (
            "insert into g values (7, null, null) returning a is null, b;",
            "t|NULL",
        ),
        (
            "select id, a, b from g order by id;",
            "2|21|yy
3|21|NULL
4|1|x
7|NULL|NULL",
        ),
    ];
    for (sql, expected) in cases {
        assert_eq!(answer(&mut s, sql), *expected, "{sql}");
    }
}

/// Drivers ask for the columns before running the statement.
#[test]
fn returning_is_described_and_needs_select() {
    let db = db();
    let mut s = db.session();
    s.execute("CREATE TABLE r (id INT PRIMARY KEY, v TEXT)")
        .unwrap();
    let mut describe = |sql: &str| {
        let stmt = super::session::parse(sql).unwrap().remove(0);
        s.describe(&stmt)
            .unwrap()
            .map(|c| c.into_iter().map(|c| c.name).collect::<Vec<_>>())
    };
    assert_eq!(describe("INSERT INTO r VALUES (1, 'a')"), None);
    assert_eq!(
        describe("INSERT INTO r VALUES (1, 'a') RETURNING *").unwrap(),
        ["id", "v"]
    );
    assert_eq!(
        describe("DELETE FROM r RETURNING id + 1 AS n").unwrap(),
        ["n"]
    );
    // Describing ran nothing.
    assert_eq!(answer(&mut s, "SELECT count(*) FROM r"), "0");

    s.execute("CREATE ROLE w LOGIN; GRANT INSERT ON r TO w")
        .unwrap();
    let mut w = db.session();
    w.set_identity("w", "tidemark");
    assert_eq!(answer(&mut w, "INSERT INTO r VALUES (1, 'a')"), "");
    for sql in [
        "INSERT INTO r VALUES (2, 'a') RETURNING id",
        "INSERT INTO r VALUES (2, 'a') RETURNING *",
    ] {
        assert!(answer(&mut w, sql).starts_with("!42501"), "{sql}");
    }
}

#[test]
fn on_conflict_answers_as_postgres() {
    let db = db();
    let mut s = db.session();
    s.execute(
        "create table k (id int primary key, u text unique, n int default 0, check (n >= 0));
insert into k values (1,'a',1),(2,'b',2);
create table e (x int, y int);
create unique index e_xy on e (x, y);
create table kc (id int primary key, k int references k on update cascade);
insert into kc values (1, 1);",
    )
    .unwrap();
    let cases: &[(&str, &str)] = &[
        (
            "insert into k values (1,'z',5) on conflict do nothing returning *;",
            "",
        ),
        (
            "insert into k values (3,'a',5),(4,'d',5) on conflict do nothing returning *;",
            "4|d|5",
        ),
        (
            "insert into k values (5,'a',5) on conflict (id) do nothing;",
            r#"!23505: duplicate key value violates unique constraint "k_u_key""#,
        ),
        (
            "insert into k values (1,'q',5) on conflict (id) do update set n = k.n + excluded.n, u = excluded.u returning *;",
            "1|q|6",
        ),
        (
            "insert into k as t values (1,'q',5) on conflict (id) do update set n = t.n * 10 where t.n > 100 returning *;",
            "",
        ),
        (
            "insert into k values (9,'b') on conflict on constraint k_u_key do update set id = excluded.id, n = default returning *;",
            "9|b|0",
        ),
        (
            "insert into k values (6,'f',1),(6,'g',2) on conflict (id) do update set n = excluded.n;",
            "!21000: ON CONFLICT DO UPDATE command cannot affect row a second time",
        ),
        (
            "insert into k values (6,'f',1),(6,'g',2) on conflict (id) do nothing returning *;",
            "6|f|1",
        ),
        (
            "insert into k values (1,'q',-1) on conflict (id) do nothing;",
            r#"!23514: new row for relation "k" violates check constraint "k_n_check""#,
        ),
        (
            "insert into k values (1,'q',1) on conflict (id) do update set n = -1;",
            r#"!23514: new row for relation "k" violates check constraint "k_n_check""#,
        ),
        (
            "insert into k values (1,'q',1) on conflict (n) do nothing;",
            "!42P10: there is no unique or exclusion constraint matching the ON CONFLICT specification",
        ),
        (
            "insert into k values (1,'q',1) on conflict (nope) do nothing;",
            r#"!42703: column "nope" does not exist"#,
        ),
        (
            "insert into k values (1,'q',1) on conflict on constraint nope do nothing;",
            r#"!42704: constraint "nope" for table "k" does not exist"#,
        ),
        (
            "insert into k values (1,'q',1) on conflict on constraint k_n_check do nothing;",
            "!42809: constraint in ON CONFLICT clause has no associated index",
        ),
        (
            "insert into k values (1,'q',1) on conflict do update set n = 1;",
            "!42601: ON CONFLICT DO UPDATE requires inference specification or constraint name",
        ),
        (
            "insert into k values (1,'q',1) on conflict (id) do update set n = n + 1;",
            r#"!42702: column reference "n" is ambiguous"#,
        ),
        (
            "insert into k values (1,'q',1) on conflict (id) do update set n = count(*);",
            "!42803: aggregate functions are not allowed in UPDATE",
        ),
        (
            "insert into k values (1,null,1) on conflict (u) do nothing;",
            r#"!23505: duplicate key value violates unique constraint "k_pkey""#,
        ),
        (
            "insert into e values (1,2) on conflict (y,x) do nothing returning x;",
            "1",
        ),
        (
            "insert into e values (1,2) on conflict (y,x) do update set y = excluded.y + (select max(n) from k) returning *;",
            "1|8",
        ),
        (
            "insert into e values (1,null),(1,null) on conflict (x,y) do nothing returning *;",
            "1|NULL
1|NULL",
        ),
        (
            "insert into e select 1, n from k on conflict do nothing returning *;",
            "1|5
1|6
1|0
1|1",
        ),
        (
            "insert into k values (1,'q') on conflict (id) do update set id = 100;",
            "",
        ),
        ("select * from kc;", "1|100"),
        (
            "insert into k (id) values (100),(101) on conflict (id) do update set n = 77 returning id, n;",
            "100|77
101|0",
        ),
        (
            "select * from k order by id;",
            "4|d|5
6|f|1
9|b|0
100|q|77
101|NULL|0",
        ),
        (
            "select * from e order by x, y;",
            "1|0
1|1
1|5
1|6
1|8
1|NULL
1|NULL",
        ),
    ];
    for (sql, expected) in cases {
        assert_eq!(answer(&mut s, sql), *expected, "{sql}");
    }
}

/// Sessions upserting the same few keys: no increment is lost, no key is
/// inserted twice, and nobody sees a unique violation. Every other round
/// is rolled back to a savepoint, which must undo exactly its own rows.
#[test]
fn concurrent_upserts_lose_nothing() {
    let db = db();
    db.session()
        .execute("CREATE TABLE c (k INT PRIMARY KEY, n INT); CREATE TABLE once (k INT PRIMARY KEY)")
        .unwrap();
    const THREADS: i32 = 4;
    const ROUNDS: i32 = 60;
    let claimed: i32 = std::thread::scope(|s| {
        let hs: Vec<_> = (0..THREADS)
            .map(|t| {
                let db = &db;
                s.spawn(move || {
                    let mut s = db.session();
                    let mut claimed = 0;
                    for i in 0..ROUNDS {
                        let k = (i + t) % 3 + i / 20 * 10;
                        let up = format!(
                            "INSERT INTO c VALUES ({k}, 1) ON CONFLICT (k) DO UPDATE SET n = c.n + 1"
                        );
                        s.execute(&up).unwrap();
                        let undone = format!("BEGIN; SAVEPOINT a; {up}; ROLLBACK TO a; COMMIT");
                        s.execute(&undone).unwrap();
                        let sql = format!(
                            "INSERT INTO once VALUES ({i}) ON CONFLICT DO NOTHING RETURNING k"
                        );
                        claimed += i32::from(!answer(&mut s, &sql).is_empty());
                    }
                    claimed
                })
            })
            .collect();
        hs.into_iter().map(|h| h.join().unwrap()).sum()
    });
    let mut s = db.session();
    assert_eq!(
        answer(&mut s, "SELECT sum(n), count(*) FROM c"),
        format!("{}|9", THREADS * ROUNDS)
    );
    assert_eq!(claimed, ROUNDS);
    assert_eq!(
        answer(&mut s, "SELECT count(*) FROM once"),
        ROUNDS.to_string()
    );
}

/// A snapshot transaction must not act on a row it cannot see.
#[test]
fn on_conflict_under_snapshot_isolation() {
    let db = db();
    let (mut a, mut b) = (db.session(), db.session());
    a.execute("CREATE TABLE c (k INT PRIMARY KEY, n INT)")
        .unwrap();
    a.execute("BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT * FROM c")
        .unwrap();
    b.execute("INSERT INTO c VALUES (1, 1)").unwrap();
    assert!(
        answer(&mut a, "INSERT INTO c VALUES (1, 2) ON CONFLICT DO NOTHING").starts_with("!40001")
    );
    a.execute("ROLLBACK").unwrap();
    // Its own rows are fine.
    assert_eq!(
        answer(
            &mut a,
            "BEGIN ISOLATION LEVEL REPEATABLE READ; INSERT INTO c VALUES (2, 2); \
             INSERT INTO c VALUES (2, 5) ON CONFLICT (k) DO UPDATE SET n = c.n + excluded.n RETURNING n"
        ),
        "7"
    );
}

#[test]
fn for_update_answers_as_postgres() {
    let db = db();
    let mut s = db.session();
    s.execute(
        "create table k (id int primary key, u text unique, n int default 0);
insert into k values (1,'a',1),(2,'b',2),(3,null,3);
create table nk (x int);
create table e (id int);",
    )
    .unwrap();
    let cases: &[(&str, &str)] = &[
        ("select * from k where id = 2 for update;", "2|b|2"),
        (
            "select n * 2 from k order by u desc nulls last, id limit 2 for update;",
            "4
2",
        ),
        (
            "select t.id from k t where n > 1 order by t.id for update of t skip locked;",
            "2
3",
        ),
        (
            "select id from k for update nowait;",
            "1
2
3",
        ),
        (
            "select * from k for update of nope;",
            r#"!42P01: relation "nope" in FOR UPDATE clause not found in FROM clause"#,
        ),
        (
            "select count(*) from k for update;",
            "!0A000: FOR UPDATE is not allowed with aggregate functions",
        ),
        (
            "select n from k group by n for update;",
            "!0A000: FOR UPDATE is not allowed with GROUP BY clause",
        ),
        (
            "select distinct n from k for update;",
            "!0A000: FOR UPDATE is not allowed with DISTINCT clause",
        ),
        (
            "update k set n = n + 10 where id in (select id from k where n < 3 order by id limit 1 for update skip locked) returning id, n;",
            "1|11",
        ),
        (
            "select x from (select id as x, n from k order by id limit 2 for update) q where x = 2;",
            "2",
        ),
        (
            "select * from k where n > (select min(n) from k) order by id for update;",
            "1|a|11
3|NULL|3",
        ),
        (
            "select id from k order by id for update;",
            "1
2
3",
        ),
    ];
    for (sql, expected) in cases {
        assert_eq!(answer(&mut s, sql), *expected, "{sql}");
    }
}

#[test]
fn regular_expressions() {
    check(
        "CREATE TABLE r (t text, p text, c char(3)); INSERT INTO r VALUES ('plain', 'l.i', 'x'), ('path', '^x', 'y'), ('query', 'Y$', 'z'), ('other', 'the', NULL), (NULL, 'a', 'b');",
        &[
            (
                "SELECT 'abc' ~ 'b', 'abc' !~ 'b', 'ABC' ~ 'b', 'ABC' ~* 'b', 'ABC' !~* 'b'",
                "t|f|f|t|f",
            ),
            ("SELECT NULL ~ 'b', 'abc' ~ NULL", "NULL|NULL"),
            ("SELECT t FROM r WHERE t ~ '^p' ORDER BY t", "path\nplain"),
            ("SELECT t FROM r WHERE t !~ '^(p|q)' ORDER BY t", "other"),
            (
                "SELECT t FROM r WHERE t OPERATOR(pg_catalog.~) '^(plain)$' COLLATE pg_catalog.default",
                "plain",
            ),
            ("SELECT t FROM r WHERE t ~ p ORDER BY t", "other\nplain"),
            (
                "SELECT c ~ 'x $', c ~ 'x  $', c ~ '^x' FROM r WHERE t = 'plain'",
                "f|t|t",
            ),
            (
                "SELECT 1 OPERATOR(pg_catalog.+) 2, 'a' OPERATOR(pg_catalog.||) 'b'",
                "3|ab",
            ),
            (
                "SELECT 'a' ~ '('",
                "!2201B: invalid regular expression: parentheses () not balanced",
            ),
            (
                "SELECT 'a' ~ 'a{3,2}'",
                "!2201B: invalid regular expression: invalid repetition count(s)",
            ),
            (
                "SELECT 'a' ~ '[b-a]'",
                "!2201B: invalid regular expression: invalid character range",
            ),
            (
                "SELECT 'a' ~ '*'",
                "!2201B: invalid regular expression: quantifier operand invalid",
            ),
            (
                "SELECT 'b' COLLATE \"C\" < 'a', 'b' COLLATE \"POSIX\" > 'a'",
                "f|t",
            ),
            (
                "SELECT 'b' COLLATE nothing",
                "!42704: collation \"nothing\" for encoding \"UTF8\" does not exist",
            ),
            (
                "SELECT 1 COLLATE \"C\"",
                "!42804: collations are not supported by type integer",
            ),
            (
                "SELECT 'foo.bar' ~ 'foo\\.bar', E'a\\nb' ~ 'a.b', E'a\\nb' ~ '^b', '한글' ~ '^..$', 'a1' ~ '^[[:alpha:]]\\d$'",
                "t|t|f|t|t",
            ),
            (
                "SELECT 'x_y' ~ '\\mx', 'x y' ~ 'x\\M', 'aa' ~ '^a{2}$', 'aab' ~ '^(a|b){3}$', 'a{x' ~ 'a{x'",
                "t|t|t|t|t",
            ),
            (
                "SELECT 1 ~ 'a'",
                "!42883: operator does not exist: integer ~ unknown",
            ),
        ],
    );
}

#[test]
fn bitwise_operators() {
    let db = super::tests::db();
    let mut s = db.session();
    let mut one = |sql: &str| super::tests::q(&mut s, sql).remove(0);
    assert_eq!(
        one("SELECT 12 & 10, 12 | 10, 12 # 10, -1::bigint & 7::smallint, 1 | NULL"),
        ["8", "14", "6", "7", "NULL"]
    );
    assert_eq!(one("SELECT 5 & 4 = 4, 1 + 2 & 1"), ["t", "1"]);
    for wrong in [
        "SELECT 1.5 & 1",
        "SELECT 1::float8 | 1",
        "SELECT true & true",
    ] {
        let e = s.execute(wrong).unwrap_err();
        assert_eq!(e.code, super::error::code::UNDEFINED_FUNCTION, "{wrong}");
    }
}
