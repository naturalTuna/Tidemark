//! The server over TCP, driven by a minimal client built on pgwire's
//! codec: startup, simple and extended query protocols, errors, limits,
//! and shutdown.

mod common;

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use pgwire::messages::cancel::CancelRequest;
use pgwire::messages::extendedquery::{Bind, Describe, Execute, Parse, Sync as SyncMsg};
use pgwire::messages::simplequery::Query;
use pgwire::messages::startup::{
    Authentication, PasswordMessageFamily, SASLInitialResponse, SASLResponse, SecretKey,
    SslRequest, Startup,
};
use pgwire::messages::terminate::Terminate;
use pgwire::messages::{
    DecodeContext, PgWireBackendMessage as B, PgWireFrontendMessage as F, ProtocolVersion,
};

use tidemark::auth::scram::Client as ScramClient;
use tidemark::buffer::SingleModeFlush;
use tidemark::catalog::BootstrapUser;
use tidemark::lock::WaitPolicy;
use tidemark::server::Server;
use tidemark::server::access::{ACCESS_FILE, Access, Rules};
use tidemark::server::config::Config;
use tidemark::sql::{Database, DbOptions};
use tidemark::storage::backend::FenceToken;
use tidemark::storage::local::LocalDirBackend;
use tidemark::wal::{Engine, WalConfig};

const FENCE: FenceToken = FenceToken::new(1);

struct TestServer {
    dir: tempfile::TempDir,
    addr: SocketAddr,
    /// The test CA's certificate (PEM) when ssl = on.
    ca: Option<String>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            t.join().unwrap();
        }
    }
}

/// A server whose clients are all trusted; the users are the superuser
/// `tester` and `alice` and `u`.
fn start(tweak: impl FnOnce(&mut Config)) -> TestServer {
    start_with(tweak, None)
}

/// With `rules`, the access rules are that text in the data directory's
/// access.conf (re-read on change).
fn start_with(tweak: impl FnOnce(&mut Config), rules: Option<&str>) -> TestServer {
    let wal = WalConfig {
        timeline: 1,
        segment_size: 256 * 1024,
    };
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let backend = || Arc::new(LocalDirBackend::open(dir.path()).unwrap());
    tidemark::catalog::initdb_with(
        backend(),
        Arc::new(SingleModeFlush::new(FENCE)),
        wal,
        &BootstrapUser {
            name: "tester".into(),
            password: None,
        },
    )
    .unwrap();
    let engine = Arc::new(
        Engine::start(backend(), Arc::new(SingleModeFlush::new(FENCE)), wal, 256).unwrap(),
    );
    let mut cfg = Config {
        listen_addresses: vec!["127.0.0.1".into()],
        port: 0,
        ..Config::default()
    };
    tweak(&mut cfg);
    let db = Database::open(
        engine,
        DbOptions {
            policy: WaitPolicy {
                lock_timeout: Some(Duration::from_secs(10)),
                deadlock_timeout: Duration::from_millis(100),
            },
            statement_timeout: None,
            time_zone: tidemark::types::zone::utc(),
            idle_in_transaction_session_timeout: cfg.idle_in_transaction_session_timeout,
            limits: tidemark::sql::spill::Limits::default(),
            max_connections: cfg.max_connections,
            max_key_locks: 1000,
            backup_directory: None,
            config_file: None,
        },
    )
    .unwrap();
    let mut setup = db.session();
    setup.set_identity("tester", "db1");
    setup
        .execute("CREATE USER alice; CREATE USER u; CREATE USER carol PASSWORD 'secret'; CREATE ROLE nologin PASSWORD 'pw'")
        .unwrap();
    drop(setup);
    let access = match rules {
        None => Access::fixed(Rules::parse("all all trust").unwrap()),
        Some(text) => {
            let path = dir.path().join(ACCESS_FILE);
            std::fs::write(&path, text).unwrap();
            Access::load(&path).unwrap()
        }
    };
    let ca = cfg.ssl.then(|| common::write_tls_files(dir.path()));
    let tls = tidemark::server::tls::load(dir.path(), &cfg).unwrap();
    let server = Server::bind(db, cfg, access).unwrap().with_tls(tls);
    let addr = server.local_addrs()[0];
    let stop = Arc::new(AtomicBool::new(false));
    let s = stop.clone();
    let thread = std::thread::spawn(move || server.run(&s).unwrap());
    TestServer {
        dir,
        addr,
        ca,
        stop,
        thread: Some(thread),
    }
}

fn startup(minor: u16, params: BTreeMap<String, String>) -> Startup {
    let mut s = Startup::new();
    s.protocol_number_major = 3;
    s.protocol_number_minor = minor;
    s.parameters = params;
    s
}

/// A client's byte stream: plaintext or TLS.
trait Io: Read + Write + Send {}
impl<T: Read + Write + Send> Io for T {}

struct Client {
    s: Box<dyn Io>,
    buf: BytesMut,
    ctx: DecodeContext,
    /// The server's certificate (DER) over TLS.
    peer_cert: Option<Vec<u8>>,
}

impl Client {
    fn raw(addr: SocketAddr) -> Self {
        Self::over(Box::new(Self::socket(addr)))
    }

    fn socket(addr: SocketAddr) -> TcpStream {
        let s = TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(common::DEADLINE)).unwrap();
        s
    }

    fn over(s: Box<dyn Io>) -> Self {
        let mut ctx = DecodeContext::default();
        ctx.protocol_version = ProtocolVersion::PROTOCOL3_0;
        Client {
            s,
            buf: BytesMut::new(),
            ctx,
            peer_cert: None,
        }
    }

    /// Asks for TLS with an SSLRequest and does the handshake for server
    /// name `localhost`; the handshake's error if it fails.
    fn tls(addr: SocketAddr, config: Arc<rustls::ClientConfig>) -> std::io::Result<Self> {
        let mut sock = Self::socket(addr);
        let mut b = BytesMut::new();
        F::SslNegotiation(pgwire::messages::SslNegotiationMetaMessage::PostgresSsl(
            SslRequest::new(),
        ))
        .encode(&mut b)
        .unwrap();
        sock.write_all(&b).unwrap();
        let mut answer = [0u8; 1];
        sock.read_exact(&mut answer)?;
        assert_eq!(&answer, b"S");
        let name = rustls::pki_types::ServerName::try_from("localhost").unwrap();
        let mut conn = rustls::ClientConnection::new(config, name).unwrap();
        while conn.is_handshaking() {
            conn.complete_io(&mut sock)?;
        }
        let cert = conn.peer_certificates().map(|c| c[0].to_vec());
        let mut c = Self::over(Box::new(rustls::StreamOwned::new(conn, sock)));
        c.peer_cert = cert;
        Ok(c)
    }

    /// Connects as `user` with extra startup parameters; returns the
    /// client and the messages up to the first ReadyForQuery (or FATAL).
    fn connect_with(addr: SocketAddr, params: &[(&str, &str)], minor: u16) -> (Self, Vec<B>) {
        let mut c = Self::raw(addr);
        let p: BTreeMap<String, String> = params
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        c.send(F::Startup(startup(minor, p)));
        let m = c.until_ready();
        (c, m)
    }

    fn connect(addr: SocketAddr) -> Self {
        let (c, m) = Self::connect_with(addr, &[("user", "tester"), ("database", "db1")], 0);
        assert!(matches!(m.last(), Some(B::ReadyForQuery(_))), "{m:?}");
        c
    }

    fn send(&mut self, m: F) {
        let mut b = BytesMut::new();
        m.encode(&mut b).unwrap();
        self.s.write_all(&b).unwrap();
    }

    fn recv(&mut self) -> Option<B> {
        loop {
            if let Some(m) = B::decode(&mut self.buf, &self.ctx).unwrap() {
                return Some(m);
            }
            let mut chunk = [0u8; 4096];
            let n = self.s.read(&mut chunk).unwrap_or(0);
            if n == 0 {
                return None;
            }
            self.buf.extend_from_slice(&chunk[..n]);
        }
    }

    /// Messages up to and including ReadyForQuery (or the end).
    fn until_ready(&mut self) -> Vec<B> {
        let mut out = Vec::new();
        while let Some(m) = self.recv() {
            let done = matches!(m, B::ReadyForQuery(_));
            let fatal =
                matches!(&m, B::ErrorResponse(e) if e.fields.contains(&(b'S', "FATAL".into())));
            out.push(m);
            if done || fatal {
                break;
            }
        }
        out
    }

    fn query(&mut self, sql: &str) -> Vec<B> {
        self.send(F::Query(Query::new(sql.into())));
        self.until_ready()
    }
}

/// A compact text form of messages, for assertions.
fn show(ms: &[B]) -> Vec<String> {
    ms.iter()
        .map(|m| match m {
            B::RowDescription(r) => format!(
                "T {}",
                r.fields
                    .iter()
                    .map(|f| format!("{}:{}:{}", f.name, f.type_id, f.format_code))
                    .collect::<Vec<_>>()
                    .join(",")
            ),
            B::DataRow(d) => format!("D {}", fields(&d.data).join("|")),
            B::CommandComplete(c) => format!("C {}", c.tag),
            B::ReadyForQuery(r) => format!("Z {}", r.status as u8 as char),
            B::ErrorResponse(e) => {
                format!("E {} {}", field(&e.fields, b'C'), field(&e.fields, b'M'))
            }
            B::NoticeResponse(e) => {
                format!("N {} {}", field(&e.fields, b'S'), field(&e.fields, b'M'))
            }
            B::ParameterStatus(p) => format!("S {}={}", p.name, p.value),
            B::ParameterDescription(p) => format!("t {:?}", p.types),
            B::ParseComplete(_) => "1".into(),
            B::BindComplete(_) => "2".into(),
            B::NoData(_) => "n".into(),
            B::PortalSuspended(_) => "s".into(),
            B::EmptyQueryResponse(_) => "I".into(),
            other => format!("{other:?}"),
        })
        .collect()
}

