//! Built-in functions against PostgreSQL 18's answers: each expected value
//! was printed by `psql -At` for the same statement.

use super::error::SqlError;
use super::session::Session;
use super::tests::db;

/// The last statement's rows as psql -At prints them, or
/// `!SQLSTATE: message`.
pub(super) fn answer(s: &mut Session, sql: &str) -> String {
    let r: Result<_, SqlError> = s.execute(sql);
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
