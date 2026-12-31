//! Inverted indexes through SQL: every answer is compared with that of the
//! same rows without an index.

use super::Session;
use super::error::code;
use super::func_tests::answer;
use super::prepared_tests::{prepare, run};
use super::tests::{
    db, fails, ok, plan_nodes, q, reader_attached, reader_caught_up, rows, writer_and_reader,
};

/// Whether the plan of `sql` scans the index `index`.
fn uses(s: &mut Session, sql: &str, index: &str) -> bool {
    plan_nodes(s, sql).contains(&format!("GinScan {index}"))
}

const DOCS: &str = r#"
    ('{}'), (NULL), ('null'), ('[]'), ('1'), ('"a"'), ('"tag"'), ('true'),
    ('["a", "b", 1]'), ('[["a"], {"b": 1}]'), ('{"a": 1}'), ('{"a": 1.0, "b": 2}'),
    ('{"a": {"b": 1}}'), ('{"a": [{"b": 1}, {"b": 2}]}'), ('{"a": [1, 2, 3]}'),
    ('{"tags": ["x", "y"], "n": null}'), ('{"tags": ["y"], "n": 5}'), ('{"a": "b"}'),
    ('{"b": "a"}'), ('{"a": {}}'), ('{"a": []}'), ('{"b": 1, "c": {"a": 1}}')"#;

#[test]
fn jsonb_conditions_find_what_a_table_scan_finds() {
    let db = db();
    let mut s = db.session();
    let long = "k".repeat(400);
    for t in ["plain", "ops", "path"] {
        ok(
            &mut s,
            &format!(
                "CREATE TABLE {t} (id serial PRIMARY KEY, d jsonb); \
                 INSERT INTO {t} (d) VALUES {DOCS}; \
                 INSERT INTO {t} (d) VALUES ('{{\"{long}\": \"{long}\"}}'); \
                 INSERT INTO {t} (d) SELECT jsonb_build_object('n', n, 'm', n % 7, 'a', \
                 jsonb_build_array(n % 5, 'v' || n % 11)) FROM generate_series(1, 3000) n"
            ),
        );
    }
    ok(&mut s, "CREATE INDEX i_ops ON ops USING gin (d)");
    ok(
        &mut s,
        "CREATE INDEX i_path ON path USING GIN (d jsonb_path_ops)",
    );
    // Condition, whether each index serves it.
    let long_doc = format!("d @> '{{\"{long}\": \"{long}\"}}'");
    let long_key = format!("d ? '{long}'");
    let cases = [
        ("d @> '{\"a\": 1}'", true, true),
        ("d @> '{\"a\": 1.00}'", true, true),
        ("d @> '{\"a\": {\"b\": 1}}'", true, true),
        ("d @> '{\"a\": [{\"b\": 1}]}'", true, true),
        ("d @> '{\"a\": [3, 1]}'", true, true),
        ("d @> '\"a\"'", true, true),
        ("d @> '[\"a\"]'", true, true),
        ("d @> '1'", true, true),
        ("d @> 'null'", true, true),
        ("d @> '{\"n\": null}'", true, true),
        ("d @> '{\"m\": 3, \"a\": [2, \"v4\"]}'", true, true),
        ("'{\"m\": 3, \"n\": 10}' <@ d", true, true),
        ("d @> '{\"a\": {}}'", true, false),
        ("d @> '{\"a\": []}'", true, false),
        ("d @> '{}'", false, false),
        ("d @> '[]'", false, false),
        ("d @> NULL", true, true),
        ("d ? 'a'", true, false),
        ("d ? 'tag'", true, false),
        ("d ? 'v3'", true, false),
        ("d ? 'nothing'", true, false),
        ("d ?| ARRAY['tags', 'b']", true, false),
        ("d ?| '{}'", true, false),
        ("d ?& '{a,b}'", true, false),
        ("d ?& '{}'", false, false),
        ("d ?& '{a,NULL}'", true, false),
        ("d @> '{\"m\": 1}' AND d @> '{\"a\": [1]}'", true, true),
        ("d @> '{\"m\": 1}' AND d ? 'n'", true, true),
        ("d @> '{\"m\": 1}' OR d @> '{\"b\": 2}'", true, true),
        ("d @> '{\"m\": 1}' OR d @> '{}'", false, false),
        ("d @> '{\"m\": 1}' OR id = 3", false, false),
        (
            "(d @> '{\"m\": 1}' AND id < 90) OR d @> '{\"b\": 2}'",
            true,
            true,
        ),
        ("d @> '{\"m\": 1}' AND id > 2900", true, true),
        ("NOT d @> '{\"m\": 1}'", false, false),
        ("(d @> '{\"m\": 1}') IS NULL", false, false),
        (&long_doc, true, true),
        (&long_key, true, false),
    ];
    let mut found = 0;
    for (cond, ops, path) in cases {
        let sql = |t: &str| format!("SELECT id FROM {t} WHERE {cond} ORDER BY id");
        let want = answer(&mut s, &sql("plain"));
        assert!(!want.starts_with('!'), "{cond}: {want}");
        found += usize::from(!want.is_empty());
        for (t, index, used) in [("ops", "i_ops", ops), ("path", "i_path", path)] {
            assert_eq!(answer(&mut s, &sql(t)), want, "{t}: {cond}");
            assert_eq!(uses(&mut s, &sql(t), index), used, "{t}: {cond}");
        }
    }
    assert!(found > 25, "{found}");
    // An equality on another index is taken to be better.
    assert_eq!(
        plan_nodes(&mut s, "SELECT 1 FROM ops WHERE d ? 'a' AND id = 9")[1],
        "IndexScan ops_pkey"
    );
}

