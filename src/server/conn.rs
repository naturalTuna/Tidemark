//! One client connection (DESIGN r15): the startup handshake, then the
//! simple and extended query protocols on a blocking socket. Messages are
//! encoded and decoded with pgwire's codec; the loop itself is ours.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use bytes::{BufMut, Bytes, BytesMut};
use pgwire::messages::cancel::CancelRequest;
use pgwire::messages::copy::{CopyData, CopyDone, CopyInResponse, CopyOutResponse};
use pgwire::messages::data::{
    DataRow, FieldDescription, NoData, ParameterDescription, RowDescription,
};
use pgwire::messages::extendedquery::{
    Bind, BindComplete, Close, CloseComplete, Describe, Execute, Parse, ParseComplete,
    PortalSuspended,
};
use pgwire::messages::response::{
    CommandComplete, EmptyQueryResponse, ErrorResponse, NoticeResponse, ReadyForQuery, SslResponse,
    TransactionStatus,
};
use pgwire::messages::startup::{
    Authentication, BackendKeyData, NegotiateProtocolVersion, ParameterStatus,
    PasswordMessageFamily, SecretKey, Startup,
};
use pgwire::messages::{
    DecodeContext, PgWireBackendMessage as B, PgWireFrontendMessage as F, ProtocolVersion,
    SslNegotiationMetaMessage,
};
use sqlparser::ast;

use super::Shared;
use super::access::Method;
use super::log::log;
use super::tls::{Stream, TlsServer};
use crate::auth::scram::{
    Binding, MECHANISM, MECHANISM_PLUS, ScramError, ServerExchange, Verifier,
};
use crate::catalog::UserInfo;
use crate::sql::binder::{CopySource, Kind, Utility, classify};
use crate::sql::cursor::Direction;
use crate::sql::datum::format_value;
use crate::sql::error::{SqlError, code};
use crate::sql::params::{self, ParamType, PlanCache};
use crate::sql::plan::OutCol;
use crate::sql::session::Deallocate;
use crate::sql::settings::SERVER_VERSION;
use crate::sql::spill::Rows;
use crate::sql::{CopyOut, Database, QueryResult, Session};
use crate::types::{DataType, Value};

/// Flush the output buffer once it holds this much.
const FLUSH_AT: usize = 64 * 1024;

/// Why a connection ended abnormally.
#[derive(Debug, thiserror::Error)]
pub enum ConnError {
    #[error(transparent)]
    Io(#[from] std::io::Error),

    #[error("protocol violation: {0}")]
    Protocol(String),

    /// The rows of a result, read from a temporary file.
    #[error("could not send the result: {0}")]
    Result(#[from] SqlError),

    #[error("idle-in-transaction timeout")]
    IdleInTransaction,
}

type Result<T> = std::result::Result<T, ConnError>;

/// A prepared statement (Parse).
struct Prepared {
    sql: Rc<str>,
    /// `None` for an empty query string.
    stmt: Option<Rc<ast::Statement>>,
    /// Parameter type OIDs (0: unspecified), one per parameter.
    types: Vec<u32>,
    params: Rc<[ParamType]>,
    /// A query or DML statement: bound once and cached in `cache`
    /// (utility statements get their parameters substituted at Bind).
    plannable: bool,
    /// Shared with its portals, which may outlive it (Close, or the
    /// unnamed statement parsed again).
    cache: Rc<RefCell<PlanCache>>,
}

impl Prepared {
    /// Gives the parameters of unspecified type the one the statement uses
    /// them as, or else text, before the client is told: it then sends
    /// values of those types.
    fn settle_types(&mut self, session: &mut Session) -> std::result::Result<(), SqlError> {
        // Nothing is bound in a failed block.
        if !self.types.contains(&0) || session.status() == 'E' {
            return Ok(());
        }
        let used = match &self.stmt {
            Some(s) if self.plannable => session.parameter_oids(s, &self.params)?,
            _ => Vec::new(),
        };
        let mut params = self.params.to_vec();
        for (i, (oid, param)) in self.types.iter_mut().zip(&mut params).enumerate() {
            if *oid == 0 {
                let known = used.get(i).copied().flatten();
                *oid = known.unwrap_or(DataType::Text.oid());
                *param = known.map_or(ParamType::AsText, ParamType::from_oid);
            }
        }
        self.params = params.into();
        // Its plan was for the types before.
        self.cache = Rc::default();
        Ok(())
    }
}

/// Rows of a portal not sent yet (Execute with a row limit).
struct Pending {
    rows: Rows,
    columns: Vec<OutCol>,
    tag: String,
}

/// A bound statement (Bind).
struct Portal {
    sql: Rc<str>,
    /// `None` once run to completion (or for an empty query string).
    stmt: Option<PortalStmt>,
    formats: Vec<i16>,
    pending: Option<Pending>,
}

enum PortalStmt {
    /// A utility statement with its parameters substituted.
    Substituted(Box<ast::Statement>),
    /// A query or DML statement and its parameter values.
    Prepared {
        stmt: Rc<ast::Statement>,
        types: Rc<[ParamType]>,
        values: Vec<Option<String>>,
        cache: Rc<RefCell<PlanCache>>,
    },
}

/// Serves one client until it disconnects.
/// Without a database (a standby) every client is refused after startup.
pub fn serve(
    db: Option<&Arc<Database>>,
    shared: &Shared,
    tls: Option<&Arc<TlsServer>>,
    stream: TcpStream,
    peer: SocketAddr,
) {
    // Without it (out of descriptors) a termination waits for the client's
    // next message.
    let wake = stream.try_clone().ok();
    let mut c = Conn {
        stream: Stream::Plain(stream),
        tls: tls.cloned(),
        input: BytesMut::with_capacity(8192),
        out: BytesMut::with_capacity(8192),
        ctx: DecodeContext::default(),
        idle_deadline: None,
        read_timeout_set: false,
    };
    match c.startup(db, shared, peer) {
        Ok(Some(mut session)) => {
            let pid = session.pid();
            log("LOG", Some(pid), &format!("connection from {peer}"));
            if let Some(sock) = wake {
                // Ends a blocked read, as the server's shutdown does; the
                // write side stays open for the goodbye.
                session.interrupt().set_waker(move || {
                    let _ = sock.shutdown(Shutdown::Read);
                });
            }
            let r = c.run(&mut session, shared);
            shared.active.fetch_sub(1, Ordering::SeqCst);
            match r {
                Ok(()) => log("LOG", Some(pid), "disconnection"),
                Err(e) => log("LOG", Some(pid), &format!("disconnection: {e}")),
            }
        }
        Ok(None) => {}
        Err(e) => log("LOG", None, &format!("connection from {peer} failed: {e}")),
    }
    c.stream.close();
}

struct Conn {
    stream: Stream,
    /// The TLS configuration when ssl = on.
    tls: Option<Arc<TlsServer>>,
    input: BytesMut,
    out: BytesMut,
    ctx: DecodeContext,
    /// While waiting for a message idle in a transaction: when to give up
    /// (idle_in_transaction_session_timeout).
    idle_deadline: Option<Instant>,
    /// Whether the socket has a read timeout (left from such a wait).
    read_timeout_set: bool,
}

impl Conn {
    /// The next message (`None` at end of input).
    fn read(&mut self) -> Result<Option<F>> {
        loop {
            match F::decode(&mut self.input, &self.ctx) {
                Ok(Some(m)) => return Ok(Some(m)),
                Ok(None) => {}
                Err(e) => return Err(ConnError::Protocol(e.to_string())),
            }
            let mut chunk = [0u8; 8192];
            let n = match self.wait_and_read(&mut chunk)? {
                Some(0) => return Ok(None),
                Some(n) => n,
                None => continue,
            };
            self.input.extend_from_slice(&chunk[..n]);
        }
    }

    /// One read from the client, bounded by `idle_deadline` (`None`: the
    /// socket's timeout ended it, look at the deadline again). Without a
    /// deadline this costs no extra system call.
    fn wait_and_read(&mut self, chunk: &mut [u8]) -> Result<Option<usize>> {
        let Some(deadline) = self.idle_deadline else {
            if self.read_timeout_set {
                self.stream.set_read_timeout(None)?;
                self.read_timeout_set = false;
            }
            return Ok(Some(self.stream.read(chunk)?));
        };
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ConnError::IdleInTransaction);
        }
        self.stream.set_read_timeout(Some(left))?;
        self.read_timeout_set = true;
        match self.stream.read(chunk) {
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => Ok(None),
            r => Ok(Some(r?)),
        }
    }

