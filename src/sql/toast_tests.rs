//! Values too large for a row, through SQL: compressed in the row or moved
//! to the table's chunk table.

use super::Session;
use super::error::code;
use super::tests::{
    db, fails, ok, q, reader_attached, reader_caught_up, rows, table_oid, writer_and_reader,
};
use super::{Database, SqlError};
use crate::access::toast::CHUNK;

/// `len` letters that do not compress, different for each `seed`.
fn noise(seed: u64, len: usize) -> String {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..len)
        .map(|_| {
            x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(11);
            char::from(
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_"
                    [(x >> 58) as usize],
            )
        })
        .collect()
}

fn one(s: &mut Session, sql: &str) -> String {
    q(s, sql)[0][0].clone()
}

/// Chunks inserted and deleted so far in `table`'s chunk table.
fn chunks(db: &Database, table: &str) -> (u64, u64) {
    let st = db.stats().get(toast_oid(db, table));
    (st.n_tup_ins, st.n_tup_del)
}

fn toast_oid(db: &Database, table: &str) -> u32 {
    let info = db.lookup_table(table_oid(db, table)).unwrap().unwrap();
    info.toast.unwrap().oid
}

/// How many pages `table`'s chunk table has.
fn toast_pages(db: &Database, table: &str) -> u32 {
    let info = db.lookup_table(toast_oid(db, table)).unwrap().unwrap();
    db.catalog().pool().nblocks(info.rel).unwrap()
}

fn count(len: usize) -> u64 {
    len.div_ceil(CHUNK) as u64
}

#[test]
fn values_of_every_type_and_size_come_back() {
    let db = db();
    let mut s = db.session();
    ok(
        &mut s,
        "CREATE TABLE t (id int PRIMARY KEY, a text, b varchar(3000000), c bytea, d json, \
         e jsonb, f text[], n numeric, k char(5000))",
    );
    let mut id = 0;
    let sizes = [1, 100, 1900, 2100, 7900, 8200, 70_000, 1_000_000];
    for len in sizes {
        for text in [noise(len as u64, len), "kelp ".repeat(len / 5 + 1)] {
            id += 1;
            ok(
                &mut s,
                &format!(
                    "INSERT INTO t VALUES ({id}, '{text}', '{text}', '{text}'::bytea, \
                     '{{\"x\": \"{text}\"}}', '{{\"x\": \"{text}\"}}', ARRAY['{text}', NULL, 'z'], \
                     1.5, 'k')"
                ),
            );
            let got = q(
                &mut s,
                &format!(
                    "SELECT a, b, encode(c, 'escape'), d->>'x', e->>'x', f[1], f[3], n, k \
                     FROM t WHERE id = {id}"
                ),
            );
            for (i, v) in got[0][..6].iter().enumerate() {
                assert!(*v == text, "column {i} of {len} bytes");
            }
            assert_eq!(got[0][6..8], ["z", "1.5"]);
            assert_eq!(got[0][8].len(), 5000);
        }
    }
    assert!(chunks(&db, "t").0 > 0);
    // The same through a sequential scan, a sort and an aggregate.
    assert_eq!(
        q(
            &mut s,
            "SELECT id, length(a), length(b), length(f[1]) FROM t ORDER BY a, id"
        )
        .len(),
        id
    );
    let total: usize = sizes.iter().map(|l| l + (l / 5 + 1) * 5).sum();
    assert_eq!(
        one(&mut s, "SELECT sum(length(a)) FROM t"),
        total.to_string()
    );
    assert_eq!(
        one(&mut s, "SELECT count(*) FROM t x JOIN t y ON x.a = y.b"),
        id.to_string()
    );
    // A number of many digits.
    let digits = "123456789".repeat(1500);
    ok(
        &mut s,
        &format!("INSERT INTO t (id, n) VALUES (99, {digits})"),
    );
    assert_eq!(one(&mut s, "SELECT n FROM t WHERE id = 99"), digits);
}

