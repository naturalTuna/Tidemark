//! pg_catalog and information_schema, and what queries over them use:
//! arrays, functions in FROM, `x::regclass`. Each expected
//! value was printed by PostgreSQL 18's `psql -At` for the same statement.

use super::error::code;
use super::func_tests::{answer, check};
use super::tests::{db, fails, ok, q};

#[test]
fn answers_as_postgres() {
    check(
        "CREATE TABLE t (id int PRIMARY KEY, name varchar(9) DEFAULT 'n', n numeric(6,2), CHECK (id > 0)); INSERT INTO t VALUES (1, 'one', 1.5), (2, 'two', NULL), (3, NULL, 3); CREATE INDEX t_n ON t (n DESC, id); CREATE TABLE \"Odd T\" (t_id int REFERENCES t ON DELETE SET NULL); CREATE VIEW w AS SELECT id FROM t;",
        &[
            (
                "SELECT 2 = ANY('{1,2,3}'), 'b' = ANY('{a,\"b\"}'), 5 = ANY('{1,NULL}'), 2 = ANY(ARRAY[1, 2]), 2 <> ALL('{1,3}'), NULL = ANY('{1}')",
                "t|t|NULL|t|t|NULL",
            ),
            (
                "SELECT id FROM t WHERE id = ANY('{3,1}') ORDER BY id",
                "1\n3",
            ),
            (
                "SELECT id FROM t WHERE id = ANY(ARRAY(SELECT id FROM t WHERE id < 3)) ORDER BY id",
                "1\n2",
            ),
            ("SELECT id FROM t WHERE id = ANY(SELECT 2) ORDER BY id", "2"),
            (
                "SELECT id FROM t WHERE id <> ALL(ARRAY[1, 2]) ORDER BY id",
                "3",
            ),
            (
                "SELECT 1 = ANY('{1')",
                "!22P02: malformed array literal: \"{1\"",
            ),
            (
                "SELECT ARRAY[1, 2, NULL], ARRAY['a b', 'c', '', 'null'], ARRAY(SELECT name FROM t ORDER BY id), ARRAY(SELECT id FROM t WHERE false)",
                "{1,2,NULL}|{\"a b\",c,\"\",\"null\"}|{one,two,NULL}|{}",
            ),
            (
                "SELECT array_to_string(ARRAY[1, NULL, 3], '-'), array_to_string(ARRAY[1, NULL, 3], '-', '?'), array_to_string(ARRAY(SELECT id FROM t ORDER BY id DESC), ', ')",
                "1-3|1-?-3|3, 2, 1",
            ),
            (
                "SELECT array_length(ARRAY[7, 8], 1), array_upper(ARRAY[7, 8], 1), array_length('{}'::int[], 1), array_length(ARRAY[7], 2)",
                "2|2|NULL|NULL",
            ),
            (
                "SELECT ('{5,6}'::int[])[2] + 1, ('{5,6}'::int[])[3], ('{5,6}'::int[])[0], ('{a,b}'::text[])[1] || 'x'",
                "7|NULL|NULL|ax",
            ),
            (
                "SELECT ARRAY[1] || ARRAY[2, 3], '{a}'::text[] || NULL",
                "{1,2,3}|{a}",
            ),
            ("SELECT * FROM generate_series(1, 4)", "1\n2\n3\n4"),
            (
                "SELECT g * 2 AS d FROM generate_series(1, 10, 4) AS g ORDER BY d DESC",
                "18\n10\n2",
            ),
            (
                "SELECT s.n FROM generate_series(3, 1, -1) AS s(n) WHERE s.n <> 2",
                "3\n1",
            ),
            (
                "SELECT count(*), sum(i) FROM generate_series(1, 100000) i",
                "100000|5000050000",
            ),
            ("SELECT count(*) FROM generate_series(1, 0)", "0"),
            ("SELECT count(*) FROM generate_series(1, NULL)", "0"),
            (
                "SELECT i FROM generate_series(1, 2, 0) i",
                "!22023: step size cannot equal zero",
            ),
            (
                "SELECT i FROM generate_series(2147483646, 2147483647) i",
                "2147483646\n2147483647",
            ),
            (
                "SELECT i FROM generate_series(9223372036854775806, 9223372036854775807) i",
                "9223372036854775806\n9223372036854775807",
            ),
            (
                "SELECT t.id, g FROM t JOIN generate_series(2, 5) g ON g = t.id ORDER BY 1",
                "2|2\n3|3",
            ),
            (
                "SELECT t.id, (SELECT count(*) FROM generate_series(1, t.id)) FROM t ORDER BY 1",
                "1|1\n2|2\n3|3",
            ),
            (
                "SELECT x FROM unnest(ARRAY['b', 'a', NULL]) x ORDER BY x",
                "a\nb\nNULL",
            ),
            ("SELECT sum(x) FROM unnest('{1,2,3}'::int[]) AS u(x)", "6"),
            (
                "SELECT 't'::regclass, 'pg_catalog.pg_class'::regclass, '\"Odd T\"'::regclass, 'public.t'::regclass::text, 'int4'::regtype, 'varchar'::regtype::text, 'public'::regnamespace",
                "t|pg_class|\"Odd T\"|t|integer|character varying|public",
            ),
            (
                "SELECT 'nothing'::regclass",
                "!42P01: relation \"nothing\" does not exist",
            ),
            (
                "SELECT 'nothing'::regtype",
                "!42704: type \"nothing\" does not exist",
            ),
            (
                "SELECT 'nothing'::regnamespace",
                "!3F000: schema \"nothing\" does not exist",
            ),
            (
                "SELECT to_regclass('nothing'), to_regclass('t'), 0::oid::regclass, 999999::regclass, 0::regtype",
                "NULL|t|-|999999|-",
            ),
            (
                "SELECT 't'::regclass::oid = 't'::regclass, 'pg_class'::regclass::oid, 'text'::regtype::oid",
                "t|1259|25",
            ),
            (
                "SELECT CASE WHEN true THEN 't'::regclass END, coalesce(NULL, 't'::regclass::text)",
                "t|t",
            ),
            (
                "SELECT relname FROM pg_class WHERE oid = 't'::regclass",
                "t",
            ),
            (
                "SELECT relname FROM pg_class WHERE oid IN (SELECT 't'::regclass)",
                "t",
            ),
            (
                "SELECT relname, relkind, relnatts, relhasindex, relchecks FROM pg_class WHERE relname IN ('t', 't_pkey', 'w', 'Odd T') ORDER BY 1",
                "Odd T|r|1|f|0\nt|r|3|t|1\nt_pkey|i|1|f|0\nw|v|1|f|0",
            ),
            (
                "SELECT attname, format_type(atttypid, atttypmod), attnotnull, atthasdef FROM pg_attribute WHERE attrelid = 't'::regclass AND attnum > 0 ORDER BY attnum",
                "id|integer|t|f\nname|character varying(9)|f|t\nn|numeric(6,2)|f|f",
            ),
            (
                "SELECT conname, contype, conkey, confkey, conrelid::regclass, confrelid::regclass, confdeltype FROM pg_constraint WHERE conrelid IN ('t'::regclass, '\"Odd T\"'::regclass) AND contype IN ('p', 'f') ORDER BY 1",
                "Odd T_t_id_fkey|f|{1}|{1}|\"Odd T\"|t|n\nt_pkey|p|{1}|NULL|t|-| ",
            ),
            (
                "SELECT pg_get_indexdef(indexrelid), pg_get_indexdef(indexrelid, 1, true), indkey, indoption, indisunique, indisprimary FROM pg_index WHERE indrelid = 't'::regclass ORDER BY 1",
                "CREATE INDEX t_n ON public.t USING btree (n DESC, id)|n|3 1|3 0|f|f\nCREATE UNIQUE INDEX t_pkey ON public.t USING btree (id)|id|1|0|t|t",
            ),
            (
                "SELECT pg_get_constraintdef(oid) FROM pg_constraint WHERE conrelid = '\"Odd T\"'::regclass AND contype = 'f'",
                "FOREIGN KEY (t_id) REFERENCES t(id) ON DELETE SET NULL",
            ),
            (
                "SELECT tablename, indexname, indexdef FROM pg_indexes WHERE schemaname = 'public' ORDER BY 2",
                "t|t_n|CREATE INDEX t_n ON public.t USING btree (n DESC, id)\nt|t_pkey|CREATE UNIQUE INDEX t_pkey ON public.t USING btree (id)",
            ),
            (
                "SELECT schemaname, tablename, hasindexes FROM pg_tables WHERE schemaname = 'public' ORDER BY 2",
                "public|Odd T|f\npublic|t|t",
            ),
            (
                "SELECT nspname FROM pg_namespace WHERE nspname !~ '^pg_' ORDER BY 1",
                "information_schema\npublic",
            ),
            (
                "SELECT format_type(23, NULL), format_type(1043, 24), format_type(1700, 524294), format_type(1042, 7), format_type(1042, NULL), format_type(1042, -1), format_type(0, NULL), format_type(NULL, NULL), format_type(987654, NULL), format_type(1184, -1)",
                "integer|character varying(20)|numeric(8,2)|character(3)|character|bpchar|-|NULL|???|timestamp with time zone",
            ),
            (
                "SELECT quote_ident('a'), quote_ident('A b'), quote_ident('select'), quote_ident('name'), quote_ident('q\"r'), quote_ident('1a'), quote_ident('user')",
                "a|\"A b\"|\"select\"|name|\"q\"\"r\"|\"1a\"|\"user\"",
            ),
            (
                "SELECT pg_size_pretty(0::bigint), pg_size_pretty(10239::bigint), pg_size_pretty(10240::bigint), pg_size_pretty(20970495::bigint), pg_size_pretty(20970496::bigint), pg_size_pretty(1099511627776000::bigint), pg_size_pretty(-10240::bigint), pg_size_pretty(9223372036854775807)",
                "0 bytes|10239 bytes|10 kB|20 MB|20 MB|1000 TB|-10 kB|8192 PB",
            ),
            (
                "SELECT table_name, column_name, data_type, is_nullable FROM information_schema.columns WHERE table_schema = 'public' AND table_name = 't' ORDER BY ordinal_position",
                "t|id|integer|NO\nt|name|character varying|YES\nt|n|numeric|YES",
            ),
            (
                "SELECT tables.table_type FROM information_schema.tables WHERE table_name = 'w'",
                "VIEW",
            ),
            (
                "SELECT * FROM information_schema.nothing",
                "!42P01: relation \"information_schema.nothing\" does not exist",
            ),
            (
                "SELECT * FROM pg_catalog.nothing",
                "!42P01: relation \"pg_catalog.nothing\" does not exist",
            ),
            ("SELECT pg_catalog.lower('A'), pg_catalog.count(*)", "a|1"),
            (
                "SELECT current_schemas(true), current_schemas(false), 'public' = ANY(current_schemas(false))",
                "{pg_catalog,public}|{public}|t",
            ),
            (
                "SELECT 1.5 = ANY('{1.5,2}'), 'a'::\"char\", 'x'::name",
                "t|a|x",
            ),
            (
                "SELECT 1 = ANY(5)",
                "!42809: op ANY/ALL (array) requires array on right side",
            ),
            ("SELECT pg_partition_ancestors('t')", ""),
            // What psql's \d asks of publications and extended statistics.
            (
                "SELECT (SELECT string_agg(attname, ', ')
                   FROM pg_catalog.generate_series(0,
                            pg_catalog.array_upper(pr.prattrs::pg_catalog.int2[], 1)) s,
                        pg_catalog.pg_attribute
                  WHERE attrelid = pr.prrelid AND attnum = prattrs[s])
                 FROM pg_catalog.pg_publication_rel pr",
                "",
            ),
            (
                "SELECT 'd' = any(stxkind) AS ndist_enabled FROM pg_catalog.pg_statistic_ext",
                "",
            ),
            (
                "SELECT name[1] FROM t",
                "!42804: cannot subscript type character varying because it does not support subscripting",
            ),
            ("SELECT 'v: ' || 't'::regclass", "v: t"),
        ],
    );
}

