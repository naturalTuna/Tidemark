//! The server with a real psql (libpq): SCRAM-SHA-256 login, simple and
//! extended protocol, role management, SHOW TABLES/DESCRIBE, COPY FROM
//! STDIN and TO STDOUT, cancel (Ctrl-C), ON_ERROR_ROLLBACK savepoints, and
//! SCRAM-SHA-256-PLUS channel binding over TLS (needs a psql built with
//! OpenSSL). Ignored by default:
//! run with the path of a PostgreSQL 18 psql, e.g.
//! `TIDEMARK_PSQL=$HOME/pg18/bin/psql cargo test --test psql -- --ignored`.

mod common;

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const SCRIPT: &str = r"
CREATE TABLE acct (id int PRIMARY KEY, owner text NOT NULL, bal int CHECK (bal >= 0));
INSERT INTO acct VALUES (1, 'kim', 100), (2, 'lee', 50);
UPDATE acct SET bal = bal - 70 WHERE id = 2;
SELECT id, owner, bal + $1 AS more FROM acct WHERE id >= $2 ORDER BY id \bind 1000 1 \g
SELECT owner FROM acct WHERE id = $1 \parse q1
\bind_named q1 2 \g
SELECT current_user, current_database();
CREATE USER bob PASSWORD 'b0b-secret';
SHOW TABLES;
DESCRIBE acct;
SELECT constraint_name, definition FROM tm_constraints ORDER BY 1 \bind \g
";

/// COPY FROM STDIN through psql: data lines follow the statement; the
/// second COPY fails on its second line and loads nothing.
const COPY_SCRIPT: &str = "COPY acct FROM STDIN;
3\tpark\t30
4\tchoi\t\\N
\\.
COPY acct (id, owner) FROM STDIN WITH (FORMAT csv);
5,\"jung, jr\"
5,dup
\\.
SELECT count(*) FROM acct;
COPY (SELECT id, owner, bal FROM acct ORDER BY id) TO STDOUT WITH (FORMAT csv, HEADER);
";