fn field(f: &[(u8, String)], k: u8) -> String {
    f.iter()
        .find(|(c, _)| *c == k)
        .map(|(_, v)| v.clone())
        .unwrap_or_default()
}

/// DataRow fields: text as is, others as hex, NULL as "NULL".
fn fields(data: &BytesMut) -> Vec<String> {
    let mut out = Vec::new();
    let mut d = &data[..];
    while d.len() >= 4 {
        let len = i32::from_be_bytes(d[..4].try_into().unwrap());
        d = &d[4..];
        if len < 0 {
            out.push("NULL".into());
            continue;
        }
        let (v, rest) = d.split_at(len as usize);
        out.push(match std::str::from_utf8(v) {
            Ok(s) if s.chars().all(|c| !c.is_control()) => s.to_owned(),
            _ => format!(
                "0x{}",
                v.iter().map(|b| format!("{b:02x}")).collect::<String>()
            ),
        });
        d = rest;
    }
    out
}

#[test]
fn startup_reports_parameters() {
    let srv = start(|_| {});
    let (mut c, m) = Client::connect_with(
        srv.addr,
        &[
            ("user", "alice"),
            ("application_name", "psql"),
            ("client_encoding", "UTF8"),
        ],
        0,
    );
    let m = show(&m);
    assert_eq!(m[0], "Authentication(Ok)");
    assert!(m.contains(&"S server_version=18.0".into()), "{m:?}");
    assert!(m.contains(&"S application_name=psql".into()), "{m:?}");
    assert!(m.contains(&"S session_authorization=alice".into()), "{m:?}");
    assert!(m.iter().any(|x| x.starts_with("BackendKeyData")), "{m:?}");
    assert_eq!(m.last().unwrap(), "Z I");
    // database defaults to the user name.
    assert_eq!(
        show(&c.query("SELECT current_user, current_database()"))[1],
        "D alice|alice"
    );
    c.send(F::Terminate(Terminate::new()));
    assert!(c.recv().is_none());
}

#[test]
fn startup_failures_and_negotiation() {
    let srv = start(|c| c.max_connections = 2);
    // SSL is refused with 'N', then a normal startup works.
    let mut c = Client::raw(srv.addr);
    c.send(F::SslNegotiation(
        pgwire::messages::SslNegotiationMetaMessage::PostgresSsl(SslRequest::new()),
    ));
    let mut b = [0u8; 1];
    c.s.read_exact(&mut b).unwrap();
    assert_eq!(&b, b"N");
    c.send(F::Startup(startup(
        0,
        BTreeMap::from([("user".into(), "u".into())]),
    )));
    assert_eq!(show(&c.until_ready()).last().unwrap(), "Z I");

    let (_, m) = Client::connect_with(srv.addr, &[("database", "x")], 0);
    assert_eq!(
        show(&m),
        ["E 28000 no PostgreSQL user name specified in startup packet"]
    );
    let (_, m) = Client::connect_with(srv.addr, &[("user", "u"), ("client_encoding", "LATIN1")], 0);
    assert_eq!(
        show(&m),
        ["E 22023 invalid value for parameter \"client_encoding\": \"LATIN1\""]
    );
    let (_, m) = Client::connect_with(srv.addr, &[("user", "u"), ("bogus", "1")], 0);
    assert_eq!(
        show(&m),
        ["E 42704 unrecognized configuration parameter \"bogus\""]
    );
    // Protocol 3.2 is negotiated down to 3.0.
    let (_d, m) = Client::connect_with(srv.addr, &[("user", "u"), ("_pq_.something", "1")], 2);
    assert!(
        matches!(&m[0], B::NegotiateProtocolVersion(n) if n.newest_minor_protocol == 0
            && n.unsupported_options == ["_pq_.something"]),
        "{m:?}"
    );
    // Two connections are open (c and _d): a third is refused.
    let (_, m) = Client::connect_with(srv.addr, &[("user", "u")], 0);
    assert_eq!(show(&m), ["E 53300 sorry, too many clients already"]);
    drop(c);
    std::thread::sleep(Duration::from_millis(200));
    let (_e, m) = Client::connect_with(srv.addr, &[("user", "u")], 0);
    assert_eq!(show(&m).last().unwrap(), "Z I");
}

/// Sends a cancel request on a connection of its own; the server answers
/// by closing it.
fn send_cancel(addr: SocketAddr, pid: i32, key: i32) {
    let mut c = Client::raw(addr);
    c.send(F::CancelRequest(CancelRequest::new(
        pid,
        SecretKey::I32(key),
    )));
    assert!(c.recv().is_none(), "no answer to a cancel request");
}

#[test]
fn cancel_request() {
    let srv = start(|_| {});
    let (mut c, m) = Client::connect_with(srv.addr, &[("user", "tester")], 0);
    let (pid, key) = m
        .iter()
        .find_map(|m| match m {
            B::BackendKeyData(k) => match k.secret_key {
                SecretKey::I32(key) => Some((k.pid, key)),
                SecretKey::Bytes(_) => None,
            },
            _ => None,
        })
        .unwrap();
    // Idle: nothing happens, and the next query runs.
    send_cancel(srv.addr, pid, key);
    assert_eq!(
        show(&c.query("SELECT 1")),
        ["T ?column?:23:0", "D 1", "C SELECT 1", "Z I"]
    );

    let start = std::time::Instant::now();
    c.send(F::Query(Query::new("SELECT pg_sleep(600)".into())));
    // A wrong key or pid is ignored.
    std::thread::sleep(Duration::from_millis(300));
    send_cancel(srv.addr, pid, key.wrapping_add(1));
    send_cancel(srv.addr, pid + 1000, key);
    std::thread::sleep(Duration::from_millis(200));
    // The right key, until the statement has seen it.
    let stop = Arc::new(AtomicBool::new(false));
    let canceler = {
        let stop = stop.clone();
        let addr = srv.addr;
        std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                send_cancel(addr, pid, key);
                std::thread::sleep(Duration::from_millis(100));
            }
        })
    };
    let m = show(&c.until_ready());
    stop.store(true, Ordering::SeqCst);
    canceler.join().unwrap();
    assert_eq!(
        m,
        ["E 57014 canceling statement due to user request", "Z I"]
    );
    let took = start.elapsed();
    assert!(took >= Duration::from_millis(500), "{took:?}");
    // Well before the sleep's own end, far above any scheduling stall.
    assert!(took < Duration::from_secs(300), "{took:?}");
    // The session goes on.
    assert_eq!(show(&c.query("SELECT 2"))[1], "D 2");

    // statement_timeout from the configuration and SET.
    assert_eq!(
        show(&c.query("SET statement_timeout = '100ms'; SELECT pg_sleep(30)")),
        [
            "C SET",
            "E 57014 canceling statement due to statement timeout",
            "Z I"
        ]
    );
}

/// The pids of the sessions of `user`, from pg_stat_activity.
fn pids_of(c: &mut Client, user: &str) -> Vec<String> {
    show(&c.query(&format!(
        "SELECT pid FROM pg_stat_activity WHERE usename = '{user}'"
    )))
    .iter()
    .filter_map(|m| m.strip_prefix("D ").map(str::to_owned))
    .collect()
}

const TERMINATED: &str = "E 57P01 terminating connection due to administrator command";

/// pg_terminate_backend: an idle session in a block (its locks go), one in
/// a statement, one waiting for a lock, and one over TLS; each client gets
/// the FATAL and the end of the connection.
#[test]
fn terminate_backend() {
    let srv = start(|c| c.ssl = true);
    let mut admin = Client::connect(srv.addr);
    admin.query(
        "CREATE TABLE t (a int PRIMARY KEY); INSERT INTO t VALUES (1); GRANT ALL ON t TO alice",
    );
    let as_alice = [("user", "alice"), ("database", "db1")];
    let kill = |admin: &mut Client| {
        let pids = pids_of(admin, "alice");
        assert_eq!(pids.len(), 1, "{pids:?}");
        let r = show(&admin.query(&format!("SELECT pg_terminate_backend({})", pids[0])));
        assert_eq!(r[1], "D t", "{r:?}");
    };
    let gone = |c: &mut Client, admin: &mut Client| {
        assert_eq!(show(&c.until_ready()), [TERMINATED]);
        assert!(c.recv().is_none());
        let start = std::time::Instant::now();
        while !pids_of(admin, "alice").is_empty() {
            assert!(start.elapsed() < common::DEADLINE, "session still listed");
            std::thread::sleep(Duration::from_millis(10));
        }
    };

    // Idle in a transaction that locks the row.
    let (mut c, _) = Client::connect_with(srv.addr, &as_alice, 0);
    c.query("BEGIN; UPDATE t SET a = 2 WHERE a = 1");
    kill(&mut admin);
    gone(&mut c, &mut admin);
    // Rolled back, and its lock released.
    assert_eq!(
        show(&admin.query("UPDATE t SET a = 3 WHERE a = 1"))[0],
        "C UPDATE 1"
    );

    // In a statement: only the FATAL, no ERROR and no ReadyForQuery.
    let (mut c, _) = Client::connect_with(srv.addr, &as_alice, 0);
    c.send(F::Query(Query::new("SELECT pg_sleep(600)".into())));
    let start = std::time::Instant::now();
    while !show(&admin.query("SELECT state FROM pg_stat_activity WHERE usename = 'alice'"))
        .contains(&"D active".to_owned())
    {
        assert!(start.elapsed() < common::DEADLINE, "not active");
        std::thread::sleep(Duration::from_millis(10));
    }
    kill(&mut admin);
    gone(&mut c, &mut admin);

    // Waiting for a row lock.
    admin.query("BEGIN; UPDATE t SET a = 4 WHERE a = 3");
    let (mut c, _) = Client::connect_with(srv.addr, &as_alice, 0);
    c.query("SET lock_timeout = 0");
    c.send(F::Query(Query::new("DELETE FROM t".into())));
    let start = std::time::Instant::now();
    while !show(&admin.query("SELECT granted FROM pg_locks WHERE granted = false"))
        .contains(&"D f".to_owned())
    {
        assert!(start.elapsed() < common::DEADLINE, "not waiting");
        std::thread::sleep(Duration::from_millis(10));
    }
    kill(&mut admin);
    gone(&mut c, &mut admin);
    admin.query("COMMIT");

    // Idle over TLS.
    let ca = srv.ca.clone().unwrap();
    let mut c = Client::tls(srv.addr, common::tls_client_config(&ca, &[])).unwrap();
    assert_eq!(startup_as(&mut c, "alice").last().unwrap(), "Z I");
    kill(&mut admin);
    gone(&mut c, &mut admin);

    // No such session; and only one's own sessions without superuser.
    let r = show(&admin.query("SELECT pg_terminate_backend(99999)"));
    assert!(r.contains(&"D f".to_owned()), "{r:?}");
    let me = pids_of(&mut admin, "tester");
    let (mut c, _) = Client::connect_with(srv.addr, &as_alice, 0);
    assert_eq!(
        show(&c.query(&format!("SELECT pg_terminate_backend({})", me[0])))[0],
        "E 42501 permission denied to terminate process"
    );
}

