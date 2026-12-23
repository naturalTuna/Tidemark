//! SELECT ... FOR UPDATE between sessions.

use std::time::Duration;

use super::func_tests::answer;
use super::session::Session;
use super::tests::db;

/// `sql` in a session that gives up on a lock soon: what it waits for is
/// held by a session that does nothing meanwhile.
fn blocked(s: &mut Session, sql: &str) {
    s.execute("SET lock_timeout = '50ms'").unwrap();
    let r = answer(s, sql);
    s.execute("RESET lock_timeout").unwrap();
    assert!(r.starts_with("!55P03"), "{sql}: {r}");
}

#[test]
fn a_locked_row_keeps_writers_and_references_away() {
    let db = db();
    let (mut a, mut b) = (db.session(), db.session());
    a.execute(
        "CREATE TABLE p (id INT PRIMARY KEY, u INT UNIQUE, n INT);
         CREATE TABLE c (id INT PRIMARY KEY, p INT REFERENCES p, u INT REFERENCES p (u));
         INSERT INTO p VALUES (1, 10, 0), (2, 20, 0), (3, 30, 0)",
    )
    .unwrap();
    assert_eq!(
        answer(&mut a, "BEGIN; SELECT id FROM p WHERE id = 1 FOR UPDATE"),
        "1"
    );
    blocked(&mut b, "UPDATE p SET n = 1 WHERE id = 1");
    blocked(&mut b, "DELETE FROM p WHERE id = 1");
    blocked(&mut b, "SELECT id FROM p ORDER BY id FOR UPDATE");
    blocked(&mut b, "INSERT INTO c VALUES (1, 1, NULL)");
    blocked(&mut b, "INSERT INTO c VALUES (1, NULL, 10)");
    blocked(
        &mut b,
        "INSERT INTO p VALUES (1) ON CONFLICT (id) DO UPDATE SET n = 5",
    );
    assert_eq!(
        answer(&mut b, "SELECT id FROM p FOR UPDATE NOWAIT"),
        "!55P03: could not obtain lock on row in relation \"p\""
    );
    // Reading and the other rows are free.
    assert_eq!(answer(&mut b, "SELECT n FROM p WHERE id = 1"), "0");
    assert_eq!(
        answer(&mut b, "UPDATE p SET n = 1 WHERE id = 2 RETURNING n"),
        "1"
    );
    assert_eq!(
        answer(
            &mut b,
            "SELECT id FROM p ORDER BY id LIMIT 1 FOR UPDATE SKIP LOCKED"
        ),
        "2"
    );
    // The holder itself may change the row, and lock it again.
    assert_eq!(
        answer(&mut a, "UPDATE p SET n = 7 WHERE id = 1 RETURNING n"),
        "7"
    );
    assert_eq!(
        answer(&mut a, "SELECT n FROM p WHERE id = 1 FOR UPDATE"),
        "7"
    );
    blocked(&mut b, "SELECT id FROM p WHERE id = 1 FOR UPDATE");
    a.execute("COMMIT").unwrap();
    assert_eq!(
        answer(&mut b, "UPDATE p SET n = n + 1 WHERE id = 1 RETURNING n"),
        "8"
    );
    assert_eq!(db.locks().key_locks(), 0);
    assert!(!db.locks().rows_may_be_locked());
}

/// A child row's reference does not lock its parent against updates that
/// keep the key, even while others lock rows.
#[test]
fn a_reference_does_not_block_updates_of_the_parent() {
    let db = db();
    let (mut a, mut b, mut c) = (db.session(), db.session(), db.session());
    a.execute(
        "CREATE TABLE p (id INT PRIMARY KEY, n INT); CREATE TABLE c (p INT REFERENCES p);
         INSERT INTO p VALUES (1, 0), (2, 0)",
    )
    .unwrap();
    c.execute("BEGIN; SELECT * FROM p WHERE id = 2 FOR UPDATE")
        .unwrap();
    a.execute("BEGIN; INSERT INTO c VALUES (1)").unwrap();
    assert_eq!(
        answer(&mut b, "UPDATE p SET n = 1 WHERE id = 1 RETURNING n"),
        "1"
    );
    blocked(&mut b, "SELECT * FROM p WHERE id = 1 FOR UPDATE");
}