/// Runs `script` through psql as `user` with `password`, connecting with
/// `db` (a database name or a conninfo string); returns the non-empty
/// stdout lines and stderr.
fn run_psql(
    psql: &str,
    port: &str,
    user: &str,
    password: &str,
    db: &str,
    script: &str,
) -> (Vec<String>, String) {
    let mut child = Command::new(psql)
        .args([
            "-X",
            "-A",
            "-t",
            "-h",
            "127.0.0.1",
            "-p",
            port,
            "-U",
            user,
            "-d",
            db,
            "-w",
        ])
        .env("PGPASSWORD", password)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(script.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let lines = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect();
    (lines, String::from_utf8_lossy(&out.stderr).into_owned())
}

fn psql_path() -> String {
    let Ok(psql) = std::env::var("TIDEMARK_PSQL") else {
        panic!("set TIDEMARK_PSQL to a psql binary");
    };
    psql
}

/// Creates a cluster in `data` whose bootstrap superuser `alice` logs in
/// with SCRAM-SHA-256 everywhere.
fn initdb(data: &Path) {
    let pwfile = data.with_extension("pw");
    std::fs::write(&pwfile, "al1ce-secret\n").unwrap();
    assert!(
        Command::new(env!("CARGO_BIN_EXE_tidemark"))
            .args([
                "initdb",
                "-U",
                "alice",
                "--auth",
                "scram-sha-256",
                "--pwfile"
            ])
            .arg(&pwfile)
            .arg("-D")
            .arg(data)
            .status()
            .unwrap()
            .success()
    );
}

/// Starts the server on a free loopback port with the extra `-c`
/// settings and waits until it accepts connections.
fn start_server(data: &Path, settings: &[&str]) -> (Child, String) {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
        .to_string();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tidemark"));
    cmd.args(["server", "-D"]).arg(data).args([
        "-c",
        &format!("port={port}"),
        "-c",
        "listen_addresses=127.0.0.1",
    ]);
    for setting in settings {
        cmd.args(["-c", setting]);
    }
    let server = cmd.stderr(Stdio::null()).spawn().unwrap();
    let deadline = Instant::now() + common::DEADLINE;
    while std::net::TcpStream::connect(format!("127.0.0.1:{port}")).is_err() {
        assert!(Instant::now() < deadline, "server did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    (server, port)
}

fn stop_server(mut server: Child) {
    let _ = Command::new("kill")
        .args(["-TERM", &server.id().to_string()])
        .status();
    assert!(server.wait().unwrap().success());
}

#[test]
#[ignore = "needs TIDEMARK_PSQL"]
fn psql_session() {
    let psql = psql_path();
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let data = dir.path().join("data");
    initdb(&data);
    let (server, port) = start_server(&data, &[]);
    let (alice, alice_err) = run_psql(
        &psql,
        &port,
        "alice",
        "al1ce-secret",
        "shop",
        &format!("{SCRIPT}{COPY_SCRIPT}"),
    );
    let (bob, bob_err) = run_psql(
        &psql,
        &port,
        "bob",
        "b0b-secret",
        "shop",
        "SELECT current_user, owner FROM acct ORDER BY id;\nDROP ROLE alice;\n",
    );
    let (_, wrong_err) = run_psql(&psql, &port, "bob", "wrong", "shop", "SELECT 1;\n");
    let (_, ghost_err) = run_psql(&psql, &port, "ghost", "wrong", "shop", "SELECT 1;\n");
    // Ctrl-C: psql sends a cancel request on a new connection.
    let started = Instant::now();
    let sleeper = Command::new(&psql)
        .args([
            "-X",
            "-h",
            "127.0.0.1",
            "-p",
            &port,
            "-U",
            "bob",
            "-d",
            "shop",
        ])
        .args(["-c", "SELECT pg_sleep(600)"])
        .env("PGPASSWORD", "b0b-secret")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(1000));
    let _ = Command::new("kill")
        .args(["-INT", &sleeper.id().to_string()])
        .status();
    let canceled = sleeper.wait_with_output().unwrap();
    let cancel_err = String::from_utf8_lossy(&canceled.stderr).into_owned();
    assert!(started.elapsed() < Duration::from_secs(300), "not canceled");
    stop_server(server);
    assert!(
        cancel_err.contains("ERROR:  canceling statement due to user request"),
        "{cancel_err}"
    );
    assert_eq!(
        alice,
        [
            "CREATE TABLE",
            "INSERT 0 2",
            "1|kim|1100",
            "2|lee|1050",
            "lee",
            "alice|shop",
            "CREATE ROLE",
            "acct",
            "id|integer|t|",
            "owner|text|t|",
            "bal|integer|f|",
            "acct_bal_check|CHECK (bal >= 0)",
            "acct_pkey|PRIMARY KEY (id)",
            "COPY 2",
            "4",
            "id,owner,bal",
            "1,kim,100",
            "2,lee,50",
            "3,park,30",
            "4,choi,"
        ],
        "stderr: {alice_err}"
    );
    assert!(
        alice_err.contains("violates check constraint \"acct_bal_check\""),
        "{alice_err}"
    );
    assert!(
        alice_err.contains("duplicate key value violates unique constraint")
            && alice_err.contains("CONTEXT:  COPY acct, line 2"),
        "{alice_err}"
    );
    assert_eq!(
        bob,
        ["bob|kim", "bob|lee", "bob|park", "bob|choi"],
        "stderr: {bob_err}"
    );
    assert!(
        bob_err.contains("permission denied to drop role"),
        "{bob_err}"
    );
    // A wrong password and an unknown user fail the same way.
    for err in [wrong_err, ghost_err] {
        assert!(
            err.contains("password authentication failed for user"),
            "{err}"
        );
    }
}

/// libpq's `channel_binding=require` against the server's
/// tls-server-end-point binding: the hash follows the certificate's
/// signature (SHA-256 for RSA, SHA-384 for P-384), and an Ed25519
/// certificate offers no -PLUS, so libpq refuses `require` but `prefer`
/// logs in with plain SCRAM-SHA-256.
#[test]
#[ignore = "needs TIDEMARK_PSQL built with OpenSSL"]
fn psql_channel_binding() {
    let psql = psql_path();
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let data = dir.path().join("data");
    initdb(&data);
    let ssl_row = "SELECT ssl, version FROM pg_stat_ssl WHERE pid = pg_backend_pid();\n";
    for (alg, binds) in [
        (&rcgen::PKCS_RSA_SHA256, true),
        (&rcgen::PKCS_ECDSA_P384_SHA384, true),
        (&rcgen::PKCS_ED25519, false),
    ] {
        let key = rcgen::KeyPair::generate_for(alg).unwrap();
        let cert = rcgen::CertificateParams::new(vec!["127.0.0.1".to_owned()])
            .unwrap()
            .self_signed(&key)
            .unwrap();
        let cert_file = data.join("server.crt");
        std::fs::write(&cert_file, cert.pem()).unwrap();
        let key_file = data.join("server.key");
        std::fs::write(&key_file, key.serialize_pem()).unwrap();
        std::fs::set_permissions(&key_file, std::fs::Permissions::from_mode(0o600)).unwrap();
        let (server, port) = start_server(&data, &["ssl=on"]);
        let conninfo = |cb: &str| {
            format!(
                "dbname=shop sslmode=verify-full sslrootcert={} channel_binding={cb}",
                cert_file.display()
            )
        };
        let (required, required_err) = run_psql(
            &psql,
            &port,
            "alice",
            "al1ce-secret",
            &conninfo("require"),
            ssl_row,
        );
        let (preferred, preferred_err) = run_psql(
            &psql,
            &port,
            "alice",
            "al1ce-secret",
            &conninfo("prefer"),
            ssl_row,
        );
        let (_, wrong_err) = run_psql(
            &psql,
            &port,
            "alice",
            "wrong",
            &conninfo("require"),
            ssl_row,
        );
        stop_server(server);
        assert_eq!(preferred, ["t|TLSv1.3"], "{alg:?}: {preferred_err}");
        if binds {
            assert_eq!(required, ["t|TLSv1.3"], "{alg:?}: {required_err}");
            assert!(
                wrong_err.contains("password authentication failed for user \"alice\""),
                "{alg:?}: {wrong_err}"
            );
        } else {
            assert!(required.is_empty(), "{alg:?}: {required:?}");
            assert!(
                required_err.contains(
                    "server did not offer an authentication method that supports channel binding"
                ),
                "{alg:?}: {required_err}"
            );
        }
    }
}

/// psql's `ON_ERROR_ROLLBACK`: psql wraps each statement of a block in
/// its own savepoint and rolls back to it after an error, so the failed
/// statements leave the block usable and the rest commits. It reads the
/// transaction status of each ReadyForQuery to decide.
#[test]
#[ignore = "needs TIDEMARK_PSQL"]
fn psql_on_error_rollback() {
    let psql = psql_path();
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let data = dir.path().join("data");
    initdb(&data);
    let (server, port) = start_server(&data, &[]);
    let script = "\\set ON_ERROR_ROLLBACK on
CREATE TABLE acct (id int PRIMARY KEY, bal int CHECK (bal >= 0));
BEGIN;
INSERT INTO acct VALUES (1, 10);
INSERT INTO acct VALUES (1, 20);
UPDATE acct SET bal = bal + 5 WHERE id = 1;
UPDATE acct SET bal = -1 WHERE id = 1;
INSERT INTO acct VALUES (2, 30);
SELECT 1 / 0;
COMMIT;
SELECT id, bal FROM acct ORDER BY id;
\\set ON_ERROR_ROLLBACK off
BEGIN;
INSERT INTO acct VALUES (3, 40);
INSERT INTO acct VALUES (3, 40);
SELECT 1;
COMMIT;
SELECT count(*) FROM acct;
";
    let (out, err) = run_psql(&psql, &port, "alice", "al1ce-secret", "shop", script);
    stop_server(server);
    assert_eq!(
        out,
        [
            "CREATE TABLE",
            "BEGIN",
            "INSERT 0 1",
            "UPDATE 1",
            "INSERT 0 1",
            "COMMIT",
            "1|15",
            "2|30",
            "BEGIN",
            "INSERT 0 1",
            "ROLLBACK",
            "2"
        ],
        "stderr: {err}"
    );
    assert!(
        err.contains("violates check constraint \"acct_bal_check\""),
        "{err}"
    );
    assert!(err.contains("division by zero"), "{err}");
    assert!(
        err.contains(
            "current transaction is aborted, commands ignored until end of transaction block"
        ),
        "{err}"
    );
}