/// Every view has as many values in a row as columns, and the columns of the
/// same name in PostgreSQL have the types tools expect.
#[test]
fn every_view_can_be_read() {
    let db = db();
    let mut s = db.session();
    ok(
        &mut s,
        "CREATE TABLE t (id int GENERATED ALWAYS AS IDENTITY PRIMARY KEY, a text DEFAULT 'x', \
         b serial, CHECK (id > 0), UNIQUE (a))",
    );
    ok(&mut s, "CREATE TABLE u (t int REFERENCES t)");
    ok(&mut s, "CREATE VIEW w AS SELECT id FROM t");
    ok(&mut s, "CREATE SEQUENCE sq");
    let mut empty = Vec::new();
    for name in (super::pgcatalog::NAMES.iter()).chain(&super::infoschema::NAMES) {
        let r = s.execute(&format!("SELECT * FROM {name}")).unwrap();
        let r = r.last().unwrap();
        for row in &r.rows {
            assert_eq!(row.len(), r.columns.len(), "{name}");
            for (v, c) in row.iter().zip(&r.columns) {
                let fits = c.ty.validate(v).is_ok();
                assert!(fits, "{name}.{}: {v:?} as {}", c.name, c.ty);
            }
        }
        if r.rows.is_empty() {
            empty.push(*name);
        }
        // Its name is taken, unless it is found only with its schema.
        if !name.contains('.') {
            let e = s.execute(&format!("CREATE TABLE {name} (a int)"));
            assert_eq!(e.unwrap_err().code, "42P07", "{name}");
            ok(&mut s, &format!("SELECT count(*) FROM pg_catalog.{name}"));
        }
    }
    assert_eq!(
        empty,
        [
            "pg_description",
            "pg_enum",
            "pg_inherits",
            "pg_policy",
            "pg_publication",
            "pg_publication_namespace",
            "pg_publication_rel",
            "pg_range",
            "pg_rewrite",
            "pg_shdescription",
            "pg_statistic_ext",
            "pg_trigger",
            "pg_auth_members",
            "pg_extension",
            "pg_proc",
        ]
    );
    // A table may have the name of a view of information_schema.
    ok(&mut s, "CREATE TABLE columns (a int)");
    assert_eq!(answer(&mut s, "SELECT count(*) FROM columns"), "0");
}