/// Runs `sql` in `b` while `a` has changed its row, commits `a` once `b`
/// waits, and returns `b`'s answer.
fn after_commit(a: &mut Session, b: &mut Session, db: &super::Database, sql: &str) -> String {
    std::thread::scope(|s| {
        let h = s.spawn(|| answer(b, sql));
        while !db.locks().snapshot().iter().any(|l| !l.granted) {
            if h.is_finished() {
                panic!("did not wait: {}", h.join().unwrap());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        a.execute("COMMIT").unwrap();
        h.join().unwrap()
    })
}

#[test]
fn a_changed_row_is_locked_in_its_newest_version() {
    let db = db();
    let (mut a, mut b) = (db.session(), db.session());
    a.execute("CREATE TABLE t (id INT PRIMARY KEY, n INT); INSERT INTO t VALUES (1, 1), (2, 2)")
        .unwrap();
    let sql = "SELECT id, n * 10 FROM t WHERE n < 5 ORDER BY id FOR UPDATE";
    a.execute("BEGIN; UPDATE t SET n = 3 WHERE id = 1").unwrap();
    assert_eq!(after_commit(&mut a, &mut b, &db, sql), "1|30\n2|20");
    // No longer matching; its key changed; deleted.
    a.execute("BEGIN; UPDATE t SET n = 9 WHERE id = 1").unwrap();
    assert_eq!(after_commit(&mut a, &mut b, &db, sql), "2|20");
    a.execute("BEGIN; UPDATE t SET id = 5 WHERE id = 2")
        .unwrap();
    assert_eq!(after_commit(&mut a, &mut b, &db, sql), "5|20");
    a.execute("BEGIN; DELETE FROM t WHERE id = 5").unwrap();
    assert_eq!(after_commit(&mut a, &mut b, &db, sql), "");
    // A snapshot transaction may not follow the row.
    a.execute("INSERT INTO t VALUES (6, 1)").unwrap();
    a.execute("BEGIN; UPDATE t SET n = 2 WHERE id = 6").unwrap();
    b.execute("BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT 1")
        .unwrap();
    assert!(after_commit(&mut a, &mut b, &db, sql).starts_with("!40001"));
}

/// Workers taking jobs from a queue: each job is done once, though they
/// never wait for each other.
#[test]
fn skip_locked_hands_out_each_job_once() {
    const JOBS: usize = 120;
    let db = db();
    let mut s = db.session();
    s.execute("CREATE TABLE q (id INT PRIMARY KEY, done INT DEFAULT 0)")
        .unwrap();
    for i in 0..JOBS {
        s.execute(&format!("INSERT INTO q VALUES ({i})")).unwrap();
    }
    let mut taken: Vec<String> = std::thread::scope(|sc| {
        let hs: Vec<_> = (0..4)
            .map(|_| {
                sc.spawn(|| {
                    let mut s = db.session();
                    let mut mine = Vec::new();
                    loop {
                        let r = answer(
                            &mut s,
                            "UPDATE q SET done = done + 1 WHERE id IN
                               (SELECT id FROM q WHERE done = 0 ORDER BY id LIMIT 1
                                FOR UPDATE SKIP LOCKED) RETURNING id",
                        );
                        if r.is_empty() {
                            // None free: finished, or the last ones are
                            // being taken.
                            if answer(&mut s, "SELECT count(*) FROM q WHERE done = 0") == "0" {
                                return mine;
                            }
                            continue;
                        }
                        mine.push(r);
                    }
                })
            })
            .collect();
        hs.into_iter().flat_map(|h| h.join().unwrap()).collect()
    });
    assert_eq!(taken.len(), JOBS);
    taken.sort();
    taken.dedup();
    assert_eq!(taken.len(), JOBS);
    assert_eq!(answer(&mut s, "SELECT min(done), max(done) FROM q"), "1|1");
}

/// Reading a value FOR UPDATE and writing it back loses no update, also
/// against plain UPDATEs that find no lockers at first.
#[test]
fn read_modify_write_loses_nothing() {
    const ROUNDS: usize = 60;
    let db = db();
    db.session()
        .execute("CREATE TABLE t (id INT PRIMARY KEY, n INT); INSERT INTO t VALUES (1, 0)")
        .unwrap();
    std::thread::scope(|sc| {
        for k in 0..4 {
            let db = &db;
            sc.spawn(move || {
                let mut s = db.session();
                for _ in 0..ROUNDS {
                    if k % 2 == 0 {
                        s.execute("UPDATE t SET n = n + 1").unwrap();
                        continue;
                    }
                    let n: i32 = answer(&mut s, "BEGIN; SELECT n FROM t FOR UPDATE")
                        .parse()
                        .unwrap();
                    s.execute(&format!("UPDATE t SET n = {}; COMMIT", n + 1))
                        .unwrap();
                }
            });
        }
    });
    assert_eq!(
        answer(&mut db.session(), "SELECT n FROM t"),
        (4 * ROUNDS).to_string()
    );
    assert_eq!(db.locks().key_locks(), 0);
}