    fn send(&mut self, m: B) -> Result<()> {
        m.encode(&mut self.out)
            .map_err(|e| ConnError::Protocol(e.to_string()))?;
        if self.out.len() >= FLUSH_AT {
            self.flush()?;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        self.stream.write_all(&self.out)?;
        self.out.clear();
        self.stream.flush()?;
        Ok(())
    }

    fn fatal(&mut self, code: &str, msg: &str) -> Result<()> {
        self.fatal_detail(code, msg, None)
    }

    fn fatal_detail(&mut self, code: &str, msg: &str, detail: Option<&str>) -> Result<()> {
        let mut fields = vec![
            (b'S', "FATAL".to_owned()),
            (b'V', "FATAL".to_owned()),
            (b'C', code.to_owned()),
            (b'M', msg.to_owned()),
        ];
        if let Some(d) = detail {
            fields.push((b'D', d.to_owned()));
        }
        self.send(B::ErrorResponse(ErrorResponse::new(fields)))?;
        self.flush()
    }

    fn error(&mut self, e: &SqlError) -> Result<()> {
        let mut fields = vec![
            (b'S', "ERROR".to_owned()),
            (b'V', "ERROR".to_owned()),
            (b'C', e.code.to_owned()),
            (b'M', e.message.clone()),
        ];
        if let Some(d) = &e.detail {
            fields.push((b'D', d.clone()));
        }
        if let Some(c) = &e.context {
            fields.push((b'W', c.clone()));
        }
        self.send(B::ErrorResponse(ErrorResponse::new(fields)))
    }

    fn ready(&mut self, session: &mut Session) -> Result<()> {
        for (n, v) in session.take_reports() {
            self.send(B::ParameterStatus(ParameterStatus::new(n, v)))?;
        }
        let status = match session.status() {
            'T' => TransactionStatus::Transaction,
            'E' => TransactionStatus::Error,
            _ => TransactionStatus::Idle,
        };
        self.send(B::ReadyForQuery(ReadyForQuery::new(status)))?;
        self.flush()
    }

    /// A cancel request (a connection of its own, answered by closing it,
    /// as in PostgreSQL). Not subject to access.conf: the key is the
    /// credential. A wrong key is only logged.
    fn cancel_request(&mut self, db: Option<&Arc<Database>>, c: &CancelRequest) {
        // pgwire decodes the key as bytes; protocol 3.0 keys are 4 bytes
        // in network order, as BackendKeyData sent them.
        let key = match &c.secret_key {
            SecretKey::I32(k) => Some(*k),
            SecretKey::Bytes(b) => <[u8; 4]>::try_from(b.as_ref()).ok().map(i32::from_be_bytes),
        };
        let pid = u32::try_from(c.pid).ok();
        let (Some(db), Some(pid), Some(key)) = (db, pid, key) else {
            return;
        };
        if db.activity().interrupt_with_key(pid, key).is_none() {
            log(
                "LOG",
                None,
                &format!("no process {pid} with the key in a cancel request"),
            );
        } else if db.cancel_request(pid, key) {
            log("LOG", Some(pid), "statement canceled by cancel request");
        }
    }

    /// Answers an SSLRequest: 'S' and the TLS handshake with ssl = on,
    /// 'N' otherwise (one byte, not a framed message).
    fn ssl_request(&mut self) -> Result<()> {
        let (Some(config), Stream::Plain(sock)) = (&self.tls, &self.stream) else {
            if matches!(self.stream, Stream::Tls(_)) {
                return Err(ConnError::Protocol(
                    "an SSL request inside an SSL connection".into(),
                ));
            }
            self.send(B::SslResponse(SslResponse::Refuse))?;
            return self.flush();
        };
        if !self.input.is_empty() {
            // Bytes sent before the handshake would pass as if they had
            // come through TLS (PostgreSQL refuses them too:
            // CVE-2021-23214).
            return Err(ConnError::Protocol(
                "received unencrypted data after SSL request".into(),
            ));
        }
        let (config, sock) = (config.config.clone(), sock.try_clone()?);
        self.out.put_u8(b'S');
        self.flush()?;
        self.stream = Stream::accept_tls(sock, config)?;
        Ok(())
    }

    /// The startup handshake; `None` if the connection ends during it.
    fn startup(
        &mut self,
        db: Option<&Arc<Database>>,
        shared: &Shared,
        peer: SocketAddr,
    ) -> Result<Option<Session>> {
        let startup = loop {
            let Some(m) = self.read()? else {
                return Ok(None);
            };
            match m {
                F::SslNegotiation(SslNegotiationMetaMessage::PostgresSsl(_)) => {
                    self.ssl_request()?;
                }
                F::SslNegotiation(SslNegotiationMetaMessage::PostgresGss(_)) => {
                    self.out.put_u8(b'N');
                    self.flush()?;
                }
                F::SslNegotiation(SslNegotiationMetaMessage::None) => {
                    self.ctx.awaiting_frontend_ssl = false;
                }
                F::CancelRequest(c) => {
                    self.cancel_request(db, &c);
                    return Ok(None);
                }
                F::Startup(s) => break s,
                _ => return Err(ConnError::Protocol("expected a startup message".into())),
            }
        };
        self.ctx.awaiting_frontend_startup = false;
        self.ctx.protocol_version = ProtocolVersion::PROTOCOL3_0;
        if startup.protocol_number_minor > 0 {
            let unsupported = startup
                .parameters
                .keys()
                .filter(|k| k.starts_with("_pq_."))
                .cloned()
                .collect();
            self.send(B::NegotiateProtocolVersion(NegotiateProtocolVersion::new(
                0,
                unsupported,
            )))?;
        }
        let params = &startup.parameters;
        let Some(user) = params.get("user").filter(|u| !u.is_empty()).cloned() else {
            self.fatal(
                code::INVALID_AUTHORIZATION,
                "no PostgreSQL user name specified in startup packet",
            )?;
            return Ok(None);
        };
        let database = params
            .get("database")
            .filter(|d| !d.is_empty())
            .cloned()
            .unwrap_or_else(|| user.clone());
        if shared.shutting_down.load(Ordering::SeqCst) {
            self.fatal("57P03", "the database system is shutting down")?;
            return Ok(None);
        }
        let Some(db) = db else {
            // PostgreSQL's wording for a standby with hot_standby = off.
            self.fatal_detail(
                "57P03",
                "the database system is not accepting connections",
                Some("Hot standby mode is disabled."),
            )?;
            return Ok(None);
        };
        if let Err(e) = db.accepting() {
            // A reader node before it can vouch for what it reads.
            self.fatal_detail(
                "57P03",
                "the database system is not yet accepting connections",
                Some(&e.to_string()),
            )?;
            return Ok(None);
        }
        let host = crate::server::config::canonical(peer.ip());
        let tls = self.stream.is_tls();
        let scram = match shared.access.rules().method(&user, peer.ip(), tls) {
            Some(Method::Trust) => false,
            Some(Method::Scram) => true,
            found => {
                let what = if found.is_none() {
                    "no access.conf entry for"
                } else {
                    "access.conf rejects connection for"
                };
                // With ssl = on, which kind of connection was refused
                // (rules may name one; PostgreSQL words it the same).
                let enc = match (&self.tls, tls) {
                    (None, _) => "",
                    (Some(_), true) => ", SSL encryption",
                    (Some(_), false) => ", no encryption",
                };
                self.fatal(
                    code::INVALID_AUTHORIZATION,
                    &format!(
                        "{what} host \"{host}\", user \"{user}\", database \"{database}\"{enc}"
                    ),
                )?;
                log("LOG", None, &format!("rejected connection from {peer}"));
                return Ok(None);
            }
        };
        let Some(info) = self.authenticate(db, shared, scram, &user, peer)? else {
            return Ok(None);
        };
        if shared.active.fetch_add(1, Ordering::SeqCst) >= shared.cfg.max_connections {
            shared.active.fetch_sub(1, Ordering::SeqCst);
            self.fatal(
                code::TOO_MANY_CONNECTIONS,
                "sorry, too many clients already",
            )?;
            return Ok(None);
        }
        match self.open_session(db, &startup, &info, &database, peer) {
            Ok(Some(s)) => Ok(Some(s)),
            other => {
                shared.active.fetch_sub(1, Ordering::SeqCst);
                other
            }
        }
    }

    /// Checks the user and, under `scram`, the password; `None` if the
    /// connection was refused or ended.
    fn authenticate(
        &mut self,
        db: &Database,
        shared: &Shared,
        scram: bool,
        user: &str,
        peer: SocketAddr,
    ) -> Result<Option<UserInfo>> {
        let found = match db.lookup_user(user) {
            Ok(u) => u,
            Err(e) => {
                self.fatal(e.code, &e.message)?;
                return Ok(None);
            }
        };
        if scram {
            // An unknown user or one without a password gets a mock
            // exchange that fails like a wrong password: user names do
            // not leak (PostgreSQL does the same).
            // An expired password fails like a wrong one, too.
            let expired = found
                .as_ref()
                .and_then(|u| u.valid_until)
                .is_some_and(|t| t < crate::stats::now_micros());
            let verifier = found
                .as_ref()
                .filter(|_| !expired)
                .and_then(|u| u.password.as_deref())
                .and_then(Verifier::parse);
            let Some(outcome) = self.scram(verifier, user, &shared.mock_secret)? else {
                return Ok(None);
            };
            match outcome {
                Ok(()) => {}
                Err(ScramError::Failed) => {
                    let reason = match &found {
                        None => format!("Role \"{user}\" does not exist."),
                        Some(u) if u.password.is_none() => {
                            format!("User \"{user}\" has no password assigned.")
                        }
                        Some(_) if expired => {
                            format!("User \"{user}\" has an expired password.")
                        }
                        Some(_) => "Password does not match.".to_owned(),
                    };
                    log(
                        "LOG",
                        None,
                        &format!(
                            "password authentication failed for user \"{user}\" from {peer}: {reason}"
                        ),
                    );
                    self.fatal(
                        code::INVALID_PASSWORD,
                        &format!("password authentication failed for user \"{user}\""),
                    )?;
                    return Ok(None);
                }
                Err(e) => {
                    self.fatal(code::PROTOCOL_VIOLATION, &e.to_string())?;
                    return Ok(None);
                }
            }
        }
        let Some(info) = found else {
            self.fatal(
                code::INVALID_AUTHORIZATION,
                &format!("role \"{user}\" does not exist"),
            )?;
            return Ok(None);
        };
        if !info.can_login {
            self.fatal(
                code::INVALID_AUTHORIZATION,
                &format!("role \"{user}\" is not permitted to log in"),
            )?;
            return Ok(None);
        }
        Ok(Some(info))
    }

    /// The SASL SCRAM-SHA-256 exchange, offering SCRAM-SHA-256-PLUS
    /// first over TLS when the certificate allows channel binding;
    /// `None` if the client left or broke the protocol.
    fn scram(
        &mut self,
        verifier: Option<Verifier>,
        user: &str,
        secret: &[u8],
    ) -> Result<Option<std::result::Result<(), ScramError>>> {
        let end_point = match (&self.stream, &self.tls) {
            (Stream::Tls(_), Some(tls)) => tls.end_point.clone(),
            _ => None,
        };
        let mut mechanisms = vec![MECHANISM.to_owned()];
        if end_point.is_some() {
            // The preferred one first, as PostgreSQL lists them.
            mechanisms.insert(0, MECHANISM_PLUS.to_owned());
        }
        self.send(B::Authentication(Authentication::SASL(mechanisms)))?;
        self.flush()?;
        let Some(m) = self.password_message()? else {
            return Ok(None);
        };
        let first = m
            .into_sasl_initial_response()
            .map_err(|e| ConnError::Protocol(e.to_string()))?;
        let binding = match (first.auth_method.as_str(), end_point) {
            (MECHANISM, None) => Binding::NotOffered,
            (MECHANISM, Some(_)) => Binding::Offered,
            (MECHANISM_PLUS, Some(data)) => Binding::Used(data),
            _ => {
                self.fatal(
                    code::PROTOCOL_VIOLATION,
                    "client selected an invalid SASL authentication mechanism",
                )?;
                return Ok(None);
            }
        };
        let mut exchange = ServerExchange::new(verifier, user, secret, binding);
        let server_first = match exchange.client_first(first.data.as_deref().unwrap_or(&[])) {
            Ok(s) => s,
            Err(e) => return Ok(Some(Err(e))),
        };
        self.send(B::Authentication(Authentication::SASLContinue(
            server_first.into_bytes().into(),
        )))?;
        self.flush()?;
        let Some(m) = self.password_message()? else {
            return Ok(None);
        };
        let last = m
            .into_sasl_response()
            .map_err(|e| ConnError::Protocol(e.to_string()))?;
        match exchange.client_final(&last.data) {
            Ok(server_final) => {
                self.send(B::Authentication(Authentication::SASLFinal(
                    server_final.into_bytes().into(),
                )))?;
                Ok(Some(Ok(())))
            }
            Err(e) => Ok(Some(Err(e))),
        }
    }

    /// The next message, which must be a password-family message; `None`
    /// if the client left (psql does, to ask for the password).
    fn password_message(&mut self) -> Result<Option<PasswordMessageFamily>> {
        match self.read()? {
            None => Ok(None),
            Some(F::PasswordMessageFamily(m)) => Ok(Some(m)),
            Some(_) => {
                self.fatal(code::PROTOCOL_VIOLATION, "expected SASL response")?;
                Ok(None)
            }
        }
    }

    fn open_session(
        &mut self,
        db: &Arc<Database>,
        startup: &Startup,
        info: &UserInfo,
        database: &str,
        peer: SocketAddr,
    ) -> Result<Option<Session>> {
        let user = info.name.as_str();
        let mut session = db.session();
        session.set_identity(user, database);
        session.set_client_addr(&crate::server::config::canonical(peer.ip()).to_string());
        if let Some(ssl) = self.stream.ssl_info() {
            session.set_ssl(ssl);
        }
        for (k, v) in &startup.parameters {
            match k.as_str() {
                "user" | "database" => {}
                "options" if v.trim().is_empty() => {}
                "replication" => {
                    self.fatal(
                        code::FEATURE_NOT_SUPPORTED,
                        "replication connections are not supported",
                    )?;
                    return Ok(None);
                }
                k if k.starts_with("_pq_.") => {}
                _ => {
                    if let Err(e) = session.set_parameter(k, v) {
                        self.fatal(e.code, &e.message)?;
                        return Ok(None);
                    }
                }
            }
        }
        // This session counts too; superusers are not limited.
        if let Some(limit) = info.connection_limit
            && !info.superuser
            && db.activity().sessions_of(user) > limit as usize
        {
            self.fatal(
                code::TOO_MANY_CONNECTIONS,
                &format!("too many connections for role \"{user}\""),
            )?;
            return Ok(None);
        }
        self.send(B::Authentication(Authentication::Ok))?;
        let s = session.settings();
        let reported = [
            ("application_name", s.application_name.clone()),
            ("client_encoding", "UTF8".to_owned()),
            ("DateStyle", format!("ISO, {}", s.date_order)),
            ("default_transaction_read_only", "off".to_owned()),
            ("in_hot_standby", "off".to_owned()),
            ("integer_datetimes", "on".to_owned()),
            ("IntervalStyle", "postgres".to_owned()),
            (
                "is_superuser",
                if info.superuser { "on" } else { "off" }.to_owned(),
            ),
            ("server_encoding", "UTF8".to_owned()),
            ("server_version", SERVER_VERSION.to_owned()),
            ("session_authorization", user.to_owned()),
            ("standard_conforming_strings", "on".to_owned()),
            ("TimeZone", s.time_zone.name().to_owned()),
        ];
        for (n, v) in reported {
            self.send(B::ParameterStatus(ParameterStatus::new(n.to_owned(), v)))?;
        }
        let pid = i32::try_from(session.pid()).unwrap_or(i32::MAX);
        self.send(B::BackendKeyData(BackendKeyData::new(
            pid,
            SecretKey::I32(session.cancel_key()),
        )))?;
        self.ready(&mut session)?;
        Ok(Some(session))
    }

    /// The message loop after startup.
    fn run(&mut self, session: &mut Session, shared: &Shared) -> Result<()> {
        let mut statements: HashMap<String, Prepared> = HashMap::new();
        let mut portals: HashMap<String, Portal> = HashMap::new();
        // After an error in the extended protocol, messages up to Sync are
        // ignored.
        let mut skipping = false;
        // Whether the client was last told ReadyForQuery: only then is an
        // open transaction idle (not between extended protocol messages).
        let mut ready = true;
        loop {
            self.idle_deadline = session
                .settings()
                .idle_in_transaction_session_timeout
                .filter(|_| ready && session.status() != 'I')
                .map(|t| Instant::now() + t);
            // Checked before each read (a statement ended by it) and after
            // (an idle session woken by it, or a message that raced it).
            let m = match session.interrupt().is_terminated() {
                true => None,
                false => match self.read() {
                    Err(ConnError::IdleInTransaction) => {
                        let _ = self.fatal(
                            code::IDLE_IN_TRANSACTION_SESSION_TIMEOUT,
                            "terminating connection due to idle-in-transaction timeout",
                        );
                        return Err(ConnError::IdleInTransaction);
                    }
                    r => r?,
                },
            };
            self.idle_deadline = None;
            ready = matches!(m, Some(F::Query(_) | F::Sync(_)));
            let terminated = session.interrupt().is_terminated();
            let Some(m) = m.filter(|_| !terminated) else {
                if terminated || shared.shutting_down.load(Ordering::SeqCst) {
                    let _ = self.fatal(
                        code::ADMIN_SHUTDOWN,
                        "terminating connection due to administrator command",
                    );
                }
                return Ok(());
            };
            if skipping && !matches!(m, F::Sync(_) | F::Terminate(_)) {
                continue;
            }
            let r = match m {
                F::Query(q) => {
                    self.simple_query(session, &mut statements, &mut portals, &q.query)?;
                    Ok(())
                }
                F::Parse(p) => self.parse(session, &mut statements, p),
                F::Bind(b) => self.bind(session, &statements, &mut portals, b),
                F::Describe(d) => self.describe(session, &mut statements, &portals, &d),
                F::Execute(e) => self.execute(session, &mut statements, &mut portals, &e),
                F::Close(c) => {
                    close(&mut statements, &mut portals, &c);
                    self.send(B::CloseComplete(CloseComplete::new()))?;
                    Ok(())
                }
                F::Flush(_) => {
                    self.flush()?;
                    Ok(())
                }
                F::Sync(_) => {
                    // Sync ends the group: its implicit transaction
                    // commits, or rolls back after an error (DESIGN r32).
                    if let Err(e) = session.end_group(!skipping) {
                        self.error(&e)?;
                    }
                    for n in session.take_warnings() {
                        self.notice(&n)?;
                    }
                    // pg_stat_activity: no longer in the implicit
                    // transaction.
                    session.end_statement();
                    skipping = false;
                    portals.remove("");
                    self.ready(session)?;
                    Ok(())
                }
                F::Terminate(_) => return Ok(()),
                // The rest of the data of a COPY FROM STDIN that failed
                // (PostgreSQL ignores it the same way).
                F::CopyData(_) | F::CopyDone(_) | F::CopyFail(_) => Ok(()),
                other => {
                    let _ = self.fatal(
                        code::PROTOCOL_VIOLATION,
                        &format!("unexpected message {other:?}"),
                    );
                    return Err(ConnError::Protocol("unexpected message".into()));
                }
            };
            if let Err(e) = r {
                // Errors outside a statement (Bind, Describe, ...) also
                // fail the open block or roll back the implicit
                // transaction, as in PostgreSQL.
                if session.status() == 'T' {
                    let _ = session.fail_block();
                }
                if !session.interrupt().is_terminated() {
                    self.error(&e)?;
                    // Now: a client may wait for it before it sends Sync,
                    // and a Flush after the error is skipped.
                    self.flush()?;
                }
                skipping = true;
            }
        }
    }

    fn simple_query(
        &mut self,
        session: &mut Session,
        statements: &mut HashMap<String, Prepared>,
        portals: &mut HashMap<String, Portal>,
        sql: &str,
    ) -> Result<()> {
        session.begin_statement(sql);
        match session.parse_statements(sql) {
            Err(e) => self.error(&e)?,
            Ok(stmts) if stmts.is_empty() => {
                self.send(B::EmptyQueryResponse(EmptyQueryResponse::new()))?;
            }
            Ok(stmts) => {
                // The message's statements share an implicit transaction
                // (DESIGN r32).
                session.begin_group(stmts.len() > 1);
                let mut ok = true;
                for s in &stmts {
                    let r = match self.portal_command(session, statements, portals, s) {
                        Ok(Some(r)) => Ok(r),
                        Ok(None) => session
                            .run_with_input(s, &CopyIn(RefCell::new(&mut *self)))
                            .and_then(|r| forget(session, statements, r)),
                        Err(e) => session.fail_block().and(Err(e)),
                    };
                    match r {
                        Ok(r) => {
                            let _zone = session.enter_zone();
                            self.result(&r, Some(&[]), &[])?;
                        }
                        // The FATAL that ends the connection follows
                        // instead.
                        Err(_) if session.interrupt().is_terminated() => {
                            ok = false;
                            break;
                        }
                        Err(e) => {
                            self.error(&e)?;
                            ok = false;
                            break;
                        }
                    }
                }
                if let Err(e) = session.end_group(ok) {
                    self.error(&e)?;
                }
                for n in session.take_warnings() {
                    self.notice(&n)?;
                }
            }
        }
        session.end_statement();
        if session.interrupt().is_terminated() {
            return Ok(());
        }
        self.ready(session)
    }

    /// Sends a statement's notices, rows, and completion. `describe`:
    /// also send RowDescription with these result formats (simple query).
    fn result(&mut self, r: &QueryResult, describe: Option<&[i16]>, formats: &[i16]) -> Result<()> {
        for n in &r.notices {
            self.notice(n)?;
        }
        if let Some(f) = describe
            && returns_rows(r)
        {
            self.send(B::RowDescription(row_description(&r.columns, f)))?;
        }
        let types = &r.columns;
        for row in &r.rows {
            self.send(B::DataRow(data_row(row, types, formats)?))?;
        }
        if let Some(s) = &r.spilled {
            s.for_each(|row| self.send(B::DataRow(data_row(row, types, formats)?)))?;
        }
        if let Some(c) = &r.copy_out {
            self.copy_out(c)?;
        }
        self.send(B::CommandComplete(CommandComplete::new(r.tag.clone())))?;
        for (n, v) in &r.reports {
            self.send(B::ParameterStatus(ParameterStatus::new(
                n.clone(),
                v.clone(),
            )))?;
        }
        Ok(())
    }

    /// The data of a COPY TO STDOUT: CopyOutResponse, a CopyData per
    /// line, CopyDone (CommandComplete follows).
    fn copy_out(&mut self, c: &CopyOut) -> Result<()> {
        let columns = c.columns.len();
        let n = i16::try_from(columns)
            .map_err(|_| ConnError::Protocol("too many columns for COPY".into()))?;
        self.send(B::CopyOutResponse(CopyOutResponse::new(
            0,
            n,
            vec![0; columns],
        )))?;
        c.for_each_line(|line| {
            self.send(B::CopyData(CopyData::new(Bytes::copy_from_slice(line))))
        })?;
        self.send(B::CopyDone(CopyDone::new()))
    }

    fn notice(&mut self, n: &str) -> Result<()> {
        let (severity, code, msg) = match n.split_once(": ") {
            Some(("WARNING", m)) => ("WARNING", "01000", m),
            Some(("NOTICE", m)) => ("NOTICE", "00000", m),
            _ => ("NOTICE", "00000", n),
        };
        self.send(B::NoticeResponse(NoticeResponse::new(vec![
            (b'S', severity.to_owned()),
            (b'V', severity.to_owned()),
            (b'C', code.to_owned()),
            (b'M', msg.to_owned()),
        ])))
    }

    fn parse(
        &mut self,
        session: &mut Session,
        statements: &mut HashMap<String, Prepared>,
        p: Parse,
    ) -> std::result::Result<(), SqlError> {
        let name = p.name.unwrap_or_default();
        if !name.is_empty() && statements.contains_key(&name) {
            return Err(SqlError::new(
                code::DUPLICATE_PREPARED_STATEMENT,
                format!("prepared statement \"{name}\" already exists"),
            ));
        }
        let mut stmts = session.parse_statements(&p.query)?;
        if stmts.len() > 1 {
            return Err(SqlError::new(
                code::SYNTAX_ERROR,
                "cannot insert multiple commands into a prepared statement",
            ));
        }
        let stmt = stmts.pop();
        let count = match &stmt {
            Some(s) => params::param_count(s)?,
            None => 0,
        };
        let mut types = p.type_oids;
        if types.len() < count {
            types.resize(count, 0);
        }
        let plannable = stmt
            .as_ref()
            .is_some_and(|s| matches!(classify(s), Ok(Kind::Plannable(_))));
        statements.insert(
            name,
            Prepared {
                sql: p.query.into(),
                stmt: stmt.map(Rc::new),
                params: types.iter().map(|&o| ParamType::from_oid(o)).collect(),
                types,
                plannable,
                cache: Rc::default(),
            },
        );
        self.send(B::ParseComplete(ParseComplete::new()))
            .map_err(io_to_sql)
    }

    fn bind(
        &mut self,
        session: &mut Session,
        statements: &HashMap<String, Prepared>,
        portals: &mut HashMap<String, Portal>,
        b: Bind,
    ) -> std::result::Result<(), SqlError> {
        let sname = b.statement_name.unwrap_or_default();
        let Some(p) = statements.get(&sname) else {
            return Err(SqlError::new(
                code::INVALID_SQL_STATEMENT_NAME,
                format!("prepared statement \"{sname}\" does not exist"),
            ));
        };
        // What ends the failed state gets through, as in PostgreSQL.
        if session.status() == 'E' && !p.stmt.as_deref().is_some_and(ends_failure) {
            return Err(SqlError::new(
                code::IN_FAILED_SQL_TRANSACTION,
                "current transaction is aborted, commands ignored until end of transaction block",
            ));
        }
        if b.parameters.len() != p.types.len() {
            return Err(SqlError::new(
                code::PROTOCOL_VIOLATION,
                format!(
                    "bind message supplies {} parameters, but prepared statement \"{sname}\" requires {}",
                    b.parameters.len(),
                    p.types.len()
                ),
            ));
        }
        let types = &p.params;
        let _zone = session.enter_zone();
        let mut values = Vec::with_capacity(b.parameters.len());
        for (i, v) in b.parameters.iter().enumerate() {
            values.push(match v {
                None => None,
                Some(bytes) => Some(match format_of(&b.parameter_format_codes, i) {
                    1 => params::decode_binary(types[i], bytes)?,
                    _ => String::from_utf8(bytes.to_vec()).map_err(|_| {
                        SqlError::new(
                            code::CHARACTER_NOT_IN_REPERTOIRE,
                            "invalid byte sequence for encoding \"UTF8\"",
                        )
                    })?,
                }),
            });
        }
        let stmt = match &p.stmt {
            Some(s) if p.plannable => Some(PortalStmt::Prepared {
                stmt: s.clone(),
                types: p.params.clone(),
                values,
                cache: p.cache.clone(),
            }),
            Some(s) => Some(PortalStmt::Substituted(Box::new(params::substitute(
                s, &values, types,
            )?))),
            None => None,
        };
        portals.insert(
            b.portal_name.unwrap_or_default(),
            Portal {
                sql: p.sql.clone(),
                stmt,
                formats: b.result_column_format_codes,
                pending: None,
            },
        );
        self.send(B::BindComplete(BindComplete::new()))
            .map_err(io_to_sql)
    }

    fn describe(
        &mut self,
        session: &mut Session,
        statements: &mut HashMap<String, Prepared>,
        portals: &HashMap<String, Portal>,
        d: &Describe,
    ) -> std::result::Result<(), SqlError> {
        let name = d.name.clone().unwrap_or_default();
        let (cols, formats) = if d.target_type == b'S' {
            let Some(p) = statements.get_mut(&name) else {
                return Err(SqlError::new(
                    code::INVALID_SQL_STATEMENT_NAME,
                    format!("prepared statement \"{name}\" does not exist"),
                ));
            };
            p.settle_types(session)?;
            self.send(B::ParameterDescription(ParameterDescription::new(
                p.types.clone(),
            )))
            .map_err(io_to_sql)?;
            let types = &p.params;
            let nulls = vec![None; types.len()];
            let cols = match &p.stmt {
                Some(s) => session.describe_prepared(&p.cache.borrow(), || {
                    params::substitute(s, &nulls, types)
                })?,
                None => None,
            };
            (cols, Vec::new())
        } else if let (None, Some(columns)) = (portals.get(&name), session.cursor_columns(&name)) {
            // A cursor is a portal (psycopg describes it as one).
            (Some(columns), Vec::new())
        } else {
            let Some(p) = portals.get(&name) else {
                return Err(SqlError::new(
                    code::INVALID_CURSOR_NAME,
                    format!("portal \"{name}\" does not exist"),
                ));
            };
            let cols = match &p.stmt {
                Some(PortalStmt::Substituted(s)) => session.describe(s)?,
                Some(PortalStmt::Prepared {
                    stmt,
                    types,
                    values,
                    cache,
                }) => session.describe_prepared(&cache.borrow(), || {
                    params::substitute(stmt, values, types)
                })?,
                None => None,
            };
            (cols, p.formats.clone())
        };
        let m = match cols {
            Some(c) => B::RowDescription(row_description(&c, &formats)),
            None => B::NoData(NoData::new()),
        };
        self.send(m).map_err(io_to_sql)
    }

    fn execute(
        &mut self,
        session: &mut Session,
        statements: &mut HashMap<String, Prepared>,
        portals: &mut HashMap<String, Portal>,
        e: &Execute,
    ) -> std::result::Result<(), SqlError> {
        let name = e.name.clone().unwrap_or_default();
        let Some(p) = portals.get_mut(&name) else {
            return Err(SqlError::new(
                code::INVALID_CURSOR_NAME,
                format!("portal \"{name}\" does not exist"),
            ));
        };
        let limit = usize::try_from(e.max_rows).ok().filter(|&n| n > 0);
        if p.pending.is_none() {
            if p.stmt.is_none() {
                return self
                    .send(B::EmptyQueryResponse(EmptyQueryResponse::new()))
                    .map_err(io_to_sql);
            }
            if self.start(session, statements, p)? {
                return Ok(());
            }
        }
        let formats = p.formats.clone();
        let Some(pending) = p.pending.as_mut() else {
            return Err(SqlError::internal("portal without results"));
        };
        let n = limit.unwrap_or(pending.rows.len()).min(pending.rows.len());
        let types = pending.columns.clone();
        let tag = if pending.tag.starts_with("SELECT") {
            format!("SELECT {n}")
        } else {
            pending.tag.clone()
        };
        let _zone = session.enter_zone();
        for _ in 0..n {
            let Some(row) = pending.rows.next_row()? else {
                break;
            };
            let dr = data_row(&row, &types, &formats).map_err(io_to_sql)?;
            self.send(B::DataRow(dr)).map_err(io_to_sql)?;
        }
        if pending.rows.is_empty() {
            p.pending = None;
            p.stmt = None;
            return self
                .send(B::CommandComplete(CommandComplete::new(tag)))
                .map_err(io_to_sql);
        }
        self.send(B::PortalSuspended(PortalSuspended::new()))
            .map_err(io_to_sql)
    }

    /// Runs the statement of portal `p`, whose rows are then pending; true
    /// if it was a COPY, which has sent them all.
    fn start(
        &mut self,
        session: &mut Session,
        statements: &mut HashMap<String, Prepared>,
        p: &mut Portal,
    ) -> std::result::Result<bool, SqlError> {
        let Some(stmt) = &mut p.stmt else {
            return Err(SqlError::internal("portal without a statement"));
        };
        session.begin_statement(&p.sql);
        session.begin_group(false);
        let r = match stmt {
            PortalStmt::Substituted(s) => {
                session.run_with_input(s, &CopyIn(RefCell::new(&mut *self)))
            }
            PortalStmt::Prepared {
                stmt,
                types,
                values,
                cache,
            } => session.run_prepared(stmt, types, std::mem::take(values), &mut cache.borrow_mut()),
        };
        session.end_statement();
        let r = forget(session, statements, r?)?;
        for n in &r.notices {
            self.notice(n).map_err(io_to_sql)?;
        }
        for (k, v) in &r.reports {
            self.send(B::ParameterStatus(ParameterStatus::new(
                k.clone(),
                v.clone(),
            )))
            .map_err(io_to_sql)?;
        }
        if let Some(c) = &r.copy_out {
            // COPY TO STDOUT runs to the end whatever max_rows says,
            // as in PostgreSQL.
            let _zone = session.enter_zone();
            self.copy_out(c).map_err(io_to_sql)?;
            p.stmt = None;
            self.send(B::CommandComplete(CommandComplete::new(r.tag)))
                .map_err(io_to_sql)?;
            return Ok(true);
        }
        p.pending = Some(Pending {
            columns: r.columns.clone(),
            tag: r.tag.clone(),
            rows: r.into_rows(),
        });
        Ok(false)
    }

    /// MOVE, FETCH and CLOSE of a portal, which SQL knows as a cursor
    /// (asyncpg moves its cursors so); `None` for any other statement.
    fn portal_command(
        &mut self,
        session: &mut Session,
        statements: &mut HashMap<String, Prepared>,
        portals: &mut HashMap<String, Portal>,
        stmt: &ast::Statement,
    ) -> std::result::Result<Option<QueryResult>, SqlError> {
        if !matches!(
            stmt,
            ast::Statement::Fetch { .. } | ast::Statement::Close { .. }
        ) || session.status() != 'T'
        {
            return Ok(None);
        }
        match classify(stmt)? {
            Kind::Utility(Utility::CloseCursor(Some(name))) => Ok(portals
                .remove(&name)
                .map(|_| QueryResult::tag("CLOSE CURSOR"))),
            Kind::Utility(Utility::Fetch { name, to, keep }) => {
                let Some(p) = portals.get_mut(&name) else {
                    return Ok(None);
                };
                let Direction::Forward(n) = to else {
                    return Err(SqlError::new(
                        code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                        "cursor can only scan forward",
                    ));
                };
                if p.pending.is_none() && p.stmt.is_some() {
                    self.start(session, statements, p)?;
                }
                let Some(pending) = p.pending.as_mut() else {
                    let verb = if keep { "FETCH" } else { "MOVE" };
                    return Ok(Some(QueryResult::tag(format!("{verb} 0"))));
                };
                let n = n.and_then(|n| usize::try_from(n).ok());
                let n = n.unwrap_or(usize::MAX).min(pending.rows.len());
                if !keep {
                    for _ in 0..n {
                        pending.rows.next_row()?;
                    }
                    return Ok(Some(QueryResult::tag(format!("MOVE {n}"))));
                }
                Ok(Some(QueryResult {
                    columns: pending.columns.clone(),
                    ..session.take_rows("FETCH", &mut pending.rows, n)?
                }))
            }
            _ => Ok(None),
        }
    }
}

/// Whether a failed block takes `stmt`: ROLLBACK [TO], and COMMIT, which
/// rolls back.
fn ends_failure(stmt: &sqlparser::ast::Statement) -> bool {
    use sqlparser::ast::Statement as S;
    matches!(stmt, S::Rollback { .. } | S::Commit { .. })
}

/// Drops the prepared statements that DEALLOCATE or DISCARD named. An
/// unknown name is an error, which fails an open block.
fn forget(
    session: &mut Session,
    statements: &mut HashMap<String, Prepared>,
    r: QueryResult,
) -> std::result::Result<QueryResult, SqlError> {
    let name = match &r.deallocate {
        None => return Ok(r),
        // The unnamed statement stays, as in PostgreSQL.
        Some(Deallocate::All) => {
            statements.retain(|n, _| n.is_empty());
            return Ok(r);
        }
        Some(Deallocate::One(name)) => name,
    };
    if name.is_empty() || statements.remove(name).is_none() {
        if session.status() == 'T' {
            session.fail_block()?;
        }
        return Err(SqlError::new(
            code::INVALID_SQL_STATEMENT_NAME,
            format!("prepared statement \"{name}\" does not exist"),
        ));
    }
    Ok(r)
}

fn close(
    statements: &mut HashMap<String, Prepared>,
    portals: &mut HashMap<String, Portal>,
    c: &Close,
) {
    let name = c.name.clone().unwrap_or_default();
    if c.target_type == b'S' {
        statements.remove(&name);
    } else {
        portals.remove(&name);
    }
}

/// The data of a COPY FROM STDIN, read from the connection.
struct CopyIn<'c>(RefCell<&'c mut Conn>);

