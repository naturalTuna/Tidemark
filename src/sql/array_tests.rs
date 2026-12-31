//! Arrays: the answers are PostgreSQL 18.3's.

use super::func_tests::{answer, check};
use super::tests::db;

#[test]
fn expressions() {
    check(
        "",
        &[
            (
                "select '{1,2,NULL}'::int[], '{}'::text[], '[0:1]={1,2}'::int[], '{\"a b\",c}'::varchar[]",
                "{1,2,NULL}|{}|[0:1]={1,2}|{\"a b\",c}",
            ),
            (
                "select '{1,a}'::int[]",
                "!22P02: invalid input syntax for type integer: \"a\"",
            ),
            (
                "select '{1,2'::int[]",
                "!22P02: malformed array literal: \"{1,2\"",
            ),
            (
                "select '{1,2}'::int[]::text, '{1,2}'::int[]::bigint[], '{1.5,2.4}'::numeric[]::int[], '{1,2}'::int[]::text[]",
                "{1,2}|{1,2}|{2,2}|{1,2}",
            ),
            (
                "select '{1,2}'::int[]::int",
                "!42846: cannot cast type integer[] to integer",
            ),
            (
                "select 5::int[]",
                "!42846: cannot cast type integer to integer[]",
            ),
            (
                "select '{abc}'::varchar(2)[], '{1.256}'::numeric(5,2)[], '{a}'::char(3)[]",
                "{ab}|{1.26}|{\"a  \"}",
            ),
            (
                "select array[1,2,null], array[1, 2.5], array['a','b'], array[]::int[], array['2020-01-01'::date], array[true,false]",
                "{1,2,NULL}|{1,2.5}|{a,b}|{}|{2020-01-01}|{t,f}",
            ),
            (
                "select array[]",
                "!42P18: cannot determine type of empty array",
            ),
            (
                "select array[1,'a']",
                "!22P02: invalid input syntax for type integer: \"a\"",
            ),
            (
                "select array[1, true]",
                "!42804: ARRAY types integer and boolean cannot be matched",
            ),
            (
                "select (array[1,2,3])[2], (array[1,2,3])[4], (array[1,2,3])[2:3], (array[1,2,3])[:2], (array[1,2,3])[2:], (array[1,2,3])[3:2], (array[1,2,3])[null::int]",
                "2|NULL|{2,3}|{1,2}|{2,3}|{}|NULL",
            ),
            (
                "select ('[5:7]={1,2,3}'::int[])[6], ('[5:7]={1,2,3}'::int[])[6:9], (5)[1]",
                "!42804: cannot subscript type integer because it does not support subscripting",
            ),
            (
                "select ('[5:7]={1,2,3}'::int[])[6], ('[5:7]={1,2,3}'::int[])[6:9]",
                "2|{2,3}",
            ),
            (
                "select array[1,2] || array[3], array[1,2] || 3, 0 || array[1,2], array[1] || null, null || array[1], array[1] || '{2}', '{a}'::text[] || 'b'::text, array[1] || 2::bigint",
                "{1,2,3}|{1,2,3}|{0,1,2}|{1}|{1}|{1,2}|{a,b}|{1,2}",
            ),
            (
                "select array[1] || 'x'::text",
                "!42883: operator does not exist: integer[] || text",
            ),
            (
                "select array[1,2] = array[1,2], array[1,2] < array[1,3], array[1,2] < array[1,2,0], array[1,null] = array[1,null], array[null::int] > array[5], '[0:1]={1,2}'::int[] = array[1,2], '{}'::int[] < array[null::int], array[1,2] <> '{1,2}'",
                "t|t|t|t|t|f|t|f",
            ),
            (
                "select array[1] = array[1::bigint]",
                "!42883: operator does not exist: integer[] = bigint[]",
            ),
            (
                "select array['a']::varchar[] = array['a']::text[]",
                "!42883: operator does not exist: character varying[] = text[]",
            ),
            (
                "select array[1,2,3] @> array[3,1], array[1,2] @> array[1,null], array[1] <@ array[1,2], array[1,2] && array[2,9], array[1] && '{}', '{}'::int[] <@ array[1]",
                "t|f|t|t|f|t",
            ),
            (
                "select array[1] @> array['a']",
                "!42883: operator does not exist: integer[] @> text[]",
            ),
            (
                "select array_length(array[1,2],1), array_length('{}'::int[],1), array_length(array[1],2), array_upper('[2:4]={1,2,3}'::int[],1), array_lower('[2:4]={1,2,3}'::int[],1), cardinality('{}'::int[]), cardinality(array[1,2]), array_ndims(array[1]), array_ndims('{}'::int[]), array_dims('[2:4]={1,2,3}'::int[])",
                "2|NULL|NULL|4|2|0|2|1|NULL|[2:4]",
            ),
            (
                "select array_append(array[1],2), array_append(null::int[],2), array_append(array[1],null), array_prepend(0,array[1]), array_prepend(0,'[3:4]={1,2}'::int[]), array_cat(array[1],array[2]), array_cat('[3:4]={1,2}'::int[], array[5]), array_append(array[1], 2::bigint)",
                "{1,2}|{2}|{1,NULL}|{0,1}|[3:5]={0,1,2}|{1,2}|[3:5]={1,2,5}|{1,2}",
            ),
            (
                "select array_remove(array[1,2,1,null],1), array_remove(array[1,null],null), array_remove(null::int[],1), array_replace(array[1,2,1],1,9), array_replace(array[1,null],null,0), array_remove(array[1],1)",
                "{2,NULL}|{1}|NULL|{9,2,9}|{1,0}|{}",
            ),
            (
                "select array_position(array['a','b','a'],'a'), array_position(array['a','b','a'],'a',2), array_position(array[1,null],null), array_position(array[1],5), array_positions(array[1,2,1],1), array_positions(array[1],5), array_position('[0:1]={7,8}'::int[],8)",
                "1|3|2|NULL|{1,3}|{}|1",
            ),
            (
                "select array_position(array[1,2],1,null)",
                "!22004: initial position must not be null",
            ),
            (
                "select array_to_string(array[1,null,3],','), array_to_string(array[1,null,3],',','*'), array_to_string(array['a','b'],null), array_to_string('{}'::int[],','), array_to_string(array[true,false],' ')",
                "1,3|1,*,3|NULL||t f",
            ),
            (
                "select string_to_array('a,b,,c',','), string_to_array('a,b,,c',',',''), string_to_array('abc',null), string_to_array('',','), string_to_array(null,','), string_to_array('abc','')",
                "{a,b,\"\",c}|{a,b,NULL,c}|{a,b,c}|{}|NULL|{abc}",
            ),
            (
                "select trim_array(array[1,2,3],2), trim_array(array[1,2,3],0), array_fill(7,array[3]), array_fill(7,array[2],array[0]), array_fill(null::int,array[2]), array_fill(1,array[0])",
                "{1}|{1,2,3}|{7,7,7}|[0:1]={7,7}|{NULL,NULL}|{}",
            ),
            (
                "select trim_array(array[1,2],3)",
                "!2202E: number of elements to trim must be between 0 and 2",
            ),
            (
                "select array_reverse(array[1,2,3]), array_sort(array[3,null,1]), array_sort(array[3,null,1],true), array_sort(array[3,null,1],false,true)",
                "{3,2,1}|{1,3,NULL}|{NULL,3,1}|{NULL,1,3}",
            ),
            (
                "select array_length('{1}',1)",
                "!42804: could not determine polymorphic type because input has type unknown",
            ),
            (
                "select 2 = any(array[1,2]), 3 > all(array[1,2]), 3 > all(array[1,null]), 1 < any('{0,2}'), null = any(array[1]), 1 = any(null::int[]), 1 = any('{}'::int[]), null = all('{}'::int[]), 1 <> any(array[1,1]), 1.5 = any(array[1,2]), 'a' = any(array['a ']::char(2)[])",
                "t|t|NULL|t|NULL|NULL|f|t|f|f|t",
            ),
            (
                "select 1 = any(array['a'])",
                "!42883: operator does not exist: integer = text",
            ),
            (
                "select 1 = any(5)",
                "!42809: op ANY/ALL (array) requires array on right side",
            ),
            (
                "select 3 > all(select generate_series(1,2)), 0 = any(select 1), 2 >= any(select generate_series(1,3))",
                "t|f|t",
            ),
            (
                "select min(a), max(a), count(distinct a) from (values (array[2,1]), (array[1,5]), (array[1]), (array[1,5])) t(a)",
                "{1}|{2,1}|3",
            ),
            (
                "select a, count(*) from (values (array[2,1]), (array[1,5]), (array[1]), (array[1,5]), (null)) t(a) group by a order by a desc",
                "NULL|1\n{2,1}|1\n{1,5}|2\n{1}|1",
            ),
            (
                "select array_agg(x order by x desc), array_agg(distinct x), array_agg(x) filter (where x > 5) from (values (2),(1),(null),(2)) t(x)",
                "{NULL,2,2,1}|{1,2,NULL}|NULL",
            ),
            (
                "select array_agg(x) from (values ('a b'),('c')) t(x)",
                "{\"a b\",c}",
            ),
            ("select unnest(array[1,null,2]) + 1", "2\nNULL\n3"),
            (
                "select x, y from unnest(array['b','a']) x, unnest(array[1.5]) y order by x",
                "a|1.5\nb|1.5",
            ),
            (
                "select generate_subscripts('[3:4]={a,b}'::text[],1)",
                "3\n4",
            ),
            (
                "select coalesce(null, array[1]), case when true then '{1}' else array[2] end, greatest(array[1],array[2]), nullif(array[1],array[1])",
                "{1}|{1}|{2}|NULL",
            ),
            (
                "select array[1] union select array[2::bigint] order by 1",
                "{1}\n{2}",
            ),
            (
                "select array[1] is null, array[1] is distinct from array[2], array[1] in (array[1], array[2])",
                "f|t|t",
            ),
            (
                "select 'int4[]'::regtype, format_type(1007,-1), format_type(1015,9), format_type(22,null)",
                "integer[]|integer[]|character varying(5)[]|int2vector",
            ),
            (
                "select typname, typlen, typcategory, typelem, typarray from pg_type where oid in (23,1007,1015,1016) order by oid",
                "int4|4|N|0|1007\n_int4|-1|A|23|0\n_varchar|-1|A|1043|0\n_int8|-1|A|20|0",
            ),
            (
                "select array['a']::bpchar[] || 'b'::bpchar, array['x'::name], '1 2'::int2vector, ('1 2'::int2vector)[0], '1 2'::int2vector::int2[]",
                "{a,b}|{x}|1 2|1|[0:1]={1,2}",
            ),
            (
                "select sum(array[1]) ",
                "!42883: function sum(integer[]) does not exist",
            ),
            (
                "select -array[1]",
                "!42883: operator does not exist: - integer[]",
            ),
            (
                "select array[1] + 1",
                "!42883: operator does not exist: integer[] + integer",
            ),
            (
                "select row_number() over (partition by a order by a) from (values (array[1]),(array[1])) t(a)",
                "1\n2",
            ),
            (
                "select '{1,2}'::int[] = '{1,2}', array[1.0] = array[1.00], '{NaN,1}'::float8[] < '{NaN,2}'",
                "t|t|t",
            ),
            (
                "select ('{\"(a)\",NULL,\"null\",\"\"}'::text[])[1], '{NULL}'::text[] = array['NULL'], '{NULL}'::text[] = array[null]",
                "(a)|f|t",
            ),
        ],
    );
}