/// idle_in_transaction_session_timeout: from the configuration and SET,
/// in an open and in a failed block, plaintext and TLS; not while idle
/// outside a block, running a statement, or between extended protocol
/// messages.
#[test]
fn idle_in_transaction_timeout() {
    const FATAL: &str = "E 25P03 terminating connection due to idle-in-transaction timeout";
    let srv = start(|c| {
        c.ssl = true;
        c.idle_in_transaction_session_timeout = Some(Duration::from_millis(300));
    });
    let ended = |c: &mut Client| {
        assert_eq!(show(&c.until_ready()), [FATAL]);
        assert!(c.recv().is_none());
    };
    let mut admin = Client::connect(srv.addr);
    assert_eq!(
        show(&admin.query("SHOW idle_in_transaction_session_timeout"))[1],
        "D 300ms"
    );
    admin.query("CREATE TABLE t (a int PRIMARY KEY); INSERT INTO t VALUES (1)");
    // Idle outside a block for longer: nothing happens.
    std::thread::sleep(Duration::from_millis(600));

    let mut c = Client::connect(srv.addr);
    let start = std::time::Instant::now();
    c.query("BEGIN; UPDATE t SET a = 2");
    ended(&mut c);
    assert!(start.elapsed() >= Duration::from_millis(300));
    // Rolled back, and the row lock released.
    assert_eq!(
        show(&admin.query("UPDATE t SET a = 3 WHERE a = 1"))[0],
        "C UPDATE 1"
    );

    // A failed block, over TLS.
    let ca = srv.ca.clone().unwrap();
    let mut c = Client::tls(srv.addr, common::tls_client_config(&ca, &[])).unwrap();
    tester_startup(&mut c);
    assert_eq!(show(&c.query("BEGIN; SELECT 1/0")).last().unwrap(), "Z E");
    ended(&mut c);

    // Off by SET. A statement longer than the timeout is not idle time
    // (with the timeout on again only at its end).
    let mut c = Client::connect(srv.addr);
    c.query("SET idle_in_transaction_session_timeout = 0");
    c.query("BEGIN");
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(
        show(&c.query("SET idle_in_transaction_session_timeout = '300ms'; SELECT pg_sleep(0.6)"))
            .last()
            .unwrap(),
        "Z T"
    );
    ended(&mut c);

    // An extended protocol group without its Sync is not idle.
    let mut c = Client::connect(srv.addr);
    c.send(F::Parse(Parse::new(None, "SELECT 1".into(), vec![])));
    c.send(F::Bind(Bind::new(None, None, vec![], vec![], vec![])));
    c.send(F::Execute(Execute::new(None, 0)));
    c.send(F::Flush(pgwire::messages::extendedquery::Flush::new()));
    std::thread::sleep(Duration::from_millis(600));
    c.send(F::Sync(pgwire::messages::extendedquery::Sync::new()));
    assert_eq!(show(&c.until_ready()).last().unwrap(), "Z I");
}

#[test]
fn simple_query_protocol() {
    let srv = start(|_| {});
    let mut c = Client::connect(srv.addr);
    assert_eq!(
        show(&c.query("CREATE TABLE t (id int PRIMARY KEY, name varchar(10), f float8)")),
        ["C CREATE TABLE", "Z I"]
    );
    assert_eq!(
        show(&c.query(
            "INSERT INTO t VALUES (1, 'a', 0.5), (2, NULL, 1e20); SELECT * FROM t ORDER BY id"
        )),
        [
            "C INSERT 0 2",
            "T id:23:0,name:1043:0,f:701:0",
            "D 1|a|0.5",
            "D 2|NULL|1e+20",
            "C SELECT 2",
            "Z I"
        ]
    );
    // The first error ends the string; a block fails and recovers.
    assert_eq!(
        show(&c.query("BEGIN; SELECT 1/0; SELECT 2")),
        ["C BEGIN", "E 22012 division by zero", "Z E"]
    );
    assert_eq!(
        show(&c.query("SELECT 1")),
        [
            "E 25P02 current transaction is aborted, commands ignored until end of transaction block",
            "Z E"
        ]
    );
    assert_eq!(show(&c.query("ROLLBACK")), ["C ROLLBACK", "Z I"]);
    assert_eq!(show(&c.query("")), ["I", "Z I"]);
    assert_eq!(show(&c.query("SELEC 1"))[1], "Z I");
    assert_eq!(
        show(&c.query("BEGIN; BEGIN")),
        [
            "C BEGIN",
            "N WARNING there is already a transaction in progress",
            "C BEGIN",
            "Z T"
        ]
    );
    assert_eq!(show(&c.query("COMMIT")), ["C COMMIT", "Z I"]);
    assert_eq!(
        show(&c.query("SET application_name = 'x'; SHOW application_name")),
        [
            "C SET",
            "S application_name=x",
            "T application_name:25:0",
            "D x",
            "C SHOW",
            "Z I"
        ]
    );
    // Sessions see each other in pg_stat_activity.
    let mut d = Client::connect(srv.addr);
    let m = show(&d.query(
        "SELECT usename, datname, application_name, state, client_addr FROM pg_stat_activity ORDER BY pid",
    ));
    assert_eq!(
        m[1..3],
        [
            "D tester|db1|x|idle|127.0.0.1",
            "D tester|db1||active|127.0.0.1"
        ]
    );
}