#[test]
fn many_middling_values_share_a_row() {
    let db = db();
    let mut s = db.session();
    let columns: Vec<String> = (0..12).map(|i| format!("c{i} text")).collect();
    ok(&mut s, &format!("CREATE TABLE t ({})", columns.join(", ")));
    let values: Vec<String> = (0..12).map(|i| noise(i, 1500)).collect();
    let list: Vec<String> = values.iter().map(|v| format!("'{v}'")).collect();
    ok(
        &mut s,
        &format!("INSERT INTO t VALUES ({})", list.join(", ")),
    );
    assert_eq!(q(&mut s, "SELECT * FROM t"), vec![values]);
}

#[test]
fn an_update_leaves_the_values_it_does_not_change() {
    let db = db();
    let mut s = db.session();
    ok(
        &mut s,
        "CREATE TABLE t (id int PRIMARY KEY, n int, doc text, other text)",
    );
    let (a, b) = (noise(1, 50_000), noise(2, 30_000));
    ok(
        &mut s,
        &format!("INSERT INTO t VALUES (1, 0, '{a}', '{b}')"),
    );
    let written = count(a.len()) + count(b.len());
    assert_eq!(chunks(&db, "t"), (written, 0));

    // Even if the value is looked at.
    ok(&mut s, "UPDATE t SET n = n + 1");
    ok(&mut s, "UPDATE t SET n = length(doc) WHERE id = 1");
    ok(&mut s, &format!("UPDATE t SET n = n + 1 WHERE doc = '{a}'"));
    ok(
        &mut s,
        "INSERT INTO t VALUES (1, 0, '', '') ON CONFLICT (id) DO UPDATE SET n = t.n + 1",
    );
    assert_eq!(chunks(&db, "t"), (written, 0));
    assert_eq!(
        q(&mut s, "SELECT n, doc, other FROM t"),
        rows(&[&["50002", &a, &b]])
    );

    // The value that changes goes, the other stays.
    let c = noise(3, 10_000);
    ok(&mut s, &format!("UPDATE t SET doc = '{c}'"));
    assert_eq!(chunks(&db, "t"), (written + count(c.len()), count(a.len())));
    ok(&mut s, "UPDATE t SET other = NULL");
    assert_eq!(chunks(&db, "t").1, written);
    ok(&mut s, "VACUUM t");
    assert_eq!(
        q(&mut s, "SELECT doc, other IS NULL FROM t"),
        rows(&[&[&c, "t"]])
    );
    ok(&mut s, "DELETE FROM t");
    assert_eq!(chunks(&db, "t").1, written + count(c.len()));
}

#[test]
fn vacuum_makes_room_for_new_values() {
    let db = db();
    let mut s = db.session();
    ok(&mut s, "CREATE TABLE t (id int PRIMARY KEY, doc text)");
    ok(
        &mut s,
        &format!("INSERT INTO t VALUES (1, '{}')", noise(0, 80_000)),
    );
    let mut most = 0;
    for i in 1..=20 {
        let v = noise(i, 80_000);
        ok(&mut s, &format!("UPDATE t SET doc = '{v}'"));
        ok(&mut s, "VACUUM t");
        assert_eq!(one(&mut s, "SELECT doc FROM t"), v);
        if i == 3 {
            most = toast_pages(&db, "t");
        }
    }
    assert!(toast_pages(&db, "t") <= most + 1, "{most}");

    // Autovacuum takes chunk tables by their own numbers.
    ok(&mut s, "DELETE FROM t");
    let r = db.autovacuum_round(&crate::sql::AutovacuumConfig {
        threshold: 1,
        scale_factor: 0.0,
        ..Default::default()
    });
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    assert!(r.vacuumed.contains(&toast_oid(&db, "t")));
}