/// How drivers find a primary key: indkey is a vector (`1 2`), not `{1,2}`.
#[test]
fn vectors_of_the_catalogs() {
    check(
        "CREATE TABLE t (a int, b int, c int, PRIMARY KEY (c, a)); \
         CREATE TABLE u (k int PRIMARY KEY)",
        &[
            (
                "SELECT a.attname FROM pg_index i JOIN pg_attribute a \
                 ON a.attrelid = i.indrelid AND a.attnum = ANY(i.indkey) \
                 WHERE i.indrelid = 't'::regclass AND i.indisprimary ORDER BY a.attnum",
                "a\nc",
            ),
            (
                "SELECT a.attname FROM pg_index i JOIN pg_attribute a \
                 ON a.attrelid = i.indrelid AND a.attnum = ANY(i.indkey) \
                 WHERE i.indrelid = 'u'::regclass",
                "k",
            ),
            (
                "SELECT indkey, indkey[0], indkey[1], indkey[2] FROM pg_index \
                 WHERE indrelid = 't'::regclass",
                "3 1|3|1|NULL",
            ),
        ],
    );
}

#[test]
fn the_catalogs_follow_the_transaction() {
    let db = db();
    let (mut s, mut other) = (db.session(), db.session());
    let tables = "SELECT relname FROM pg_class WHERE relkind = 'r' AND relnamespace = 2200 \
                  ORDER BY 1";
    ok(&mut s, "BEGIN");
    ok(&mut s, "CREATE TABLE a (x int)");
    assert_eq!(answer(&mut s, tables), "a");
    assert_eq!(answer(&mut other, tables), "");
    ok(
        &mut s,
        "ALTER TABLE a ADD COLUMN y text NOT NULL DEFAULT 'z'",
    );
    let columns = "SELECT attname, pg_get_expr(adbin, adrelid) FROM pg_attribute a \
                   LEFT JOIN pg_attrdef d ON adrelid = attrelid AND adnum = attnum \
                   WHERE attrelid = 'a'::regclass ORDER BY attnum";
    assert_eq!(answer(&mut s, columns), "x|NULL\ny|'z'");
    ok(&mut s, "ROLLBACK");
    assert_eq!(answer(&mut s, tables), "");
    assert_eq!(
        answer(&mut s, columns),
        "!42P01: relation \"a\" does not exist"
    );
}

