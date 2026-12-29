//! Indexes with descending columns.

use super::func_tests::answer;
use super::tests::{db, ok, q, rows};

/// Every range condition gives the rows a sequential scan gives, whatever
/// the order of the index.
#[test]
fn a_descending_index_finds_the_same_rows() {
    let db = db();
    let mut s = db.session();
    let data = "INSERT INTO {t} SELECT 1, 1 UNION ALL VALUES (1, 2), (1, NULL), (2, 1), (2, 5), \
                (2, 9), (3, 0), (3, 5), (NULL, 5), (NULL, NULL), (3, -7), (2, 5)";
    ok(&mut s, "CREATE TABLE plain (a int, b int)");
    ok(&mut s, &data.replace("{t}", "plain"));
    let orders = ["ASC", "DESC", "ASC NULLS FIRST", "DESC NULLS LAST"];
    for (n, (x, y)) in orders
        .iter()
        .flat_map(|x| orders.iter().map(move |y| (x, y)))
        .enumerate()
    {
        let t = format!("t{n}");
        ok(
            &mut s,
            &format!("CREATE TABLE {t} (a int, b int); CREATE INDEX ON {t} (a {x}, b {y})"),
        );
        ok(&mut s, &data.replace("{t}", &t));
        for cond in [
            "a = 2",
            "a > 1",
            "a >= 2",
            "a < 3",
            "a <= 2",
            "a > 1 AND a < 3",
            "a = 2 AND b > 1",
            "a = 2 AND b >= 5",
            "a = 2 AND b < 5",
            "a = 2 AND b <= 5 AND b > 0",
            "a = 3 AND b = 5",
            "a IN (1, 3) AND b < 2",
            "a IN (1, 3) AND b >= 0",
        ] {
            let sql = |t: &str| format!("SELECT a, b FROM {t} WHERE {cond} ORDER BY a, b");
            let plan = q(&mut s, &format!("EXPLAIN {}", sql(&t)));
            assert!(
                plan.iter().any(|r| r[0].contains("Index Scan")),
                "{cond}: {plan:?}"
            );
            assert_eq!(
                answer(&mut s, &sql(&t)),
                answer(&mut s, &sql("plain")),
                "({x}, {y}) {cond}"
            );
        }
    }
}

#[test]
fn a_descending_unique_index_serves_constraints() {
    let db = db();
    let mut s = db.session();
    ok(
        &mut s,
        "CREATE TABLE p (a int, b text); CREATE UNIQUE INDEX p_ab ON p (a DESC, b); \
         CREATE TABLE c (a int, b text, FOREIGN KEY (a, b) REFERENCES p (a, b) ON DELETE CASCADE); \
         CREATE INDEX c_ab ON c (a DESC NULLS LAST, b DESC); \
         INSERT INTO p VALUES (1, 'x'), (2, 'y'); INSERT INTO c VALUES (1, 'x'), (2, 'y'), (2, 'y')",
    );
    assert_eq!(
        answer(&mut s, "INSERT INTO p VALUES (2, 'y')"),
        "!23505: duplicate key value violates unique constraint \"p_ab\""
    );
    assert!(answer(&mut s, "INSERT INTO c VALUES (3, 'x')").starts_with("!23503"));
    ok(
        &mut s,
        "INSERT INTO p VALUES (2, 'y') ON CONFLICT (a, b) DO UPDATE SET b = 'z' WHERE p.b = 'no'",
    );
    ok(&mut s, "DELETE FROM p WHERE a = 2");
    assert_eq!(q(&mut s, "SELECT * FROM c"), rows(&[&["1", "x"]]));
    assert_eq!(
        q(
            &mut s,
            "SELECT index_name, columns FROM tm_indexes WHERE table_name IN ('c', 'p') ORDER BY 1"
        ),
        rows(&[
            &["c_ab", "a DESC NULLS LAST, b DESC"],
            &["p_ab", "a DESC, b"]
        ])
    );
    // The order survives a rewrite of the table.
    ok(&mut s, "ALTER TABLE c ADD COLUMN n int DEFAULT 1");
    ok(&mut s, "ALTER TABLE c DROP COLUMN n");
    assert_eq!(
        q(
            &mut s,
            "SELECT columns FROM tm_indexes WHERE index_name = 'c_ab'"
        ),
        rows(&[&["a DESC NULLS LAST, b DESC"]])
    );
    assert_eq!(q(&mut s, "SELECT b FROM c WHERE a = 1"), rows(&[&["x"]]));
}