#[test]
fn rollbacks_take_large_values_with_them() {
    let db = db();
    let mut s = db.session();
    ok(&mut s, "CREATE TABLE t (id int PRIMARY KEY, doc text)");
    let (a, b, c) = (noise(1, 20_000), noise(2, 20_000), noise(3, 20_000));
    ok(&mut s, &format!("INSERT INTO t VALUES (1, '{a}')"));
    ok(&mut s, "BEGIN");
    ok(&mut s, &format!("UPDATE t SET doc = '{b}'"));
    ok(&mut s, "ROLLBACK");
    ok(&mut s, "VACUUM t");
    assert_eq!(one(&mut s, "SELECT doc FROM t"), a);

    ok(&mut s, "BEGIN");
    ok(&mut s, "SAVEPOINT x");
    ok(&mut s, &format!("UPDATE t SET doc = '{b}'"));
    ok(&mut s, &format!("INSERT INTO t VALUES (2, '{b}')"));
    ok(&mut s, "ROLLBACK TO x");
    assert_eq!(one(&mut s, "SELECT doc FROM t"), a);
    ok(&mut s, &format!("INSERT INTO t VALUES (2, '{c}')"));
    ok(&mut s, "SAVEPOINT y");
    ok(&mut s, "DELETE FROM t");
    ok(&mut s, "ROLLBACK TO y");
    ok(&mut s, "COMMIT");
    ok(&mut s, "VACUUM t");
    assert_eq!(
        q(&mut s, "SELECT doc FROM t ORDER BY id"),
        rows(&[&[&a], &[&c]])
    );
}