#[test]
fn roles_see_the_relations_they_may_use() {
    let db = db();
    let mut s = db.session();
    for sql in [
        "CREATE TABLE open (a int)",
        "CREATE TABLE closed (a int)",
        "CREATE VIEW w AS SELECT a FROM closed",
        "CREATE USER bob",
        "GRANT INSERT ON open TO bob",
        "GRANT SELECT ON w TO PUBLIC",
    ] {
        ok(&mut s, sql);
    }
    let mut bob = db.session();
    bob.set_identity("bob", "tidemark");
    let names = "SELECT table_name FROM information_schema.tables \
                 WHERE table_schema = 'public' ORDER BY 1";
    assert_eq!(answer(&mut s, names), "closed\nopen\nw");
    assert_eq!(answer(&mut bob, names), "open\nw");
    let definition = "SELECT view_definition FROM information_schema.views";
    assert_eq!(answer(&mut s, definition), " SELECT a FROM closed;");
    assert_eq!(answer(&mut bob, definition), "NULL");
    // As in PostgreSQL, pg_catalog hides nothing.
    let all = "SELECT relname, relacl FROM pg_class WHERE relnamespace = 2200 ORDER BY 1";
    assert_eq!(
        answer(&mut bob, all),
        "closed|NULL\nopen|{tidemark=arwdDx/tidemark,bob=a/tidemark}\n\
         w|{tidemark=arwdDx/tidemark,=r/tidemark}"
    );
    // The verifiers of passwords are not there.
    assert_eq!(
        answer(
            &mut bob,
            "SELECT rolname, rolpassword FROM pg_roles ORDER BY 1"
        ),
        "bob|********\ntidemark|********"
    );
}

