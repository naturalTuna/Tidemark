use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

use bytes::Bytes;

use super::Session;
use super::binder::CopySource;
use super::error::{Result, SqlError, code};
use super::tests::{db, fails, ok, q, rows};

/// A client sending COPY data in fixed pieces.
#[derive(Debug, Default)]
struct Client {
    pieces: RefCell<VecDeque<Result<Bytes>>>,
    started: Cell<Option<usize>>,
}

impl Client {
    fn sending(pieces: &[&str]) -> Self {
        let c = Self::default();
        for p in pieces {
            c.pieces
                .borrow_mut()
                .push_back(Ok(Bytes::copy_from_slice(p.as_bytes())));
        }
        c
    }
}

impl CopySource for Client {
    fn start(&self, columns: usize) -> Result<()> {
        self.started.set(Some(columns));
        Ok(())
    }

    fn read(&self) -> Result<Option<Bytes>> {
        self.pieces.borrow_mut().pop_front().transpose()
    }
}

fn copy_in(s: &mut Session, sql: &str, client: &Client) -> Result<String> {
    let stmt = s.parse_statements(sql)?.remove(0);
    s.run_with_input(&stmt, client).map(|r| r.tag)
}

#[test]
fn copy_from_text_inline_with_defaults_and_nulls() {
    let db = db();
    let mut s = db.session();
    ok(
        &mut s,
        "CREATE TABLE t (id int PRIMARY KEY, name text, n numeric(5,2) DEFAULT 1.5)",
    );
    assert_eq!(
        ok(
            &mut s,
            "COPY t (id, name) FROM STDIN;\n1\tone\n2\t\\N\n3\ttab\\there\n\\.\n"
        ),
        "COPY 3"
    );
    assert_eq!(
        q(&mut s, "SELECT id, name, n FROM t ORDER BY id"),
        rows(&[
            &["1", "one", "1.50"],
            &["2", "NULL", "1.50"],
            &["3", "tab\there", "1.50"]
        ])
    );
}

#[test]
fn copy_from_a_client_in_pieces_with_csv() {
    let db = db();
    let mut s = db.session();
    ok(
        &mut s,
        "CREATE TABLE t (id int, note varchar(10), x float8)",
    );
    let c = Client::sending(&[
        "id,note,x\n1,\"a,b\",2.5\n2,",
        ",\n3,\"say \"\"hi\"\"\",1e3",
    ]);
    assert_eq!(
        copy_in(&mut s, "COPY t FROM STDIN WITH (FORMAT csv, HEADER)", &c).unwrap(),
        "COPY 3"
    );
    assert_eq!(c.started.get(), Some(3));
    assert_eq!(
        q(&mut s, "SELECT id, note, x FROM t ORDER BY id"),
        rows(&[
            &["1", "a,b", "2.5"],
            &["2", "NULL", "NULL"],
            &["3", "say \"hi\"", "1000"]
        ])
    );
}

#[test]
fn copy_from_errors_name_the_line_and_roll_back() {
    let db = db();
    let mut s = db.session();
    ok(
        &mut s,
        "CREATE TABLE t (id int PRIMARY KEY, name text NOT NULL)",
    );
    let e = fails(&mut s, "COPY t FROM STDIN;\n1\ta\n2x\tb\n\\.\n");
    assert_eq!(e.code, code::INVALID_TEXT_REPRESENTATION);
    assert_eq!(
        e.context.as_deref(),
        Some("COPY t, line 2, column id: \"2x\"")
    );
    let e = fails(&mut s, "COPY t FROM STDIN;\n1\n\\.\n");
    assert_eq!(
        (e.code, e.message.as_str(), e.context.as_deref()),
        (
            code::BAD_COPY_FILE_FORMAT,
            "missing data for column \"name\"",
            Some("COPY t, line 1")
        )
    );
    let e = fails(&mut s, "COPY t FROM STDIN;\n1\ta\tb\n\\.\n");
    assert_eq!(e.message, "extra data after last expected column");
    let e = fails(&mut s, "COPY t FROM STDIN;\n1\ta\n1\tb\n\\.\n");
    assert_eq!(e.code, code::UNIQUE_VIOLATION);
    assert_eq!(e.context.as_deref(), Some("COPY t, line 2"));
    let e = fails(&mut s, "COPY t FROM STDIN;\n3\t\\N\n\\.\n");
    assert_eq!(e.code, code::NOT_NULL_VIOLATION);
    // Nothing of the failed COPYs stays.
    assert_eq!(q(&mut s, "SELECT count(*) FROM t"), rows(&[&["0"]]));

    // The client giving up fails the COPY, also inside a block.
    ok(&mut s, "BEGIN");
    let c = Client::sending(&["1\ta\n"]);
    c.pieces.borrow_mut().push_back(Err(SqlError::new(
        code::QUERY_CANCELED,
        "COPY from stdin failed: no",
    )));
    let e = copy_in(&mut s, "COPY t FROM STDIN", &c).unwrap_err();
    assert_eq!(e.code, code::QUERY_CANCELED);
    assert_eq!(
        fails(&mut s, "SELECT 1").code,
        code::IN_FAILED_SQL_TRANSACTION
    );
    ok(&mut s, "ROLLBACK");
}