impl std::fmt::Debug for CopyIn<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CopyIn")
    }
}

impl CopySource for CopyIn<'_> {
    fn start(&self, columns: usize) -> std::result::Result<(), SqlError> {
        let mut c = self.0.borrow_mut();
        let n = i16::try_from(columns)
            .map_err(|_| SqlError::new(code::TOO_MANY_COLUMNS, "too many columns for COPY"))?;
        c.send(B::CopyInResponse(CopyInResponse::new(
            0,
            n,
            vec![0; columns],
        )))
        .map_err(io_to_sql)?;
        c.flush().map_err(io_to_sql)
    }

    fn read(&self) -> std::result::Result<Option<Bytes>, SqlError> {
        let mut c = self.0.borrow_mut();
        loop {
            match c.read().map_err(io_to_sql)? {
                None => {
                    return Err(SqlError::new(
                        code::CONNECTION_FAILURE,
                        "unexpected EOF on client connection with an open transaction",
                    ));
                }
                Some(F::CopyData(d)) => return Ok(Some(d.data)),
                Some(F::CopyDone(_)) => return Ok(None),
                Some(F::CopyFail(f)) => {
                    return Err(SqlError::new(
                        code::QUERY_CANCELED,
                        format!("COPY from stdin failed: {}", f.message),
                    ));
                }
                // Allowed during COPY and ignored, as in PostgreSQL.
                Some(F::Flush(_) | F::Sync(_)) => {}
                Some(other) => {
                    return Err(SqlError::new(
                        code::PROTOCOL_VIOLATION,
                        format!("unexpected message during COPY from stdin: {other:?}"),
                    ));
                }
            }
        }
    }
}