#[test]
fn plans_and_limits() {
    let db = db();
    let mut s = db.session();
    ok(&mut s, "CREATE TABLE t (id int PRIMARY KEY, a int)");
    ok(
        &mut s,
        "INSERT INTO t SELECT g, g FROM generate_series(1, 500) g",
    );
    let plan: Vec<String> = q(
        &mut s,
        "EXPLAIN SELECT t.a FROM generate_series(1, 3) g JOIN t ON t.id = g",
    )
    .concat();
    assert!(
        plan.iter()
            .any(|l| l.contains("Function Scan on generate_series")),
        "{plan:?}"
    );
    // A constant array is a list, which an index serves.
    let plan = q(
        &mut s,
        "EXPLAIN SELECT a FROM t WHERE id = ANY('{3,5}'::int[])",
    )
    .concat();
    assert!(
        plan.iter().any(|l| l.contains("Index Scan using t_pkey")),
        "{plan:?}"
    );
    // A function sees the columns of the FROM items before it (LATERAL).
    assert_eq!(
        answer(&mut s, "SELECT count(*) FROM t, generate_series(1, t.id)"),
        "125250"
    );
    assert_eq!(
        answer(&mut s, "SELECT 1 FROM generate_series(1, t.id), t"),
        "!42P01: missing FROM-clause entry for table \"t\""
    );
}

/// A view or prepared statement over the catalogs reads them each time.
#[test]
fn views_over_the_catalogs_are_not_frozen() {
    let db = db();
    let mut s = db.session();
    ok(
        &mut s,
        "CREATE VIEW mine AS SELECT relname, oid::regclass AS r FROM pg_catalog.pg_class \
         WHERE relkind = 'r' AND relnamespace = 'public'::regnamespace",
    );
    ok(
        &mut s,
        "CREATE VIEW names AS SELECT table_name FROM information_schema.tables \
         WHERE table_schema = 'public'",
    );
    ok(&mut s, "CREATE TABLE a (x int)");
    assert_eq!(answer(&mut s, "SELECT * FROM mine"), "a|a");
    ok(&mut s, "ALTER TABLE a RENAME TO b");
    assert_eq!(answer(&mut s, "SELECT * FROM mine"), "b|b");
    assert_eq!(
        answer(&mut s, "SELECT * FROM names ORDER BY 1"),
        "b\nmine\nnames"
    );
    // Neither is the plan of a prepared statement kept.
    let stmt = super::session::parse("SELECT count(*) FROM pg_class WHERE relname = $1")
        .unwrap()
        .remove(0);
    let types = [super::params::ParamType::from_oid(25)];
    let mut cache = super::params::PlanCache::default();
    for want in [0, 1] {
        s.begin_group(false);
        let r = s.run_prepared(&stmt, &types, vec![Some("c".to_owned())], &mut cache);
        s.end_group(r.is_ok()).unwrap();
        assert_eq!(r.unwrap().rows, [[crate::types::Value::Int8(want)]]);
        if want == 0 {
            ok(&mut s, "CREATE TABLE c (x int)");
        }
    }
}