#[test]
fn columns() {
    check(
        "create table a (id int primary key, n int[], t varchar(4)[] default '{x,\"y z\"}'); \
         insert into a values (1, '{1,2}', '{a,b}'), (2, '{}', '{}'), (3, null, null), (4, '{1,2}', '{NULL,\"q r\"}'), (5, '[0:1]={1,2}', '{a}'), (6, '{3,NULL}', '{b}'), (7, '{1,2,3}', '{c}'); \
         create index ai on a (n);",
        &[
            (
                "select * from a order by id",
                "1|{1,2}|{a,b}\n2|{}|{}\n3|NULL|NULL\n4|{1,2}|{NULL,\"q r\"}\n5|[0:1]={1,2}|{a}\n6|{3,NULL}|{b}\n7|{1,2,3}|{c}",
            ),
            ("select id from a where n = '{1,2}'", "1\n4"),
            (
                "select id from a where n > '{1}' order by n, id",
                "5\n1\n4\n7\n6",
            ),
            ("select id from a where 3 = any(n) order by id", "6\n7"),
            (
                "select id from a where n @> '{2}' order by id",
                "1\n4\n5\n7",
            ),
            (
                "select id, n[1], t[2] from a where n[2] is not null order by id",
                "1|1|b\n4|1|q r\n7|1|NULL",
            ),
            (
                "select n, count(*) from a group by n order by n",
                "{}|1\n[0:1]={1,2}|1\n{1,2}|2\n{1,2,3}|1\n{3,NULL}|1\nNULL|1",
            ),
            (
                "select distinct n from a order by n desc nulls last",
                "{3,NULL}\n{1,2,3}\n{1,2}\n[0:1]={1,2}\n{}\nNULL",
            ),
            (
                "select x.id, y.id from a x join a y on x.n = y.n and x.id < y.id",
                "1|4",
            ),
            (
                "select unnest(n) u, id from a order by u, id",
                "1|1\n1|4\n1|5\n1|7\n2|1\n2|4\n2|5\n2|7\n3|6\n3|7\nNULL|6",
            ),
            (
                "select id, cardinality(n), array_to_string(t, '/') from a order by id",
                "1|2|a/b\n2|0|\n3|NULL|NULL\n4|2|q r\n5|2|a\n6|2|b\n7|3|c",
            ),
            (
                "insert into a values (9, '{1,x}')",
                "!22P02: invalid input syntax for type integer: \"x\"",
            ),
            (
                "insert into a values (9, '{1,2}', '{toolong}')",
                "!22001: value too long for type character varying(4)",
            ),
            (
                "insert into a values (9, array[1.6, 2]::int[], array['ab']) returning n, t",
                "{2,2}|{ab}",
            ),
            (
                "insert into a values (10, array[1, 2]::bigint[]) returning n",
                "{1,2}",
            ),
            (
                "insert into a values (11, '5')",
                "!22P02: malformed array literal: \"5\"",
            ),
            (
                "insert into a values (11, 5)",
                "!42804: column \"n\" is of type integer[] but expression is of type integer",
            ),
            (
                "insert into a (id, n) values (12, null) returning *",
                "12|NULL|{x,\"y z\"}",
            ),
            (
                "update a set n = n || 7, t = array_append(t, null) where id = 1 returning n, t",
                "{1,2,7}|{a,b,NULL}",
            ),
            ("delete from a where n = array[]::int[] returning id", "2"),
            (
                "insert into a (id) values (20) returning *",
                "20|NULL|{x,\"y z\"}",
            ),
            (
                "select attname, atttypid, attlen, attndims, atttypmod, format_type(atttypid, atttypmod) from pg_attribute where attrelid = 'a'::regclass and attnum > 0 order by attnum",
                "id|23|4|0|-1|integer\nn|1007|-1|1|-1|integer[]\nt|1015|-1|1|8|character varying(4)[]",
            ),
            (
                "select column_name, data_type, udt_name, character_maximum_length from information_schema.columns where table_name = 'a' order by ordinal_position",
                "id|integer|int4|NULL\nn|ARRAY|_int4|NULL\nt|ARRAY|_varchar|NULL",
            ),
            (
                "select conkey, conkey[1], array_length(conkey, 1) from pg_constraint where conrelid = 'a'::regclass and contype = 'p'",
                "{1}|1|1",
            ),
            (
                "select indkey, indkey[0], indkey::int2[], indoption, array_length(indkey, 1), 1 = any(indkey) from pg_index where indrelid = 'a'::regclass order by indexrelid",
                "1|1|[0:0]={1}|0|1|t\n2|2|[0:0]={2}|0|1|f",
            ),
            (
                "select a.id, x from a, (select 1 as x) s where a.id = any(array(select id from a where id < 3)) order by 1",
                "1|1",
            ),
        ],
    );
}