fn io_to_sql(e: ConnError) -> SqlError {
    SqlError::new(code::PROTOCOL_VIOLATION, e.to_string())
}

/// Whether a result carries rows (and so a RowDescription).
fn returns_rows(r: &QueryResult) -> bool {
    !r.columns.is_empty() || r.tag.starts_with("SELECT")
}

/// The format code of column or parameter `i` (none: text; one: all).
fn format_of(codes: &[i16], i: usize) -> i16 {
    match codes {
        [] => 0,
        [one] => *one,
        many => many.get(i).copied().unwrap_or(0),
    }
}

fn row_description(cols: &[OutCol], formats: &[i16]) -> RowDescription {
    RowDescription::new(
        cols.iter()
            .enumerate()
            .map(|(i, c)| {
                let size = match c.ty.fixed_len() {
                    Some(n) => i16::try_from(n).unwrap_or(-1),
                    None => -1,
                };
                FieldDescription::new(
                    c.name.clone(),
                    0,
                    0,
                    c.oid(),
                    size,
                    c.ty.wire_typmod(),
                    format_of(formats, i),
                )
            })
            .collect(),
    )
}

fn data_row(row: &[Value], columns: &[OutCol], formats: &[i16]) -> Result<DataRow> {
    let mut data = BytesMut::with_capacity(row.len() * 16);
    for (i, v) in row.iter().enumerate() {
        // The length goes in front, once the value is there.
        let start = data.len();
        data.put_i32(-1);
        let null = if format_of(formats, i) == 1 {
            let column = columns.get(i);
            let bytes = match v {
                // How PostgreSQL sends a "char" of nothing.
                Value::Text(s) if s.is_empty() && column.is_some_and(|c| c.one_char) => {
                    Some(vec![0])
                }
                v => binary(column.map_or(DataType::Text, |c| c.ty), v),
            };
            data.extend_from_slice(bytes.as_deref().unwrap_or_default());
            bytes.is_none()
        } else {
            put_text(v, &mut data);
            v.is_null()
        };
        if !null {
            let len = i32::try_from(data.len() - start - 4)
                .map_err(|_| ConnError::Protocol("value too large".into()))?;
            data[start..start + 4].copy_from_slice(&len.to_be_bytes());
        }
    }
    let n = i16::try_from(row.len()).map_err(|_| ConnError::Protocol("too many columns".into()))?;
    Ok(DataRow::new(data, n))
}

