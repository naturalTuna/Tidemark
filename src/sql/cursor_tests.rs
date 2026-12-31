//! Cursors: the answers are PostgreSQL 18.3's, but for cursors declared
//! without SCROLL, which only go forward here whatever their plan.

use super::func_tests::answer;
use super::tests::db;

/// As [`answer`], but the command tag for MOVE.
fn told(s: &mut super::Session, sql: &str) -> String {
    match sql.starts_with("move") {
        true => match s.execute(sql) {
            Ok(r) => r[0].tag.clone(),
            Err(e) => format!("!{}: {}", e.code, e.message),
        },
        false => answer(s, sql),
    }
}

#[test]
fn cursors_answer_as_postgres() {
    let db = db();
    let mut s = db.session();
    s.execute("create table t(a int primary key, b text); insert into t select g, 'r'||g from generate_series(1,10) g")
        .unwrap();
    let cases = [
        (
            "declare c cursor for select 1",
            "!25P01: DECLARE CURSOR can only be used in transaction blocks",
        ),
        ("fetch 1 from c", "!34000: cursor \"c\" does not exist"),
        ("begin", ""),
        ("declare c scroll cursor for select a from t order by a", ""),
        ("fetch c", "1"),
        ("fetch next from c", "2"),
        ("fetch 3 c", "3\n4\n5"),
        ("fetch from c", "6"),
        ("fetch prior from c", "5"),
        ("fetch backward 2 from c", "4\n3"),
        ("fetch -1 in c", "2"),
        ("fetch 0 from c", "2"),
        ("fetch relative 0 from c", "2"),
        ("fetch relative 3 from c", "5"),
        ("fetch relative -2 from c", "3"),
        ("fetch absolute 5 from c", "5"),
        ("fetch absolute -2 from c", "9"),
        ("fetch absolute 0 from c", ""),
        ("fetch prior from c", ""),
        ("fetch next from c", "1"),
        ("fetch first from c", "1"),
        ("fetch last from c", "10"),
        ("fetch next from c", ""),
        ("fetch next from c", ""),
        ("fetch prior from c", "10"),
        ("fetch forward all in c", ""),
        ("fetch relative 0 from c", ""),
        ("fetch backward all from c", "10\n9\n8\n7\n6\n5\n4\n3\n2\n1"),
        ("fetch relative 0 from c", ""),
        ("fetch absolute 100 from c", ""),
        ("fetch prior from c", "10"),
        ("fetch absolute -100 from c", ""),
        ("fetch next from c", "1"),
        ("move 3 from c", "MOVE 3"),
        ("fetch from c", "5"),
        ("move forward 2 in c", "MOVE 2"),
        ("fetch 1 from c", "8"),
        ("move backward 1 from c", "MOVE 1"),
        ("fetch 0 from c", "7"),
        ("move absolute 2 c", "MOVE 1"),
        ("fetch 1 from c", "3"),
        ("move all from c", "MOVE 7"),
        ("move backward all in c", "MOVE 10"),
        ("fetch all from c", "1\n2\n3\n4\n5\n6\n7\n8\n9\n10"),
        ("close c", ""),
        ("close c", "!34000: cursor \"c\" does not exist"),
        ("rollback", ""),
        ("begin", ""),
        (
            "declare \"My C\" no scroll cursor for select a, b from t where a < 5 order by a",
            "",
        ),
        ("fetch 2 from \"My C\"", "1|r1\n2|r2"),
        ("fetch my", "!34000: cursor \"my\" does not exist"),
        ("rollback", ""),
        ("begin", ""),
        (
            "declare c no scroll cursor for select a from t order by a",
            "",
        ),
        (
            "fetch backward 1 from c",
            "!55000: cursor can only scan forward",
        ),
        (
            "fetch 2 from c",
            "!25P02: current transaction is aborted, commands ignored until end of transaction block",
        ),
        (
            "fetch prior from c",
            "!25P02: current transaction is aborted, commands ignored until end of transaction block",
        ),
        ("rollback", ""),
        ("begin", ""),
        (
            "declare c no scroll cursor for select a from t order by a",
            "",
        ),
        ("fetch absolute 3 from c", "3"),
        ("fetch absolute 4 from c", "4"),
        ("fetch absolute 6 from c", "6"),
        ("fetch relative 2 from c", "8"),
        (
            "fetch absolute 2 from c",
            "!55000: cursor can only scan forward",
        ),
        ("rollback", ""),
        ("begin", ""),
        (
            "declare c no scroll cursor for select a from t order by a",
            "",
        ),
        ("fetch all from c", "1\n2\n3\n4\n5\n6\n7\n8\n9\n10"),
        ("fetch next from c", ""),
        ("fetch 0 from c", ""),
        (
            "fetch absolute 0 from c",
            "!55000: cursor can only scan forward",
        ),
        ("rollback", ""),
        ("begin", ""),
        (
            "declare c no scroll cursor for select a from t order by a",
            "",
        ),
        ("fetch last from c", "!55000: cursor can only scan forward"),
        ("rollback", ""),
        ("begin", ""),
        (
            "declare c no scroll cursor for select a from t order by a",
            "",
        ),
        ("fetch 1 from c", "1"),
        ("fetch 0 from c", "!55000: cursor can only scan forward"),
        ("rollback", ""),
        ("begin", ""),
        ("declare c cursor for select 1", ""),
        (
            "declare c cursor for select 2",
            "!42P03: cursor \"c\" already exists",
        ),
        ("rollback", ""),
        ("begin", ""),
        ("declare c cursor for select a from t order by a", ""),
        ("delete from t where a > 3", ""),
        ("insert into t values (0,'z')", ""),
        ("fetch all from c", "1\n2\n3\n4\n5\n6\n7\n8\n9\n10"),
        ("select count(*) from t", "4"),
        ("rollback", ""),
        ("begin", ""),
        (
            "declare c cursor with hold for select a from t order by a",
            "",
        ),
        ("fetch 2 from c", "1\n2"),
        ("commit", ""),
        ("fetch 2 from c", "3\n4"),
        ("begin", ""),
        ("fetch 2 from c", "5\n6"),
        ("rollback", ""),
        ("fetch 2 from c", "7\n8"),
        (
            "declare d scroll cursor with hold for select a from t where a > 7 order by a",
            "",
        ),
        ("fetch all from d", "8\n9\n10"),
        ("fetch first from d", "8"),
        (
            "select name, is_holdable, is_binary, is_scrollable from pg_cursors order by name",
            "c|t|f|f\nd|t|f|t",
        ),
        ("close all", ""),
        ("fetch 1 from c", "!34000: cursor \"c\" does not exist"),
        ("begin", ""),
        ("declare c cursor with hold for select 1", ""),
        ("rollback", ""),
        ("fetch 1 from c", "!34000: cursor \"c\" does not exist"),
        ("begin", ""),
        ("declare c0 cursor for select a from t order by a", ""),
        ("savepoint s", ""),
        ("declare c1 cursor for select a from t order by a", ""),
        ("fetch 2 from c0", "1\n2"),
        ("rollback to s", ""),
        ("fetch 1 from c0", "3"),
        ("fetch 1 from c1", "!34000: cursor \"c1\" does not exist"),
        ("rollback", ""),
        ("begin", ""),
        ("savepoint s", ""),
        ("declare c1 cursor for select a from t order by a", ""),
        ("release s", ""),
        ("fetch 2 from c1", "1\n2"),
        ("rollback", ""),
        ("begin", ""),
        ("savepoint s", ""),
        ("savepoint s2", ""),
        ("declare c1 cursor for select a from t order by a", ""),
        ("release s2", ""),
        ("rollback to s", ""),
        ("fetch 2 from c1", "!34000: cursor \"c1\" does not exist"),
        ("rollback", ""),
        ("begin", ""),
        ("declare c cursor for select 10/(3-a) from t", ""),
        ("fetch 2 from c", "5\n10"),
        ("fetch 1 from c", "!22012: division by zero"),
        ("rollback", ""),
        ("begin", ""),
        (
            "declare c cursor with hold for select 10/(3-a) from t order by a",
            "",
        ),
        ("commit", "!22012: division by zero"),
        ("fetch 1 from c", "!34000: cursor \"c\" does not exist"),
        ("begin", ""),
        (
            "declare c scroll cursor for select a from t for update",
            "!0A000: DECLARE SCROLL CURSOR ... FOR UPDATE is not supported",
        ),
        ("rollback", ""),
        ("begin", ""),
        (
            "declare c cursor with hold for select a from t for update",
            "!0A000: DECLARE CURSOR WITH HOLD ... FOR UPDATE is not supported",
        ),
        ("rollback", ""),
        ("begin", ""),
        (
            "declare c cursor for select a from t order by a for update",
            "",
        ),
        ("fetch 2 from c", "1\n2"),
        ("rollback", ""),
        ("begin", ""),
        ("declare c cursor for values (1),(2)", ""),
        ("fetch forward from c", "1"),
        ("fetch forward 1 from c", "2"),
        ("rollback", ""),
        ("begin", ""),
        (
            "declare c cursor for with x as (select 1 as q) select * from x",
            "",
        ),
        ("fetch all c", "1"),
        ("rollback", ""),
        ("begin", ""),
        (
            "declare c scroll cursor for select a from t where a > 100",
            "",
        ),
        ("fetch 1 from c", ""),
        ("fetch prior from c", ""),
        ("fetch last from c", ""),
        ("fetch absolute 1 from c", ""),
        ("move 5 from c", "MOVE 0"),
        ("rollback", ""),
    ];
    let wrong: Vec<String> = cases
        .iter()
        .filter_map(|(sql, want)| {
            let got = told(&mut s, sql);
            (got != *want).then(|| format!("{sql}\n  got:  {got:?}\n  want: {want:?}"))
        })
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// An open cursor keeps its rows from VACUUM, from later statements of its
/// transaction, and from changes to the relation.
#[test]
fn an_open_cursor_sees_the_rows_of_its_declare() {
    let db = db();
    let (mut s, mut other) = (db.session(), db.session());
    s.execute("create table t(a int, b text); insert into t select g, repeat('x', 500) from generate_series(1, 2000) g")
        .unwrap();
    s.execute("begin; declare c cursor for select a from t; fetch 10 from c")
        .unwrap();
    other.execute("delete from t where a > 5").unwrap();
    other.execute("vacuum t").unwrap();
    other
        .execute("insert into t select -g, repeat('y', 500) from generate_series(1, 2000) g")
        .unwrap();
    assert_eq!(answer(&mut s, "select count(*) from t where a > 0"), "5");
    assert_eq!(answer(&mut s, "fetch 2 from c"), "11\n12");
    s.execute("move 1000 from c; truncate t").unwrap();
    let rest = answer(&mut s, "fetch all from c");
    assert_eq!(rest.lines().count(), 988);
    assert_eq!(rest.lines().last(), Some("2000"));
    s.execute("commit").unwrap();
    assert_eq!(
        told(&mut s, "fetch 1 from c"),
        "!34000: cursor \"c\" does not exist"
    );
}

#[test]
fn a_reader_has_cursors() {
    let (w, r, db) = super::tests::writer_and_reader();
    w.session()
        .execute("create table t(a int); insert into t select generate_series(1, 5)")
        .unwrap();
    super::tests::reader_attached(&w, &r);
    let mut s = db.session();
    s.execute("begin; declare c cursor with hold for select a from t; fetch 2 from c; commit")
        .unwrap();
    assert_eq!(answer(&mut s, "fetch all from c"), "3\n4\n5");
}

#[test]
fn describe_gives_the_columns_of_a_cursor() {
    let db = db();
    let mut s = db.session();
    s.execute("begin; declare c cursor for select 1 as one, 'x' as x")
        .unwrap();
    let of = |s: &mut super::Session, sql: &str| -> Option<Vec<String>> {
        let stmts = s.parse_statements(sql).unwrap();
        let cols = s.describe(&stmts[0]).unwrap();
        cols.map(|c| c.into_iter().map(|c| c.name).collect())
    };
    let names = Some(vec!["one".to_owned(), "x".to_owned()]);
    assert_eq!(of(&mut s, "fetch 1 from c"), names);
    assert_eq!(of(&mut s, "move 1 from c"), None);
    assert_eq!(s.cursor_columns("c").map(|c| c.len()), Some(2));
    assert!(s.cursor_columns("d").is_none());
}