#[test]
fn extended_query_protocol() {
    let srv = start(|_| {});
    let mut c = Client::connect(srv.addr);
    c.query("CREATE TABLE t (id int PRIMARY KEY, name text)");
    // Unnamed statement, text parameters, unspecified types.
    c.send(F::Parse(Parse::new(
        None,
        "INSERT INTO t VALUES ($1, $2)".into(),
        vec![],
    )));
    for (id, name) in [("1", Some("a")), ("2", None), ("3", Some("c"))] {
        c.send(F::Bind(Bind::new(
            None,
            None,
            vec![],
            vec![Some(Bytes::from(id)), name.map(Bytes::from)],
            vec![],
        )));
        c.send(F::Execute(Execute::new(None, 0)));
    }
    c.send(F::Sync(SyncMsg::new()));
    assert_eq!(
        show(&c.until_ready()),
        [
            "1",
            "2",
            "C INSERT 0 1",
            "2",
            "C INSERT 0 1",
            "2",
            "C INSERT 0 1",
            "Z I"
        ]
    );

    // Named statement with a declared int4 parameter sent in binary;
    // results in binary for column 0 only... (one code: all binary).
    c.send(F::Parse(Parse::new(
        Some("q".into()),
        "SELECT id, name FROM t WHERE id >= $1 ORDER BY id".into(),
        vec![23],
    )));
    c.send(F::Describe(Describe::new(b'S', Some("q".into()))));
    c.send(F::Bind(Bind::new(
        Some("p".into()),
        Some("q".into()),
        vec![1],
        vec![Some(Bytes::copy_from_slice(&1i32.to_be_bytes()))],
        vec![1, 0],
    )));
    c.send(F::Describe(Describe::new(b'P', Some("p".into()))));
    c.send(F::Execute(Execute::new(Some("p".into()), 2)));
    c.send(F::Execute(Execute::new(Some("p".into()), 2)));
    c.send(F::Sync(SyncMsg::new()));
    assert_eq!(
        show(&c.until_ready()),
        [
            "1",
            "t [23]",
            "T id:23:0,name:25:0",
            "2",
            "T id:23:1,name:25:0",
            "D 0x00000001|a",
            "D 0x00000002|NULL",
            "s",
            "D 0x00000003|c",
            "C SELECT 1",
            "Z I"
        ]
    );

    // Describe of a statement without rows; an error skips to Sync.
    c.send(F::Parse(Parse::new(
        Some("ins".into()),
        "INSERT INTO t VALUES ($1)".into(),
        vec![],
    )));
    c.send(F::Describe(Describe::new(b'S', Some("ins".into()))));
    c.send(F::Bind(Bind::new(
        None,
        Some("ins".into()),
        vec![],
        vec![],
        vec![],
    )));
    c.send(F::Execute(Execute::new(None, 0)));
    c.send(F::Sync(SyncMsg::new()));
    assert_eq!(
        show(&c.until_ready()),
        [
            "1",
            "t [23]",
            "n",
            "E 08P01 bind message supplies 0 parameters, but prepared statement \"ins\" requires 1",
            "Z I"
        ]
    );
    // A duplicate key in a block fails it; Sync reports the state.
    c.query("BEGIN");
    c.send(F::Bind(Bind::new(
        None,
        Some("ins".into()),
        vec![],
        vec![Some(Bytes::from("1"))],
        vec![],
    )));
    c.send(F::Execute(Execute::new(None, 0)));
    c.send(F::Execute(Execute::new(None, 0)));
    c.send(F::Sync(SyncMsg::new()));
    let m = show(&c.until_ready());
    assert_eq!(m[0], "2");
    assert!(m[1].starts_with("E 23505"), "{m:?}");
    assert_eq!(m[2], "Z E");
    assert_eq!(show(&c.query("ROLLBACK")), ["C ROLLBACK", "Z I"]);
    assert_eq!(show(&c.query("SELECT count(*) FROM t"))[1], "D 3");

    // Outside a block, Executes up to Sync share an implicit transaction:
    // the error rolls back the insert of 4 before it, and other sessions
    // see nothing until Sync commits.
    let exec_ins = |c: &mut Client, id: &str| {
        c.send(F::Bind(Bind::new(
            None,
            Some("ins".into()),
            vec![],
            vec![Some(Bytes::from(id.to_owned()))],
            vec![],
        )));
        c.send(F::Execute(Execute::new(None, 0)));
    };
    exec_ins(&mut c, "4");
    exec_ins(&mut c, "1");
    c.send(F::Sync(SyncMsg::new()));
    let m = show(&c.until_ready());
    assert!(m[3].starts_with("E 23505"), "{m:?}");
    assert_eq!(m[4], "Z I");
    let mut d = Client::connect(srv.addr);
    exec_ins(&mut c, "4");
    c.send(F::Flush(pgwire::messages::extendedquery::Flush::new()));
    assert_eq!(
        show(&[c.recv().unwrap(), c.recv().unwrap()]),
        ["2", "C INSERT 0 1"]
    );
    assert_eq!(show(&d.query("SELECT count(*) FROM t"))[1], "D 3");
    c.send(F::Sync(SyncMsg::new()));
    assert_eq!(show(&c.until_ready()), ["Z I"]);
    assert_eq!(show(&d.query("SELECT count(*) FROM t"))[1], "D 4");
}

#[test]
fn shutdown_terminates_connections() {
    let srv = start(|_| {});
    let mut c = Client::connect(srv.addr);
    c.query("BEGIN");
    drop(srv);
    let m = show(&c.until_ready());
    assert_eq!(
        m,
        ["E 57P01 terminating connection due to administrator command"]
    );
    assert!(c.recv().is_none());
}

/// The `tidemark` binary: initdb, server, SIGTERM, and a restart that keeps
/// the data.
#[test]
fn binary_initdb_server_and_sigterm() {
    use std::process::{Command, Stdio};
    let bin = env!("CARGO_BIN_EXE_tidemark");
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let data = dir.path().join("data");
    let st = Command::new(bin)
        .args(["initdb", "-U", "tester", "-D"])
        .arg(&data)
        .output()
        .unwrap();
    assert!(st.status.success(), "{st:?}");
    assert!(data.join("tidemark.conf").exists());
    assert!(data.join(ACCESS_FILE).exists());
    let again = Command::new(bin)
        .args(["initdb", "-D"])
        .arg(&data)
        .output()
        .unwrap();
    assert!(!again.status.success());

    let port = common::free_port();
    // The service manager's side of sd_notify.
    let notify_path = dir.path().join("notify");
    let notify = std::os::unix::net::UnixDatagram::bind(&notify_path).unwrap();
    notify.set_read_timeout(Some(common::DEADLINE)).unwrap();
    let notified = |what: &str| {
        let mut buf = [0u8; 256];
        loop {
            let n = notify.recv(&mut buf).unwrap();
            let m = String::from_utf8_lossy(&buf[..n]).into_owned();
            // STATUS alone reports progress.
            if !m.starts_with("STATUS=") {
                assert!(m.starts_with(what), "{m}");
                return;
            }
        }
    };
    let run = |sql: &[&str], while_running: &dyn Fn()| -> Vec<Vec<String>> {
        let child = Command::new(bin)
            .env("NOTIFY_SOCKET", &notify_path)
            .args(["server", "-D"])
            .arg(&data)
            .args([
                "-c",
                &format!("port={port}"),
                "-c",
                "listen_addresses=127.0.0.1",
            ])
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        // Killed if an assertion fails, so no server outlives the test.
        struct Reap(std::process::Child);
        impl Drop for Reap {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let mut child = Reap(child);
        let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
        // READY means that a client can connect at once.
        notified("READY=1");
        let mut c = Client::connect(addr);
        let out = sql.iter().map(|q| show(&c.query(q))).collect();
        while_running();
        let kill = Command::new("kill")
            .args(["-TERM", &child.0.id().to_string()])
            .status()
            .unwrap();
        assert!(kill.success());
        assert_eq!(
            show(&c.until_ready()),
            ["E 57P01 terminating connection due to administrator command"]
        );
        assert!(child.0.wait().unwrap().success());
        notified("STOPPING=1");
        out
    };
    // While a server runs, the data directory lock refuses a second one
    // (on another port) before it touches anything.
    let refused = || {
        let other = common::free_port();
        let second = Command::new(bin)
            .args(["server", "-D"])
            .arg(&data)
            .args(["-c", &format!("port={other}")])
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&second.stderr);
        assert!(!second.status.success(), "{err}");
        assert!(err.contains("is running on data directory"), "{err}");
        assert!(err.contains("server"), "{err}");
        // The tools that change a stopped directory refuse it too.
        let tool = |args: &[&str]| {
            let out = Command::new(bin).args(args).output().unwrap();
            let err = String::from_utf8_lossy(&out.stderr).into_owned();
            assert!(!out.status.success(), "{args:?}: {err}");
            assert!(err.contains("is running on"), "{args:?}: {err}");
        };
        let d = data.to_str().unwrap();
        let elsewhere = dir.path().join("nothing");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let e = elsewhere.to_str().unwrap();
        tool(&["make-standby", "-D", d]);
        tool(&["rewind", "-D", d, "--source-dir", e, "--dry-run"]);
        tool(&["rewind", "-D", d, "--source-dir", e]);
        tool(&["rewind", "-D", e, "--source-dir", d]);
        tool(&["restore", "-B", e, "-D", d]);
    };
    let r = run(
        &[
            "CREATE TABLE t (a int PRIMARY KEY, b text)",
            "INSERT INTO t VALUES (1, 'one'), (2, 'two')",
        ],
        &refused,
    );
    assert_eq!(r[1], ["C INSERT 0 2", "Z I"]);
    // The lock file stays after the stop and blocks nothing.
    assert!(data.join("tidemark.pid").exists());
    let r = run(&["SELECT * FROM t ORDER BY a"], &|| {});
    assert_eq!(r[0][1..3], ["D 1|one", "D 2|two"]);

    // A standby with no server running: promote fails at once instead of
    // waiting for a start that removes its promote file.
    let st = Command::new(bin)
        .args(["make-standby", "-D"])
        .arg(&data)
        .output()
        .unwrap();
    assert!(st.status.success(), "{st:?}");
    let started = std::time::Instant::now();
    let out = Command::new(bin)
        .args(["promote", "-D"])
        .arg(&data)
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{err}");
    assert!(err.contains("no server is running"), "{err}");
    assert!(started.elapsed() < Duration::from_secs(30), "{err}");
    assert!(!data.join("promote").exists());
}

/// Connects as `user` with `password` by SCRAM-SHA-256; the messages
/// after the exchange (up to ReadyForQuery or FATAL).
fn scram_connect(addr: SocketAddr, user: &str, password: &str) -> (Client, Vec<B>) {
    let scram = ScramClient::new(password).unwrap();
    scram_over(
        Client::raw(addr),
        user,
        "SCRAM-SHA-256",
        scram,
        &["SCRAM-SHA-256"],
    )
}

/// The SCRAM exchange over `c` choosing `mechanism` with `scram`, after
/// checking that the server offers `offered`; the messages after it.
fn scram_over(
    mut c: Client,
    user: &str,
    mechanism: &str,
    mut scram: ScramClient,
    offered: &[&str],
) -> (Client, Vec<B>) {
    c.send(F::Startup(startup(
        0,
        BTreeMap::from([("user".into(), user.into())]),
    )));
    match c.recv() {
        Some(B::Authentication(Authentication::SASL(m))) => assert_eq!(m, offered),
        other => return (c, other.into_iter().collect()),
    }
    c.send(F::PasswordMessageFamily(
        PasswordMessageFamily::SASLInitialResponse(SASLInitialResponse::new(
            mechanism.into(),
            Some(Bytes::from(scram.client_first())),
        )),
    ));
    let first = match c.recv() {
        Some(B::Authentication(Authentication::SASLContinue(first))) => first,
        other => {
            let mut m: Vec<B> = other.into_iter().collect();
            m.extend(c.until_ready());
            return (c, m);
        }
    };
    let last = scram
        .server_first(std::str::from_utf8(&first).unwrap())
        .unwrap();
    c.send(F::PasswordMessageFamily(
        PasswordMessageFamily::SASLResponse(SASLResponse::new(Bytes::from(last))),
    ));
    let mut m = c.until_ready();
    if let Some(B::Authentication(Authentication::SASLFinal(v))) = m.first() {
        scram.server_final(std::str::from_utf8(v).unwrap()).unwrap();
        m.remove(0);
    }
    (c, m)
}