#[test]
fn columns_may_be_named_with_their_schema() {
    let db = db();
    let mut s = db.session();
    ok(&mut s, "CREATE TABLE t (a int)");
    ok(&mut s, "INSERT INTO t VALUES (7)");
    assert_eq!(
        q(
            &mut s,
            "SELECT public.t.a FROM public.t WHERE public.t.a > 1"
        ),
        [["7"]]
    );
    assert_eq!(
        q(
            &mut s,
            "SELECT pg_catalog.pg_class.relname FROM pg_catalog.pg_class \
             JOIN pg_catalog.pg_namespace \
             ON pg_catalog.pg_namespace.oid = pg_catalog.pg_class.relnamespace \
             WHERE pg_catalog.pg_namespace.nspname = 'public'"
        ),
        [["t"]]
    );
    for wrong in [
        "SELECT pg_catalog.t.a FROM t",
        "SELECT public.pg_class.relname FROM pg_class",
        "SELECT public.t.a FROM t AS x",
        "SELECT nope.t.a FROM t",
    ] {
        let e = s.execute(wrong).unwrap_err();
        assert_eq!(e.code, code::UNDEFINED_TABLE, "{wrong}: {e}");
    }
}

#[test]
fn array_agg_collects_values() {
    let db = db();
    let mut s = db.session();
    ok(&mut s, "CREATE TABLE t (g int, a int, b text)");
    ok(
        &mut s,
        "INSERT INTO t VALUES (1, 10, 'x,y'), (1, 9, NULL), (1, 10, 'z'), (2, NULL, '')",
    );
    assert_eq!(
        q(
            &mut s,
            "SELECT g, array_agg(a ORDER BY a), array_agg(DISTINCT a), \
             array_agg(b ORDER BY a DESC, b) FROM t GROUP BY g ORDER BY g"
        ),
        [
            ["1", "{9,10,10}", "{9,10}", "{\"x,y\",z,NULL}"],
            ["2", "{NULL}", "{NULL}", "{\"\"}"]
        ]
    );
    // Typed: the elements are integers. No rows: NULL.
    assert_eq!(
        q(
            &mut s,
            "SELECT 9 = ANY (array_agg(a)), (array_agg(a ORDER BY a))[1] + 1 FROM t WHERE g = 1"
        ),
        [["t", "10"]]
    );
    assert_eq!(
        q(&mut s, "SELECT array_agg(a) FROM t WHERE g = 9"),
        [["NULL"]]
    );
    assert_eq!(
        q(&mut s, "SELECT array_agg(a) FILTER (WHERE a > 9) FROM t"),
        [["{10,10}"]]
    );
}