#[test]
fn array_conditions_find_what_a_table_scan_finds() {
    let db = db();
    let mut s = db.session();
    let fill = "INSERT INTO {t} VALUES (1, '{}', '{}'), (2, NULL, NULL), (3, '{1,2,NULL}', \
                '{a,NULL}'), (4, '{NULL}', '{b}'), (5, '{2}', '{a,b}'), (6, '{3,1,2,1}', '{c}'); \
                INSERT INTO {t} SELECT n, ARRAY[n, n % 10], ARRAY['s' || n % 4] \
                FROM generate_series(7, 2000) n";
    for t in ["plain", "t"] {
        ok(
            &mut s,
            &format!("CREATE TABLE {t} (id int, a bigint[], v varchar(9)[])"),
        );
        ok(&mut s, &fill.replace("{t}", t));
    }
    ok(
        &mut s,
        "CREATE INDEX ia ON t USING gin (a); CREATE INDEX iv ON t USING gin (v array_ops)",
    );
    for (cond, index) in [
        ("a @> '{1,2}'", "ia"),
        ("a @> '{1,NULL}'", "ia"),
        ("a @> '{}'", ""),
        ("'{5}' <@ a", "ia"),
        ("a <@ '{1,2,3}'", ""),
        ("a && '{1999,2,NULL}'", "ia"),
        ("'{7}' && a", "ia"),
        ("a && '{}'", "ia"),
        ("3 = ANY (a)", "ia"),
        ("NULL = ANY (a)", "ia"),
        ("3 < ANY (a)", ""),
        ("3 = ALL (a)", ""),
        ("v @> '{a,b}'", "iv"),
        ("v && '{a,b2}'", "iv"),
        ("'c' = ANY (v)", "iv"),
        ("v @> '{s1}' AND a @> '{5}' AND id > 100", "ia"),
    ] {
        let sql = |t: &str| format!("SELECT id FROM {t} WHERE {cond} ORDER BY id");
        let want = answer(&mut s, &sql("plain"));
        assert!(!want.starts_with('!'), "{cond}: {want}");
        assert_eq!(answer(&mut s, &sql("t")), want, "{cond}");
        let plan = plan_nodes(&mut s, &sql("t"));
        let used = plan.iter().find_map(|n| n.strip_prefix("GinScan "));
        assert_eq!(used.unwrap_or(""), index, "{cond}: {plan:?}");
    }
}