#[test]
fn a_role_has_a_connection_limit_and_its_password_expires() {
    let srv = start_with(
        |_| {},
        Some("tester loopback trust\nall loopback scram-sha-256\n"),
    );
    let mut root = Client::connect_with(srv.addr, &[("user", "tester")], 0).0;
    let m = root.query("ALTER USER carol CONNECTION LIMIT 1 VALID UNTIL '2100-01-01'");
    assert_eq!(show(&m)[0], "C ALTER ROLE", "{m:?}");
    let (c, m) = scram_connect(srv.addr, "carol", "secret");
    assert_eq!(show(&m)[0], "Authentication(Ok)");
    let (_, m) = scram_connect(srv.addr, "carol", "secret");
    assert_eq!(
        show(&m),
        ["E 53300 too many connections for role \"carol\""]
    );
    // The refused session does not count.
    drop(c);
    let deadline = Instant::now() + common::DEADLINE;
    let sessions = "SELECT count(*) FROM pg_stat_activity WHERE usename = 'carol'";
    while show(&root.query(sessions))[1] != "D 0" {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    let (_c, m) = scram_connect(srv.addr, "carol", "secret");
    assert_eq!(show(&m)[0], "Authentication(Ok)");
    // A superuser is not limited.
    root.query("ALTER USER carol SUPERUSER");
    let (_c2, m) = scram_connect(srv.addr, "carol", "secret");
    assert_eq!(show(&m)[0], "Authentication(Ok)");
    let row = "SELECT connection_limit, valid_until FROM tm_users WHERE user_name = 'carol'";
    assert_eq!(show(&root.query(row))[1], "D 1|2100-01-01 00:00:00+00");

    root.query("ALTER USER carol CONNECTION LIMIT -1 VALID UNTIL '2020-01-01'");
    let (_, m) = scram_connect(srv.addr, "carol", "secret");
    assert_eq!(
        show(&m),
        ["E 28P01 password authentication failed for user \"carol\""]
    );
    root.query("ALTER USER carol VALID UNTIL 'infinity'");
    let (_c3, m) = scram_connect(srv.addr, "carol", "secret");
    assert_eq!(show(&m)[0], "Authentication(Ok)");
}

#[test]
fn scram_authentication() {
    let srv = start_with(|_| {}, Some("all loopback scram-sha-256\n"));
    let (mut c, m) = scram_connect(srv.addr, "carol", "secret");
    let m = show(&m);
    assert_eq!(m[0], "Authentication(Ok)");
    assert!(m.contains(&"S is_superuser=off".into()), "{m:?}");
    assert!(m.contains(&"S session_authorization=carol".into()), "{m:?}");
    assert_eq!(show(&c.query("SELECT current_user"))[1], "D carol");
    // A wrong password, a user without one, and a user that does not
    // exist all fail the same way.
    for (user, pw) in [("carol", "wrong"), ("alice", "x"), ("nobody", "x")] {
        let (_, m) = scram_connect(srv.addr, user, pw);
        assert_eq!(
            show(&m),
            [format!(
                "E 28P01 password authentication failed for user \"{user}\""
            )],
            "{user}"
        );
    }
    // The right password of a role that cannot log in.
    let (_, m) = scram_connect(srv.addr, "nologin", "pw");
    assert_eq!(
        show(&m),
        ["E 28000 role \"nologin\" is not permitted to log in"]
    );
    // A client that leaves when asked for a password (psql does, to
    // prompt) ends the attempt quietly.
    let mut quit = Client::raw(srv.addr);
    quit.send(F::Startup(startup(
        0,
        BTreeMap::from([("user".into(), "carol".into())]),
    )));
    assert!(matches!(
        quit.recv(),
        Some(B::Authentication(Authentication::SASL(_)))
    ));
    drop(quit);
    let (_c2, m) = scram_connect(srv.addr, "carol", "secret");
    assert_eq!(show(&m).last().unwrap(), "Z I");
}

#[test]
fn access_rules() {
    let srv = start_with(
        |_| {},
        Some("u  loopback  reject\nnologin all trust\nall 127.0.0.1 trust\n"),
    );
    let (_, m) = Client::connect_with(srv.addr, &[("user", "u"), ("database", "d")], 0);
    assert_eq!(
        show(&m),
        [
            "E 28000 access.conf rejects connection for host \"127.0.0.1\", user \"u\", database \"d\""
        ]
    );
    let (_, m) = Client::connect_with(srv.addr, &[("user", "nobody")], 0);
    assert_eq!(show(&m), ["E 28000 role \"nobody\" does not exist"]);
    let (_, m) = Client::connect_with(srv.addr, &[("user", "nologin")], 0);
    assert_eq!(
        show(&m),
        ["E 28000 role \"nologin\" is not permitted to log in"]
    );
    let (_, m) = Client::connect_with(srv.addr, &[("user", "tester")], 0);
    let m = show(&m);
    assert!(m.contains(&"S is_superuser=on".into()), "{m:?}");
    assert_eq!(m.last().unwrap(), "Z I");

    // An edit applies to the next connection.
    let path = srv.dir.path().join(ACCESS_FILE);
    std::fs::write(&path, "all 10.0.0.0/8 trust\n").unwrap();
    let (_, m) = Client::connect_with(srv.addr, &[("user", "alice")], 0);
    assert_eq!(
        show(&m),
        ["E 28000 no access.conf entry for host \"127.0.0.1\", user \"alice\", database \"alice\""]
    );
    // A broken edit keeps the previous rules.
    std::fs::write(&path, "all loopback trust maybe\n").unwrap();
    let (_, m) = Client::connect_with(srv.addr, &[("user", "alice")], 0);
    assert!(
        show(&m)[0].starts_with("E 28000 no access.conf entry"),
        "{m:?}"
    );
    std::fs::write(&path, "all loopback trust\n").unwrap();
    let (_, m) = Client::connect_with(srv.addr, &[("user", "alice")], 0);
    assert_eq!(show(&m).last().unwrap(), "Z I");
}

/// Startup as `tester` over `c`; the messages up to ReadyForQuery.
fn tester_startup(c: &mut Client) -> Vec<String> {
    startup_as(c, "tester")
}

fn startup_as(c: &mut Client, user: &str) -> Vec<String> {
    c.send(F::Startup(startup(
        0,
        BTreeMap::from([
            ("user".into(), user.to_owned()),
            ("database".into(), "db1".into()),
        ]),
    )));
    show(&c.until_ready())
}

#[test]
fn tls_connections() {
    let srv = start(|c| c.ssl = true);
    let ca = srv.ca.clone().unwrap();

    // An SSLRequest gets 'S' and a handshake; the session runs over TLS.
    let mut c = Client::tls(srv.addr, common::tls_client_config(&ca, &[])).unwrap();
    assert_eq!(tester_startup(&mut c).last().unwrap(), "Z I");
    assert_eq!(show(&c.query("SELECT 1 + 1"))[1], "D 2");
    c.send(F::Terminate(Terminate::new()));
    assert!(c.recv().is_none());

    // TLS 1.2 is accepted by default (ssl_min_protocol_version).
    let tls12 = common::tls_client_config(&ca, &[&rustls::version::TLS12]);
    let mut c = Client::tls(srv.addr, tls12).unwrap();
    assert_eq!(tester_startup(&mut c).last().unwrap(), "Z I");
    let r = show(&c.query(
        "SELECT version, cipher LIKE 'TLS_ECDHE_%' FROM pg_stat_ssl WHERE pid = pg_backend_pid()",
    ));
    assert_eq!(r[1], "D TLSv1.2|t", "{r:?}");

    // Plaintext clients are still served.
    let mut c = Client::connect(srv.addr);
    assert_eq!(show(&c.query("SELECT 1"))[1], "D 1");

    // A client that does not trust the server's CA fails the handshake.
    let other = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let other_ca = common::write_tls_files(other.path());
    assert!(Client::tls(srv.addr, common::tls_client_config(&other_ca, &[])).is_err());

    // Plaintext sent right behind the SSLRequest is refused before the
    // answer (it would pass as if it had come through TLS).
    let mut sock = Client::socket(srv.addr);
    let mut b = BytesMut::new();
    F::SslNegotiation(pgwire::messages::SslNegotiationMetaMessage::PostgresSsl(
        SslRequest::new(),
    ))
    .encode(&mut b)
    .unwrap();
    F::Startup(startup(
        0,
        BTreeMap::from([("user".into(), "tester".into())]),
    ))
    .encode(&mut b)
    .unwrap();
    sock.write_all(&b).unwrap();
    let mut answer = [0u8; 1];
    assert_eq!(sock.read(&mut answer).unwrap_or(0), 0);

    // A second SSLRequest inside TLS ends the connection.
    let mut c = Client::tls(srv.addr, common::tls_client_config(&ca, &[])).unwrap();
    c.send(F::SslNegotiation(
        pgwire::messages::SslNegotiationMetaMessage::PostgresSsl(SslRequest::new()),
    ));
    assert!(c.recv().is_none());
}

#[test]
fn tls_minimum_version() {
    let srv = start(|c| {
        c.ssl = true;
        c.ssl_min_protocol_version = tidemark::server::config::TlsVersion::Tls13;
    });
    let ca = srv.ca.clone().unwrap();
    let tls12 = common::tls_client_config(&ca, &[&rustls::version::TLS12]);
    assert!(Client::tls(srv.addr, tls12).is_err());
    let mut c = Client::tls(srv.addr, common::tls_client_config(&ca, &[])).unwrap();
    assert_eq!(tester_startup(&mut c).last().unwrap(), "Z I");
}

/// Startup as `user` over `c`; the messages up to ReadyForQuery or FATAL.
fn user_startup(c: &mut Client, user: &str) -> Vec<String> {
    c.send(F::Startup(startup(
        0,
        BTreeMap::from([("user".into(), user.into())]),
    )));
    show(&c.until_ready())
}

#[test]
fn tls_access_rules_and_pg_stat_ssl() {
    let srv = start_with(
        |c| c.ssl = true,
        Some("alice all trust ssl\nu all trust nossl\ntester all trust\n"),
    );
    let tls = common::tls_client_config(&srv.ca.clone().unwrap(), &[]);

    // An ssl rule admits TLS connections only, a nossl rule plaintext
    // ones; the refusal says which kind was refused.
    let mut a = Client::tls(srv.addr, tls.clone()).unwrap();
    assert_eq!(user_startup(&mut a, "alice").last().unwrap(), "Z I");
    let (_, m) = Client::connect_with(srv.addr, &[("user", "alice")], 0);
    assert_eq!(
        show(&m),
        [
            "E 28000 no access.conf entry for host \"127.0.0.1\", user \"alice\", database \"alice\", no encryption"
        ]
    );
    let mut c = Client::tls(srv.addr, tls.clone()).unwrap();
    assert_eq!(
        user_startup(&mut c, "u"),
        [
            "E 28000 no access.conf entry for host \"127.0.0.1\", user \"u\", database \"u\", SSL encryption"
        ]
    );
    let (_u, m) = Client::connect_with(srv.addr, &[("user", "u")], 0);
    assert_eq!(show(&m).last().unwrap(), "Z I");

    // pg_stat_ssl shows every session; TLS ones with their parameters.
    let r = show(
        &a.query("SELECT ssl, version, cipher, bits FROM pg_stat_ssl WHERE pid = pg_backend_pid()"),
    );
    assert_eq!(r[1], "D t|TLSv1.3|TLS_AES_256_GCM_SHA384|256", "{r:?}");
    let mut p = Client::connect(srv.addr);
    let r = show(&p.query(
        "SELECT ssl, version IS NULL, bits IS NULL FROM pg_stat_ssl WHERE pid = pg_backend_pid()",
    ));
    assert_eq!(r[1], "D f|t|t", "{r:?}");
    let r = show(&p.query("SELECT count(*), count(cipher) FROM pg_stat_ssl"));
    assert_eq!(r[1], "D 3|1", "{r:?}");
}

#[test]
fn scram_channel_binding() {
    use sha2::{Digest, Sha256, Sha384};
    let srv = start_with(|c| c.ssl = true, Some("all all scram-sha-256\n"));
    let tls = common::tls_client_config(&srv.ca.clone().unwrap(), &[]);
    let both = ["SCRAM-SHA-256-PLUS", "SCRAM-SHA-256"];
    let connect = |mechanism: &str, scram: ScramClient, offered: &[&str]| {
        let c = Client::tls(srv.addr, tls.clone()).unwrap();
        scram_over(c, "carol", mechanism, scram, offered)
    };
    // The binding data is the hash of the certificate the client got,
    // by the certificate's signature hash: the test CA's key is rcgen's
    // default ECDSA P-384, so ecdsa-with-SHA384 and SHA-384 (not the
    // SHA-256 of the SCRAM mechanism).
    let cert = Client::tls(srv.addr, tls.clone())
        .unwrap()
        .peer_cert
        .unwrap();
    let data = Sha384::digest(&cert).to_vec();
    assert_ne!(data, Sha256::digest(&cert).to_vec());
    let plus = |d: &[u8]| ScramClient::plus("secret", d).unwrap();
    let (mut c, m) = connect("SCRAM-SHA-256-PLUS", plus(&data), &both);
    assert_eq!(show(&m)[0], "Authentication(Ok)");
    assert_eq!(show(&c.query("SELECT current_user"))[1], "D carol");

    // Another certificate's hash (a man in the middle) fails, even with
    // the right password.
    let (_, m) = connect("SCRAM-SHA-256-PLUS", plus(b"another"), &both);
    assert_eq!(show(&m), ["E 08P01 SCRAM channel binding check failed"]);
    // Plain SCRAM over TLS still works ('n').
    let (_, m) = connect("SCRAM-SHA-256", ScramClient::new("secret").unwrap(), &both);
    assert_eq!(show(&m)[0], "Authentication(Ok)");
    // 'y' when the server offered binding is a downgrade.
    let y = ScramClient::without_binding_offered("secret").unwrap();
    let (_, m) = connect("SCRAM-SHA-256", y, &both);
    let m = show(&m);
    assert!(
        m[0].starts_with("E 08P01 SCRAM channel binding negotiation error"),
        "{m:?}"
    );
    // -PLUS chosen without binding data, and binding data under the plain
    // mechanism.
    let n = ScramClient::new("secret").unwrap();
    let (_, m) = connect("SCRAM-SHA-256-PLUS", n, &both);
    assert!(
        show(&m)[0].starts_with("E 08P01 malformed SCRAM message"),
        "{m:?}"
    );
    let (_, m) = connect("SCRAM-SHA-256", plus(&data), &both);
    assert!(
        show(&m)[0].starts_with("E 08P01 malformed SCRAM message"),
        "{m:?}"
    );

    // Plaintext: -PLUS is not offered and cannot be chosen.
    let only = ["SCRAM-SHA-256"];
    let (_, m) = scram_over(
        Client::raw(srv.addr),
        "carol",
        "SCRAM-SHA-256-PLUS",
        plus(&data),
        &only,
    );
    assert_eq!(
        show(&m),
        ["E 08P01 client selected an invalid SASL authentication mechanism"]
    );
    let (_, m) = scram_connect(srv.addr, "carol", "secret");
    assert_eq!(show(&m)[0], "Authentication(Ok)");
}

/// SIGHUP on the `tidemark` binary: settings that can change do, also in
/// open sessions that have not SET them; one that needs a restart waits;
/// a file with an error changes nothing; TLS is turned on and its
/// certificate replaced without a restart.
#[test]
fn reload_on_sighup() {
    use std::process::{Child, Command};
    struct Reap(Child);
    impl Drop for Reap {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let bin = env!("CARGO_BIN_EXE_tidemark");
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let data = dir.path().join("data");
    let init = Command::new(bin)
        .args(["initdb", "-U", "tester", "-D"])
        .arg(&data)
        .output()
        .unwrap();
    assert!(init.status.success(), "{init:?}");
    let port = common::free_port();
    let conf = data.join("tidemark.conf");
    let base = format!("port = {port}\nlisten_addresses = '127.0.0.1'\n");
    std::fs::write(&conf, &base).unwrap();
    let log = dir.path().join("log");
    let mut child = Reap(
        Command::new(bin)
            .args(["server", "-D"])
            .arg(&data)
            .stderr(std::fs::File::create(&log).unwrap())
            .spawn()
            .unwrap(),
    );
    let log_text = || std::fs::read_to_string(&log).unwrap();
    let wait = |what: &str, done: &mut dyn FnMut() -> bool| {
        let start = std::time::Instant::now();
        while !done() {
            assert!(start.elapsed() < common::DEADLINE, "{what}: {}", log_text());
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
    wait("start", &mut || TcpStream::connect(addr).is_ok());
    let pid = child.0.id().to_string();
    // Rewrites the file, sends SIGHUP, and waits for `logged`.
    let reload = |text: &str, logged: &str| {
        std::fs::write(&conf, format!("{base}{text}")).unwrap();
        let before = log_text().matches(logged).count();
        assert!(
            Command::new("kill")
                .args(["-HUP", &pid])
                .status()
                .unwrap()
                .success()
        );
        wait(logged, &mut || log_text().matches(logged).count() > before);
    };
    let show_value =
        |c: &mut Client, name: &str| show(&c.query(&format!("SHOW {name}")))[1].clone();

    let mut open = Client::connect(addr);
    let mut own = Client::connect(addr);
    own.query("SET statement_timeout = '7s'");
    reload(
        "statement_timeout = 9s\nautovacuum = off\nmax_connections = 50\n",
        "parameter \"statement_timeout\" changed to \"9s\"",
    );
    wait("open session", &mut || {
        show_value(&mut open, "statement_timeout") == "D 9s"
    });
    assert_eq!(show_value(&mut own, "statement_timeout"), "D 7s");
    own.query("RESET statement_timeout");
    assert_eq!(show_value(&mut own, "statement_timeout"), "D 9s");
    assert_eq!(show_value(&mut open, "max_connections"), "D 100");
    let text = log_text();
    assert!(
        text.contains("parameter \"autovacuum\" changed to \"off\""),
        "{text}"
    );
    assert!(
        text.contains("parameter \"max_connections\" cannot be changed without restarting"),
        "{text}"
    );

    // An error anywhere: nothing changes, and the server goes on.
    reload(
        "statement_timeout = 1s\nbogus = 1\n",
        "no changes were applied",
    );
    assert_eq!(show_value(&mut open, "statement_timeout"), "D 9s");

    // The same from SQL, and what is in effect in tm_settings. Only a
    // superuser may ask.
    let setting = |c: &mut Client, name: &str| {
        show(&c.query(&format!(
            "SELECT setting, boot_val, context, pending_restart FROM tm_settings \
             WHERE name = '{name}'"
        )))[1]
            .clone()
    };
    assert_eq!(setting(&mut open, "statement_timeout"), "D 9s|0|reload|f");
    assert_eq!(setting(&mut open, "max_connections"), "D 100|100|restart|t");
    std::fs::write(&conf, format!("{base}statement_timeout = 11s\n")).unwrap();
    assert_eq!(show(&open.query("SELECT pg_reload_conf()"))[1], "D t");
    wait("pg_reload_conf", &mut || {
        setting(&mut open, "statement_timeout") == "D 11s|0|reload|f"
    });
    assert_eq!(setting(&mut open, "max_connections"), "D 100|100|restart|f");
    assert_eq!(show_value(&mut open, "statement_timeout"), "D 11s");
    open.query("CREATE USER alice");
    let (mut alice, _) = Client::connect_with(addr, &[("user", "alice")], 0);
    assert_eq!(
        show(&alice.query("SELECT pg_reload_conf()"))[0],
        "E 42501 permission denied for function pg_reload_conf"
    );

    // TLS on; then a new certificate under the same name, for new
    // connections (the open one goes on).
    let ca = common::write_tls_files(&data);
    reload("ssl = on\n", "parameter \"ssl\" changed to \"on\"");
    let mut tls = None;
    wait("tls", &mut || {
        tls = Client::tls(addr, common::tls_client_config(&ca, &[])).ok();
        tls.is_some()
    });
    let mut tls = tls.unwrap();
    assert_eq!(tester_startup(&mut tls).last().unwrap(), "Z I");
    let ca = common::write_tls_files(&data);
    reload("ssl = on\n", "reloading configuration files");
    wait("new certificate", &mut || {
        Client::tls(addr, common::tls_client_config(&ca, &[])).is_ok()
    });
    assert_eq!(show(&tls.query("SELECT 1"))[1], "D 1");
    // A broken certificate keeps the last good one.
    std::fs::write(data.join("server.crt"), "junk").unwrap();
    reload("ssl = on\n", "TLS configuration was not reloaded");
    assert!(Client::tls(addr, common::tls_client_config(&ca, &[])).is_ok());

    assert!(
        Command::new("kill")
            .args(["-TERM", &pid])
            .status()
            .unwrap()
            .success()
    );
    assert!(child.0.wait().unwrap().success(), "{}", log_text());
}

/// Runs `sql` through the extended protocol, with parameters in binary.
fn extended(c: &mut Client, sql: &str, types: Vec<u32>, args: Vec<Option<Bytes>>) -> Vec<String> {
    c.send(F::Parse(Parse::new(None, sql.into(), types)));
    c.send(F::Bind(Bind::new(None, None, vec![1], args, vec![])));
    c.send(F::Execute(Execute::new(None, 0)));
    c.send(F::Sync(SyncMsg::new()));
    show(&c.until_ready())
}

/// JDBC, asyncpg and others end a failed transaction with the extended
/// protocol.
#[test]
fn a_failed_block_can_be_ended_with_the_extended_protocol() {
    let srv = start(|_| {});
    let mut c = Client::connect(srv.addr);
    let mut run = |sql: &str| extended(&mut c, sql, vec![], vec![]);
    run("CREATE TABLE t (id int)");
    assert_eq!(run("BEGIN"), ["1", "2", "C BEGIN", "Z T"]);
    run("INSERT INTO t VALUES (1)");
    run("SAVEPOINT s");
    assert_eq!(run("SELECT 1/0").last().unwrap(), "Z E");
    let refused = run("SELECT 1");
    assert!(refused[1].starts_with("E 25P02"), "{refused:?}");
    assert_eq!(
        run("ROLLBACK TO SAVEPOINT s"),
        ["1", "2", "C ROLLBACK", "Z T"]
    );
    assert_eq!(run("COMMIT"), ["1", "2", "C COMMIT", "Z I"]);
    run("BEGIN");
    run("SELECT 1/0");
    assert_eq!(run("ROLLBACK"), ["1", "2", "C ROLLBACK", "Z I"]);
    run("BEGIN");
    run("SELECT 1/0");
    assert_eq!(run("COMMIT"), ["1", "2", "C ROLLBACK", "Z I"]);
    assert_eq!(run("SELECT count(*) FROM t")[2], "D 1");
}

#[test]
fn deallocate_forgets_prepared_statements() {
    let srv = start(|_| {});
    let mut c = Client::connect(srv.addr);
    let prepare = |c: &mut Client, name: &str| {
        c.send(F::Parse(Parse::new(
            Some(name.into()),
            "SELECT 1".into(),
            vec![],
        )));
        c.send(F::Sync(SyncMsg::new()));
        show(&c.until_ready())
    };
    assert_eq!(prepare(&mut c, "a"), ["1", "Z I"]);
    assert_eq!(prepare(&mut c, "b"), ["1", "Z I"]);
    assert_eq!(show(&c.query("DEALLOCATE a")), ["C DEALLOCATE", "Z I"]);
    assert_eq!(prepare(&mut c, "a"), ["1", "Z I"]);
    assert!(prepare(&mut c, "b")[0].starts_with("E 42P05"));
    // Unknown: an error, which fails the block it is in.
    c.query("BEGIN");
    let r = show(&c.query("DEALLOCATE nope"));
    assert!(r[0].starts_with("E 26000"), "{r:?}");
    assert_eq!(r[1], "Z E");
    c.query("ROLLBACK");
    assert_eq!(
        extended(&mut c, "DEALLOCATE ALL", vec![], vec![]),
        ["1", "2", "C DEALLOCATE ALL", "Z I"]
    );
    assert_eq!(prepare(&mut c, "a"), ["1", "Z I"]);
    assert_eq!(show(&c.query("DISCARD ALL")), ["C DISCARD ALL", "Z I"]);
    assert_eq!(prepare(&mut c, "a"), ["1", "Z I"]);
}

#[test]
fn arrays_can_be_sent_in_binary() {
    let srv = start(|_| {});
    let mut c = Client::connect(srv.addr);
    let ints = |items: &[Option<i32>]| {
        let mut b = Vec::new();
        for n in [1, 1, 23, items.len() as i32, 1] {
            b.extend_from_slice(&i32::to_be_bytes(n));
        }
        for i in items {
            match i {
                None => b.extend_from_slice(&(-1i32).to_be_bytes()),
                Some(i) => {
                    b.extend_from_slice(&4i32.to_be_bytes());
                    b.extend_from_slice(&i.to_be_bytes());
                }
            }
        }
        b
    };
    let sql = "SELECT count(*) FROM generate_series(1, 9) AS g(n) WHERE n = ANY ($1)";
    let good = ints(&[Some(2), None, Some(5), Some(70)]);
    let r = extended(&mut c, sql, vec![1007], vec![Some(good.clone().into())]);
    assert_eq!(r[2], "D 2");
    let oids: Vec<u8> = [1i32, 0, 26, 1, 1, 4, 8]
        .iter()
        .flat_map(|n| n.to_be_bytes())
        .collect();
    let r = extended(&mut c, sql, vec![1028], vec![Some(oids.into())]);
    assert_eq!(r[2], "D 1");
    let empty: Vec<u8> = [0i32, 0, 23].iter().flat_map(|n| n.to_be_bytes()).collect();
    let r = extended(&mut c, sql, vec![1007], vec![Some(empty.into())]);
    assert_eq!(r[2], "D 0");
    // Cut short anywhere, or of another type: an error, not a panic.
    for n in 0..good.len() {
        let cut = Bytes::copy_from_slice(&good[..n]);
        let r = extended(&mut c, sql, vec![1007], vec![Some(cut)]);
        assert!(r[1].starts_with("E 22P03"), "{n}: {r:?}");
    }
    let r = extended(&mut c, sql, vec![1016], vec![Some(good.into())]);
    assert!(r[1].starts_with("E 22P03"), "{r:?}");
}

/// Describe tells the types that the statement gives its parameters, and
/// then takes binary values of them (asyncpg, pgx, tokio-postgres).
#[test]
fn describe_infers_parameter_types() {
    let srv = start(|_| {});
    let mut c = Client::connect(srv.addr);
    c.query(
        "CREATE TABLE t (id int PRIMARY KEY, b bigint, n numeric(9,2), v varchar(5), \
         ts timestamptz, ok boolean)",
    );
    let describe = |c: &mut Client, sql: &str, declared: Vec<u32>| {
        c.send(F::Parse(Parse::new(None, sql.into(), declared)));
        c.send(F::Describe(Describe::new(b'S', None)));
        c.send(F::Sync(SyncMsg::new()));
        show(&c.until_ready())[1].clone()
    };
    for (sql, types) in [
        (
            "INSERT INTO t VALUES ($1, $2, $3, $4, $5, $6)",
            "t [23, 20, 1700, 1043, 1184, 16]",
        ),
        (
            "INSERT INTO t (v, id) VALUES ('a', $1), ($2, 2) \
             ON CONFLICT (id) DO UPDATE SET b = $3 WHERE t.n > $4",
            "t [23, 1043, 20, 1700]",
        ),
        ("UPDATE t SET v = $1 WHERE id = $2", "t [1043, 23]"),
        ("DELETE FROM t WHERE ts < $1", "t [1184]"),
        (
            "SELECT id FROM t WHERE id = ANY ($1) LIMIT $2",
            "t [1007, 20]",
        ),
        ("SELECT * FROM t WHERE $1 IS NULL OR id = $1", "t [23]"),
        ("SELECT id FROM t WHERE b = ANY ($1::int8[])", "t [1016]"),
        ("SELECT id FROM t WHERE id = ANY ($1::oid[])", "t [1028]"),
        ("SELECT id + $1 FROM t WHERE v LIKE $2", "t [23, 25]"),
        (
            "SELECT 1 FROM t WHERE EXISTS (SELECT 1 FROM t u WHERE u.b = $1)",
            "t [20]",
        ),
        ("SELECT $1::date", "t [1082]"),
        // As int and as bigint: the wider.
        ("SELECT id FROM t WHERE id = $1 AND b = $1", "t [20]"),
        // Nothing to go by, or no one type: text.
        ("SELECT $1", "t [25]"),
        ("SELECT id FROM t WHERE id = $1 AND ts = $1", "t [25]"),
        ("SET application_name = 'x'", "t []"),
    ] {
        assert_eq!(describe(&mut c, sql, vec![]), types, "{sql}");
    }
    // A declared type stays.
    let sql = "SELECT id FROM t WHERE id = $1 AND b = $2";
    assert_eq!(describe(&mut c, sql, vec![20]), "t [20, 20]");

    let bind = |c: &mut Client, args: Vec<Option<Bytes>>, format: i16| {
        c.send(F::Bind(Bind::new(None, None, vec![format], args, vec![])));
        c.send(F::Execute(Execute::new(None, 0)));
        c.send(F::Sync(SyncMsg::new()));
        show(&c.until_ready())
    };
    describe(
        &mut c,
        "INSERT INTO t (id, b, v) VALUES ($1, $2, $3)",
        vec![],
    );
    let binary = vec![
        Some(Bytes::copy_from_slice(&7i32.to_be_bytes())),
        Some(Bytes::copy_from_slice(&(1i64 << 40).to_be_bytes())),
        Some(Bytes::from("abc")),
    ];
    assert_eq!(bind(&mut c, binary, 1), ["2", "C INSERT 0 1", "Z I"]);
    let text = ["8", "9", "x"].map(|s| Some(Bytes::from(s))).to_vec();
    assert_eq!(bind(&mut c, text, 0), ["2", "C INSERT 0 1", "Z I"]);
    describe(&mut c, "SELECT $1 || '!', id FROM t WHERE v = $2", vec![]);
    let binary = ["hi", "abc"].map(|s| Some(Bytes::from(s))).to_vec();
    assert_eq!(bind(&mut c, binary, 1)[1], "D hi!|7");
    // Mixed uses of a value that is text to the client.
    describe(&mut c, "SELECT id FROM t WHERE id = $1 AND v < $1", vec![]);
    assert_eq!(bind(&mut c, vec![Some(Bytes::from("8"))], 1).len(), 3);

    // An error fails the block.
    c.query("BEGIN");
    let r = describe(&mut c, "SELECT nope FROM t WHERE id = $1", vec![]);
    assert!(r.starts_with("E 42703"), "{r}");
    assert_eq!(show(&c.query("COMMIT")), ["C ROLLBACK", "Z I"]);
}

/// asyncpg sends Flush, not Sync, and waits for the answer.
#[test]
fn an_error_is_sent_before_sync() {
    let srv = start(|_| {});
    let mut c = Client::connect(srv.addr);
    c.send(F::Parse(Parse::new(None, "SELECT nope".into(), vec![])));
    c.send(F::Describe(Describe::new(b'S', None)));
    c.send(F::Flush(pgwire::messages::extendedquery::Flush::new()));
    let before = [c.recv().unwrap(), c.recv().unwrap()];
    assert_eq!(show(&before), ["1", "t []"]);
    let e = show(&[c.recv().expect("the error without a Sync")]);
    assert!(e[0].starts_with("E 42703"), "{e:?}");
    c.send(F::Sync(SyncMsg::new()));
    assert_eq!(show(&c.until_ready()), ["Z I"]);
}

/// SQL knows a portal as a cursor: asyncpg moves its cursors with MOVE.
#[test]
fn a_portal_can_be_moved_and_closed_as_a_cursor() {
    let srv = start(|_| {});
    let mut c = Client::connect(srv.addr);
    c.query("BEGIN");
    c.send(F::Parse(Parse::new(
        None,
        "SELECT generate_series(1, 9)".into(),
        vec![],
    )));
    c.send(F::Bind(Bind::new(
        Some("p".into()),
        None,
        vec![],
        vec![],
        vec![],
    )));
    c.send(F::Sync(SyncMsg::new()));
    c.until_ready();
    let mut ask = |sql: &str| show(&c.query(sql));
    assert_eq!(ask("MOVE FORWARD 3 p"), ["C MOVE 3", "Z T"]);
    assert_eq!(
        ask("FETCH 2 FROM p")[1..],
        ["D 4", "D 5", "C FETCH 2", "Z T"]
    );
    c.send(F::Execute(Execute::new(Some("p".into()), 1)));
    c.send(F::Sync(SyncMsg::new()));
    assert_eq!(show(&c.until_ready()), ["D 6", "s", "Z T"]);
    let mut ask = |sql: &str| show(&c.query(sql));
    assert_eq!(ask("CLOSE p"), ["C CLOSE CURSOR", "Z T"]);
    assert_eq!(ask("CLOSE p").last().map(String::as_str), Some("Z E"));
}

/// Rows that did not fit in the statement's memory reach the client on
/// every path, and nothing is left of them on disk.
#[test]
fn results_larger_than_work_mem_are_sent_whole() {
    let srv = start(|c| c.work_mem = 64 << 10);
    let mut c = Client::connect(srv.addr);
    let sql = "SELECT i, repeat('x', 100) FROM generate_series(1, 3000) i ORDER BY i DESC";
    let ids = |shown: &[String]| -> Vec<u32> {
        let rows = shown.iter().filter_map(|m| m.strip_prefix("D "));
        rows.map(|r| r.split('|').next().unwrap().parse().unwrap())
            .collect()
    };
    let all: Vec<u32> = (1..=3000).rev().collect();
    let r = show(&c.query(sql));
    assert_eq!(ids(&r), all);
    assert_eq!(r[r.len() - 2..], ["C SELECT 3000", "Z I"]);

    // In parts, as with a fetch size.
    c.query("BEGIN");
    c.send(F::Parse(Parse::new(None, sql.into(), vec![])));
    c.send(F::Bind(Bind::new(None, None, vec![], vec![], vec![])));
    for n in [700, 1300, 0] {
        c.send(F::Execute(Execute::new(None, n)));
    }
    c.send(F::Sync(SyncMsg::new()));
    let r = show(&c.until_ready());
    assert_eq!(ids(&r), all);
    assert_eq!(r.iter().filter(|m| *m == "s").count(), 2);
    c.query("COMMIT");

    let copied = c.query(&format!("COPY ({sql}) TO STDOUT"));
    let lines = copied.iter().filter(|m| matches!(m, B::CopyData(_)));
    assert_eq!(lines.count(), 3000);
}

#[test]
fn json_is_sent_and_taken_in_binary() {
    let srv = start(|_| {});
    let mut c = Client::connect(srv.addr);
    c.query("CREATE TABLE t (a json, b jsonb)");
    let doc = |b: &'static [u8]| Some(Bytes::from_static(b));
    let r = extended(
        &mut c,
        "INSERT INTO t VALUES ($1, $2) RETURNING a, b, b @> '{\"b\": 2}'",
        vec![114, 3802],
        vec![doc(b"{\"b\":1}"), doc(b"\x01{\"b\":2, \"a\":1}")],
    );
    assert_eq!(r[2], "D {\"b\":1}|{\"a\": 1, \"b\": 2}|t");
    let r = extended(&mut c, "SELECT $1::jsonb", vec![3802], vec![doc(b"\x02{}")]);
    assert!(r[1].starts_with("E 22P03"), "{r:?}");
    // The client learns why a text is not JSON.
    let e = c.query("SELECT '[1,'::json");
    let B::ErrorResponse(e) = &e[0] else {
        panic!("{e:?}")
    };
    assert_eq!(field(&e.fields, b'C'), "22P02");
    assert_eq!(
        field(&e.fields, b'D'),
        "The input string ended unexpectedly."
    );
}

/// asyncpg compares columns of the type "char" with bytes, and SQLAlchemy
/// takes only a zero byte for none.
#[test]
fn one_letter_columns_of_the_catalogs_have_their_type() {
    let srv = start(|_| {});
    let mut c = Client::connect(srv.addr);
    c.query("CREATE TABLE t (id int GENERATED ALWAYS AS IDENTITY, b int)");
    let sql = "SELECT a.attidentity AS i, a.attname, a.attidentity || '' FROM pg_class c
               JOIN pg_attribute a ON a.attrelid = c.oid WHERE c.relname = 't' ORDER BY a.attnum";
    c.send(F::Parse(Parse::new(None, sql.into(), vec![])));
    c.send(F::Bind(Bind::new(None, None, vec![], vec![], vec![1])));
    c.send(F::Describe(Describe::new(b'P', None)));
    c.send(F::Execute(Execute::new(None, 0)));
    c.send(F::Sync(SyncMsg::new()));
    let r = show(&c.until_ready());
    assert_eq!(
        r[2..5],
        [
            "T i:18:1,attname:25:1,?column?:25:1",
            "D a|id|a",
            "D 0x00|b|"
        ]
    );
    // A cast says the type of a parameter that nothing reads.
    let sql = "SELECT pg_get_viewdef(1::oid, $1::bool), $2::regclass";
    c.send(F::Parse(Parse::new(None, sql.into(), vec![])));
    c.send(F::Describe(Describe::new(b'S', None)));
    c.send(F::Sync(SyncMsg::new()));
    assert_eq!(show(&c.until_ready())[1], "t [16, 25]");
}