#[test]
fn copy_from_inside_a_block_and_unsupported_forms() {
    let db = db();
    let mut s = db.session();
    ok(&mut s, "CREATE TABLE t (id int, name text)");
    ok(&mut s, "BEGIN");
    let c = Client::sending(&["1\tx\n", "2\ty\n"]);
    assert_eq!(
        copy_in(&mut s, "COPY public.t FROM STDIN", &c).unwrap(),
        "COPY 2"
    );
    assert_eq!(q(&mut s, "SELECT count(*) FROM t"), rows(&[&["2"]]));
    ok(&mut s, "ROLLBACK");
    assert_eq!(q(&mut s, "SELECT count(*) FROM t"), rows(&[&["0"]]));

    let e = fails(&mut s, "COPY t (nope) FROM STDIN");
    assert_eq!(e.code, code::UNDEFINED_COLUMN);
    let e = fails(&mut s, "COPY t FROM PROGRAM 'cat'");
    assert_eq!(e.code, code::FEATURE_NOT_SUPPORTED);
    let e = fails(&mut s, "COPY t FROM STDIN WITH (FORMAT binary)");
    assert_eq!(e.code, code::FEATURE_NOT_SUPPORTED);
    // Without a client to send data.
    let e = fails(&mut s, "COPY t FROM STDIN");
    assert_eq!(e.code, code::FEATURE_NOT_SUPPORTED);
    let e = fails(&mut s, "COPY sys_class FROM STDIN;\n\\.\n");
    assert_eq!(e.code, code::INSUFFICIENT_PRIVILEGE);
}

fn copy_out(s: &mut Session, sql: &str) -> (String, String) {
    let r = s
        .execute(sql)
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
        .pop()
        .unwrap();
    let c = r.copy_out.expect("COPY output");
    let mut text = Vec::new();
    c.for_each_line(|l| {
        text.extend_from_slice(l);
        Ok::<_, SqlError>(())
    })
    .unwrap();
    (r.tag, String::from_utf8(text).unwrap())
}

#[test]
fn copy_to_stdout_from_tables_and_queries() {
    let db = db();
    let mut s = db.session();
    ok(&mut s, "CREATE TABLE t (id int, name text, x numeric)");
    ok(
        &mut s,
        "INSERT INTO t VALUES (1, 'a\tb', 1.50), (2, NULL, NULL), (3, 'q\"x,y', 0)",
    );
    assert_eq!(
        copy_out(&mut s, "COPY t TO STDOUT"),
        (
            "COPY 3".to_owned(),
            "1\ta\\tb\t1.50\n2\t\\N\t\\N\n3\tq\"x,y\t0\n".to_owned()
        )
    );
    assert_eq!(
        copy_out(
            &mut s,
            "COPY public.t (name, id) TO STDOUT WITH (FORMAT csv, HEADER)"
        )
        .1,
        "name,id\na\tb,1\n,2\n\"q\"\"x,y\",3\n"
    );
    assert_eq!(
        copy_out(
            &mut s,
            "COPY (SELECT id * 10 AS ten FROM t WHERE id > 1 ORDER BY id DESC) TO STDOUT"
        ),
        ("COPY 2".to_owned(), "30\n20\n".to_owned())
    );

    // What COPY TO writes, COPY FROM reads back.
    ok(&mut s, "CREATE TABLE u (id int, name text, x numeric)");
    for format in ["text", "csv"] {
        ok(&mut s, "DELETE FROM u");
        let (_, data) = copy_out(&mut s, &format!("COPY t TO STDOUT (FORMAT {format})"));
        assert_eq!(
            ok(
                &mut s,
                &format!("COPY u FROM STDIN (FORMAT {format});\n{data}\\.\n")
            ),
            "COPY 3"
        );
        assert_eq!(
            q(&mut s, "SELECT * FROM u ORDER BY id"),
            q(&mut s, "SELECT * FROM t ORDER BY id")
        );
    }

    assert_eq!(
        fails(&mut s, "COPY nope TO STDOUT").code,
        code::UNDEFINED_TABLE
    );
    assert_eq!(
        fails(&mut s, "COPY t (nope) TO STDOUT").code,
        code::UNDEFINED_COLUMN
    );
}

#[test]
fn copy_with_server_files_needs_a_superuser() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.csv");
    let p = path.display();
    let db = db();
    let mut s = db.session();
    ok(&mut s, "CREATE TABLE t (id int, name text)");
    ok(&mut s, "INSERT INTO t VALUES (1, 'one'), (2, NULL)");
    assert_eq!(ok(&mut s, &format!("COPY t TO '{p}' CSV HEADER")), "COPY 2");
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "id,name\n1,one\n2,\n"
    );
    assert_eq!(
        ok(&mut s, &format!("COPY t FROM '{p}' CSV HEADER")),
        "COPY 2"
    );
    assert_eq!(q(&mut s, "SELECT count(*) FROM t"), rows(&[&["4"]]));

    let missing = dir.path().join("none");
    let e = fails(&mut s, &format!("COPY t FROM '{}'", missing.display()));
    assert_eq!(e.code, code::UNDEFINED_FILE);
    assert!(
        e.message
            .ends_with("for reading: No such file or directory"),
        "{}",
        e.message
    );
    assert_eq!(
        fails(&mut s, "COPY t TO 'rel.txt'").code,
        code::INVALID_NAME
    );

    ok(&mut s, "CREATE USER bob");
    let mut bob = db.session();
    bob.set_identity("bob", "tidemark");
    ok(&mut s, "GRANT SELECT, INSERT ON t TO bob");
    for sql in [format!("COPY t TO '{p}'"), format!("COPY t FROM '{p}'")] {
        assert_eq!(fails(&mut bob, &sql).code, code::INSUFFICIENT_PRIVILEGE);
    }
    // STDIN and STDOUT need only the table's privileges.
    assert_eq!(ok(&mut bob, "COPY t FROM STDIN;\n5\tfive\n\\.\n"), "COPY 1");
}