#[test]
fn what_is_not_there() {
    check(
        "create table a (n int[])",
        &[
            (
                "select array[array[1]]",
                "!0A000: an array of more than one dimension is not supported",
            ),
            (
                "select '{{1}}'::int[]",
                "!0A000: an array of more than one dimension is not supported",
            ),
        ],
    );
}

/// An index on an array column finds what a scan finds, and an index serves
/// `= ANY` of an array known only when the statement runs.
#[test]
fn indexes() {
    let db = db();
    let mut s = db.session();
    s.execute(
        "CREATE TABLE a (id int PRIMARY KEY, n int[], t text[]); \
         CREATE TABLE b (id int PRIMARY KEY, n int[], t text[]); \
         INSERT INTO a SELECT g, \
             CASE WHEN g % 11 = 0 THEN NULL WHEN g % 7 = 0 THEN '{}' \
                  WHEN g % 5 = 0 THEN ARRAY[g % 3, NULL] ELSE ARRAY[g % 3, g % 4, g] END, \
             ARRAY[chr(97 + g % 3), repeat('b', g % 4)] \
         FROM generate_series(1, 300) g; \
         INSERT INTO b SELECT * FROM a; \
         CREATE INDEX bn ON b (n DESC, id); CREATE INDEX bt ON b (t)",
    )
    .unwrap();
    for cond in [
        "n = '{1,2}'",
        "n = '{}'",
        "n >= '{1,1}' AND n < '{1,3}'",
        "n > '{2}'",
        "n <= '{0,NULL}'",
        "t = '{a,b}'",
        "t > '{b}'",
        "n = ANY (ARRAY['{1,1,1}'::int[]])",
    ] {
        let sql = |t| format!("SELECT id FROM {t} WHERE {cond} ORDER BY id");
        if !cond.contains("ANY") {
            let plan = answer(&mut s, &format!("EXPLAIN {}", sql("b")));
            assert!(
                plan.contains(" on b") && plan.contains("Index"),
                "{cond}: {plan}"
            );
        }
        assert_eq!(
            answer(&mut s, &sql("a")),
            answer(&mut s, &sql("b")),
            "{cond}"
        );
    }
    assert_eq!(
        answer(&mut s, "SELECT id FROM b ORDER BY n DESC, id LIMIT 20"),
        answer(&mut s, "SELECT id FROM a ORDER BY n DESC, id LIMIT 20"),
    );
    // A unique index tells arrays apart.
    s.execute("CREATE TABLE u (n int[] UNIQUE); INSERT INTO u VALUES ('{1}'), ('{1,NULL}'), ('{}'), ('[0:0]={1}')")
        .unwrap();
    let e = s
        .execute("INSERT INTO u VALUES (ARRAY[1, NULL])")
        .unwrap_err();
    assert_eq!(e.code, "23505");
}