#[test]
fn the_index_follows_changes_of_the_table() {
    let db = db();
    let mut s = db.session();
    ok(
        &mut s,
        "CREATE TABLE t (id int PRIMARY KEY, n int, d jsonb); \
         CREATE INDEX i ON t USING gin (d); \
         INSERT INTO t SELECT n, 0, jsonb_build_object('k', n % 10, 'id', n) \
         FROM generate_series(1, 500) n",
    );
    let hot = |s: &mut Session| {
        q(
            s,
            "SELECT n_tup_hot_upd FROM pg_stat_user_tables WHERE relname = 't'",
        )[0][0]
            .clone()
    };
    let find = |s: &mut Session, k: &str| {
        let sql = format!("SELECT count(*) FROM t WHERE d @> '{{\"k\": {k}}}'");
        assert!(uses(s, &sql, "i"));
        let n = q(s, &sql)[0][0].clone();
        let slow = format!("SELECT count(*) FROM t WHERE (d @> '{{\"k\": {k}}}') IS TRUE");
        assert_eq!(q(s, &slow)[0][0], n, "{k}");
        n
    };
    assert_eq!(find(&mut s, "3"), "50");
    // Other columns, or the same keys: no new entries.
    ok(&mut s, "DELETE FROM t WHERE id > 400");
    ok(&mut s, "VACUUM t");
    ok(&mut s, "UPDATE t SET n = 1 WHERE id = 400");
    ok(
        &mut s,
        "UPDATE t SET d = '{\"id\": 399, \"k\": 9.0}' WHERE id = 399",
    );
    assert_eq!(hot(&mut s), "2");
    ok(&mut s, "UPDATE t SET d = d || '{\"k\": 77}' WHERE id = 398");
    assert_eq!(hot(&mut s), "2");
    assert_eq!(find(&mut s, "77"), "1");
    assert_eq!(find(&mut s, "8"), "39");
    assert_eq!(find(&mut s, "3"), "40");
    // Rolled back, and to a savepoint.
    ok(
        &mut s,
        "BEGIN; UPDATE t SET d = '{\"k\": 78}' WHERE id < 5; SAVEPOINT a; \
         UPDATE t SET d = '{\"k\": 79}' WHERE id < 9",
    );
    assert_eq!(find(&mut s, "79"), "8");
    ok(&mut s, "ROLLBACK TO a");
    assert_eq!(find(&mut s, "79"), "0");
    assert_eq!(find(&mut s, "78"), "4");
    ok(&mut s, "ROLLBACK");
    assert_eq!(find(&mut s, "78"), "0");
    // ON CONFLICT, and DELETE and UPDATE through the index.
    ok(
        &mut s,
        "INSERT INTO t VALUES (1, 0, '{\"k\": 80}'), (900, 0, '{\"k\": 80}') \
         ON CONFLICT (id) DO UPDATE SET d = excluded.d",
    );
    assert_eq!(find(&mut s, "80"), "2");
    ok(&mut s, "UPDATE t SET n = 5 WHERE d @> '{\"k\": 80}'");
    ok(&mut s, "DELETE FROM t WHERE n = 5 AND d @> '{\"k\": 80}'");
    assert_eq!(find(&mut s, "80"), "0");
    // Its pages are cleaned: a reused place has only its new keys.
    ok(&mut s, "DELETE FROM t WHERE id % 2 = 0");
    ok(&mut s, "VACUUM t");
    ok(
        &mut s,
        "INSERT INTO t SELECT n, 0, '{\"k\": 81}'::jsonb FROM generate_series(1000, 1300) n",
    );
    assert_eq!(find(&mut s, "81"), "301");
    assert_eq!(find(&mut s, "4"), "0");
    // New files.
    ok(&mut s, "ALTER TABLE t DROP COLUMN n");
    assert_eq!(find(&mut s, "3"), "40");
    ok(&mut s, "TRUNCATE t");
    assert_eq!(find(&mut s, "81"), "0");
    ok(&mut s, "INSERT INTO t VALUES (1, '{\"k\": 1}')");
    assert_eq!(find(&mut s, "1"), "1");
}

