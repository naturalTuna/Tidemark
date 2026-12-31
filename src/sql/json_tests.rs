//! JSON against PostgreSQL 18's answers: each expected value was printed by
//! `psql -At` for the same statement.

use super::error::{SqlError, code};
use super::func_tests::check;
use super::params::{ParamType, PlanCache};
use super::tests::{db, fails, ok, q};

#[test]
fn json_answers_as_postgres() {
    check(
        r#"create table j (id int primary key, a json, b jsonb);
insert into j values (1, '{"x": 1,  "y": [1, 2, {"z": null}], "s": "t\"\u00e9"}', '{"x": 1, "y": [1, 2, {"z": null}], "s": "t\"\u00e9"}'), (2, '[10, "a", null, true]', '[10, "a", null, true]'), (3, ' "str" ', '"str"'), (4, null, null), (5, '1.50', '1.50'), (6, '{"x": 2, "x": 3}', '{"x": 2, "x": 3}');
create table p (id int primary key, name text, born date, tags text[], doc jsonb);
insert into p values (1, 'ann', '2001-02-03', '{a,b}', '{"k": [1, 2]}'), (2, 'bob "b"', null, null, '{"k": []}'), (3, null, '1999-12-31', '{}', null);
"#,
        &[
            (
                "select a from j order by id",
                r#"{"x": 1,  "y": [1, 2, {"z": null}], "s": "t\"\u00e9"}
[10, "a", null, true]
 "str" 
NULL
1.50
{"x": 2, "x": 3}"#,
            ),
            (
                "select b from j order by id",
                r#"{"s": "t\"é", "x": 1, "y": [1, 2, {"z": null}]}
[10, "a", null, true]
"str"
NULL
1.50
{"x": 3}"#,
            ),
            (
                "select id, a -> 'x', b -> 'x', a ->> 's', b ->> 's' from j order by id",
                r#"1|1|1|t"é|t"é
2|NULL|NULL|NULL|NULL
3|NULL|NULL|NULL|NULL
4|NULL|NULL|NULL|NULL
5|NULL|NULL|NULL|NULL
6|3|3|NULL|NULL"#,
            ),
            (
                "select id, a -> 0, b -> 0, a ->> 1, b ->> -1, a -> 9 from j order by id",
                r#"1|NULL|NULL|NULL|NULL|NULL
2|10|10|a|true|NULL
3|NULL|"str"|NULL|str|NULL
4|NULL|NULL|NULL|NULL|NULL
5|NULL|1.50|NULL|1.50|NULL
6|NULL|NULL|NULL|NULL|NULL"#,
            ),
            (
                "select id, a #> '{y,2,z}', b #> '{y,2}', a #>> '{y,-1}', b #>> '{y,0}' from j order by id",
                r#"1|null|{"z": null}|{"z": null}|1
2|NULL|NULL|NULL|NULL
3|NULL|NULL|NULL|NULL
4|NULL|NULL|NULL|NULL
5|NULL|NULL|NULL|NULL
6|NULL|NULL|NULL|NULL"#,
            ),
            (
                "select a #> '{}', b #>> '{}' from j where id <> 3 order by id",
                r#"{"x": 1,  "y": [1, 2, {"z": null}], "s": "t\"\u00e9"}|{"s": "t\"é", "x": 1, "y": [1, 2, {"z": null}]}
[10, "a", null, true]|[10, "a", null, true]
NULL|NULL
1.50|1.50
{"x": 2, "x": 3}|{"x": 3}"#,
            ),
            (
                "select b #> '{y,a}', b #> '{y,null}' from j where id = 1",
                "NULL|NULL",
            ),
            (
                "select b -> 'y' -> 2 ->> 'z' is null from j where id = 1",
                "t",
            ),
            (
                "select b['x'], b['y'][1], b['nope']['x'] from j where id = 1",
                "1|2|NULL",
            ),
            (r#"select ('{"a":[1,2]}'::jsonb)['a'][-1]"#, "2"),
            (
                "select json_typeof(a), jsonb_typeof(b) from j order by id",
                "object|object
array|array
string|string
NULL|NULL
number|number
object|object",
            ),
            (
                r#"select '{"a":1}'::jsonb = '{"a":1.0}'::jsonb, '1'::jsonb < '"1"'::jsonb"#,
                "t|f",
            ),
            (
                r#"select v from (values ('[]'::jsonb), ('null'), ('"b"'), ('"a"'), ('2'), ('10'), ('true'), ('false'), ('[1]'), ('[2]'), ('[1, 1]'), ('{}'), ('{"b": 1}'), ('{"aa": 1}'), ('{"a": 1, "b": 2}'), (null)) t(v) order by v"#,
                r#"[]
null
"a"
"b"
2
10
false
true
[1]
[2]
[1, 1]
{}
{"aa": 1}
{"b": 1}
{"a": 1, "b": 2}
NULL"#,
            ),
            (
                "select v, count(*) from (values ('1'::jsonb), ('1.0'), ('[1]'), ('[1.00]'), (null)) t(v) group by v order by v",
                "1|2
[1]|2
NULL|1",
            ),
            (
                "select distinct b -> 'x' from j order by 1",
                "1
3
NULL",
            ),
            (
                r#"select '{"a": {"b": [1, {"c": 2}]}, "d": 1}'::jsonb @> '{"a": {"b": [{"c": 2}]}}'"#,
                "t",
            ),
            (
                "select '[1, 2, [3]]'::jsonb @> '[2, 1, 1]', '[1, 2]'::jsonb @> '1', '1'::jsonb @> '[1]', '[[1]]'::jsonb @> '[1]', '{}'::jsonb @> '[]'",
                "t|t|f|f|f",
            ),
            (
                r#"select '{"a": 1}' <@ '{"a": 1, "b": 2}'::jsonb, '{"a": 1}'::jsonb @> '{"a": 1.0}'"#,
                "t|t",
            ),
            (
                r#"select '{"a": 1}'::jsonb ? 'a', '["a"]'::jsonb ? 'a', '"a"'::jsonb ? 'a', '[1]'::jsonb ? '1'"#,
                "t|t|t|f",
            ),
            (
                r#"select '{"a": 1, "b": 2}'::jsonb ?| array['c', 'a'], '{"a": 1}'::jsonb ?& array['a', 'b'], '{"a": 1}'::jsonb ?& '{}'"#,
                "t|f|t",
            ),
            (
                r#"select '{"a": 1, "b": 2}'::jsonb || '{"b": 3, "c": 4}', '[1]'::jsonb || '[2]', '1'::jsonb || '2', '{"a": 1}'::jsonb || '[1]', '[1]'::jsonb || '{"a": 1}'"#,
                r#"{"a": 1, "b": 3, "c": 4}|[1, 2]|[1, 2]|[{"a": 1}, 1]|[1, {"a": 1}]"#,
            ),
            (
                r#"select '{"a": 1, "b": 2}'::jsonb - 'a', '["a", "b", "a", 1]'::jsonb - 'a', '[1, 2, 3]'::jsonb - 1, '[1, 2, 3]'::jsonb - -1, '[1]'::jsonb - 7"#,
                r#"{"b": 2}|["b", 1]|[1, 3]|[1, 2]|[1]"#,
            ),
            (
                r#"select '{"a": 1, "b": 2, "c": 3}'::jsonb - array['a', 'c'], '["a", "b"]'::jsonb - '{b}'::text[]"#,
                r#"{"b": 2}|["a"]"#,
            ),
            (
                r#"select '{"a": {"b": [1, 2, 3]}}'::jsonb #- '{a,b,1}', '{"a": 1}'::jsonb #- '{b}', '[1, [2, 3]]'::jsonb #- '{1,-1}'"#,
                r#"{"a": {"b": [1, 3]}}|{"a": 1}|[1, [2]]"#,
            ),
            (
                "select '1'::jsonb - 'a'",
                "!22023: cannot delete from scalar",
            ),
            (
                r#"select '{"a": 1}'::jsonb - 1"#,
                "!22023: cannot delete from object using integer index",
            ),
            (
                "select '1'::jsonb #- '{a}'",
                "!22023: cannot delete path in scalar",
            ),
            (
                r#"select to_json(1), to_json('a"b'::text), to_json(1.50), to_json(true), to_json(null::int), to_json(1.5::float8), to_json(array[1, null, 3]), to_json(array['a', 'b c'])"#,
                r#"1|"a\"b"|1.50|true|NULL|1.5|[1,null,3]|["a","b c"]"#,
            ),
            (
                "select to_json('2024-01-02'::date), to_json('2024-01-02 03:04:05.6'::timestamp), to_json('2024-01-02 03:04:05+00'::timestamptz), to_json('NaN'::numeric), to_json('Infinity'::float8)",
                r#""2024-01-02"|"2024-01-02T03:04:05.6"|"2024-01-02T03:04:05+00:00"|"NaN"|"Infinity""#,
            ),
            (
                r#"select to_jsonb(1.50), to_jsonb('x'::text), to_jsonb(array[1, 2]), to_jsonb('2024-01-02 03:04:05'::timestamp), to_jsonb('{"b":1, "a": 2}'::json)"#,
                r#"1.50|"x"|[1, 2]|"2024-01-02T03:04:05"|{"a": 2, "b": 1}"#,
            ),
            (
                r#"select to_json('a'::text), to_jsonb('{"a":1}'::jsonb), to_json('{ "a":1}'::json)"#,
                r#""a"|{"a": 1}|{ "a":1}"#,
            ),
            (
                r#"select json_build_object('a', 1, 'b', null, 'c', array[1, 2], 'd', '{"x": 1}'::jsonb, 5, true)"#,
                r#"{"a" : 1, "b" : null, "c" : [1,2], "d" : {"x": 1}, "5" : true}"#,
            ),
            (
                "select jsonb_build_object('b', 1, 'a', 'x', 'b', 2)",
                r#"{"a": "x", "b": 2}"#,
            ),
            (
                "select json_build_object(), jsonb_build_object(), json_build_array(), jsonb_build_array()",
                "{}|{}|[]|[]",
            ),
            (
                "select json_build_array(1, 'a', null, 2.50, '[1]'::json), jsonb_build_array(1, 'a', null, 2.50)",
                r#"[1, "a", null, 2.50, [1]]|[1, "a", null, 2.50]"#,
            ),
            (
                "select json_build_object('a')",
                "!22023: argument list must have even number of elements",
            ),
            (
                "select json_build_object(null, 1)",
                "!22004: null value not allowed for object key",
            ),
            (
                "select json_build_object(array[1], 1)",
                "!22023: key value must be scalar, not array, composite, or json",
            ),
            (
                "select json_build_object('{}'::json, 1)",
                "!22023: key value must be scalar, not array, composite, or json",
            ),
            (
                "select json_build_object('d', '2024-01-02'::date, '2024-01-02 03:04:05'::timestamp, 1)",
                r#"{"d" : "2024-01-02", "2024-01-02T03:04:05" : 1}"#,
            ),
            (
                "select array_to_json(array[1, 2, 3]), array_to_json(array['a', null])",
                r#"[1,2,3]|["a",null]"#,
            ),
            (
                r#"select json_object('{a,1,b,"def"}'), json_object('{a,b}', '{1,null}'), jsonb_object('{b,2,a,1}'), jsonb_object('{a,b}', '{1,2}')"#,
                r#"{"a" : "1", "b" : "def"}|{"a" : "1", "b" : null}|{"a": "1", "b": "2"}|{"a": "1", "b": "2"}"#,
            ),
            (
                "select json_object('{a}')",
                "!2202E: array must have even number of elements",
            ),
            (
                "select json_object('{a,b}', '{1}')",
                "!2202E: mismatched array dimensions",
            ),
            ("select json_agg(id) from p", "[1, 2, 3]"),
            (
                "select jsonb_agg(name order by id desc) from p",
                r#"[null, "bob \"b\"", "ann"]"#,
            ),
            (
                "select json_agg(tags order by id) from p",
                r#"[["a","b"], null, 
 []]"#,
            ),
            (
                "select json_agg(x) from (values (1.5), (null)) t(x)",
                "[1.5, null]",
            ),
            (
                "select json_agg(doc order by id), jsonb_agg(doc order by id) from p",
                r#"[{"k": [1, 2]}, {"k": []}, null]|[{"k": [1, 2]}, {"k": []}, null]"#,
            ),
            ("select json_agg(id) from p where id > 9", "NULL"),
            (
                "select json_agg(distinct x), jsonb_agg(distinct x) from (values (3), (1), (3), (null)) t(x)",
                "[1, 3, null]|[1, 3, null]",
            ),
            (
                "select json_agg(id order by id) filter (where id > 1) from p",
                "[2, 3]",
            ),
            (
                "select json_object_agg(id, name order by id), jsonb_object_agg(name, id) filter (where name is not null) from p",
                r#"{ "1" : "ann", "2" : "bob \"b\"", "3" : null }|{"ann": 1, "bob \"b\"": 2}"#,
            ),
            (
                "select json_object_agg(name, id) from p",
                "!22004: null value not allowed for object key",
            ),
            ("select json_object_agg(id, 1) from p where id > 9", "NULL"),
            (
                "select jsonb_object_agg(k, v) from (values ('a', 1), ('b', 2), ('a', 3)) t(k, v)",
                r#"{"a": 3, "b": 2}"#,
            ),
            (
                "select row_to_json(p) from p order by id",
                r#"{"id":1,"name":"ann","born":"2001-02-03","tags":["a","b"],"doc":{"k": [1, 2]}}
{"id":2,"name":"bob \"b\"","born":null,"tags":null,"doc":{"k": []}}
{"id":3,"name":null,"born":"1999-12-31","tags":[],"doc":null}"#,
            ),
            (
                "select to_jsonb(p) from p order by id",
                r#"{"id": 1, "doc": {"k": [1, 2]}, "born": "2001-02-03", "name": "ann", "tags": ["a", "b"]}
{"id": 2, "doc": {"k": []}, "born": null, "name": "bob \"b\"", "tags": null}
{"id": 3, "doc": null, "born": "1999-12-31", "name": null, "tags": []}"#,
            ),
            (
                "select json_agg(p order by id) from p",
                r#"[{"id":1,"name":"ann","born":"2001-02-03","tags":["a","b"],"doc":{"k": [1, 2]}}, 
 {"id":2,"name":"bob \"b\"","born":null,"tags":null,"doc":{"k": []}}, 
 {"id":3,"name":null,"born":"1999-12-31","tags":[],"doc":null}]"#,
            ),
            (
                "select json_agg(q) from (select id, name from p where id < 3 order by id) q",
                r#"[{"id":1,"name":"ann"}, 
 {"id":2,"name":"bob \"b\""}]"#,
            ),
            (
                "select jsonb_agg(q order by id) from (select id, tags from p) q",
                r#"[{"id": 1, "tags": ["a", "b"]}, {"id": 2, "tags": null}, {"id": 3, "tags": []}]"#,
            ),
            (
                "select json_build_object('n', count(*), 'rows', json_agg(q)) from (select id from p order by id) q",
                r#"{"n" : 3, "rows" : [{"id":1}, 
 {"id":2}, 
 {"id":3}]}"#,
            ),
            (
                "select coalesce(json_agg(q), '[]') from (select id from p where id > 9) q",
                "[]",
            ),
            (
                "select coalesce(json_agg(q), '[]'::json) from (select id from p where id = 1) q",
                r#"[{"id":1}]"#,
            ),
            (
                r#"select jsonb_set('{"a": 1, "b": [1, 2]}', '{b,0}', '"x"'), jsonb_set('{"a": 1}', '{c}', '2'), jsonb_set('{"a": 1}', '{c}', '2', false), jsonb_set('{"a": 1}', '{c,d}', '2')"#,
                r#"{"a": 1, "b": ["x", 2]}|{"a": 1, "c": 2}|{"a": 1}|{"a": 1}"#,
            ),
            (
                r#"select jsonb_set('[1, 2]', '{5}', '3'), jsonb_set('[1, 2]', '{-5}', '3'), jsonb_set('[1, 2]', '{-1}', '3'), jsonb_set('[1, 2]', '{5}', '3', false), jsonb_set('[]', '{0}', '1'), jsonb_set('{"a": 1}', '{}', '3')"#,
                r#"[1, 2, 3]|[3, 1, 2]|[1, 3]|[1, 2]|[1]|{"a": 1}"#,
            ),
            (
                r#"select jsonb_set('{"a": [1]}', '{a,x}', '1')"#,
                r#"!22P02: path element at position 2 is not an integer: "x""#,
            ),
            (
                r#"select jsonb_set('{"a": 1}', array[null::text], '1')"#,
                "!22004: path element at position 1 is null",
            ),
            (
                "select jsonb_set('1', '{a}', '1')",
                "!22023: cannot set path in scalar",
            ),
            (r#"select jsonb_set('{"a": 1}', '{a}', null)"#, "NULL"),
            (
                r#"select jsonb_insert('{"a": [0, 1, 2]}', '{a,1}', '"n"'), jsonb_insert('{"a": [0, 1, 2]}', '{a,1}', '"n"', true), jsonb_insert('{"a": 1}', '{b}', '2'), jsonb_insert('[1]', '{9}', '2'), jsonb_insert('[1]', '{-9}', '2')"#,
                r#"{"a": [0, "n", 1, 2]}|{"a": [0, 1, "n", 2]}|{"a": 1, "b": 2}|[1, 2]|[2, 1]"#,
            ),
            (
                r#"select jsonb_insert('{"a": 1}', '{a}', '2')"#,
                "!22023: cannot replace existing key",
            ),
            (
                r#"select jsonb_strip_nulls('{"a": null, "b": [1, null, {"c": null}], "d": {"e": null}}'), json_strip_nulls('{"b" : [1.0,  null, {"c": null}], "a": null, "d": "x y"}')"#,
                r#"{"b": [1, null, {}], "d": {}}|{"b":[1.0,null,{}],"d":"x y"}"#,
            ),
            (
                r#"select jsonb_pretty('{"a": [1, {"b": 2}, []], "c": {}, "d": "x"}')"#,
                r#"{
    "a": [
        1,
        {
            "b": 2
        },
        [
        ]
    ],
    "c": {
    },
    "d": "x"
}"#,
            ),
            (
                "select jsonb_array_length('[1, 2, 3]'), json_array_length('[]'), jsonb_array_length('[[1, 2]]')",
                "3|0|1",
            ),
            (
                "select jsonb_array_length('1')",
                "!22023: cannot get array length of a scalar",
            ),
            (
                "select json_array_length('{}')",
                "!22023: cannot get array length of a non-array",
            ),
            (
                r#"select json_extract_path('{"a": {"b": 1}}', 'a', 'b'), jsonb_extract_path_text('{"a": ["x"]}', 'a', '0'), json_extract_path_text('{"a": null}', 'a')"#,
                "1|x|NULL",
            ),
            (
                r#"select * from jsonb_array_elements('[1, "a", null, [2]]')"#,
                r#"1
"a"
null
[2]"#,
            ),
            (
                r#"select * from json_array_elements('[1,  "a", { "b" :1}]') as e"#,
                r#"1
"a"
{ "b" :1}"#,
            ),
            (
                r#"select e from jsonb_array_elements_text('["x", null, 3, {"a": 1}]') e"#,
                r#"x
NULL
3
{"a": 1}"#,
            ),
            (
                r#"select value from json_array_elements_text('["x", null]')"#,
                "x
NULL",
            ),
            ("select e.value from jsonb_array_elements('[1]') e", "1"),
            ("select x from jsonb_array_elements('[1]') as t(x)", "1"),
            (
                r#"select * from jsonb_each('{"b": 1, "a": [2]}')"#,
                "a|[2]
b|1",
            ),
            (
                r#"select * from json_each('{"b": 1, "a": [2], "b": null}')"#,
                "b|1
a|[2]
b|null",
            ),
            (
                r#"select k, v from jsonb_each_text('{"b": 1, "a": null, "c": "x"}') as t(k, v)"#,
                "a|NULL
b|1
c|x",
            ),
            (
                r#"select key, value from json_each_text('{"b": "\u00e9", "a": null}')"#,
                "b|é
a|NULL",
            ),
            (
                r#"select * from jsonb_object_keys('{"b": 1, "a": 2}')"#,
                "a
b",
            ),
            (
                r#"select json_object_keys('{"b": 1, "a": 2, "b": 3}')"#,
                "b
a
b",
            ),
            (
                "select jsonb_array_elements('[3, 4]'), generate_series(1, 3)",
                "3|1
4|2
NULL|3",
            ),
            (
                "select id, jsonb_array_elements(doc -> 'k') from p order by 1, 2",
                "1|1
1|2",
            ),
            (
                "select p.id, e from p, jsonb_array_elements(p.doc -> 'k') e order by 1, 2",
                "1|1
1|2",
            ),
            (
                "select p.id, e.value from p cross join lateral jsonb_array_elements(p.doc -> 'k') e order by 1, 2",
                "1|1
1|2",
            ),
            (
                "select p.id, e from p left join jsonb_array_elements(p.doc -> 'k') e on true order by 1, 2",
                "1|1
1|2
2|NULL
3|NULL",
            ),
            (
                "select p.id, e from p join lateral jsonb_array_elements(doc -> 'k') e on e = '2' order by 1, 2",
                "1|2",
            ),
            (
                "select p.id, k, v from p, jsonb_each(doc) as d(k, v) order by 1",
                "1|k|[1, 2]
2|k|[]",
            ),
            (
                "select p.id, e, q.id from p, jsonb_array_elements(doc -> 'k') e join p q on q.id = e::int order by 1, 2",
                "1|1|1
1|2|2",
            ),
            (
                "select p.id, t from p, unnest(tags) t order by 1, 2",
                "1|a
1|b",
            ),
            (
                "select p.id, n from p, generate_series(1, p.id) n where p.id < 3 order by 1, 2",
                "1|1
2|1
2|2",
            ),
            (
                "select p.id, e, f from p, jsonb_each(doc) e(k, v), jsonb_array_elements(v) f(e) order by 1, 2, 3",
                "1|1|1
1|2|2",
            ),
            (
                "select id from p where exists (select 1 from jsonb_array_elements(p.doc -> 'k') e where e = '2')",
                "1",
            ),
            (
                "select id, (select sum(e::int) from jsonb_array_elements(doc -> 'k') e) from p order by id",
                "1|3
2|NULL
3|NULL",
            ),
            (
                "select * from jsonb_array_elements('{}')",
                "!22023: cannot extract elements from an object",
            ),
            (
                "select * from jsonb_array_elements('1')",
                "!22023: cannot extract elements from a scalar",
            ),
            (
                "select * from json_array_elements('{}')",
                "!22023: cannot call json_array_elements on a non-array",
            ),
            (
                "select * from json_array_elements('1')",
                "!22023: cannot call json_array_elements on a scalar",
            ),
            (
                "select * from json_array_elements_text('1')",
                "!22023: cannot call json_array_elements_text on a scalar",
            ),
            (
                "select * from jsonb_each('[]')",
                "!22023: cannot call jsonb_each on a non-object",
            ),
            (
                "select * from jsonb_each_text('1')",
                "!22023: cannot call jsonb_each_text on a non-object",
            ),
            (
                "select * from json_each('[]')",
                "!22023: cannot deconstruct an array as an object",
            ),
            (
                "select * from json_each('1')",
                "!22023: cannot deconstruct a scalar",
            ),
            (
                "select jsonb_object_keys('[]')",
                "!22023: cannot call jsonb_object_keys on an array",
            ),
            (
                "select jsonb_object_keys('1')",
                "!22023: cannot call jsonb_object_keys on a scalar",
            ),
            (
                "select json_object_keys('[]')",
                "!22023: cannot call json_object_keys on an array",
            ),
            (
                "select '1.7'::jsonb::int, '1.5'::jsonb::numeric, '1.25'::jsonb::float8, 'true'::jsonb::bool, '7'::jsonb::bigint, '7'::jsonb::smallint, '1.257'::jsonb::numeric(4,2)",
                "2|1.5|1.25|t|7|7|1.26",
            ),
            (
                r#"select '"1"'::jsonb::int"#,
                "!22023: cannot cast jsonb string to type integer",
            ),
            (
                "select '[1]'::jsonb::bool",
                "!22023: cannot cast jsonb array to type boolean",
            ),
            (
                "select '1'::jsonb::bool",
                "!22023: cannot cast jsonb numeric to type boolean",
            ),
            ("select 'null'::jsonb::int is null", "t"),
            ("select '1e10'::jsonb::int", "!22003: integer out of range"),
            (
                r#"select '{"a":  1}'::json::text, '{"a":  1}'::jsonb::text, '{"b":1,"a":2}'::json::jsonb, '{"a":1}'::jsonb::json, '[1]'::text::jsonb"#,
                r#"{"a":  1}|{"a": 1}|{"a": 2, "b": 1}|{"a": 1}|[1]"#,
            ),
            (r#"select 'x' || '{"a": 1}'::jsonb::text"#, r#"x{"a": 1}"#),
            (r#"select '{"a": 1}'::jsonb::varchar(5)"#, r#"{"a":"#),
            (
                r#"select '{"a": 1'::json"#,
                "!22P02: invalid input syntax for type json",
            ),
            (
                r#"select '{"a": 1'::jsonb"#,
                "!22P02: invalid input syntax for type json",
            ),
            (
                "select 'tru'::json",
                "!22P02: invalid input syntax for type json",
            ),
            (
                "select ''::json",
                "!22P02: invalid input syntax for type json",
            ),
            (
                "select '[1,]'::json",
                "!22P02: invalid input syntax for type json",
            ),
            (
                r#"select '{"a":1,}'::json"#,
                "!22P02: invalid input syntax for type json",
            ),
            (
                r#"select '{"a" 1}'::json"#,
                "!22P02: invalid input syntax for type json",
            ),
            (
                r#"select '"\u0000"'::jsonb"#,
                "!22P05: unsupported Unicode escape sequence",
            ),
            (r#"select '"\u0000"'::json"#, r#""\u0000""#),
            (
                r#"select '"\ud83d"'::jsonb"#,
                "!22P02: invalid input syntax for type json",
            ),
            (r#"select '{"a": "\ud83d\ude00"}'::json ->> 'a'"#, "😀"),
            (
                "select '1'::json = '1'::json",
                "!42883: operator does not exist: json = json",
            ),
            (
                "select a from j order by a",
                "!42883: could not identify an ordering operator for type json",
            ),
            (
                "select distinct a from j",
                "!42883: could not identify an equality operator for type json",
            ),
            (
                "select a from j group by a",
                "!42883: could not identify an equality operator for type json",
            ),
            (
                "select a from j union select a from j",
                "!42883: could not identify an equality operator for type json",
            ),
            (
                "select count(distinct a) from j",
                "!42883: could not identify an equality operator for type json",
            ),
            (
                "select a from j union all select a from j where id = 5 order by 1",
                "!42883: could not identify an ordering operator for type json",
            ),
            (
                "select min(b) from j",
                "!42883: function min(jsonb) does not exist",
            ),
            (
                "select b from j where a = '1'",
                "!42883: operator does not exist: json = unknown",
            ),
            (
                "select b -> true from j",
                "!42883: operator does not exist: jsonb -> boolean",
            ),
            (
                "select a @> '{}' from j",
                "!42883: operator does not exist: json @> unknown",
            ),
            (
                "select a || '{}' from j",
                r#"{"x": 1,  "y": [1, 2, {"z": null}], "s": "t\"\u00e9"}{}
[10, "a", null, true]{}
 "str" {}
NULL
1.50{}
{"x": 2, "x": 3}{}"#,
            ),
            (r#"select '{"a": 1}'::jsonb - 'a'::varchar"#, "{}"),
            (
                r#"select '{"a": 1}'::json ? 'a'"#,
                "!42883: operator does not exist: json ? unknown",
            ),
            (
                "select a ? 'x' from j",
                "!42883: operator does not exist: json ? unknown",
            ),
            (
                "select b['x':'y'] from j",
                "!42804: jsonb subscript does not support slices",
            ),
            (
                "select a['x'] from j",
                "!42804: cannot subscript type json because it does not support subscripting",
            ),
            ("select b -> 'a' -> 'b' || '1' from j where id = 1", "NULL"),
            (
                "select b ->> 'x' = '1', b -> 'x' = '1', (b ->> 'x')::int + 1 from j where id = 1",
                "t|t|2",
            ),
            (r#"select id from j where b @> '{"x": 1}'"#, "1"),
            (r#"select id from j where b = '{"x": 3}'"#, "6"),
            (
                r#"select id from j where b in ('1.5', '"str"') order by id"#,
                "3
5",
            ),
            (r#"select greatest('1'::jsonb, '[1]', '"a"')"#, "[1]"),
            (
                r#"select case when true then '{"a": 1}'::jsonb else '1' end"#,
                r#"{"a": 1}"#,
            ),
            (
                r#"select array['1'::jsonb, '{"a": 1}'], array['1'::json]"#,
                r#"{1,"{\"a\": 1}"}|{1}"#,
            ),
            (
                r#"select '{"{\"a\": 1}",null}'::jsonb[], ('{1,2}'::jsonb[])[2]"#,
                r#"{"{\"a\": 1}",NULL}|2"#,
            ),
            (
                r#"select unnest(array['{"a": 1}'::jsonb, '2'])"#,
                r#"{"a": 1}
2"#,
            ),
            (
                "select pg_typeof(b -> 'x'), pg_typeof(a -> 'x'), pg_typeof(b ->> 'x'), pg_typeof(1), pg_typeof('a') from j where id = 1",
                "jsonb|json|text|integer|unknown",
            ),
            (
                r#"select '1'::jsonb -> 0, '1'::jsonb ->> -1, '1'::jsonb -> 1, '1'::jsonb #> '{0}', '"a"'::jsonb::bool"#,
                "!22023: cannot cast jsonb string to type boolean",
            ),
            (
                "select 'json'::regtype, 'jsonb'::regtype::oid, 'jsonb[]'::regtype",
                "json|3802|jsonb[]",
            ),
            (
                "select typname, typcategory, typstorage, typarray from pg_type where typname in ('json', 'jsonb', '_json', '_jsonb') order by oid",
                "json|U|x|199
_json|A|x|0
jsonb|U|x|3807
_jsonb|A|x|0",
            ),
            (
                "create index on j (a)",
                r#"!42704: data type json has no default operator class for access method "btree""#,
            ),
            (
                "create table bad (a json primary key)",
                r#"!42704: data type json has no default operator class for access method "btree""#,
            ),
            ("create unique index jb on j (b)", ""),
            (
                "insert into j values (7, '1', '1.5')",
                r#"!23505: duplicate key value violates unique constraint "jb""#,
            ),
            (
                "insert into j values (7, 'x', '1')",
                "!22P02: invalid input syntax for type json",
            ),
            (
                r#"insert into j values (8, '1', '{"a"}')"#,
                "!22P02: invalid input syntax for type json",
            ),
            ("select id from j where b = '1.5'", "5"),
            (
                "select id from j where b > '1' order by b",
                "5
2
6
1",
            ),
            (
                "insert into j (id, a, b) values (9, to_json(5), jsonb_build_object('k', 'v')) returning a, b",
                r#"5|{"k": "v"}"#,
            ),
            (
                r#"update j set b = jsonb_set(b, '{k}', '"w"'), a = b where id = 9 returning a, b"#,
                r#"{"k": "v"}|{"k": "w"}"#,
            ),
            (
                r#"update j set b = b || '{"n": 1}' - 'k' where id = 9 returning b"#,
                "!42725: operator is not unique: unknown - unknown",
            ),
            (
                "insert into j (id, b) select 10, jsonb_agg(id order by id) from p returning b",
                "[1, 2, 3]",
            ),
            (
                "insert into j (id, b) values (11, 5)",
                r#"!42804: column "b" is of type jsonb but expression is of type integer"#,
            ),
            (
                r#"select sum((e ->> 'n')::int) from jsonb_array_elements('[{"n": 1}, {"n": 2}]') e"#,
                "3",
            ),
            (
                r#"select e ->> 'n' as n, count(*) from jsonb_array_elements('[{"n": 1}, {"n": 2}, {"n": 1}]') e group by e ->> 'n' order by n"#,
                "1|2
2|1",
            ),
        ],
    );
}

#[test]
fn jsonb_columns_are_indexed_grouped_and_spilled() {
    let db = db();
    let mut s = db.session();
    ok(
        &mut s,
        "CREATE TABLE t (id int PRIMARY KEY, j jsonb);
         INSERT INTO t SELECT i, jsonb_build_object('n', i % 500, 'pad', repeat('x', 100))
             FROM generate_series(1, 3000) i;
         CREATE INDEX tj ON t (j)",
    );
    let one =
        "SELECT count(*) FROM t WHERE j = jsonb_build_object('pad', repeat('x', 100), 'n', 7.0)";
    assert_eq!(q(&mut s, one), [["6"]]);
    for sql in [
        "SELECT j, count(*) FROM t GROUP BY j ORDER BY j",
        "SELECT DISTINCT j FROM t ORDER BY j DESC",
        "SELECT a.id, b.j FROM t a JOIN t b ON a.j = b.j ORDER BY a.id, b.id",
        "SELECT id, j -> 'n' FROM t ORDER BY j -> 'n', id",
        "SELECT jsonb_agg(j ORDER BY id), json_agg(t ORDER BY id) FROM t",
    ] {
        ok(&mut s, "SET work_mem = '1GB'");
        let want = q(&mut s, sql);
        ok(&mut s, "SET work_mem = '64kB'");
        assert_eq!(q(&mut s, sql), want, "{sql}");
    }
}

#[test]
fn json_parameters() {
    let db = db();
    let mut s = db.session();
    ok(&mut s, "CREATE TABLE t (id int, a json, b jsonb)");
    let mut run = |sql: &str, types: &[u32], values: &[&str]| {
        let stmt = super::session::parse(sql).unwrap().remove(0);
        let types: Vec<_> = types.iter().map(|&o| ParamType::from_oid(o)).collect();
        let raw = values.iter().map(|v| Some((*v).to_owned())).collect();
        let r = s.run_prepared(&stmt, &types, raw, &mut PlanCache::default())?;
        let text = |v| super::datum::format_value(v).unwrap_or_default();
        Ok::<_, SqlError>(r.rows.first().map(|r| text(&r[0])).unwrap_or_default())
    };
    // As drivers send them: typed, or as text of no type.
    let insert = "INSERT INTO t VALUES ($1, $2, $3) RETURNING b";
    let doc = r#"{"b":1,"a":[ ]}"#;
    let kept = r#"{"a": [], "b": 1}"#;
    assert_eq!(
        run(insert, &[23, 114, 3802], &["1", doc, doc]).unwrap(),
        kept
    );
    assert_eq!(run(insert, &[0, 0, 0], &["2", doc, doc]).unwrap(), kept);
    let get = "SELECT b ->> $1 FROM t WHERE b @> $2 AND a ->> 'b' = $3";
    assert_eq!(
        run(get, &[0, 0, 0], &["b", r#"{"b":1}"#, "1"]).unwrap(),
        "1"
    );
    assert_eq!(run(get, &[25, 3802, 25], &["a", "{}", "1"]).unwrap(), "[]");
    assert_eq!(run("SELECT $1::jsonb -> 0", &[0], &["[7]"]).unwrap(), "7");
    let e = run(insert, &[0, 0, 0], &["3", "{", "1"]).unwrap_err();
    assert_eq!(e.code, code::INVALID_TEXT_REPRESENTATION);
    assert_eq!(
        e.detail.as_deref(),
        Some("The input string ended unexpectedly.")
    );
}

#[test]
fn what_json_does_not_have() {
    let db = db();
    let mut s = db.session();
    ok(&mut s, "CREATE TABLE t (id int, j jsonb)");
    for sql in [
        "SELECT jsonb_each(j) FROM t",
        "SELECT json_agg(id) OVER () FROM t",
        "SELECT * FROM t LEFT JOIN jsonb_array_elements(t.j) e ON e = '1'",
        "SELECT * FROM t a, jsonb_array_elements(a.j) e FULL JOIN t b ON true",
    ] {
        let e = fails(&mut s, sql);
        assert_eq!(e.code, code::FEATURE_NOT_SUPPORTED, "{sql}: {e}");
    }
    // A value may not get deeper than one that can be read.
    let deep = "[".repeat(250) + &"]".repeat(250);
    let grow = format!("SELECT jsonb_set('{deep}', array_fill('0'::text, array[249]), '{deep}')");
    let e = fails(&mut s, &grow);
    assert_eq!(e.code, code::STATEMENT_TOO_COMPLEX, "{e}");
}