#[test]
fn select_lists_may_return_sets() {
    let db = db();
    let mut s = db.session();
    ok(
        &mut s,
        "CREATE TABLE t (a int, b int, c text, PRIMARY KEY (c, a))",
    );
    ok(
        &mut s,
        "INSERT INTO t VALUES (1, 3, 'x'), (2, 0, 'y'), (3, 1, 'z')",
    );
    // None for a row without results; the shorter ends in NULLs.
    assert_eq!(
        q(
            &mut s,
            "SELECT a, generate_series(1, b) AS n, generate_series(1, 2) + 10 \
             FROM t WHERE a <> 2 ORDER BY a, n"
        ),
        [
            ["1", "1", "11"],
            ["1", "2", "12"],
            ["1", "3", "NULL"],
            ["3", "1", "11"],
            ["3", "NULL", "12"]
        ]
    );
    assert_eq!(
        q(&mut s, "SELECT a, generate_series(1, b) FROM t WHERE a = 2"),
        Vec::<Vec<String>>::new()
    );
    assert_eq!(
        q(
            &mut s,
            "SELECT unnest(ARRAY[3, 1, 2]) AS u ORDER BY u LIMIT 2"
        ),
        [["1"], ["2"]]
    );
    // Above an aggregation and window functions.
    assert_eq!(
        q(
            &mut s,
            "SELECT unnest(array_agg(a ORDER BY a DESC)), count(*) FROM t"
        ),
        [["3", "3"], ["2", "3"], ["1", "3"]]
    );
    assert_eq!(
        q(
            &mut s,
            "SELECT a, generate_series(1, row_number() OVER (ORDER BY a)) FROM t ORDER BY 1, 2"
        )
        .len(),
        6
    );
    // A condition on a result stays above it; one on the row does not.
    assert_eq!(
        q(
            &mut s,
            "SELECT * FROM (SELECT a, generate_series(1, b) AS n FROM t) s WHERE n = 3 AND a = 1"
        ),
        [["1", "3"]]
    );
    // As drivers ask for the columns of a key.
    assert_eq!(
        q(
            &mut s,
            "SELECT a.attname, (i.keys).n FROM pg_attribute a JOIN \
             (SELECT indrelid, information_schema._pg_expandarray(indkey) AS keys \
              FROM pg_index WHERE indisprimary) i \
             ON a.attnum = (i.keys).x AND a.attrelid = i.indrelid ORDER BY 2"
        ),
        [["c", "1"], ["a", "2"]]
    );
    assert_eq!(
        q(
            &mut s,
            "SELECT unnest(indkey) + 0, generate_subscripts(indkey, 1), \
             (information_schema._pg_expandarray(indkey)).n FROM pg_index \
             WHERE indrelid = 't'::regclass"
        ),
        [["3", "0", "1"], ["1", "1", "2"]]
    );
    for (sql, code) in [
        (
            "SELECT a FROM t WHERE generate_series(1, 2) = 1",
            code::FEATURE_NOT_SUPPORTED,
        ),
        (
            "SELECT sum(generate_series(1, 2)) FROM t",
            code::FEATURE_NOT_SUPPORTED,
        ),
        (
            "SELECT sum(generate_series(1, 2)) OVER () FROM t",
            code::FEATURE_NOT_SUPPORTED,
        ),
        (
            "SELECT count(*) FROM t GROUP BY generate_series(1, 2)",
            code::FEATURE_NOT_SUPPORTED,
        ),
        ("SELECT unnest(1)", code::UNDEFINED_FUNCTION),
    ] {
        let e = s.execute(sql).unwrap_err();
        assert_eq!(e.code, code, "{sql}: {e}");
    }
}

/// asyncpg asks about types it does not know this way, and then about those
/// of the answer, but for oid[] and text[].
#[test]
fn oids_of_the_catalogs_are_sent_as_such() {
    let db = db();
    let mut s = db.session();
    let r = s
        .execute("select array_agg(oid), array_agg(typname::text) from pg_type where oid = any('{23}'::oid[])")
        .unwrap();
    let types: Vec<u32> = r[0].columns.iter().map(|c| c.ty.oid()).collect();
    assert_eq!(types, [1028, 1009]);
}

/// SQLAlchemy finds the sequence of each identity column so.
#[test]
fn names_that_differ_by_row_are_looked_up() {
    let db = db();
    let mut s = db.session();
    ok(
        &mut s,
        "CREATE TABLE \"Q t\" (\"Id\" serial, b int GENERATED ALWAYS AS IDENTITY, c int);
         CREATE TABLE n (t text)",
    );
    let sql = "SELECT a.attname, pg_get_serial_sequence(a.attrelid::regclass::text, a.attname)
               FROM pg_attribute a WHERE a.attrelid = '\"Q t\"'::regclass ORDER BY a.attnum";
    assert_eq!(
        answer(&mut s, sql),
        "Id|public.\"Q t_Id_seq\"\nb|public.\"Q t_b_seq\"\nc|NULL"
    );
    ok(
        &mut s,
        "INSERT INTO n VALUES ('n'), ('public.n'), ('\"Q t\"'), ('pg_catalog.pg_class'), ('0'), (NULL)",
    );
    assert_eq!(
        answer(&mut s, "SELECT t::regclass FROM n"),
        "n\nn\n\"Q t\"\npg_class\n-\nNULL"
    );
    ok(&mut s, "INSERT INTO n VALUES ('nosuch')");
    let e = fails(&mut s, "SELECT t::regclass FROM n");
    assert_eq!(e.code, "42P01", "{e}");
    assert_eq!(answer(&mut s, "SHOW jit"), "off");
    ok(&mut s, "SET jit = on");
    assert_eq!(fails(&mut s, "SET jit = maybe").code, "22023");
}