/// Built over HOT chains, the index has the keys of every version some
/// snapshot sees.
#[test]
fn an_index_built_over_hot_chains_serves_every_snapshot() {
    let db = db();
    let (mut s, mut old) = (db.session(), db.session());
    ok(
        &mut s,
        "CREATE TABLE t (id int, d jsonb); INSERT INTO t VALUES (1, '{\"a\": 1, \"c\": 1}')",
    );
    ok(&mut old, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    assert_eq!(q(&mut old, "SELECT count(*) FROM t"), rows(&[&["1"]]));
    ok(&mut s, "UPDATE t SET d = '{\"a\": 2, \"c\": 1}'");
    ok(&mut s, "CREATE INDEX i ON t USING gin (d)");
    let find =
        |s: &mut Session, k: &str| q(s, &format!("SELECT id FROM t WHERE d @> '{{{k}}}'")).len();
    for (k, new, before) in [("\"a\": 1", 0, 1), ("\"a\": 2", 1, 0), ("\"c\": 1", 1, 1)] {
        assert_eq!(find(&mut s, k), new, "{k}");
        assert_eq!(find(&mut old, k), before, "{k}");
    }
    ok(&mut old, "COMMIT");
}

#[test]
fn values_known_only_when_the_plan_runs() {
    let db = db();
    let mut s = db.session();
    ok(
        &mut s,
        "CREATE TABLE t (id int, d jsonb, a int[]); CREATE INDEX i ON t USING gin (d); \
         CREATE INDEX ia ON t USING gin (a); \
         INSERT INTO t VALUES (1, '{\"a\": 1}', '{1}'), (2, '{\"a\": 2}', '{1,2}'), \
         (3, NULL, NULL), (4, '[]', '{}')",
    );
    let mut p = [
        "d @> $1",
        "d ? $1",
        "$1 = ANY (a)",
        "a && $1",
        "d @> $1 AND id < 2",
    ]
    .map(|c| prepare(&format!("SELECT id FROM t WHERE {c} ORDER BY id"), &[0]));
    for _ in 0..2 {
        for (n, value, want) in [
            (0, Some("{\"a\": 1}"), "1"),
            (0, Some("{}"), "1 2"),
            (0, Some("[]"), "4"),
            (0, None, ""),
            (0, Some("{\"a\": 2}"), "2"),
            (1, Some("a"), "1 2"),
            (1, None, ""),
            (2, Some("1"), "1 2"),
            (2, Some("2"), "2"),
            (2, None, ""),
            (3, Some("{2,5}"), "2"),
            (3, Some("{}"), ""),
            (4, Some("{\"a\": 1}"), "1"),
            (4, Some("{\"a\": 2}"), ""),
        ] {
            let got = run(&mut s, &mut p[n], &[value]).concat().join(" ");
            assert_eq!(got, want, "{n} {value:?}");
            let plan = format!("{:?}", p[n].cache.entry.as_ref().unwrap().bound);
            assert!(plan.contains("GinScan"), "{n}: {plan}");
        }
    }
    // Of the row outside.
    let sql = "SELECT v, (SELECT count(*) FROM t WHERE d @> v::jsonb) FROM \
               (VALUES ('{\"a\": 1}'), ('{}'), (NULL), ('{\"a\": 3}')) x(v)";
    assert_eq!(
        q(&mut s, sql),
        rows(&[
            &["{\"a\": 1}", "1"],
            &["{}", "2"],
            &["NULL", "0"],
            &["{\"a\": 3}", "0"]
        ])
    );
}

#[test]
fn partial_and_large() {
    let db = db();
    let mut s = db.session();
    ok(
        &mut s,
        "CREATE TABLE t (id int PRIMARY KEY, live boolean, d jsonb); \
         CREATE INDEX p ON t USING gin (d) WHERE live; \
         INSERT INTO t SELECT n, n % 2 = 0, jsonb_build_object('k', n % 5) \
         FROM generate_series(1, 200) n",
    );
    let live = "SELECT count(*) FROM t WHERE live AND d @> '{\"k\": 1}'";
    assert!(uses(&mut s, live, "p"));
    assert!(!uses(
        &mut s,
        "SELECT 1 FROM t WHERE d @> '{\"k\": 1}'",
        "p"
    ));
    assert_eq!(q(&mut s, live), rows(&[&["20"]]));
    ok(&mut s, "UPDATE t SET live = NOT live WHERE id <= 100");
    assert_eq!(q(&mut s, live), rows(&[&["20"]]));

    // A document of many keys, far larger than a page, is moved out of its
    // row and still found by any of its keys.
    let key = "((i * 10000 + k) * 7919::bigint % 1000003)::text || '-' || i";
    ok(
        &mut s,
        &format!(
            "CREATE TABLE big (id int PRIMARY KEY, n int, d jsonb); \
             CREATE INDEX b ON big USING gin (d); \
             INSERT INTO big SELECT i, 0, (SELECT jsonb_object_agg({key}, k) \
             FROM generate_series(1, 4000) k) FROM generate_series(1, 4) i"
        ),
    );
    assert_ne!(
        q(
            &mut s,
            "SELECT large_values_bytes FROM tm_tables WHERE table_name = 'big'"
        )[0][0],
        "0"
    );
    let key_of = |i: i64| format!("{}-{i}", (i * 10000 + 1234) * 7919 % 1_000_003);
    let by_index = |s: &mut Session, i: i64| {
        let sql = format!("SELECT id FROM big WHERE d ? '{}'", key_of(i));
        assert!(uses(s, &sql, "b"));
        q(s, &sql).concat()
    };
    for i in 1..=4 {
        assert_eq!(by_index(&mut s, i), [i.to_string()]);
    }
    // Updated in place, and then to another page, where the entries have to
    // be made from the stored value.
    ok(&mut s, "UPDATE big SET n = n + 1");
    ok(&mut s, "CREATE INDEX n ON big (n)");
    ok(&mut s, "UPDATE big SET n = n + 1");
    ok(
        &mut s,
        &format!("UPDATE big SET d = d - '{}' WHERE id = 1", key_of(1)),
    );
    assert_eq!(by_index(&mut s, 1), Vec::<String>::new());
    for i in 2..=4 {
        assert_eq!(by_index(&mut s, i), [i.to_string()]);
    }
    ok(&mut s, "DROP INDEX b; CREATE INDEX b ON big USING gin (d)");
    for i in 2..=4 {
        assert_eq!(by_index(&mut s, i), [i.to_string()]);
    }
}

#[test]
fn definitions_and_errors() {
    let db = db();
    let mut s = db.session();
    ok(
        &mut s,
        "CREATE TABLE t (id int, name text, d jsonb, j json, a int[], ja json[]); \
         CREATE INDEX ON t USING gin (d); \
         CREATE INDEX p ON t USING gin (d jsonb_path_ops) WHERE id > 0; \
         CREATE INDEX b ON t (d DESC)",
    );
    assert_eq!(
        q(
            &mut s,
            "SELECT indexdef FROM pg_indexes WHERE tablename = 't' ORDER BY indexname"
        ),
        rows(&[
            &["CREATE INDEX b ON public.t USING btree (d DESC)"],
            &["CREATE INDEX p ON public.t USING gin (d jsonb_path_ops) WHERE (id > 0)"],
            &["CREATE INDEX t_d_idx ON public.t USING gin (d)"],
        ])
    );
    assert_eq!(
        q(
            &mut s,
            "SELECT index_name, columns, method FROM tm_indexes WHERE table_name = 't' ORDER BY 1"
        ),
        rows(&[
            &["b", "d DESC", "btree"],
            &["p", "d jsonb_path_ops", "gin"],
            &["t_d_idx", "d", "gin"],
        ])
    );
    assert_eq!(
        q(
            &mut s,
            "SELECT c.relname, a.amname FROM pg_class c JOIN pg_am a ON a.oid = c.relam \
             WHERE c.relname IN ('b', 'p', 't') ORDER BY 1"
        ),
        rows(&[&["b", "btree"], &["p", "gin"], &["t", "heap"]])
    );
    assert_eq!(
        q(
            &mut s,
            "EXPLAIN SELECT * FROM t WHERE d ? 'x' AND name = 'y'"
        ),
        rows(&[
            &["Index Scan using t_d_idx on t"],
            &["  Index Cond: jsonb_exists(d, 'x')"],
            &["  Filter: (name = 'y')"],
        ])
    );
    for (sql, want) in [
        ("CREATE INDEX ON t USING gin (name)", code::UNDEFINED_OBJECT),
        ("CREATE INDEX ON t USING gin (j)", code::UNDEFINED_OBJECT),
        ("CREATE INDEX ON t USING gin (ja)", code::UNDEFINED_OBJECT),
        (
            "CREATE INDEX ON t USING gin (d nothing)",
            code::UNDEFINED_OBJECT,
        ),
        (
            "CREATE INDEX ON t USING gin (a jsonb_ops)",
            code::DATATYPE_MISMATCH,
        ),
        (
            "CREATE INDEX ON t USING gin (nothing)",
            code::UNDEFINED_COLUMN,
        ),
        (
            "CREATE INDEX ON nothing USING gin (d)",
            code::UNDEFINED_TABLE,
        ),
        (
            "CREATE INDEX ON t USING gin (d, a)",
            code::FEATURE_NOT_SUPPORTED,
        ),
        (
            "CREATE INDEX ON t USING gin (d DESC)",
            code::FEATURE_NOT_SUPPORTED,
        ),
        (
            "CREATE UNIQUE INDEX ON t USING gin (d)",
            code::FEATURE_NOT_SUPPORTED,
        ),
        (
            "CREATE INDEX ON t USING gist (d)",
            code::FEATURE_NOT_SUPPORTED,
        ),
        ("ALTER TABLE t ALTER d TYPE text", code::UNDEFINED_OBJECT),
    ] {
        assert_eq!(fails(&mut s, sql).code, want, "{sql}");
    }
    // Neither the order of the table nor its least value come from one.
    ok(
        &mut s,
        "DROP INDEX b; INSERT INTO t (d) VALUES ('2'), ('1'), (NULL)",
    );
    assert_eq!(
        q(&mut s, "SELECT d FROM t ORDER BY d LIMIT 2"),
        rows(&[&["1"], &["2"]])
    );
    assert_eq!(
        q(&mut s, "SELECT count(*) FROM t WHERE d IS NULL"),
        rows(&[&["1"]])
    );
}

#[test]
fn a_reader_searches_the_index() {
    let (w, r, rdb) = writer_and_reader();
    reader_attached(&w, &r);
    let mut s = w.session();
    ok(
        &mut s,
        "CREATE TABLE t (id int, d jsonb); CREATE INDEX i ON t USING gin (d); \
         INSERT INTO t SELECT n, jsonb_build_object('k', n % 50) FROM generate_series(1, 2000) n",
    );
    reader_caught_up(&w, &r);
    let sql = "SELECT count(*), min(id) FROM t WHERE d @> '{\"k\": 7}'";
    let mut old = rdb.session();
    ok(&mut old, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    assert!(uses(&mut old, sql, "i"));
    assert_eq!(q(&mut old, sql), rows(&[&["40", "7"]]));
    ok(
        &mut s,
        "DELETE FROM t WHERE d @> '{\"k\": 7}' AND id < 1000",
    );
    reader_caught_up(&w, &r);
    assert_eq!(q(&mut old, sql), rows(&[&["40", "7"]]));
    assert_eq!(q(&mut rdb.session(), sql), rows(&[&["20", "1007"]]));
}