/// Appends the text form of `v` ([`format_value`]), nothing for NULL; the
/// most common types without a string in between.
fn put_text(v: &Value, out: &mut BytesMut) {
    match v {
        Value::Text(s) | Value::Bpchar(s) | Value::Json(s) => {
            out.extend_from_slice(s.as_bytes());
        }
        Value::Int2(x) => put_int(i64::from(*x), out),
        Value::Int4(x) => put_int(i64::from(*x), out),
        Value::Int8(x) => put_int(*x, out),
        v => out.extend_from_slice(format_value(v).unwrap_or_default().as_bytes()),
    }
}

fn put_int(x: i64, out: &mut BytesMut) {
    let mut digits = [0u8; 20];
    let mut at = digits.len();
    let mut rest = x.unsigned_abs();
    loop {
        at -= 1;
        digits[at] = b'0' + (rest % 10) as u8;
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    if x < 0 {
        out.put_u8(b'-');
    }
    out.extend_from_slice(&digits[at..]);
}

/// PostgreSQL's binary send format of a value of type `ty`.
fn binary(ty: DataType, v: &Value) -> Option<Vec<u8>> {
    Some(match v {
        // Scans have read what is sent.
        Value::Null | Value::Stored(_) => return None,
        Value::Int2(x) => x.to_be_bytes().to_vec(),
        Value::Int4(x) | Value::Date(x) => x.to_be_bytes().to_vec(),
        Value::Int8(x) | Value::Timestamp(x) | Value::TimestampTz(x) => x.to_be_bytes().to_vec(),
        Value::Bool(b) => vec![u8::from(*b)],
        Value::Float8(f) => f.to_be_bytes().to_vec(),
        Value::Text(s) | Value::Bpchar(s) | Value::Json(s) => s.as_bytes().to_vec(),
        // The version of the format, then the text.
        Value::Jsonb(_) => {
            let mut out = vec![1];
            out.extend(format_value(v).unwrap_or_default().into_bytes());
            out
        }
        Value::Numeric(n) => n.to_binary(),
        Value::Uuid(u) => u.to_vec(),
        Value::Bytea(b) => b.clone(),
        Value::Array(a) => {
            let DataType::Array(elem) = ty else {
                return None;
            };
            let int = |out: &mut Vec<u8>, n: usize| {
                out.extend(i32::try_from(n).unwrap_or(i32::MAX).to_be_bytes());
            };
            let oids = elem.is_oid();
            let nulls = a.items.iter().any(Value::is_null);
            let mut out = Vec::new();
            int(&mut out, usize::from(!a.items.is_empty()));
            int(&mut out, usize::from(nulls));
            let oid = if oids { 26 } else { elem.ty().oid() };
            out.extend(oid.to_be_bytes());
            if !a.items.is_empty() {
                int(&mut out, a.items.len());
                out.extend(a.lower.to_be_bytes());
            }
            for v in &a.items {
                match (v, binary(elem.ty(), v)) {
                    (Value::Int8(x), _) if oids => {
                        int(&mut out, 4);
                        out.extend((*x as u32).to_be_bytes());
                    }
                    (_, Some(b)) => {
                        int(&mut out, b.len());
                        out.extend(b);
                    }
                    (_, None) => out.extend((-1i32).to_be_bytes()),
                }
            }
            out
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sql::datum::{format_value, parse_value};
    use crate::sql::params::{ParamType, decode_binary};
    use crate::types::DataType;

    /// A value sent in binary reads back as a binary parameter.
    #[test]
    fn binary_results_read_back_as_parameters() {
        let array = |t| DataType::Array(crate::types::Elem::new(t).unwrap());
        for (ty, text, bytes) in [
            (DataType::Int2, "-2", Some(vec![0xFF, 0xFE])),
            (DataType::Date, "2000-01-02", Some(vec![0, 0, 0, 1])),
            (DataType::Date, "0044-03-15 BC", None),
            (DataType::Timestamp, "2024-02-29 13:45:06.789", None),
            (
                DataType::TimestampTz,
                "2000-01-01 00:00:00.000001+00",
                Some(vec![0, 0, 0, 0, 0, 0, 0, 1]),
            ),
            (DataType::Char(None), "ab  ", Some(b"ab  ".to_vec())),
            (DataType::Uuid, "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11", None),
            (DataType::Bytea, "\\x00ff10", Some(vec![0, 0xFF, 0x10])),
            (DataType::Bytea, "\\x", Some(vec![])),
            (DataType::Numeric(None), "-1234.5678", None),
            (DataType::Json, "[1 ]", Some(b"[1 ]".to_vec())),
            (DataType::Jsonb, "[1, 2]", Some(b"\x01[1, 2]".to_vec())),
            (array(DataType::Jsonb), "{\"[1, 2]\",NULL}", None),
            (
                array(DataType::Int4),
                "[0:1]={1,NULL}",
                Some(vec![
                    0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 23, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 4, 0, 0,
                    0, 1, 255, 255, 255, 255,
                ]),
            ),
            (
                array(DataType::Text),
                "{}",
                Some(vec![0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 25]),
            ),
            (array(DataType::Text), "{a,\"b c\",NULL}", None),
            (array(DataType::Numeric(None)), "{1.50,-2}", None),
            (array(DataType::Bool), "{t,f}", None),
        ] {
            let v = parse_value(ty, text).unwrap();
            assert_eq!(format_value(&v).as_deref(), Some(text));
            let b = binary(ty, &v).unwrap();
            if let Some(bytes) = bytes {
                assert_eq!(b, bytes, "{text}");
            }

            assert_eq!(
                decode_binary(ParamType::from_oid(ty.oid()), &b).unwrap(),
                text
            );
        }
    }

    #[test]
    fn text_goes_out_as_it_is_formatted() {
        for v in [
            Value::Int2(i16::MIN),
            Value::Int4(0),
            Value::Int4(-7),
            Value::Int8(i64::MIN),
            Value::Int8(i64::MAX),
            Value::Text("é".into()),
            Value::Bpchar("a ".into()),
            Value::Bool(true),
            Value::Float8(1.5),
        ] {
            let text = format_value(&v).unwrap();
            let row = data_row(&[Value::Null, v, Value::Text(String::new())], &[], &[]).unwrap();
            let mut expected = vec![0xff; 4];
            expected.extend((text.len() as i32).to_be_bytes());
            expected.extend(text.as_bytes());
            expected.extend([0; 4]);
            assert_eq!(row.data[..], expected[..]);
        }
    }
}