#[test]
fn a_parameter_array_uses_the_index() {
    use super::params::{ParamType, PlanCache};
    let db = db();
    let mut s = db.session();
    s.execute(
        "CREATE TABLE t (id int PRIMARY KEY, v text); \
         INSERT INTO t SELECT g, 'v' || g FROM generate_series(1, 500) g",
    )
    .unwrap();
    let mut run = |sql: &str, ty: ParamType, value: Option<&str>| {
        let stmt = super::session::parse(sql).unwrap().remove(0);
        let raw = vec![value.map(str::to_owned)];
        let mut r = s
            .run_prepared(&stmt, &[ty], raw, &mut PlanCache::default())
            .unwrap();
        r.load().unwrap();
        let rows = r.rows.iter();
        let text = |v| super::datum::format_value(v).unwrap_or_default();
        rows.map(|r| text(&r[0])).collect::<Vec<_>>().join("\n")
    };
    let sql = "SELECT v FROM t WHERE id = ANY ($1) ORDER BY id";
    for ty in [0, 1007, 1016, 1005] {
        let ty = ParamType::from_oid(ty);
        assert_eq!(run(sql, ty, Some("{7,3,NULL,3,900}")), "v3\nv7", "{ty:?}");
        assert_eq!(run(sql, ty, Some("{}")), "");
        assert_eq!(run(sql, ty, None), "");
    }
    let plan = run(
        &format!("EXPLAIN {sql}"),
        ParamType::from_oid(1007),
        Some("{7,3}"),
    );
    assert!(plan.contains("Index Scan using t_pkey"), "{plan}");
}

#[test]
fn arrays_survive_a_change_of_type_and_a_restart_of_the_plan() {
    let db = db();
    let mut s = db.session();
    s.execute(
        "CREATE TABLE t (n int[]); INSERT INTO t VALUES ('{1,2}'), (NULL); \
         ALTER TABLE t ALTER COLUMN n TYPE bigint[]; \
         ALTER TABLE t ADD COLUMN d text[] NOT NULL DEFAULT '{a}'; \
         CREATE VIEW v AS SELECT n[1] AS x, d || 'b'::text AS y FROM t",
    )
    .unwrap();
    assert_eq!(
        answer(&mut s, "SELECT n || 5000000000, d FROM t"),
        "{1,2,5000000000}|{a}\n{5000000000}|{a}"
    );
    assert_eq!(answer(&mut s, "SELECT * FROM v"), "1|{a,b}\nNULL|{a,b}");
}