#[test]
fn an_older_snapshot_reads_what_it_sees() {
    let db = db();
    let (mut s, mut old) = (db.session(), db.session());
    ok(
        &mut s,
        "CREATE TABLE t (id int PRIMARY KEY, n int, doc text)",
    );
    let (a, b) = (noise(1, 40_000), noise(2, 40_000));
    ok(
        &mut s,
        &format!("INSERT INTO t VALUES (1, 0, '{a}'), (2, 0, '{b}')"),
    );
    ok(&mut old, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    assert_eq!(one(&mut old, "SELECT count(*) FROM t"), "2");
    // The first version shares its value with the second.
    ok(&mut s, "UPDATE t SET n = 1");
    ok(&mut s, "UPDATE t SET doc = 'gone' WHERE id = 1");
    ok(&mut s, "DELETE FROM t WHERE id = 2");
    ok(&mut s, "VACUUM t");
    assert_eq!(
        q(&mut old, "SELECT n, doc FROM t ORDER BY id"),
        rows(&[&["0", &a], &["0", &b]])
    );
    ok(&mut old, "COMMIT");
    ok(&mut s, "VACUUM t");
    assert_eq!(q(&mut s, "SELECT n, doc FROM t"), rows(&[&["1", "gone"]]));
}

#[test]
fn statements_that_look_twice_read_large_values() {
    let db = db();
    let mut s = db.session();
    ok(
        &mut s,
        "CREATE TABLE p (id int PRIMARY KEY, doc text CHECK (length(doc) <> 7), n int)",
    );
    ok(
        &mut s,
        "CREATE TABLE c (id int, pid int REFERENCES p ON DELETE CASCADE ON UPDATE CASCADE, doc text)",
    );
    let (a, b) = (noise(1, 25_000), noise(2, 25_000));
    ok(&mut s, &format!("INSERT INTO p VALUES (1, '{a}', 0)"));
    ok(&mut s, &format!("INSERT INTO c VALUES (1, 1, '{b}')"));

    // RETURNING, of the old values and the new.
    assert_eq!(
        q(&mut s, "UPDATE p SET n = 1 RETURNING doc, n"),
        rows(&[&[&a, "1"]])
    );
    assert_eq!(
        q(
            &mut s,
            &format!(
                "INSERT INTO p VALUES (1, '{b}', 5) ON CONFLICT (id) DO UPDATE \
                 SET n = length(p.doc || excluded.doc) RETURNING doc, n"
            )
        ),
        rows(&[&[&a, "50000"]])
    );
    // The check sees the value itself.
    ok(&mut s, "UPDATE p SET n = 2");
    let e = fails(&mut s, "UPDATE p SET doc = 'seventh'");
    assert_eq!(e.code, code::CHECK_VIOLATION);

    // A cascade passes the child's value on, then deletes it.
    ok(&mut s, "UPDATE p SET id = 9");
    assert_eq!(chunks(&db, "c"), (count(b.len()), 0));
    assert_eq!(q(&mut s, "SELECT pid, doc FROM c"), rows(&[&["9", &b]]));
    assert_eq!(
        q(&mut s, "SELECT doc FROM p WHERE id = 9 FOR UPDATE"),
        rows(&[&[&a]])
    );
    assert_eq!(q(&mut s, "DELETE FROM p RETURNING doc"), rows(&[&[&a]]));
    assert_eq!(chunks(&db, "c"), (count(b.len()), count(b.len())));
    assert_eq!(q(&mut s, "SELECT * FROM c"), rows(&[]));

    // From one table to another, and through a set operation.
    ok(
        &mut s,
        &format!("INSERT INTO p VALUES (1, '{a}', 0), (2, '{b}', 0)"),
    );
    ok(&mut s, "CREATE TABLE q (id int, doc text)");
    ok(&mut s, "INSERT INTO q SELECT id, doc FROM p");
    ok(&mut s, "DELETE FROM p");
    ok(&mut s, "VACUUM");
    assert_eq!(
        q(
            &mut s,
            "SELECT doc FROM q UNION SELECT doc FROM q ORDER BY 1 DESC"
        )
        .len(),
        2
    );
}

#[test]
fn concurrent_updates_go_on_with_the_newest_version() {
    let db = db();
    let mut s = db.session();
    ok(
        &mut s,
        "CREATE TABLE t (id int PRIMARY KEY, n int, doc text)",
    );
    let (a, b) = (noise(1, 25_000), noise(2, 25_000));
    ok(&mut s, &format!("INSERT INTO t VALUES (1, 0, '{a}')"));
    ok(&mut s, "BEGIN");
    ok(&mut s, &format!("UPDATE t SET doc = '{b}'"));
    let other = {
        let db = db.clone();
        let c = noise(3, 25_000);
        std::thread::spawn(move || -> Result<(), SqlError> {
            let mut s = db.session();
            // Writes its own value, waits, and starts over.
            s.execute(&format!(
                "UPDATE t SET n = length(doc), doc = '{c}' WHERE id = 1"
            ))
            .map(|_| ())
        })
    };
    std::thread::sleep(std::time::Duration::from_millis(200));
    ok(&mut s, "COMMIT");
    other.join().unwrap().unwrap();
    assert_eq!(
        q(&mut s, "SELECT n, doc FROM t"),
        rows(&[&["25000", &noise(3, 25_000)]])
    );
    ok(&mut s, "VACUUM t");
    assert_eq!(one(&mut s, "SELECT doc FROM t"), noise(3, 25_000));
}

#[test]
fn indexes_and_keys_over_values_that_were_moved_out() {
    let db = db();
    let mut s = db.session();
    // Without an index each value may go: with six of them most have to.
    ok(
        &mut s,
        "CREATE TABLE t (id int, a text, b text, c text, d text, e text, f text)",
    );
    let v = |i: u64| noise(i, 1500);
    for i in 0..3 {
        let list: Vec<String> = (0..6).map(|c| format!("'{}'", v(i * 10 + c))).collect();
        ok(
            &mut s,
            &format!("INSERT INTO t VALUES ({i}, {})", list.join(", ")),
        );
    }
    assert!(chunks(&db, "t").0 >= 15);
    for (i, c) in ["a", "b", "c", "d", "e", "f"].iter().enumerate() {
        ok(&mut s, &format!("CREATE UNIQUE INDEX t_{c} ON t ({c})"));
        let key = v(10 + i as u64);
        assert_eq!(
            q(&mut s, &format!("SELECT id FROM t WHERE {c} = '{key}'")),
            rows(&[&["1"]])
        );
        let e = fails(
            &mut s,
            &format!("INSERT INTO t (id, {c}) VALUES (7, '{key}')"),
        );
        assert_eq!(e.code, code::UNIQUE_VIOLATION, "{e}");
    }
    // Referred to by a table whose own values were moved out as well.
    ok(
        &mut s,
        "CREATE TABLE r (id int, a text, b text, c text, d text)",
    );
    ok(&mut s, "INSERT INTO r SELECT id, a, b, c, d FROM t");
    ok(&mut s, "ALTER TABLE r ADD FOREIGN KEY (a) REFERENCES t (a)");
    let e = fails(&mut s, "DELETE FROM t WHERE id = 1");
    assert_eq!(e.code, code::FOREIGN_KEY_VIOLATION, "{e}");
    ok(&mut s, "DELETE FROM r WHERE id = 1");
    ok(&mut s, "DELETE FROM t WHERE id = 1");
    let e = fails(&mut s, "INSERT INTO r (a) VALUES ('nobody')");
    assert_eq!(e.code, code::FOREIGN_KEY_VIOLATION);
    // A partial index looks at other columns too.
    ok(&mut s, "CREATE INDEX t_part ON t (id) WHERE length(b) > 5");
    ok(&mut s, "UPDATE t SET b = 'short' WHERE id = 0");
    assert_eq!(
        q(&mut s, "SELECT id FROM t WHERE length(b) > 5 AND id >= 0"),
        rows(&[&["2"]])
    );
}

#[test]
fn table_changes_carry_large_values_along() {
    let db = db();
    let mut s = db.session();
    ok(&mut s, "CREATE TABLE t (id int)");
    let info = db.lookup_table(table_oid(&db, "t")).unwrap().unwrap();
    assert_eq!(info.toast, None);
    ok(&mut s, "INSERT INTO t VALUES (1)");
    ok(&mut s, "ALTER TABLE t ADD COLUMN doc text");
    let a = noise(1, 30_000);
    ok(&mut s, &format!("UPDATE t SET doc = '{a}'"));
    ok(&mut s, "ALTER TABLE t ALTER COLUMN id TYPE bigint");
    assert_eq!(q(&mut s, "SELECT * FROM t"), rows(&[&["1", &a]]));
    ok(
        &mut s,
        "ALTER TABLE t ALTER COLUMN doc TYPE bytea USING doc::bytea",
    );
    assert_eq!(one(&mut s, "SELECT encode(doc, 'escape') FROM t"), a);
    ok(&mut s, "ALTER TABLE t DROP COLUMN id");
    ok(&mut s, "ALTER TABLE t RENAME TO u");
    assert_eq!(one(&mut s, "SELECT length(doc) FROM u"), "30000");

    ok(&mut s, "BEGIN");
    ok(&mut s, "TRUNCATE u");
    ok(&mut s, "ROLLBACK");
    assert_eq!(one(&mut s, "SELECT length(doc) FROM u"), "30000");
    ok(&mut s, "TRUNCATE u");
    assert_eq!(toast_pages(&db, "u"), 0);
    ok(&mut s, &format!("INSERT INTO u VALUES ('{a}')"));
    assert_eq!(one(&mut s, "SELECT length(doc) FROM u"), "30000");

    let toast = toast_oid(&db, "u");
    ok(&mut s, "DROP TABLE u");
    assert!(db.lookup_table(toast).unwrap().is_none());
    // Statements do not reach chunk tables.
    ok(&mut s, "CREATE TABLE t (doc text)");
    let name = format!("sys_toast_{}", table_oid(&db, "t"));
    assert_eq!(
        fails(&mut s, &format!("SELECT * FROM {name}")).code,
        code::WRONG_OBJECT_TYPE
    );
    fails(&mut s, &format!("DROP TABLE {name}"));
}

#[test]
fn a_table_without_a_chunk_table_gets_one_from_vacuum() {
    let db = db();
    let mut s = db.session();
    // As in a data directory from before: the name is taken, so the table is
    // made without one.
    ok(&mut s, "CREATE TABLE x (id int)");
    let next = table_oid(&db, "x") + 2;
    ok(&mut s, &format!("CREATE TABLE sys_toast_{next} (id int)"));
    ok(&mut s, "CREATE TABLE t (id int, doc text)");
    assert_eq!(table_oid(&db, "t"), next);
    let a = noise(1, 30_000);
    let e = fails(&mut s, &format!("INSERT INTO t VALUES (1, '{a}')"));
    assert_eq!(e.code, code::PROGRAM_LIMIT_EXCEEDED);
    // What can be compressed enough fits all the same.
    ok(&mut s, "INSERT INTO t VALUES (1, repeat('x', 100000))");
    ok(&mut s, "VACUUM t");
    fails(&mut s, &format!("INSERT INTO t VALUES (2, '{a}')"));

    ok(&mut s, &format!("DROP TABLE sys_toast_{next}"));
    ok(&mut s, "VACUUM t");
    ok(&mut s, &format!("INSERT INTO t VALUES (2, '{a}')"));
    assert_eq!(
        q(&mut s, "SELECT length(doc) FROM t ORDER BY id"),
        rows(&[&["100000"], &["30000"]])
    );
}

#[test]
fn a_reader_node_reads_large_values() {
    let (w, r, rdb) = writer_and_reader();
    reader_attached(&w, &r);
    let mut s = w.session();
    ok(&mut s, "CREATE TABLE t (id int PRIMARY KEY, doc text)");
    let (a, b) = (noise(1, 60_000), noise(2, 60_000));
    ok(&mut s, &format!("INSERT INTO t VALUES (1, '{a}')"));
    reader_caught_up(&w, &r);
    let mut old = rdb.session();
    ok(&mut old, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    assert_eq!(one(&mut old, "SELECT doc FROM t"), a);
    ok(&mut s, &format!("UPDATE t SET doc = '{b}'"));
    reader_caught_up(&w, &r);
    assert_eq!(one(&mut old, "SELECT doc FROM t WHERE id = 1"), a);
    let mut new = rdb.session();
    assert_eq!(one(&mut new, "SELECT doc FROM t"), b);
}

#[test]
fn sizes_and_plans_show_large_values() {
    let db = db();
    let mut s = db.session();
    ok(&mut s, "CREATE TABLE t (id int, doc text)");
    ok(
        &mut s,
        &format!(
            "INSERT INTO t VALUES (1, '{}'), (2, 'short')",
            noise(1, 100_000)
        ),
    );
    let size = |s: &mut Session, f: &str| -> i64 {
        one(s, &format!("SELECT {f}('t'::regclass)"))
            .parse()
            .unwrap()
    };
    assert_eq!(size(&mut s, "pg_relation_size"), 8192);
    let table = size(&mut s, "pg_table_size");
    assert!(table > 100_000, "{table}");
    assert_eq!(size(&mut s, "pg_total_relation_size"), table);
    let shown = one(
        &mut s,
        "SELECT large_values_bytes FROM tm_tables WHERE table_name = 't'",
    );
    assert_eq!(shown, (i64::from(toast_pages(&db, "t")) * 8192).to_string());

    // Only the statement that looks at the value reads it.
    let plan = |s: &mut Session, sql: &str| -> String {
        let lines = q(s, &format!("EXPLAIN ANALYZE {sql}"));
        lines.concat().join("\n")
    };
    assert!(plan(&mut s, "SELECT doc FROM t").contains("Large values: 1"));
    assert!(!plan(&mut s, "SELECT id FROM t").contains("Large values"));
    assert!(!plan(&mut s, "SELECT doc FROM t WHERE id = 2").contains("Large values"));
}

#[test]
fn a_value_larger_than_the_statement_may_have_is_not_read() {
    let db = super::spill_tests::db_with(super::spill::Limits {
        statement: 2 << 20,
        ..Default::default()
    });
    let mut s = db.session();
    ok(&mut s, "CREATE TABLE t (id int, doc text)");
    ok(&mut s, "INSERT INTO t VALUES (1, repeat('kelp', 250000))");
    assert_eq!(one(&mut s, "SELECT length(doc) FROM t"), "1000000");
    ok(&mut s, "UPDATE t SET doc = doc || doc");
    ok(&mut s, "UPDATE t SET doc = doc || doc");
    let e = fails(&mut s, "SELECT length(doc) FROM t");
    assert_eq!(e.code, code::OUT_OF_MEMORY, "{e}");
}
