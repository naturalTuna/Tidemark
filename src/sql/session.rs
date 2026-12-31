//! Sessions: statement execution and transaction blocks (DESIGN r11).
//!
//! Outside a block the statements of one message group (a simple query
//! message, or the extended protocol's messages up to Sync) share an
//! implicit transaction, committed when the group ends and rolled back by
//! any error in it (DESIGN r32). After BEGIN, statements share one
//! transaction until COMMIT/ROLLBACK; an error puts the block in the failed
//! state where everything but COMMIT/ROLLBACK (and, with a savepoint open,
//! ROLLBACK TO) is refused (25P02).

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use sqlparser::ast;
use sqlparser::dialect::PostgreSqlDialect;
use sqlparser::keywords::Keyword;
use sqlparser::parser::Parser;
use sqlparser::tokenizer::Token;

use super::access::{self, Actor};
use super::activity::{Activity, BackendState};
use super::binder::{
    Binder, Bound, ConstraintDef, CopySource, CopyTarget, Discard, Env as BindEnv, Kind, Modes,
    OnConflict, Returning, Rules, Signal, Utility, classify, new_stored, parse_expr,
};
use super::calls::SessionCalls;
use super::copy;
use super::cursor::{self, Cursor, Cursors};
use super::datum::{format_value, parse_value};
use super::error::{Result, SqlError, code};
use super::exec::{self, ExecEnv};
use super::explain;
use super::expr::Expr;
use super::params::{self, CachedPlan, ParamType, PlanCache};
use super::plan::{OutCol, Plan};
use super::planner;
use super::sequence::{self, SessionSequences};
use super::settings::{self, Current, LocalSettings, ServerSetting, Settings};
use super::spill::{Limits, Memory, RowStore, Rows, SharedRows};
use super::sysviews;
use super::view;
use super::writer::{TableWriter, Writer};
use crate::access::btree::BTree;
use crate::access::btree::SortSpace;
use crate::access::gin::GinOps;
use crate::access::heap::{HeapError, HeapFile, TmResult};
use crate::access::tuple::{TupleHeader, deform_tuple};
use crate::access::visibility::{Me, satisfies_mvcc};
use crate::auth::scram::Verifier;
use crate::backup::{BackupError, BaseBackups};
use crate::catalog::schema::BOOTSTRAP_USER_OID;
use crate::catalog::{
    Catalog, CatalogError, Column, ConstraintKind, NewConstraint, Privileges, RelKind,
    RelationInfo, UserChange, UserInfo,
};
use crate::interrupt::Interrupt;
use crate::lock::LockMode;
use crate::lock::{LockManager, WaitPolicy};
use crate::reader::{NotServing, Reader};
use crate::replication::sender::SenderStatusSource;
use crate::stats::now_micros;
use crate::stats::{StatsCollector, VacuumReport};
use crate::storage::backend::RelFileId;
use crate::txn::{CommandId, Isolation, Transaction, TransactionError, TransactionManager};
use crate::types::{Value, zone};
use crate::vacuum::{self, VacuumStats};
use crate::wal::Engine;
use crate::wal::recovery::FIRST_OID;

/// Shared state of a running database: catalogs and the lock manager.
#[derive(Debug)]
pub struct Database {
    catalog: Catalog,
    locks: Arc<LockManager>,
    /// What sessions start with, and follow unless they SET it.
    defaults: Mutex<SessionDefaults>,
    /// The server's settings (tm_settings).
    server_settings: Mutex<Vec<ServerSetting>>,
    /// Asks the server for a reload (pg_reload_conf), if there is one.
    reload: OnceLock<fn()>,
    /// Counts the changes of `defaults`.
    generation: AtomicU64,
    stats: Arc<StatsCollector>,
    max_connections: usize,
    activity: Activity,
    backups: BaseBackups,
    backup_directory: Option<PathBuf>,
    config_file: Option<PathBuf>,
    /// The WAL senders' standbys (pg_stat_replication), once started.
    replication: OnceLock<SenderStatusSource>,
    /// On a reader node: the node whose pool and snapshots the catalogs
    /// are read with. Sessions are read-only there.
    reader: Option<Arc<Reader>>,
}

/// What building an index may use: as much disk as a statement.
fn sort_space(limits: &Limits) -> SortSpace {
    SortSpace {
        directory: limits.directory.clone(),
        limit: limits.temp_file,
        ..SortSpace::default()
    }
}

fn read_only(what: &str) -> SqlError {
    SqlError::new(
        code::READ_ONLY_SQL_TRANSACTION,
        format!("cannot execute {what} in a read-only transaction"),
    )
}

/// Sets the modes of an open transaction.
fn set_modes(t: &mut Transaction, modes: Modes) -> Result<()> {
    let late = |what: &str| {
        SqlError::new(
            code::ACTIVE_SQL_TRANSACTION,
            format!("{what} must be called before any query"),
        )
    };
    if modes.isolation.is_some_and(|i| !t.set_isolation(i)) {
        return Err(late("SET TRANSACTION ISOLATION LEVEL"));
    }
    if modes.read_only.is_some_and(|r| !t.set_read_only(r)) {
        return Err(late("SET TRANSACTION READ WRITE"));
    }
    Ok(())
}

fn not_serving(e: NotServing) -> SqlError {
    SqlError::new(code::CANNOT_CONNECT_NOW, e.to_string())
}

/// What `kind` would change, by the name PostgreSQL's error gives it;
/// `None` for what a reader node can run.
fn write_command(kind: &Kind<'_>) -> Option<&'static str> {
    Some(match kind {
        Kind::Plannable(ast::Statement::Insert(_)) => "INSERT",
        Kind::Plannable(ast::Statement::Update(_)) => "UPDATE",
        Kind::Plannable(ast::Statement::Delete(_)) => "DELETE",
        Kind::Plannable(ast::Statement::Explain {
            analyze: true,
            statement,
            ..
        }) => return write_command(&Kind::Plannable(statement)),
        Kind::Plannable(_) => return None,
        Kind::Copy(..) if kind.is_copy_from() => "COPY FROM",
        Kind::Copy(..) => return None,
        Kind::Utility(u) => match u {
            Utility::Begin(_)
            | Utility::Declare { .. }
            | Utility::Fetch { .. }
            | Utility::CloseCursor(_)
            | Utility::Commit
            | Utility::Rollback
            | Utility::Savepoint(_)
            | Utility::Release(_)
            | Utility::RollbackTo(_)
            | Utility::SetTransaction(_)
            | Utility::SetCharacteristics(_)
            | Utility::Deallocate(_)
            | Utility::Discard(_)
            | Utility::Set { .. }
            | Utility::Show(_)
            | Utility::ShowAll
            | Utility::Reset(_) => return None,
            Utility::CreateTable { .. } => "CREATE TABLE",
            Utility::DropTable { .. } => "DROP TABLE",
            Utility::CreateView(_) => "CREATE VIEW",
            Utility::DropView { .. } => "DROP VIEW",
            Utility::Truncate { .. } => "TRUNCATE TABLE",
            Utility::CreateIndex { .. } => "CREATE INDEX",
            Utility::DropIndex { .. } => "DROP INDEX",
            Utility::CreateSequence { .. } => "CREATE SEQUENCE",
            Utility::AlterSequence(_) => "ALTER SEQUENCE",
            Utility::DropSequence { .. } => "DROP SEQUENCE",
            Utility::Vacuum { .. } => "VACUUM",
            Utility::SwitchWal { .. } => "pg_switch_wal()",
            Utility::Sleep { .. } | Utility::SignalBackend { .. } | Utility::ReloadConf { .. } => {
                return None;
            }
            Utility::BaseBackup { .. } => "tidemark_base_backup()",
            Utility::CreateRole { .. } => "CREATE ROLE",
            Utility::AlterRole { .. } => "ALTER ROLE",
            Utility::DropRole { .. } => "DROP ROLE",
            Utility::Grant(g) if g.revoke => "REVOKE",
            Utility::Grant(_) => "GRANT",
            Utility::AlterOwner { .. } | Utility::AlterTable { .. } => "ALTER TABLE",
        },
    })
}

/// The session settings the server's configuration gives.
#[derive(Debug, Clone)]
pub struct SessionDefaults {
    pub policy: WaitPolicy,
    pub statement_timeout: Option<Duration>,
    pub time_zone: Arc<zone::Zone>,
    pub idle_in_transaction_session_timeout: Option<Duration>,
    /// What a statement may use of memory and disk; SET changes only the
    /// `work_mem`.
    pub limits: Limits,
}

/// Settings of a database instance.
#[derive(Debug, Clone)]
pub struct DbOptions {
    /// Default lock waiting policy of sessions.
    pub policy: WaitPolicy,
    /// Default statement_timeout of sessions (`None`: no timeout).
    pub statement_timeout: Option<Duration>,
    /// Default TimeZone of sessions.
    pub time_zone: Arc<zone::Zone>,
    /// Default idle_in_transaction_session_timeout of sessions.
    pub idle_in_transaction_session_timeout: Option<Duration>,
    /// What each statement may use of memory and disk.
    pub limits: Limits,
    /// Shown by SHOW max_connections (the server enforces it).
    pub max_connections: usize,
    pub max_key_locks: usize,
    /// Where tidemark_base_backup() writes (`None`: disabled, 55000).
    pub backup_directory: Option<PathBuf>,
    /// The server's configuration file, copied into base backups.
    pub config_file: Option<PathBuf>,
}

impl Database {
    pub fn new(engine: Arc<Engine>, policy: WaitPolicy) -> Result<Arc<Self>> {
        Self::open(
            engine,
            DbOptions {
                policy,
                statement_timeout: None,
                time_zone: zone::utc(),
                idle_in_transaction_session_timeout: None,
                limits: Limits::default(),
                max_connections: 100,
                max_key_locks: crate::lock::DEFAULT_MAX_KEY_LOCKS,
                backup_directory: None,
                config_file: None,
            },
        )
    }

    pub fn open(engine: Arc<Engine>, opts: DbOptions) -> Result<Arc<Self>> {
        Self::open_on(Catalog::open(engine)?, None, opts)
    }

    /// The database of a reader node: sessions read the writer's data
    /// through `reader` and change nothing (25006).
    pub fn open_reader(reader: Arc<Reader>, opts: DbOptions) -> Result<Arc<Self>> {
        let tm: Arc<dyn TransactionManager> = reader.txn().clone();
        let catalog = Catalog::open_read_only(reader.pool().clone(), tm)?;
        Self::open_on(catalog, Some(reader), opts)
    }

    fn open_on(
        catalog: Catalog,
        reader: Option<Arc<Reader>>,
        opts: DbOptions,
    ) -> Result<Arc<Self>> {
        catalog.set_predicate_binder(super::binder::index_predicate);
        catalog.set_sort_space(sort_space(&opts.limits));
        Ok(Arc::new(Self {
            catalog,
            reader,
            locks: Arc::new(LockManager::with_key_limit(opts.max_key_locks)),
            defaults: Mutex::new(SessionDefaults {
                policy: opts.policy,
                statement_timeout: opts.statement_timeout,
                time_zone: opts.time_zone.clone(),
                idle_in_transaction_session_timeout: opts.idle_in_transaction_session_timeout,
                limits: opts.limits,
            }),
            server_settings: Mutex::new(Vec::new()),
            reload: OnceLock::new(),
            generation: AtomicU64::new(0),
            stats: Arc::new(StatsCollector::new()),
            max_connections: opts.max_connections,
            activity: Activity::default(),
            backups: BaseBackups::new(),
            backup_directory: opts.backup_directory,
            config_file: opts.config_file,
            replication: OnceLock::new(),
        }))
    }

    /// Shows the standbys of `senders` in pg_stat_replication. Only the
    /// first call has an effect.
    pub fn set_replication(&self, senders: SenderStatusSource) {
        let _ = self.replication.set(senders);
    }

    /// What every session is doing.
    pub fn activity(&self) -> &Activity {
        &self.activity
    }

    pub fn max_connections(&self) -> usize {
        self.max_connections
    }

    pub fn catalog(&self) -> &Catalog {
        &self.catalog
    }

    /// The storage engine of a writer (25006 on a reader node).
    pub fn engine(&self) -> Result<&Arc<Engine>> {
        Ok(self.catalog.engine()?)
    }

    /// The reader node this database runs on, if it does.
    pub fn reader(&self) -> Option<&Arc<Reader>> {
        self.reader.as_ref()
    }

    /// Whether a new client can be served: always on a writer; on a
    /// reader node once it is safe and has snapshots.
    pub fn accepting(&self) -> std::result::Result<(), NotServing> {
        match &self.reader {
            Some(r) => r.begin_read().map(|_| ()),
            None => Ok(()),
        }
    }

    /// Vacuums one table in its own transaction and records the result in
    /// the statistics. Autovacuum (`auto`) does not wait for the table
    /// lock: it fails with 55P03 instead. A table dropped meanwhile is
    /// skipped (`None`).
    pub fn vacuum_table(
        &self,
        table: &RelationInfo,
        auto: bool,
        interrupt: Option<&Interrupt>,
    ) -> Result<Option<VacuumStats>> {
        let policy = if auto {
            WaitPolicy {
                lock_timeout: Some(Duration::ZERO),
                ..self.defaults.lock().policy
            }
        } else {
            self.defaults.lock().policy
        };
        let pool = self.engine()?.pool().clone();
        let tm = self.catalog.txn_manager().clone();
        let mut t = Transaction::begin(tm, self.locks.clone(), Isolation::ReadCommitted, policy)
            .with_stats(self.stats.clone());
        if let Some(i) = interrupt {
            t.set_interrupt(i.clone());
        }
        t.lock_relation(RelFileId(table.oid), LockMode::ShareUpdateExclusive)?;
        t.statement_snapshot();
        // Read again: a TRUNCATE may have given it another file.
        let Some(table) = &self.catalog.lookup_oid(&mut t, table.oid)? else {
            return Ok(None);
        };
        // A table from before there were chunk tables gets its own now.
        if table.lacks_toast() {
            self.catalog.create_toast(&mut t, table)?;
        }
        let stats = if table.oid < FIRST_OID {
            self.catalog.vacuum_system_table(&mut t, table.rel)?
        } else {
            let heap = HeapFile::open(table.rel, pool)?;
            let indexes = self.catalog.table_indexes(&mut t, table)?;
            let trees: Vec<&BTree> = indexes.iter().map(|(_, b)| b).collect();
            vacuum::vacuum(&heap, &trees, &mut t)?
        };
        t.commit()?;
        self.stats.report_vacuum(
            table.oid,
            VacuumReport {
                live: stats.live_tuples as u64,
                dead: stats.recently_dead_tuples as u64,
                auto,
            },
        );
        Ok(Some(stats))
    }

    /// Vacuums the chunk table `oid` (after its table, whose dead rows point
    /// at the dead chunks). Autovacuum treats it as a table of its own.
    fn vacuum_toast(&self, oid: u32, interrupt: Option<&Interrupt>) -> Result<()> {
        if let Some(info) = self.lookup_table(oid)? {
            self.vacuum_table(&info, false, interrupt)?;
        }
        Ok(())
    }

    pub fn lock_manager(&self) -> &Arc<LockManager> {
        &self.locks
    }

    /// Table statistics (DESIGN r14).
    pub fn stats(&self) -> &Arc<StatsCollector> {
        &self.stats
    }

    /// The user `name` as of now (connection authentication).
    pub fn lookup_user(&self, name: &str) -> Result<Option<UserInfo>> {
        let policy = self.defaults.lock().policy;
        let mut t = self.begin(Isolation::ReadCommitted, policy);
        t.statement_snapshot();
        let r = self.catalog.lookup_user(&mut t, name);
        t.abort()?;
        Ok(r?)
    }

    pub fn session(self: &Arc<Self>) -> Session {
        let pid = self.activity.register("tidemark", "tidemark");
        let interrupt = Interrupt::new();
        let cancel_key = new_cancel_key(pid);
        self.activity
            .set_interrupt(pid, cancel_key, interrupt.clone());
        let calls = SessionCalls::new(self.locks.clone(), self.catalog.txn_manager().begin());
        let owner = calls.owner();
        self.activity.update(pid, |b| b.lock_owner = Some(owner));
        Session {
            calls: Arc::new(calls),
            db: self.clone(),
            state: State::Idle,
            // Read before the settings: a change in between is seen again.
            generation: self.generation.load(Ordering::SeqCst),
            settings: self.default_settings(),
            user: "tidemark".to_owned(),
            database: "tidemark".to_owned(),
            pid,
            group: None,
            interrupt,
            cancel_key,
            params: RefCell::new(None),
            sequences: Arc::default(),
            cursors: Cursors::default(),
            local: None,
            reports: Vec::new(),
        }
    }

    /// Cancels what session `pid` is running (a cancel request or
    /// pg_cancel_backend); false if there is no such session or it is
    /// idle.
    pub fn cancel_backend(&self, pid: u32) -> bool {
        self.activity
            .interrupt(pid)
            .is_some_and(|i| self.cancel(&i))
    }

    /// A protocol cancel request: cancels session `pid` if `key` is its
    /// cancel key. False if not (wrong key, no such session, idle).
    pub fn cancel_request(&self, pid: u32, key: i32) -> bool {
        self.activity
            .interrupt_with_key(pid, key)
            .is_some_and(|i| self.cancel(&i))
    }

    fn cancel(&self, i: &Interrupt) -> bool {
        if !i.cancel() {
            return false;
        }
        self.wake_waits();
        true
    }

    /// Ends session `pid` (pg_terminate_backend): its statement fails, an
    /// open transaction rolls back, and its connection closes. False if
    /// there is no such session.
    pub fn terminate_backend(&self, pid: u32) -> bool {
        let Some(i) = self.activity.interrupt(pid) else {
            return false;
        };
        i.terminate();
        self.wake_waits();
        true
    }

    /// Lock and commit waits do not poll their interrupt: wakes them to
    /// look at it.
    fn wake_waits(&self) {
        self.locks.wake_all();
        if let Ok(e) = self.engine() {
            e.wal().sync_rep().wake();
        }
    }

    /// Settings a new session starts with.
    pub fn default_settings(&self) -> Settings {
        let d = self.defaults.lock().clone();
        let mut s = Settings::new(d.policy.lock_timeout, d.policy.deadlock_timeout);
        s.statement_timeout = d.statement_timeout;
        s.time_zone = d.time_zone;
        s.work_mem = d.limits.work_mem;
        s.idle_in_transaction_session_timeout = d.idle_in_transaction_session_timeout;
        s
    }

    /// Shows `settings` in tm_settings.
    pub fn set_server_settings(&self, settings: Vec<ServerSetting>) {
        *self.server_settings.lock() = settings;
    }

    /// What pg_reload_conf() calls to ask for a reload. Only the first
    /// call has an effect.
    pub fn on_reload_request(&self, ask: fn()) {
        let _ = self.reload.set(ask);
    }

    /// Changes the settings sessions start with (a configuration reload).
    /// Open sessions follow at their next statement, except for what they
    /// have SET; an open transaction keeps its lock_timeout.
    pub fn set_defaults(&self, d: SessionDefaults) {
        self.catalog.set_sort_space(sort_space(&d.limits));
        *self.defaults.lock() = d;
        self.generation.fetch_add(1, Ordering::SeqCst);
    }

    fn begin(&self, isolation: Isolation, policy: WaitPolicy) -> Transaction {
        let tm = self.catalog.txn_manager().clone();
        Transaction::begin(tm, self.locks.clone(), isolation, policy).with_stats(self.stats.clone())
    }
}

/// One boolean row.
fn bool_result(column: String, v: bool) -> QueryResult {
    QueryResult {
        copy_out: None,
        columns: vec![OutCol {
            name: column,
            ty: crate::types::DataType::Bool,
            one_char: false,
        }],
        rows: vec![vec![Value::Bool(v)]],
        ..QueryResult::tag("SELECT 1")
    }
}

fn text_columns<S: Into<String>>(names: impl IntoIterator<Item = S>) -> Vec<OutCol> {
    names
        .into_iter()
        .map(|name| OutCol {
            name: name.into(),
            ty: crate::types::DataType::Text,
            one_char: false,
        })
        .collect()
}

fn backup_error(e: BackupError) -> SqlError {
    let code = match &e {
        BackupError::BadLabel(_) => code::INVALID_PARAMETER_VALUE,
        BackupError::InProgress
        | BackupError::AlreadyStandby(_)
        | BackupError::RecoveryPending(_)
        | BackupError::NotShutDown(_) => code::OBJECT_NOT_IN_PREREQUISITE_STATE,
        BackupError::Exists(_) | BackupError::NotEmpty(_) => code::DUPLICATE_FILE,
        BackupError::NotABackup(_) | BackupError::NoArchive(_) => code::INVALID_PARAMETER_VALUE,
        BackupError::Io { .. } | BackupError::Storage(_) => code::IO_ERROR,
        BackupError::Wal(_) | BackupError::Recovery(_) => code::INTERNAL_ERROR,
    };
    SqlError::new(code, e.to_string())
}

/// Result of one statement.
#[derive(Debug, Clone, PartialEq)]
pub struct QueryResult {
    /// Result columns (empty for statements returning no rows).
    pub columns: Vec<OutCol>,
    pub rows: Vec<Vec<Value>>,
    /// The rows after those, if they did not all fit in the statement's
    /// memory (see [`QueryResult::load`]).
    pub spilled: Option<SharedRows>,
    /// Command tag (CommandComplete), e.g. `SELECT 2`, `INSERT 0 1`.
    pub tag: String,
    /// NOTICE/WARNING messages raised by the statement.
    pub notices: Vec<String>,
    /// Reported parameters whose value changed (ParameterStatus).
    pub reports: Vec<(String, String)>,
    /// Prepared statements to forget, which the connection keeps.
    pub deallocate: Option<Deallocate>,
    /// COPY TO STDOUT: the data, sent as CopyData messages in place of
    /// rows.
    pub copy_out: Option<CopyOut>,
}

/// Which prepared statements DEALLOCATE names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Deallocate {
    All,
    One(String),
}

/// The output of COPY TO STDOUT, formatted line by line as it is sent.
#[derive(Debug, Clone, PartialEq)]
pub struct CopyOut {
    pub columns: Vec<OutCol>,
    rows: Vec<Vec<Value>>,
    spilled: Option<SharedRows>,
    format: copy::CopyFormat,
}

impl CopyOut {
    /// Calls `f` with a line for each row, after a header line if one was
    /// asked for. Times are shown in the zone of the thread.
    pub fn for_each_line<E: From<SqlError>>(
        &self,
        mut f: impl FnMut(&[u8]) -> std::result::Result<(), E>,
    ) -> std::result::Result<(), E> {
        let mut line = Vec::new();
        if self.format.header {
            let names: Vec<Option<&str>> =
                self.columns.iter().map(|c| Some(c.name.as_str())).collect();
            copy::write_line(&self.format, &names, &mut line);
            f(&line)?;
        }
        let mut row = |row: &[Value]| {
            let text: Vec<Option<String>> = row.iter().map(format_value).collect();
            let fields: Vec<Option<&str>> = text.iter().map(Option::as_deref).collect();
            line.clear();
            copy::write_line(&self.format, &fields, &mut line);
            f(&line)
        };
        self.rows.iter().try_for_each(|r| row(r))?;
        match &self.spilled {
            Some(s) => s.for_each(row),
            None => Ok(()),
        }
    }
}

impl QueryResult {
    pub fn tag(tag: impl Into<String>) -> Self {
        Self {
            copy_out: None,
            columns: Vec::new(),
            rows: Vec::new(),
            spilled: None,
            tag: tag.into(),
            notices: Vec::new(),
            reports: Vec::new(),
            deallocate: None,
        }
    }

    /// The rows of a statement whose tag is `verb` and their number.
    fn rows(verb: &str, rows: RowStore) -> Self {
        let tag = format!("{verb} {}", rows.len());
        let (rows, spilled) = rows.split();
        Self {
            rows,
            spilled,
            ..Self::tag(tag)
        }
    }

    /// Brings all the rows into `rows`, however many there are.
    pub fn load(&mut self) -> Result<()> {
        if let Some(s) = self.spilled.take() {
            self.rows.reserve(s.0.len());
            s.for_each(|r| {
                self.rows.push(r.to_vec());
                Ok::<_, SqlError>(())
            })?;
        }
        Ok(())
    }

    /// The rows, to be taken out one by one.
    pub fn into_rows(self) -> Rows {
        Rows::of(self.rows, self.spilled)
    }

    pub(super) fn with_notice(mut self, n: impl Into<String>) -> Self {
        self.notices.push(n.into());
        self
    }
}

#[derive(Debug)]
enum State {
    Idle,
    /// The implicit transaction of the open message group: ends with the
    /// group (commit) or at the first error (rollback, back to `Idle`).
    Implicit(Box<Transaction>),
    Block(Box<Transaction>),
    /// A block whose transaction failed; waits for COMMIT or ROLLBACK, or
    /// ROLLBACK TO. With a savepoint open the transaction is kept, with
    /// its locks and changes, for ROLLBACK TO to undo the changes since a
    /// savepoint (DESIGN r37); otherwise it was already aborted, which
    /// released its locks.
    Failed(Option<Box<Transaction>>),
}

const SHOW_ALL_COLUMNS: [&str; 3] = ["name", "setting", "description"];

const FAILED_BLOCK: &str =
    "current transaction is aborted, commands ignored until end of transaction block";

/// One client's session.
#[derive(Debug)]
pub struct Session {
    db: Arc<Database>,
    state: State,
    settings: Settings,
    /// While a transaction with SET LOCAL is open.
    local: Option<LocalSettings>,
    /// Parameters to report to the client that no result carries.
    reports: Vec<(String, String)>,
    /// The database's `generation` that `settings` follows.
    generation: u64,
    user: String,
    database: String,
    /// The session's number (pg_stat_activity.pid, BackendKeyData).
    pid: u32,
    /// The open message group, if any (see [`Session::begin_group`]).
    group: Option<Group>,
    /// Cancel requests and statement_timeout.
    interrupt: Interrupt,
    /// The secret a cancel request must show (BackendKeyData).
    cancel_key: i32,
    /// The prepared statement being run by [`Session::run_prepared`].
    params: RefCell<Option<ParamCtx>>,
    sequences: Arc<SessionSequences>,
    cursors: Cursors,
    calls: Arc<SessionCalls>,
}

/// A prepared statement's execution: its parameters and cached plan.
#[derive(Debug)]
struct ParamCtx {
    types: Vec<ParamType>,
    raw: Vec<Option<String>>,
    cache: PlanCache,
}

/// A random cancel key. /dev/urandom should not fail; if it does, a
/// per-process random hash still keeps keys unguessable across restarts.
fn new_cancel_key(pid: u32) -> i32 {
    let mut b = [0u8; 4];
    if crate::auth::random_bytes(&mut b).is_ok() {
        return i32::from_ne_bytes(b);
    }
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u32(pid);
    h.finish() as i32
}

/// A message group: statements outside a block share an implicit
/// transaction until the group ends.
#[derive(Debug, Clone, Copy)]
struct Group {
    /// A simple query message with several statements: commands that
    /// cannot run in a transaction block are refused even as the first.
    multi: bool,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.calls.unlock_all();
        self.db.activity.remove(self.pid);
    }
}

/// Parses SQL text (PostgreSQL dialect).
///
/// As `Parser::parse_statements`, except that `CREATE USER` is read as
/// PostgreSQL does (`CREATE ROLE ... LOGIN`): sqlparser reads it in
/// Snowflake's syntax under every dialect. ALTER SEQUENCE is read here too,
/// as sqlparser does not know it.
pub fn parse(sql: &str) -> Result<Vec<ast::Statement>> {
    let dialect = PostgreSqlDialect {};
    let mut p = Parser::new(&dialect).try_with_sql(sql)?;
    let mut stmts = Vec::new();
    let mut expecting_delimiter = false;
    loop {
        while p.consume_token(&Token::SemiColon) {
            expecting_delimiter = false;
        }
        match &p.peek_token_ref().token {
            Token::EOF => break,
            Token::Word(w) if expecting_delimiter && w.keyword == Keyword::END => break,
            _ => {}
        }
        if expecting_delimiter {
            p.expected_ref::<()>("end of statement", p.peek_token_ref())?;
        }
        let is_kw = |n: usize, k: Keyword| matches!(&p.peek_nth_token_ref(n).token, Token::Word(w) if w.keyword == k);
        let is_word = |n: usize, k: &str| matches!(&p.peek_nth_token_ref(n).token, Token::Word(w) if w.value.eq_ignore_ascii_case(k));
        let create_user =
            is_kw(0, Keyword::CREATE) && is_kw(1, Keyword::USER) && !is_kw(2, Keyword::MAPPING);
        let stmt = if create_user {
            let _ = p.parse_keywords(&[Keyword::CREATE, Keyword::USER]);
            let mut role = p.parse_create_role(ast::RoleKeyword::Role)?;
            role.login.get_or_insert(true);
            ast::Statement::CreateRole(role)
        } else if is_kw(0, Keyword::ALTER) && is_kw(1, Keyword::SEQUENCE) {
            let _ = p.parse_keywords(&[Keyword::ALTER, Keyword::SEQUENCE]);
            sequence::parse_alter(&mut p)?
        } else if is_kw(0, Keyword::FETCH) || is_word(0, "move") {
            cursor::parse_fetch(&mut p)?
        } else if is_kw(0, Keyword::RESET) && is_kw(1, Keyword::TIME) && is_kw(2, Keyword::ZONE) {
            for _ in 0..3 {
                p.next_token();
            }
            ast::Statement::Reset(ast::ResetStatement {
                reset: ast::Reset::ConfigurationParameter(ast::Ident::new("timezone").into()),
            })
        } else {
            p.parse_statement()?
        };
        stmts.push(stmt);
        expecting_delimiter = true;
    }
    Ok(stmts)
}

impl Session {
    /// Whether a transaction is open (`T`: a block, or the implicit
    /// transaction of an open message group) or a block failed (`E`),
    /// else idle (`I`) — ReadyForQuery's status byte. A group's implicit
    /// transaction ends with the group, so ReadyForQuery never shows it.
    pub fn status(&self) -> char {
        match self.state {
            State::Idle => 'I',
            State::Implicit(_) | State::Block(_) => 'T',
            State::Failed(_) => 'E',
        }
    }

    /// Opens a message group (DESIGN r32): until [`Session::end_group`],
    /// statements outside a block share one implicit transaction. `multi`:
    /// a simple query message with several statements. Opening an open
    /// group does nothing.
    pub fn begin_group(&mut self, multi: bool) {
        if self.group.is_none() {
            self.group = Some(Group { multi });
        }
    }

    /// Ends the message group: commits its implicit transaction if `ok`,
    /// else rolls it back. An explicit block stays as it is.
    pub fn end_group(&mut self, ok: bool) -> Result<()> {
        let r = self.end_implicit(ok);
        self.end_cursors();
        self.end_local()?;
        r
    }

    fn end_implicit(&mut self, ok: bool) -> Result<()> {
        self.group = None;
        match std::mem::replace(&mut self.state, State::Idle) {
            State::Implicit(t) if ok => {
                // The commit may wait for a standby: let a cancel reach it
                // also at an extended protocol Sync, outside any Execute,
                // and time it like a statement (PostgreSQL's timeout also
                // covers the implicit commit).
                let opened = !self.interrupt.is_active();
                if opened {
                    self.interrupt.begin();
                }
                self.interrupt.arm(self.settings.statement_timeout);
                let r = self.commit(t);
                self.interrupt.disarm();
                if opened {
                    self.interrupt.end();
                }
                r
            }
            State::Implicit(t) => Ok(t.abort()?),
            other => {
                self.state = other;
                Ok(())
            }
        }
    }

    /// Whether a command that cannot run in a transaction block may run
    /// now: outside any block, implicit or explicit.
    fn outside_block(&self) -> bool {
        matches!(self.state, State::Idle) && !self.group.is_some_and(|g| g.multi)
    }

    /// Sets who is connected (startup message `user` and `database`).
    pub fn set_identity(&mut self, user: &str, database: &str) {
        self.user = user.to_owned();
        self.database = database.to_owned();
        self.db.activity.update(self.pid, |b| {
            b.user = user.to_owned();
            b.database = database.to_owned();
        });
    }

    /// Records the client's network address (pg_stat_activity).
    pub fn set_client_addr(&self, addr: &str) {
        self.db
            .activity
            .update(self.pid, |b| b.client_addr = Some(addr.to_owned()));
    }

    /// Records the session's TLS parameters (pg_stat_ssl).
    pub fn set_ssl(&self, ssl: crate::sql::activity::SslInfo) {
        self.db.activity.update(self.pid, |b| b.ssl = Some(ssl));
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// The session's interrupt (its connection installs the waker).
    pub fn interrupt(&self) -> &Interrupt {
        &self.interrupt
    }

    /// The key a cancel request for this session must show.
    pub fn cancel_key(&self) -> i32 {
        self.cancel_key
    }

    /// Marks the session active running `query` (pg_stat_activity).
    pub fn begin_statement(&mut self, query: &str) {
        let generation = self.db.generation.load(Ordering::SeqCst);
        if generation != self.generation {
            self.generation = generation;
            let defaults = self.db.default_settings();
            self.settings.adopt(&defaults);
            if let Some(l) = &mut self.local {
                l.adopt(&defaults);
            }
        }
        // From here to end_statement a cancel request applies.
        self.interrupt.begin();
        let in_block = self.status() != 'I';
        self.db.activity.update(self.pid, |b| {
            b.state = BackendState::Active;
            b.query = query.to_owned();
            if !in_block || b.xact_start.is_none() {
                b.xact_start = Some(now_micros());
            }
        });
    }

    /// Marks the session idle again after a statement.
    pub fn end_statement(&self) {
        self.interrupt.end();
        let status = self.status();
        self.db.activity.update(self.pid, |b| {
            b.state = BackendState::from_status(status);
            if status == 'I' {
                b.xact_start = None;
            }
        });
    }

    pub(super) fn catalog(&self) -> &Catalog {
        &self.db.catalog
    }

    pub fn user(&self) -> &str {
        &self.user
    }

    pub fn database(&self) -> &str {
        &self.database
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub(super) fn env_for_binder(&self) -> BindEnv<'_> {
        BindEnv {
            stats: &self.db.stats,
            activity: &self.db.activity,
            locks: &self.db.locks,
            sequences: &self.sequences,
            user: &self.user,
            database: &self.database,
            pid: self.pid,
            wal_lsn: match (&self.db.reader, self.db.catalog.engine()) {
                // A reader node has no WAL of its own: the position it
                // has replayed.
                (Some(r), _) => r.replayed(),
                (None, Ok(e)) => e.wal().flushed_lsn(),
                (None, Err(_)) => crate::storage::page::Lsn::INVALID,
            },
            replication: self.db.replication.get(),
            pool: self.db.catalog.pool(),
            settings: &self.db.server_settings,
            session: &self.settings,
            cursors: &self.cursors,
            calls: &self.calls,
            db: &self.db,
        }
    }

    /// Makes the session's time zone that of the thread, for reading and
    /// showing values, until the guard is dropped.
    pub fn enter_zone(&self) -> zone::Entered {
        zone::enter(self.settings.time_zone.clone())
    }

    /// The lock waiting policy of this session's transactions.
    fn policy(&self) -> WaitPolicy {
        WaitPolicy {
            lock_timeout: self.settings.lock_timeout,
            deadlock_timeout: self.settings.deadlock_timeout,
        }
    }

    fn begin(&self, modes: Modes) -> Transaction {
        let mut t = self.db.begin(
            modes.isolation.unwrap_or(self.settings.default_isolation),
            self.policy(),
        );
        t.set_read_only(modes.read_only.unwrap_or(self.settings.default_read_only));
        t.set_interrupt(self.interrupt.clone());
        let id = t.id();
        self.calls.begin(id);
        self.db.activity.update(self.pid, |b| b.txn = Some(id));
        t
    }

    /// SET, or SET LOCAL with `local` savepoints open.
    fn set(
        &mut self,
        name: &str,
        value: Option<&str>,
        local: Option<usize>,
        defaults: &Settings,
    ) -> Result<()> {
        match (&mut self.local, local) {
            (None, None) => {
                self.settings.set(name, value, defaults)?;
            }
            (Some(l), None) => self.settings = l.set(name, value, defaults)?,
            (l, Some(depth)) => {
                let new = match l {
                    Some(l) => l.set_local(name, value, depth, defaults)?,
                    None => {
                        let mut new = LocalSettings::new(self.settings.clone());
                        let s = new.set_local(name, value, depth, defaults)?;
                        *l = Some(new);
                        s
                    }
                };
                self.settings = new;
            }
        }
        self.show_application_name();
        Ok(())
    }

    fn show_application_name(&self) {
        let app = self.settings.application_name.clone();
        self.db
            .activity
            .update(self.pid, |b| b.application_name = app);
    }

    /// Goes from the settings SET LOCAL made to `to`, telling the client
    /// about the parameters it follows.
    fn leave_local(&mut self, to: Settings) -> Result<()> {
        for name in [
            "application_name",
            "DateStyle",
            "TimeZone",
            "default_transaction_read_only",
        ] {
            let (n, v) = to.show(name, None, 0)?;
            if self.settings.show(name, None, 0)?.1 != v {
                self.reports.push((n.to_owned(), v));
            }
        }
        self.settings = to;
        self.show_application_name();
        Ok(())
    }

    /// Ends what SET LOCAL did, once no transaction is open.
    fn end_local(&mut self) -> Result<()> {
        if matches!(self.state, State::Idle)
            && let Some(l) = self.local.take()
        {
            self.leave_local(l.into_base())?;
        }
        Ok(())
    }

    /// Parameters that changed other than by a statement's result, to be
    /// reported before ReadyForQuery.
    pub fn take_reports(&mut self) -> Vec<(String, String)> {
        std::mem::take(&mut self.reports)
    }

    /// RESET ALL. Returns the parameters to report to the client.
    fn reset_all(&mut self, defaults: Settings) -> Result<Vec<(String, String)>> {
        let before = std::mem::replace(&mut self.settings, defaults);
        self.local = None;
        self.show_application_name();
        let mut reports = Vec::new();
        for name in [
            "application_name",
            "DateStyle",
            "TimeZone",
            "default_transaction_read_only",
        ] {
            let (n, v) = self.settings.show(name, None, 0)?;
            if before.show(name, None, 0)?.1 != v {
                reports.push((n.to_owned(), v));
            }
        }
        Ok(reports)
    }

    /// SET, SHOW, and RESET (`txn`: the open block's transaction, which
    /// picks up a new lock_timeout at once).
    fn session_command(
        &mut self,
        txn: Option<&mut Transaction>,
        u: &Utility,
    ) -> Result<QueryResult> {
        let defaults = self.db.default_settings();
        let r = match u {
            Utility::Set {
                name,
                value,
                local: true,
            } if txn.is_none() => {
                self.settings
                    .clone()
                    .set(name, value.as_deref(), &defaults)?;
                QueryResult::tag("SET")
                    .with_notice("WARNING: SET LOCAL can only be used in transaction blocks")
            }
            Utility::Set { name, value, local } => {
                let depth = txn.as_ref().map_or(0, |t| t.savepoint_depth());
                self.set(name, value.as_deref(), local.then_some(depth), &defaults)?;
                let name = settings::canonical_name(name)?;
                let mut r = QueryResult::tag("SET");
                if settings::is_reported(name) {
                    let (n, v) = self.settings.show(name, None, 0)?;
                    r.reports.push((n.to_owned(), v));
                }
                r
            }
            Utility::Reset(name) => {
                let mut r = QueryResult::tag("RESET");
                match name {
                    Some(n) => {
                        self.set(n, None, None, &defaults)?;
                        let name = settings::canonical_name(n)?;
                        if settings::is_reported(name) {
                            let (n, v) = self.settings.show(name, None, 0)?;
                            r.reports.push((n.to_owned(), v));
                        }
                    }
                    None => {
                        r.reports = self.reset_all(defaults)?;
                    }
                }
                r
            }
            Utility::SetCharacteristics(modes) => {
                let mut r = QueryResult::tag("SET");
                if let Some(i) = modes.isolation {
                    let name = "default_transaction_isolation";
                    self.set(name, Some(settings::isolation_name(i)), None, &defaults)?;
                }
                if let Some(ro) = modes.read_only {
                    let name = "default_transaction_read_only";
                    let v = if ro { "on" } else { "off" };
                    self.set(name, Some(v), None, &defaults)?;
                    r.reports.push((name.to_owned(), v.to_owned()));
                }
                r
            }
            Utility::Deallocate(name) => QueryResult {
                deallocate: Some(match name {
                    Some(n) => Deallocate::One(n.clone()),
                    None => Deallocate::All,
                }),
                ..QueryResult::tag(if name.is_some() {
                    "DEALLOCATE"
                } else {
                    "DEALLOCATE ALL"
                })
            },
            Utility::Discard(Discard::All) => {
                if txn.is_some() {
                    return Err(SqlError::new(
                        code::ACTIVE_SQL_TRANSACTION,
                        "DISCARD ALL cannot run inside a transaction block",
                    ));
                }
                self.sequences = Arc::default();
                self.cursors = Cursors::default();
                self.calls.unlock_all();
                QueryResult {
                    reports: self.reset_all(defaults)?,
                    deallocate: Some(Deallocate::All),
                    ..QueryResult::tag("DISCARD ALL")
                }
            }
            Utility::Discard(Discard::Sequences) => {
                self.sequences = Arc::default();
                QueryResult::tag("DISCARD SEQUENCES")
            }
            Utility::Discard(Discard::Nothing(tag)) => QueryResult::tag(*tag),
            Utility::Show(name) => {
                let now = txn.as_ref().map(|t| Current::of(t));
                let (n, v) = self.settings.show(name, now, self.db.max_connections())?;
                QueryResult {
                    copy_out: None,
                    columns: vec![OutCol {
                        name: n.to_ascii_lowercase(),
                        ty: crate::types::DataType::Text,
                        one_char: false,
                    }],
                    rows: vec![vec![Value::Text(v)]],
                    ..QueryResult::tag("SHOW")
                }
            }
            Utility::ShowAll => {
                let now = txn.as_ref().map(|t| Current::of(t));
                let rows = self.settings.show_all(now, self.db.max_connections())?;
                QueryResult {
                    copy_out: None,
                    columns: text_columns(SHOW_ALL_COLUMNS),
                    rows: rows
                        .into_iter()
                        .map(|r| r.into_iter().map(Value::Text).collect())
                        .collect(),
                    ..QueryResult::tag("SHOW")
                }
            }
            _ => return Err(SqlError::internal("not a session command")),
        };
        if let Some(t) = txn {
            t.set_policy(self.policy());
        }
        Ok(r)
    }

    /// Parses `sql`; a syntax error fails an open block, as running it
    /// would.
    pub fn parse_statements(&mut self, sql: &str) -> Result<Vec<ast::Statement>> {
        match parse(sql) {
            Ok(s) => Ok(s),
            Err(e) => {
                self.fail()?;
                Err(e)
            }
        }
    }

    /// Fails an open block (an error outside statement execution, such as
    /// a bad Bind message).
    pub fn fail_block(&mut self) -> Result<()> {
        let r = self.fail();
        self.end_cursors();
        r
    }

    /// Makes the changes that set_config() asked for in the statement that
    /// gave `r`; none if it failed.
    fn apply_changes(&mut self, r: &mut Result<QueryResult>) -> Result<()> {
        let changes = self.calls.take_changes();
        let (Ok(r), false) = (r, changes.is_empty()) else {
            return Ok(());
        };
        let defaults = self.db.default_settings();
        for c in changes {
            // Without a block the transaction has ended already, and with it
            // what is local to it.
            let depth = match &self.state {
                State::Block(t) | State::Implicit(t) => Some(t.savepoint_depth()),
                State::Idle | State::Failed(_) => None,
            };
            if c.local && depth.is_none() {
                continue;
            }
            let local = depth.filter(|_| c.local);
            self.set(&c.name, Some(&c.value), local, &defaults)?;
            let name = settings::canonical_name(&c.name)?;
            if settings::is_reported(name) {
                let (n, v) = self.settings.show(name, None, 0)?;
                r.reports.push((n.to_owned(), v));
            }
        }
        let policy = self.policy();
        if let State::Block(t) | State::Implicit(t) = &mut self.state {
            t.set_policy(policy);
        }
        Ok(())
    }

    /// Closes the cursors of a transaction that has ended.
    fn end_cursors(&mut self) {
        if matches!(self.state, State::Idle | State::Failed(None)) {
            self.cursors.end_transaction(false);
            self.calls.end_transaction();
        }
    }

    /// Commits `t`, after reading the rest of the rows of its cursors WITH
    /// HOLD, which stay.
    fn commit(&mut self, t: Box<Transaction>) -> Result<()> {
        if let Err(e) = self.cursors.before_commit() {
            t.abort()?;
            return Err(e);
        }
        t.commit()?;
        self.cursors.end_transaction(true);
        Ok(())
    }

    /// DECLARE, FETCH, MOVE and CLOSE; `txn`: the open transaction.
    fn cursor_command(&mut self, txn: &mut Transaction, u: &Utility) -> Result<QueryResult> {
        match u {
            Utility::Declare {
                name,
                statement,
                query,
                scroll,
                hold,
            } => {
                self.cursors.check_new(name)?;
                let r = self.declare(txn, statement, query, (*scroll, *hold));
                self.cursors
                    .insert(name.clone(), self.checked_for_conflict(txn, r)?);
                txn.next_command();
                Ok(QueryResult::tag("DECLARE CURSOR"))
            }
            Utility::Fetch { name, to, keep } => {
                let (rows, count) = self.cursors.fetch(name, *to, *keep)?;
                // As for a query that takes values of a sequence.
                if self.sequences.take_unflushed() {
                    txn.write_xid()?;
                }
                self.fetched(name, rows, count, *keep)
            }
            u => self.close_cursor(u),
        }
    }

    fn fetched(&self, name: &str, rows: RowStore, count: u64, keep: bool) -> Result<QueryResult> {
        if !keep {
            return Ok(QueryResult::tag(format!("MOVE {count}")));
        }
        Ok(QueryResult {
            columns: self.cursors.get(name)?.columns.clone(),
            tag: format!("FETCH {count}"),
            ..QueryResult::rows("FETCH", rows)
        })
    }

    fn close_cursor(&mut self, u: &Utility) -> Result<QueryResult> {
        let Utility::CloseCursor(name) = u else {
            return Err(SqlError::internal("not a cursor command"));
        };
        self.cursors.close(name.as_deref())?;
        Ok(QueryResult::tag(match name {
            Some(_) => "CLOSE CURSOR",
            None => "CLOSE CURSOR ALL",
        }))
    }

    /// Opens the plan of a cursor for `query` (see [`cursor`]).
    fn declare(
        &self,
        txn: &mut Transaction,
        statement: &str,
        query: &ast::Query,
        options: (bool, bool),
    ) -> Result<Cursor> {
        txn.statement_snapshot();
        let stmt = ast::Statement::Query(Box::new(query.clone()));
        let bound = Binder::new(&self.db.catalog, txn)
            .with_env(self.env_for_binder())
            .bind(&stmt)?;
        let mut bound = self.optimize_statement(txn, bound)?;
        let columns = bound.columns().map(<[OutCol]>::to_vec).unwrap_or_default();
        let cursor = Cursor::new(
            statement.to_owned(),
            columns,
            options,
            txn.savepoint_depth(),
            now_micros(),
            self.memory(),
        );
        let mut at_once = self.db.reader.is_some();
        if let Bound::Query { plan, signals, .. } = &bound {
            at_once |= !signals.is_empty();
            plan.walk(&mut |p| at_once |= matches!(p, Plan::LockRows { .. }));
        }
        if at_once {
            let rows = self.execute_optimized(txn, bound)?.into_rows();
            return Ok(cursor.read_rows(rows));
        }
        let env = self.env(txn);
        let Some((plan, _)) = bound.parts_mut() else {
            return Err(SqlError::internal("cursor for other than a query"));
        };
        exec::run_subplans(plan, &env, None)?;
        let op = exec::build(plan, &env)?;
        txn.pin_snapshot();
        Ok(cursor.read_plan(op))
    }

    /// The columns of the open cursor `name`: what a Describe of a portal
    /// by its name asks for.
    pub fn cursor_columns(&self, name: &str) -> Option<Vec<OutCol>> {
        Some(self.cursors.get(name).ok()?.columns.clone())
    }

    /// Sets a parameter given in the startup message.
    pub fn set_parameter(&mut self, name: &str, value: &str) -> Result<()> {
        let defaults = self.db.default_settings();
        self.settings.set(name, Some(value), &defaults)?;
        let app = self.settings.application_name.clone();
        self.db
            .activity
            .update(self.pid, |b| b.application_name = app);
        Ok(())
    }

    /// Runs every statement in `sql` as one message group (as a simple
    /// query message), stopping at the first error. All the rows are in
    /// memory then, also those of a large result.
    pub fn execute(&mut self, sql: &str) -> Result<Vec<QueryResult>> {
        let stmts = match parse(sql) {
            Ok(s) => s,
            Err(e) => {
                self.fail()?;
                return Err(e);
            }
        };
        self.begin_statement(sql);
        self.begin_group(stmts.len() > 1);
        let r: Result<Vec<QueryResult>> = stmts
            .iter()
            .map(|s| {
                let mut r = self.run(s)?;
                r.load()?;
                Ok(r)
            })
            .collect();
        let ended = self.end_group(r.is_ok());
        self.end_statement();
        let mut r = r?;
        ended?;
        if let Some(last) = r.last_mut() {
            last.notices.extend(self.take_warnings());
        }
        Ok(r)
    }

    /// The result columns of `stmt` without running it (`None`: it
    /// returns no rows), for the extended protocol's Describe. Queries are
    /// bound in the open block's transaction (an error fails the block)
    /// or in a throwaway one.
    pub fn describe(&mut self, stmt: &ast::Statement) -> Result<Option<Vec<OutCol>>> {
        let _zone = self.enter_zone();
        let kind = match classify(stmt) {
            Ok(k) => k,
            Err(e) => {
                self.fail()?;
                return Err(e);
            }
        };
        if matches!(self.state, State::Failed(_)) {
            return Err(SqlError::new(code::IN_FAILED_SQL_TRANSACTION, FAILED_BLOCK));
        }
        let stmt = match kind {
            Kind::Utility(Utility::Show(name)) => {
                let (n, _) = self.settings.show(&name, None, 0)?;
                return Ok(Some(vec![OutCol {
                    name: n.to_ascii_lowercase(),
                    ty: crate::types::DataType::Text,
                    one_char: false,
                }]));
            }
            Kind::Utility(Utility::ShowAll) => {
                return Ok(Some(text_columns(SHOW_ALL_COLUMNS)));
            }
            Kind::Utility(Utility::Fetch {
                name, keep: true, ..
            }) => {
                let columns = self.cursors.get(&name).map(|c| c.columns.clone());
                return match columns {
                    Ok(c) => Ok(Some(c)),
                    Err(e) => {
                        self.fail()?;
                        Err(e)
                    }
                };
            }
            Kind::Utility(Utility::SwitchWal { columns }) => {
                return Ok(Some(text_columns(columns)));
            }
            Kind::Utility(Utility::Sleep { column, .. }) => {
                return Ok(Some(text_columns([column])));
            }
            Kind::Utility(
                Utility::SignalBackend { column, .. } | Utility::ReloadConf { column },
            ) => {
                return Ok(Some(vec![OutCol {
                    name: column,
                    ty: crate::types::DataType::Bool,
                    one_char: false,
                }]));
            }
            Kind::Utility(Utility::BaseBackup { columns, .. }) => {
                return Ok(Some(text_columns(columns.into_iter().map(|(_, n)| n))));
            }
            Kind::Plannable(
                stmt @ (ast::Statement::Query(_)
                | ast::Statement::ShowTables { .. }
                | ast::Statement::ShowColumns { .. }
                | ast::Statement::ExplainTable { .. }
                | ast::Statement::Explain { .. }),
            ) => stmt,
            Kind::Plannable(
                stmt @ (ast::Statement::Insert(ast::Insert {
                    returning: Some(_), ..
                })
                | ast::Statement::Update(ast::Update {
                    returning: Some(_), ..
                })
                | ast::Statement::Delete(ast::Delete {
                    returning: Some(_), ..
                })),
            ) => stmt,
            _ => return Ok(None),
        };
        let bind = |s: &Session, t: &mut Transaction| -> Result<Vec<OutCol>> {
            t.statement_snapshot();
            let bound = Binder::new(&s.db.catalog, t)
                .with_env(s.env_for_binder())
                .bind(stmt)?;
            match bound.columns() {
                Some(c) => Ok(c.to_vec()),
                None => Err(SqlError::internal("statement without result columns")),
            }
        };
        self.look(bind).map(Some)
    }

    /// The type OIDs of the parameters of a query or DML statement: as
    /// declared in `types`, or as the statement uses those of unspecified
    /// type (`None`: it does not say).
    pub fn parameter_oids(
        &mut self,
        stmt: &ast::Statement,
        types: &[ParamType],
    ) -> Result<Vec<Option<u32>>> {
        let nulls = vec![Value::Null; types.len()];
        self.look(|s, t| {
            t.statement_snapshot();
            let mut binder = Binder::new(&s.db.catalog, t)
                .with_env(s.env_for_binder())
                .with_params(types, &nulls);
            let mut bound = binder.bind(stmt)?;
            let (others, casts) = (binder.param_oids(), binder.param_casts());
            let mut oids: Vec<_> = params::inferred(&mut bound, types.len())?
                .into_iter()
                .map(|t| t.map(|t| t.oid()))
                .collect();
            for (i, oid) in casts {
                if let Some(o) = oids.get_mut(i) {
                    o.get_or_insert(oid);
                }
            }
            for (i, oid) in others {
                if let Some(o) = oids.get_mut(i) {
                    *o = Some(oid);
                }
            }
            Ok(oids)
        })
    }

    /// Binds something without running it: in the open block's transaction
    /// (an error fails the block) or in a throwaway one.
    fn look<T>(&mut self, bind: impl FnOnce(&Session, &mut Transaction) -> Result<T>) -> Result<T> {
        let _zone = self.enter_zone();
        match std::mem::replace(&mut self.state, State::Idle) {
            State::Block(mut t) => {
                let r = bind(self, &mut t);
                self.state = State::Block(t);
                if r.is_err() {
                    self.fail()?;
                }
                r
            }
            State::Implicit(mut t) => {
                let r = bind(self, &mut t);
                self.state = State::Implicit(t);
                if r.is_err() {
                    self.fail()?;
                }
                r
            }
            other => {
                self.state = other;
                let mut t = self.begin(Modes::default());
                let r = bind(self, &mut t);
                t.abort()?;
                r
            }
        }
    }

    /// The optimized plan of one query or DML statement, bound in a
    /// throwaway transaction (for EXPLAIN and tests).
    pub fn plan(&mut self, sql: &str) -> Result<Plan> {
        let _zone = self.enter_zone();
        let stmts = parse(sql)?;
        let [stmt] = stmts.as_slice() else {
            return Err(SqlError::new(code::SYNTAX_ERROR, "expected one statement"));
        };
        let mut t = self.begin(Modes::default());
        t.statement_snapshot();
        let plan = match Binder::new(&self.db.catalog, &mut t)
            .with_env(self.env_for_binder())
            .bind(stmt)
        {
            Ok(Bound::Query { plan, .. }) => self.optimize(&mut t, plan),
            Ok(Bound::Insert { source, .. }) => self.optimize(&mut t, source),
            Ok(Bound::Update { scan, .. } | Bound::Delete { scan, .. }) => {
                self.optimize(&mut t, scan)
            }
            Ok(Bound::Explain { .. }) => Err(SqlError::unsupported("plan of EXPLAIN")),
            Err(e) => Err(e),
        };
        t.abort()?;
        plan
    }

    /// Runs one statement.
    ///
    /// On a reader node, statements that would change something fail
    /// with 25006, and a query runs only while the reader can vouch for
    /// its pages (57P03 otherwise, also for a query during which that
    /// stopped being true); either failure fails an open block.
    pub fn run(&mut self, stmt: &ast::Statement) -> Result<QueryResult> {
        self.run_with(stmt, None)
    }

    /// Runs one statement as [`Session::run`] does, a COPY FROM STDIN
    /// reading its data from `input`.
    pub fn run_with_input(
        &mut self,
        stmt: &ast::Statement,
        input: &dyn CopySource,
    ) -> Result<QueryResult> {
        self.run_with(stmt, Some(input))
    }

    fn run_with(
        &mut self,
        stmt: &ast::Statement,
        input: Option<&dyn CopySource>,
    ) -> Result<QueryResult> {
        let _zone = self.enter_zone();
        // statement_timeout runs per statement, also within a message
        // of several (PostgreSQL 13+).
        self.interrupt.arm(self.settings.statement_timeout);
        let mut r = self.run_statement(stmt, input);
        self.interrupt.disarm();
        self.end_cursors();
        self.apply_changes(&mut r)?;
        self.end_local()?;
        if let Ok(q) = &mut r {
            q.notices.extend(self.calls.take_warnings());
            q.notices.extend(self.interrupt.take_warnings());
        }
        r
    }

    /// Runs a prepared query or DML statement with the text values `raw`
    /// of its parameters (`None`: NULL), reusing and refreshing `cache`
    /// (see [`params`]). Utility statements go through [`Session::run`]
    /// with the values substituted.
    pub fn run_prepared(
        &mut self,
        stmt: &ast::Statement,
        types: &[ParamType],
        raw: Vec<Option<String>>,
        cache: &mut PlanCache,
    ) -> Result<QueryResult> {
        *self.params.borrow_mut() = Some(ParamCtx {
            types: types.to_vec(),
            raw,
            cache: std::mem::take(cache),
        });
        let r = self.run(stmt);
        if let Some(ctx) = self.params.borrow_mut().take() {
            *cache = ctx.cache;
        }
        r
    }

    /// The result columns of a prepared statement: from its cached plan
    /// while that is valid, otherwise by binding `probe()` (the statement
    /// with its parameters substituted) as [`Session::describe`] does.
    pub fn describe_prepared(
        &mut self,
        cache: &PlanCache,
        probe: impl FnOnce() -> Result<ast::Statement>,
    ) -> Result<Option<Vec<OutCol>>> {
        let own_ddl = match &self.state {
            State::Block(t) | State::Implicit(t) => t.changed_catalog(),
            State::Failed(_) => true,
            State::Idle => false,
        };
        if !own_ddl
            && let Some(c) = &cache.entry
            && self.db.catalog.cache_generation() == Some(c.generation)
        {
            return Ok(c.columns().map(<[OutCol]>::to_vec));
        }
        self.describe(&probe()?)
    }

    /// Warnings left after the last statement's result: a group's
    /// implicit commit that stopped waiting for a standby.
    pub fn take_warnings(&self) -> Vec<String> {
        self.interrupt.take_warnings()
    }

    fn run_statement<'a>(
        &mut self,
        stmt: &'a ast::Statement,
        input: Option<&'a dyn CopySource>,
    ) -> Result<QueryResult> {
        let kind = match classify(stmt) {
            Ok(Kind::Copy(s, _)) => Kind::Copy(s, input),
            Ok(k) => k,
            Err(e) => {
                self.fail()?;
                return Err(e);
            }
        };
        let read_only_txn = match &self.state {
            State::Block(t) | State::Implicit(t) => t.read_only(),
            State::Idle => self.settings.default_read_only,
            State::Failed(_) => false,
        };
        if read_only_txn
            // VACUUM changes no data, as PostgreSQL sees it.
            && !matches!(kind, Kind::Utility(Utility::Vacuum { .. }))
            && let Some(what) = write_command(&kind)
        {
            self.fail()?;
            return Err(read_only(what));
        }
        let Some(reader) = self.db.reader.clone() else {
            return self.run_kind(kind);
        };
        if matches!(self.state, State::Failed(_)) {
            return self.run_kind(kind);
        }
        if let Some(what) = write_command(&kind) {
            self.fail()?;
            return Err(read_only(what));
        }
        if !matches!(
            kind,
            Kind::Plannable(_) | Kind::Copy(..) | Kind::Utility(Utility::Declare { .. })
        ) {
            return self.run_kind(kind);
        }
        let mark = match reader.begin_read() {
            Ok(m) => m,
            Err(e) => {
                self.fail()?;
                return Err(not_serving(e));
            }
        };
        let r = self.run_kind(kind);
        if r.is_ok()
            && let Err(e) = reader.end_read(mark)
        {
            self.fail()?;
            return Err(not_serving(e));
        }
        r
    }

    fn run_kind(&mut self, kind: Kind<'_>) -> Result<QueryResult> {
        if matches!(self.state, State::Idle)
            && matches!(
                kind,
                Kind::Utility(Utility::Set { local: true, .. } | Utility::Declare { .. })
            )
            && self.group.is_some_and(|g| g.multi)
        {
            // It applies to the implicit transaction of the message.
            self.state = State::Implicit(Box::new(self.begin(Modes::default())));
        }
        let state = std::mem::replace(&mut self.state, State::Idle);
        let (state, kind) = match (state, kind) {
            (State::Implicit(t), kind) => return self.run_implicit(t, kind),
            (
                State::Idle,
                kind @ Kind::Utility(Utility::Vacuum { .. } | Utility::BaseBackup { .. }),
            ) if !self.outside_block() => {
                return Err(cannot_run_in_block(kind));
            }
            (State::Idle, Kind::Utility(Utility::SetTransaction(modes)))
                if self.group.is_some_and(|g| g.multi) =>
            {
                // The implicit transaction of a multi-statement message
                // starts with it, so SET TRANSACTION applies to it.
                self.state = State::Implicit(Box::new(self.begin(modes)));
                return Ok(QueryResult::tag("SET"));
            }
            (State::Idle, kind) if self.group.is_some() && starts_implicit(&kind) => {
                let mut t = self.begin(Modes::default());
                let r = self.run_in(&mut t, &kind);
                return match self.checked_for_conflict(&t, r) {
                    Ok(r) => {
                        t.next_command();
                        self.state = State::Implicit(Box::new(t));
                        Ok(r)
                    }
                    Err(e) => {
                        t.abort()?;
                        Err(e)
                    }
                };
            }
            (state, kind) => (state, kind),
        };
        self.run_explicit(state, kind)
    }

    /// A statement in the implicit transaction `t` of the open message
    /// group. Any error rolls it back and leaves the session idle.
    fn run_implicit(&mut self, t: Box<Transaction>, kind: Kind<'_>) -> Result<QueryResult> {
        match kind {
            Kind::Utility(Utility::Begin(modes)) => {
                // BEGIN turns the implicit transaction into a block.
                let mut t = t;
                let r = set_modes(&mut t, modes);
                self.state = State::Block(t);
                match r {
                    Ok(()) => Ok(QueryResult::tag("BEGIN")),
                    Err(e) => {
                        self.fail()?;
                        Err(e)
                    }
                }
            }
            Kind::Utility(Utility::Commit) => {
                self.commit(t)?;
                Ok(QueryResult::tag("COMMIT")
                    .with_notice("WARNING: there is no transaction in progress"))
            }
            Kind::Utility(Utility::Rollback) => {
                t.abort()?;
                Ok(QueryResult::tag("ROLLBACK")
                    .with_notice("WARNING: there is no transaction in progress"))
            }
            Kind::Utility(Utility::Vacuum { .. } | Utility::BaseBackup { .. }) => {
                t.abort()?;
                Err(cannot_run_in_block(kind))
            }
            Kind::Utility(
                u @ (Utility::Savepoint(_) | Utility::Release(_) | Utility::RollbackTo(_)),
            ) => {
                t.abort()?;
                Err(savepoint_outside_block(&u))
            }
            kind => {
                // Otherwise as in a block, except that a failure ends it.
                let r = self.run_explicit(State::Block(t), kind);
                self.state = match std::mem::replace(&mut self.state, State::Idle) {
                    State::Block(t) => State::Implicit(t),
                    State::Failed(_) | State::Idle => State::Idle,
                    State::Implicit(t) => State::Implicit(t),
                };
                r
            }
        }
    }

    fn run_explicit(&mut self, state: State, kind: Kind<'_>) -> Result<QueryResult> {
        match (state, kind) {
            (State::Implicit(t), kind) => self.run_implicit(t, kind),
            (State::Failed(t), Kind::Utility(Utility::Commit | Utility::Rollback)) => {
                if let Some(t) = t {
                    t.abort()?;
                }
                Ok(QueryResult::tag("ROLLBACK"))
            }
            (State::Failed(Some(t)), Kind::Utility(Utility::RollbackTo(name))) => {
                self.rollback_to(t, &name)
            }
            (State::Failed(None), Kind::Utility(Utility::RollbackTo(name))) => {
                // The transaction is gone, and its savepoints with it.
                self.state = State::Failed(None);
                Err(crate::txn::TransactionError::NoSavepoint(name).into())
            }
            (State::Failed(t), _) => {
                self.state = State::Failed(t);
                Err(SqlError::new(code::IN_FAILED_SQL_TRANSACTION, FAILED_BLOCK))
            }
            (State::Block(mut t), Kind::Utility(Utility::Savepoint(name))) => {
                t.savepoint(&name);
                self.state = State::Block(t);
                Ok(QueryResult::tag("SAVEPOINT"))
            }
            (State::Block(mut t), Kind::Utility(Utility::Release(name))) => {
                let r = t.release_savepoint(&name);
                self.cursors.release(t.savepoint_depth());
                self.calls.release(t.savepoint_depth());
                if let Some(l) = &mut self.local {
                    l.release(t.savepoint_depth());
                }
                self.state = State::Block(t);
                match r {
                    Ok(()) => Ok(QueryResult::tag("RELEASE")),
                    Err(e) => {
                        self.fail()?;
                        Err(e.into())
                    }
                }
            }
            (State::Block(t), Kind::Utility(Utility::RollbackTo(name))) => {
                self.rollback_to(t, &name)
            }
            (
                State::Idle,
                Kind::Utility(
                    u @ (Utility::Savepoint(_) | Utility::Release(_) | Utility::RollbackTo(_)),
                ),
            ) => Err(savepoint_outside_block(&u)),
            (State::Idle, Kind::Utility(Utility::Begin(modes))) => {
                let t = self.begin(modes);
                self.state = State::Block(Box::new(t));
                Ok(QueryResult::tag("BEGIN"))
            }
            (State::Block(t), Kind::Utility(Utility::Begin(_))) => {
                self.state = State::Block(t);
                Ok(QueryResult::tag("BEGIN")
                    .with_notice("WARNING: there is already a transaction in progress"))
            }
            (State::Block(t), Kind::Utility(Utility::Commit)) => {
                self.commit(t)?;
                Ok(QueryResult::tag("COMMIT"))
            }
            (State::Idle, Kind::Utility(Utility::Commit)) => Ok(QueryResult::tag("COMMIT")
                .with_notice("WARNING: there is no transaction in progress")),
            (State::Block(t), Kind::Utility(Utility::Rollback)) => {
                t.abort()?;
                Ok(QueryResult::tag("ROLLBACK"))
            }
            (State::Idle, Kind::Utility(Utility::Rollback)) => Ok(QueryResult::tag("ROLLBACK")
                .with_notice("WARNING: there is no transaction in progress")),
            (State::Block(mut t), Kind::Utility(Utility::SetTransaction(modes))) => {
                let r = set_modes(&mut t, modes);
                self.state = State::Block(t);
                match r {
                    Ok(()) => Ok(QueryResult::tag("SET")),
                    Err(e) => {
                        self.fail()?;
                        Err(e)
                    }
                }
            }
            (State::Idle, Kind::Utility(Utility::SetTransaction(_))) => Ok(QueryResult::tag("SET")
                .with_notice("WARNING: SET TRANSACTION can only be used in transaction blocks")),
            (
                State::Block(mut t),
                Kind::Utility(
                    u @ (Utility::Set { .. }
                    | Utility::SetCharacteristics(_)
                    | Utility::Deallocate(_)
                    | Utility::Discard(_)
                    | Utility::Show(_)
                    | Utility::ShowAll
                    | Utility::Reset(_)),
                ),
            ) => {
                let r = self.session_command(Some(&mut t), &u);
                self.state = State::Block(t);
                if r.is_err() {
                    self.fail()?;
                }
                r
            }
            (
                State::Idle,
                Kind::Utility(
                    u @ (Utility::Set { .. }
                    | Utility::SetCharacteristics(_)
                    | Utility::Deallocate(_)
                    | Utility::Discard(_)
                    | Utility::Show(_)
                    | Utility::ShowAll
                    | Utility::Reset(_)),
                ),
            ) => self.session_command(None, &u),
            (State::Block(t), Kind::Utility(Utility::Vacuum { .. })) => {
                self.state = State::Block(t);
                self.fail()?;
                Err(SqlError::new(
                    code::ACTIVE_SQL_TRANSACTION,
                    "VACUUM cannot run inside a transaction block",
                ))
            }
            (
                State::Block(mut t),
                Kind::Utility(
                    u @ (Utility::Declare { .. } | Utility::Fetch { .. } | Utility::CloseCursor(_)),
                ),
            ) => {
                let r = self.cursor_command(&mut t, &u);
                self.state = State::Block(t);
                if r.is_err() {
                    self.fail()?;
                }
                r
            }
            (State::Idle, Kind::Utility(u @ Utility::Declare { hold: true, .. })) => {
                let mut t = self.begin(Modes::default());
                match self.cursor_command(&mut t, &u) {
                    Ok(r) => {
                        self.commit(Box::new(t))?;
                        Ok(r)
                    }
                    Err(e) => {
                        t.abort()?;
                        Err(e)
                    }
                }
            }
            (State::Idle, Kind::Utility(Utility::Declare { .. })) => Err(SqlError::new(
                code::NO_ACTIVE_SQL_TRANSACTION,
                "DECLARE CURSOR can only be used in transaction blocks",
            )),
            // Only one WITH HOLD is open here, whose rows are in memory.
            (State::Idle, Kind::Utility(Utility::Fetch { name, to, keep })) => {
                let (rows, count) = self.cursors.fetch(&name, to, keep)?;
                self.fetched(&name, rows, count, keep)
            }
            (State::Idle, Kind::Utility(u @ Utility::CloseCursor(_))) => self.close_cursor(&u),
            (State::Idle, Kind::Utility(Utility::Vacuum { table })) => {
                self.vacuum(table.as_deref())
            }
            (state, Kind::Utility(Utility::SwitchWal { columns })) => {
                // Not transactional: allowed in a block, which it leaves
                // as it is (as in PostgreSQL).
                self.state = state;
                let r = self.switch_wal(columns);
                if r.is_err() {
                    self.fail()?;
                }
                r
            }
            (state, Kind::Utility(Utility::Sleep { seconds, column })) => {
                // Holds no lock and changes nothing, but like any
                // statement a failure (cancel, timeout) fails the block.
                self.state = state;
                let r = self.sleep(seconds, column);
                if r.is_err() {
                    self.fail()?;
                }
                r
            }
            (
                state,
                Kind::Utility(Utility::SignalBackend {
                    pid,
                    terminate,
                    column,
                }),
            ) => {
                // Not transactional, like pg_switch_wal().
                self.state = state;
                let r = self.signal_backend(pid, terminate, column);
                if r.is_err() {
                    self.fail()?;
                }
                r
            }
            (state, Kind::Utility(Utility::ReloadConf { column })) => {
                // Not transactional, like pg_switch_wal().
                self.state = state;
                let r = self.reload_conf(column);
                if r.is_err() {
                    self.fail()?;
                }
                r
            }
            (State::Block(t), Kind::Utility(Utility::BaseBackup { .. })) => {
                self.state = State::Block(t);
                self.fail()?;
                Err(SqlError::new(
                    code::ACTIVE_SQL_TRANSACTION,
                    "tidemark_base_backup() cannot run inside a transaction block",
                ))
            }
            (State::Idle, Kind::Utility(Utility::BaseBackup { label, columns })) => {
                self.base_backup(&label, columns)
            }
            (State::Block(mut t), kind) => {
                let r = match kind {
                    // It may change what an open cursor reads.
                    Kind::Utility(_) => self.cursors.read_plans(),
                    _ => Ok(()),
                };
                let r = r.and_then(|()| self.run_in(&mut t, &kind));
                let r = self.checked_for_conflict(&t, r);
                t.next_command();
                self.state = State::Block(t);
                if r.is_err() {
                    self.fail()?;
                }
                r
            }
            (State::Idle, kind) => {
                let mut t = self.begin(Modes::default());
                let r = self.run_in(&mut t, &kind);
                match self.checked_for_conflict(&t, r) {
                    Ok(r) => {
                        t.commit()?;
                        Ok(r)
                    }
                    Err(e) => {
                        t.abort()?;
                        Err(e)
                    }
                }
            }
        }
    }

    /// On a reader node: the outcome of a statement run in `t`, unless
    /// replay removed rows that the snapshot of `t` may need since it
    /// was taken. Then whatever the statement found or failed with
    /// cannot be trusted and it fails with 40001 (PostgreSQL cancels
    /// such a statement while it runs; here its result is held back,
    /// nothing has been sent yet).
    fn checked_for_conflict<T>(&self, t: &Transaction, r: Result<T>) -> Result<T> {
        match &self.db.reader {
            Some(reader) if reader.txn().known().has_conflict(t.id()) => {
                Err(SqlError::recovery_conflict())
            }
            _ => r,
        }
    }

    /// VACUUM of table `name`, or of every table; each table is vacuumed
    /// in its own transaction.
    fn vacuum(&self, name: Option<&str>) -> Result<QueryResult> {
        let cat = &self.db.catalog;
        let mut t = self.begin(Modes::default());
        t.statement_snapshot();
        let mut r = QueryResult::tag("VACUUM");
        let targets = match name {
            None => cat.tables(&mut t),
            Some(n) => match cat.lookup_relation(&mut t, n) {
                Ok(None) => Err(SqlError::new(
                    code::UNDEFINED_TABLE,
                    format!("relation \"{n}\" does not exist"),
                ))?,
                Ok(Some(info)) if info.kind != RelKind::Table => {
                    r = r.with_notice(format!(
                        "WARNING: skipping \"{n}\" --- cannot vacuum non-tables or special system tables"
                    ));
                    Ok(Vec::new())
                }
                Ok(Some(info)) => Ok(vec![info]),
                Err(e) => Err(e),
            },
        };
        let actor = Actor::new(cat, &mut t, &self.user);
        t.abort()?;
        let actor = actor?;
        for info in targets? {
            // PostgreSQL's rule: skip the tables of others, with a
            // warning (not for each system table).
            if !actor.owns(&info) {
                if name.is_some() || info.oid >= FIRST_OID {
                    r = r.with_notice(format!(
                        "WARNING: permission denied to vacuum \"{}\", skipping it",
                        info.name
                    ));
                }
                continue;
            }
            self.db.vacuum_table(&info, false, Some(&self.interrupt))?;
            if let Some(t) = &info.toast {
                self.db.vacuum_toast(t.oid, Some(&self.interrupt))?;
            }
        }
        Ok(r)
    }

    /// pg_switch_wal(): ends the current WAL segment so it can be
    /// archived. Returns the end of the switch record, or the current
    /// position if the segment was empty.
    fn switch_wal(&self, columns: Vec<String>) -> Result<QueryResult> {
        self.require_superuser_for("pg_switch_wal")?;
        let wal = self.db.engine()?.wal();
        let lsn = match wal.switch_segment() {
            Ok(Some(end)) => end,
            Ok(None) => wal.insert_lsn(),
            Err(e) => return Err(SqlError::new(code::IO_ERROR, e.to_string())),
        };
        let row = vec![Value::Text(lsn.to_string()); columns.len()];
        Ok(QueryResult {
            copy_out: None,
            columns: text_columns(columns),
            rows: vec![row],
            ..QueryResult::tag("SELECT 1")
        })
    }

    /// pg_sleep(seconds): void, shown as an empty string as PostgreSQL
    /// does (negative or NaN seconds do not sleep).
    fn sleep(&self, seconds: f64, column: String) -> Result<QueryResult> {
        // Capped so that the deadline stays representable.
        let max = Duration::from_secs(u64::from(u32::MAX));
        let d = Duration::try_from_secs_f64(seconds.max(0.0)).map_or(max, |d| d.min(max));
        self.interrupt.sleep(d)?;
        Ok(QueryResult {
            copy_out: None,
            columns: text_columns([column]),
            rows: vec![vec![Value::Text(String::new())]],
            ..QueryResult::tag("SELECT 1")
        })
    }

    /// pg_cancel_backend(pid): a superuser cancels any session, others
    /// only sessions of their own user (PostgreSQL also lets members of
    /// pg_signal_backend; there are no role memberships here). True if
    /// the session exists, also when it is idle and there is nothing to
    /// cancel (as PostgreSQL, which reports that the signal was sent).
    /// With `terminate`, pg_terminate_backend(pid): the same rules, and
    /// the session ends, idle or not.
    fn signal_backend(&self, pid: i64, terminate: bool, column: String) -> Result<QueryResult> {
        let (done, notice) = self.signal(pid, terminate, &mut || {
            let mut t = self.begin(Modes::default());
            t.statement_snapshot();
            let su = self.is_superuser(&mut t);
            t.abort()?;
            su
        })?;
        let r = bool_result(column, done);
        Ok(match notice {
            Some(n) => r.with_notice(n),
            None => r,
        })
    }

    /// The signals of a query's select list (see [`Signal`]): replaces
    /// the pids in `rows` by the answers and returns the warnings.
    fn signal_rows(
        &self,
        txn: &mut Transaction,
        signals: &[Signal],
        rows: &mut [Vec<Value>],
    ) -> Result<Vec<String>> {
        let mut notices = Vec::new();
        if signals.is_empty() {
            return Ok(notices);
        }
        for row in rows {
            for s in signals {
                let v = row
                    .get_mut(s.column)
                    .ok_or_else(|| SqlError::internal("no pid column"))?;
                *v = match v {
                    Value::Null => Value::Null,
                    Value::Int8(pid) => {
                        let (done, notice) =
                            self.signal(*pid, s.terminate, &mut || self.is_superuser(txn))?;
                        notices.extend(notice);
                        Value::Bool(done)
                    }
                    _ => return Err(SqlError::internal("pid type")),
                };
            }
        }
        Ok(notices)
    }

    /// Cancels or terminates session `pid`: the answer, and a warning if
    /// there is no such session.
    fn signal(
        &self,
        pid: i64,
        terminate: bool,
        superuser: &mut dyn FnMut() -> Result<bool>,
    ) -> Result<(bool, Option<String>)> {
        let Some((p, user)) = u32::try_from(pid)
            .ok()
            .and_then(|p| Some((p, self.db.activity.user_of(p)?)))
        else {
            return Ok((
                false,
                Some(format!(
                    "WARNING: PID {pid} is not a PostgreSQL backend process"
                )),
            ));
        };
        if user != self.user && !superuser()? {
            return Err(SqlError::new(
                code::INSUFFICIENT_PRIVILEGE,
                if terminate {
                    "permission denied to terminate process"
                } else {
                    "permission denied to cancel query"
                },
            ));
        }
        let done = if terminate {
            // False if it ended meanwhile.
            self.db.terminate_backend(p)
        } else {
            self.db.cancel_backend(p);
            true
        };
        Ok((done, None))
    }

    /// pg_reload_conf(): asks the server to read its configuration files
    /// again, as SIGHUP does. True once asked: what came of it is in the
    /// server log and in tm_settings.
    fn reload_conf(&self, column: String) -> Result<QueryResult> {
        self.require_superuser_for("pg_reload_conf")?;
        let Some(ask) = self.db.reload.get() else {
            return Err(SqlError::new(
                code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "there is no server configuration to reload",
            ));
        };
        ask();
        Ok(bool_result(column, true))
    }

    /// tidemark_base_backup(label) (DESIGN r16).
    fn base_backup(&self, label: &str, columns: Vec<(usize, String)>) -> Result<QueryResult> {
        self.require_superuser_for("tidemark_base_backup")?;
        let Some(root) = &self.db.backup_directory else {
            return Err(SqlError::new(
                code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "base backups are disabled: backup_directory is not set",
            ));
        };
        let info = self
            .db
            .backups
            .run(
                self.db.engine()?,
                root,
                label,
                self.db.config_file.as_deref(),
            )
            .map_err(backup_error)?;
        let all = [
            info.label,
            info.wal.start.to_string(),
            info.wal.end.to_string(),
        ];
        let row = columns
            .iter()
            .map(|(i, _)| Value::Text(all[*i].clone()))
            .collect();
        Ok(QueryResult {
            copy_out: None,
            columns: text_columns(columns.into_iter().map(|(_, n)| n)),
            rows: vec![row],
            ..QueryResult::tag("SELECT 1")
        })
    }

    /// Whether the session's user is a superuser, as `txn` sees sys_user
    /// (a user missing from it is not).
    fn is_superuser(&self, txn: &mut Transaction) -> Result<bool> {
        Ok(self
            .db
            .catalog
            .lookup_user(txn, &self.user)?
            .is_some_and(|u| u.superuser))
    }

    /// 42501 unless the session's user is a superuser now: for functions
    /// that run outside the statement's transaction.
    fn require_superuser_for(&self, function: &str) -> Result<()> {
        let mut t = self.begin(Modes::default());
        t.statement_snapshot();
        let r = self.is_superuser(&mut t);
        t.abort()?;
        if r? {
            Ok(())
        } else {
            Err(SqlError::new(
                code::INSUFFICIENT_PRIVILEGE,
                format!("permission denied for function {function}"),
            ))
        }
    }

    /// Fails an open block, or rolls back the group's implicit
    /// transaction (back to idle). A failed block keeps its transaction
    /// for ROLLBACK TO while a savepoint is open (DESIGN r37), unless a
    /// reader node's replay conflicts with its snapshot, which a rollback
    /// to a savepoint would not cure; otherwise the transaction is
    /// aborted, releasing its locks.
    fn fail(&mut self) -> Result<()> {
        match std::mem::replace(&mut self.state, State::Idle) {
            State::Block(t) => {
                let conflict = self
                    .db
                    .reader
                    .as_ref()
                    .is_some_and(|r| r.txn().known().has_conflict(t.id()));
                if t.has_savepoints() && !conflict {
                    self.state = State::Failed(Some(t));
                } else {
                    self.state = State::Failed(None);
                    t.abort()?;
                }
            }
            State::Implicit(t) => t.abort()?,
            other => self.state = other,
        }
        Ok(())
    }

    /// ROLLBACK TO `name` in the block (failed or not) of `t`: undoes its
    /// changes since the savepoint, which stays open, and leaves the block
    /// usable. An unknown name fails the block; a failure to undo aborts
    /// the transaction.
    fn rollback_to(&mut self, mut t: Box<Transaction>, name: &str) -> Result<QueryResult> {
        match crate::access::undo::rollback_to_savepoint(self.db.catalog.pool(), &mut t, name) {
            Ok(()) => {
                let depth = t.savepoint_depth();
                self.cursors.roll_back(depth);
                self.calls.roll_back(t.id(), depth);
                if let Some(l) = &mut self.local {
                    let to = l.roll_back(depth, &self.db.default_settings())?;
                    self.leave_local(to)?;
                    t.set_policy(self.policy());
                }
                self.state = State::Block(t);
                Ok(QueryResult::tag("ROLLBACK"))
            }
            Err(e @ HeapError::Transaction(TransactionError::NoSavepoint(_))) => {
                // Nothing was undone: a block that failed before stays so.
                self.state = State::Block(t);
                self.fail()?;
                Err(e.into())
            }
            Err(e) => {
                self.state = State::Failed(None);
                t.abort()?;
                Err(e.into())
            }
        }
    }

    fn run_in(&self, txn: &mut Transaction, kind: &Kind<'_>) -> Result<QueryResult> {
        txn.statement_snapshot();
        let r = self.execute_kind(txn, kind);
        // A sequence value must not come back after a crash: the commit
        // waits for the WAL if the transaction has an xid.
        if self.sequences.take_unflushed() && r.is_ok() {
            txn.write_xid()?;
        }
        r
    }

    fn execute_kind(&self, txn: &mut Transaction, kind: &Kind<'_>) -> Result<QueryResult> {
        match kind {
            Kind::Utility(u) => self.utility(txn, u),
            Kind::Copy(stmt, input) => self.copy(txn, stmt, *input),
            Kind::Plannable(stmt) => {
                let ctx = self.params.borrow_mut().take();
                match ctx {
                    None => {
                        let bound = Binder::new(&self.db.catalog, txn)
                            .with_env(self.env_for_binder())
                            .bind(stmt)?;
                        self.execute_bound(txn, bound)
                    }
                    Some(mut ctx) => {
                        let r = self.plan_prepared(txn, stmt, &mut ctx);
                        *self.params.borrow_mut() = Some(ctx);
                        self.execute_optimized(txn, r?)
                    }
                }
            }
        }
    }

    /// A prepared statement's optimized plan for this execution: its
    /// cached generic plan if the catalogs have not changed since it was
    /// bound (checked after retaking the locks binding took, as a DDL
    /// advances the generation before it releases its locks), otherwise
    /// bound and optimized again (and cached if it can be reused); then
    /// given this execution's values. A transaction that has changed the
    /// catalogs neither uses nor fills the cache.
    fn plan_prepared(
        &self,
        txn: &mut Transaction,
        stmt: &ast::Statement,
        ctx: &mut ParamCtx,
    ) -> Result<Bound> {
        let values = params::values(&ctx.types, &ctx.raw)?;
        let cat = &self.db.catalog;
        let generation = cat.cache_generation().filter(|_| !txn.changed_catalog());
        if let (Some(g), Some(c)) = (generation, &ctx.cache.entry)
            && c.generation == g
            && c.zone == self.settings.time_zone
        {
            for &(rel, mode) in &c.locks {
                txn.lock_relation(rel, mode)?;
            }
            txn.statement_snapshot();
            if cat.cache_generation() == Some(g) {
                return params::instantiate(c.bound.clone(), &values, txn.start_time());
            }
        }
        ctx.cache.entry = None;
        txn.record_locks();
        let mut binder = Binder::new(cat, txn)
            .with_env(self.env_for_binder())
            .with_params(&ctx.types, &values);
        let r = binder.bind(stmt);
        let reusable = binder.reusable();
        let locks = txn.recorded_locks();
        let bound = self.optimize_statement(txn, r?)?;
        if reusable && let Some(generation) = generation {
            ctx.cache.entry = Some(CachedPlan {
                generation,
                zone: self.settings.time_zone.clone(),
                bound: bound.clone(),
                locks,
            });
        }
        params::instantiate(bound, &values, txn.start_time())
    }

    fn utility(&self, txn: &mut Transaction, u: &Utility) -> Result<QueryResult> {
        let cat = &self.db.catalog;
        match u {
            Utility::CreateTable {
                name,
                columns,
                sequences,
                constraints,
                if_not_exists,
            } => {
                if *if_not_exists
                    && (sysviews::is_view(name) || cat.lookup_relation(txn, name)?.is_some())
                {
                    return Ok(QueryResult::tag("CREATE TABLE").with_notice(format!(
                        "NOTICE: relation \"{name}\" already exists, skipping"
                    )));
                }
                check_not_view(name)?;
                let owner = access::user_oid(cat, txn, &self.user)?;
                let mut columns = columns.clone();
                let mut owned = Vec::new();
                for (i, def) in sequences {
                    let c = &mut columns[*i];
                    owned.push((*i, sequence::for_column(cat, txn, name, c, def, owner)?));
                }
                let columns = &columns[..];
                let constraints = self.name_constraints(txn, name, columns, constraints, &[])?;
                let t = cat.create_table_with(txn, name, columns, &constraints, owner)?;
                for (i, s) in owned {
                    cat.own_sequence(txn, &s, t.oid, i as u16 + 1)?;
                }
                // After the fact, when the referenced tables are locked;
                // an error undoes the statement.
                for c in &constraints {
                    self.may_reference(txn, c)?;
                }
                Ok(QueryResult::tag("CREATE TABLE"))
            }
            Utility::CreateView(v) => view::create(self, txn, v),
            Utility::DropView {
                names,
                if_exists,
                cascade,
            } => view::drop(self, txn, names, *if_exists, *cascade),
            Utility::DropTable {
                names,
                if_exists,
                cascade,
            } => {
                let mut r = QueryResult::tag("DROP TABLE");
                for name in names {
                    match cat.lookup_relation(txn, name)? {
                        None if *if_exists => {
                            r = r.with_notice(format!(
                                "NOTICE: table \"{name}\" does not exist, skipping"
                            ));
                        }
                        None => {
                            return Err(SqlError::new(
                                code::UNDEFINED_TABLE,
                                format!("table \"{name}\" does not exist"),
                            ));
                        }
                        Some(info) => {
                            check_user_relation(info.oid, name)?;
                            if info.kind != RelKind::Table {
                                return Err(SqlError::new(
                                    code::WRONG_OBJECT_TYPE,
                                    format!("\"{name}\" is not a table"),
                                ));
                            }
                            access::lock_owned(
                                cat,
                                txn,
                                &self.user,
                                name,
                                &format!("table {name}"),
                                LockMode::AccessExclusive,
                            )?;
                            sequence::require_unused(cat, txn, &info, None)?;
                            let what = format!("table {name}");
                            let mut dropped =
                                view::drop_using(cat, txn, info.oid, &what, *cascade, &[])?;
                            if *cascade {
                                dropped.extend(super::alter::drop_referencing(cat, txn, &info)?);
                            }
                            if let Some(n) = view::cascade_notice(&dropped) {
                                r = r.with_notice(n);
                            }
                            cat.drop_table(txn, name)?;
                        }
                    }
                }
                Ok(r)
            }
            Utility::CreateSequence {
                name,
                def,
                owned,
                if_not_exists,
            } => sequence::create(self, txn, name, def, owned.as_ref(), *if_not_exists),
            Utility::AlterSequence(a) => sequence::alter(self, txn, a),
            Utility::DropSequence { names, if_exists } => {
                sequence::drop(self, txn, names, *if_exists)
            }
            Utility::Truncate {
                names,
                cascade,
                restart,
            } => self.truncate(txn, names, *cascade, *restart),
            Utility::CreateIndex {
                name,
                table,
                columns,
                gin,
                predicate,
                unique,
                if_not_exists,
            } => {
                if let Some(t) = cat.lookup_relation(txn, table)? {
                    check_user_relation(t.oid, table)?;
                    if t.kind == RelKind::Table {
                        access::lock_owned(
                            cat,
                            txn,
                            &self.user,
                            table,
                            &format!("table {table}"),
                            LockMode::Share,
                        )?;
                    } else {
                        return Err(SqlError::new(
                            code::WRONG_OBJECT_TYPE,
                            format!("cannot create index on relation \"{table}\""),
                        ));
                    }
                }
                let cols: Vec<&str> = columns.iter().map(|(c, _)| c.as_str()).collect();
                let name = match name {
                    Some(n) => {
                        if *if_not_exists
                            && (sysviews::is_view(n) || cat.lookup_relation(txn, n)?.is_some())
                        {
                            return Ok(QueryResult::tag("CREATE INDEX").with_notice(format!(
                                "NOTICE: relation \"{n}\" already exists, skipping"
                            )));
                        }
                        check_not_view(n)?;
                        n.clone()
                    }
                    None => {
                        // PostgreSQL's ChooseRelationName: table_cols_idx[N].
                        let base = format!("{table}_{}_idx", cols.join("_"));
                        let mut n = base.clone();
                        let mut k = 0;
                        while cat.lookup_relation(txn, &n)?.is_some() {
                            k += 1;
                            n = format!("{base}{k}");
                        }
                        n
                    }
                };
                let order = columns.iter().map(|(_, o)| *o).collect();
                if let Some(e) = predicate
                    && let Some(table) = cat.lookup_relation(txn, table)?
                {
                    new_stored(|| {
                        let _stored = crate::types::zone::read_stored();
                        Binder::new(cat, txn).bind_index_predicate(&table, e)
                    })?;
                }
                let predicate = predicate.as_ref().map(ToString::to_string);
                let gin = match gin {
                    Some(class) => gin_class(cat, txn, table, &cols, class.as_deref())?,
                    None => None,
                };
                cat.create_index_with(txn, &name, table, &cols, order, gin, *unique, predicate)?;
                Ok(QueryResult::tag("CREATE INDEX"))
            }
            Utility::DropIndex { names, if_exists } => {
                let mut r = QueryResult::tag("DROP INDEX");
                for name in names {
                    match cat.lookup_relation(txn, name)? {
                        Some(info) if info.kind == RelKind::Index => {
                            check_user_relation(info.oid, name)?;
                            if let Some(t) = cat.index_table(txn, info.oid)?
                                && let Some(t) = cat.lookup_oid(txn, t)?
                            {
                                access::lock_owned(
                                    cat,
                                    txn,
                                    &self.user,
                                    &t.name,
                                    &format!("index {name}"),
                                    LockMode::AccessExclusive,
                                )?;
                            }
                            cat.drop_index(txn, name)?;
                        }
                        Some(_) => {
                            return Err(SqlError::new(
                                code::WRONG_OBJECT_TYPE,
                                format!("\"{name}\" is not an index"),
                            ));
                        }
                        None if *if_exists => {
                            r = r.with_notice(format!(
                                "NOTICE: index \"{name}\" does not exist, skipping"
                            ));
                        }
                        None => {
                            return Err(SqlError::new(
                                code::UNDEFINED_OBJECT,
                                format!("index \"{name}\" does not exist"),
                            ));
                        }
                    }
                }
                Ok(r)
            }
            Utility::CreateRole {
                name,
                superuser,
                login,
                password,
                connection_limit,
                valid_until,
            } => {
                if !self.is_superuser(txn)? {
                    return Err(SqlError::new(
                        code::INSUFFICIENT_PRIVILEGE,
                        "permission denied to create role",
                    ));
                }
                let (password, notice) = stored_password(password.as_deref())?;
                cat.create_user(
                    txn,
                    &UserInfo {
                        oid: 0,
                        name: name.clone(),
                        superuser: *superuser,
                        can_login: *login,
                        password,
                        connection_limit: *connection_limit,
                        valid_until: *valid_until,
                    },
                )?;
                let r = QueryResult::tag("CREATE ROLE");
                Ok(match notice {
                    Some(n) => r.with_notice(n),
                    None => r,
                })
            }
            Utility::AlterRole {
                name,
                superuser,
                login,
                password,
                connection_limit,
                valid_until,
            } => {
                let target = cat
                    .lookup_user(txn, name)?
                    .ok_or_else(|| CatalogError::UndefinedUser(name.clone()))?;
                if !self.is_superuser(txn)? {
                    // A user may change their own password, nothing else.
                    let own_password = *name == self.user
                        && superuser.is_none()
                        && login.is_none()
                        && connection_limit.is_none()
                        && valid_until.is_none();
                    if !own_password {
                        return Err(SqlError::new(
                            code::INSUFFICIENT_PRIVILEGE,
                            "permission denied to alter role",
                        ));
                    }
                }
                if target.oid == BOOTSTRAP_USER_OID && *superuser == Some(false) {
                    return Err(SqlError::new(
                        code::INSUFFICIENT_PRIVILEGE,
                        "permission denied to alter role: the bootstrap user must have the SUPERUSER attribute",
                    ));
                }
                let mut notice = None;
                let password = match password {
                    Some(p) => {
                        let (v, n) = stored_password(p.as_deref())?;
                        notice = n;
                        Some(v)
                    }
                    None => None,
                };
                cat.alter_user(
                    txn,
                    name,
                    &UserChange {
                        superuser: *superuser,
                        can_login: *login,
                        password,
                        connection_limit: *connection_limit,
                        valid_until: *valid_until,
                    },
                )?;
                let r = QueryResult::tag("ALTER ROLE");
                Ok(match notice {
                    Some(n) => r.with_notice(n),
                    None => r,
                })
            }
            Utility::DropRole { names, if_exists } => {
                if !self.is_superuser(txn)? {
                    return Err(SqlError::new(
                        code::INSUFFICIENT_PRIVILEGE,
                        "permission denied to drop role",
                    ));
                }
                let mut r = QueryResult::tag("DROP ROLE");
                for name in names {
                    if cat.lookup_user(txn, name)?.is_none() {
                        if *if_exists {
                            r = r.with_notice(format!(
                                "NOTICE: role \"{name}\" does not exist, skipping"
                            ));
                            continue;
                        }
                        return Err(CatalogError::UndefinedUser(name.clone()).into());
                    }
                    if *name == self.user {
                        return Err(SqlError::new(
                            code::OBJECT_IN_USE,
                            "current user cannot be dropped",
                        ));
                    }
                    cat.drop_user(txn, name)?;
                }
                Ok(r)
            }
            Utility::Grant(g) => {
                let notices = access::run_grant(cat, txn, &self.user, g)?;
                let tag = if g.revoke { "REVOKE" } else { "GRANT" };
                Ok(notices
                    .into_iter()
                    .fold(QueryResult::tag(tag), QueryResult::with_notice))
            }
            Utility::AlterTable {
                table,
                ops,
                if_exists,
            } => super::alter::alter_table(self, txn, table, *if_exists, ops),
            Utility::AlterOwner {
                table,
                owner,
                if_exists,
            } => {
                let r = QueryResult::tag("ALTER TABLE");
                match access::alter_owner(cat, txn, &self.user, table, owner)? {
                    Some(()) => Ok(r),
                    None if *if_exists => Ok(r.with_notice(format!(
                        "NOTICE: relation \"{table}\" does not exist, skipping"
                    ))),
                    None => Err(CatalogError::UndefinedRelation(table.clone()).into()),
                }
            }
            Utility::Begin(_)
            | Utility::Declare { .. }
            | Utility::Fetch { .. }
            | Utility::CloseCursor(_)
            | Utility::Commit
            | Utility::Rollback
            | Utility::Savepoint(_)
            | Utility::Release(_)
            | Utility::RollbackTo(_)
            | Utility::SetTransaction(_)
            | Utility::SetCharacteristics(_)
            | Utility::Deallocate(_)
            | Utility::Discard(_)
            | Utility::Vacuum { .. }
            | Utility::SwitchWal { .. }
            | Utility::Sleep { .. }
            | Utility::SignalBackend { .. }
            | Utility::ReloadConf { .. }
            | Utility::BaseBackup { .. }
            | Utility::Set { .. }
            | Utility::Show(_)
            | Utility::ShowAll
            | Utility::Reset(_) => Err(SqlError::internal(
                "transaction control or VACUUM inside a statement",
            )),
        }
    }

    /// A foreign key takes the REFERENCES privilege on its parent.
    pub(super) fn may_reference(&self, txn: &mut Transaction, c: &NewConstraint) -> Result<()> {
        let cat = &self.db.catalog;
        if let ConstraintKind::ForeignKey { parent, .. } = &c.kind
            && let Some(p) = cat.lookup_relation(txn, parent)?
        {
            Actor::new(cat, txn, &self.user)?.require(cat, txn, &p, Privileges::REFERENCES)?;
        }
        Ok(())
    }

    /// Validates DEFAULT and CHECK expressions and names the constraints
    /// the way PostgreSQL does: t_pkey, t_a_b_key, t_a_check (one
    /// referenced column) or t_check, with numbers appended on collisions.
    /// `existing`: the constraints the table has.
    pub(super) fn name_constraints(
        &self,
        txn: &mut Transaction,
        table: &str,
        columns: &[Column],
        defs: &[ConstraintDef],
        existing: &[String],
    ) -> Result<Vec<NewConstraint>> {
        let cat = &self.db.catalog;
        for c in columns {
            if let Some(text) = &c.default {
                let expr = parse_expr(text)?;
                new_stored(|| Binder::new(cat, txn).bind_default(c, &expr))?;
            }
        }
        // Explicit names are reserved first.
        let mut taken: Vec<String> = defs
            .iter()
            .filter_map(|d| match d {
                ConstraintDef::PrimaryKey { name, .. }
                | ConstraintDef::Unique { name, .. }
                | ConstraintDef::Check { name, .. }
                | ConstraintDef::ForeignKey { name, .. } => name.clone(),
            })
            .collect();
        for (i, n) in taken.iter().enumerate() {
            if taken[..i].contains(n) {
                return Err(SqlError::new(
                    code::DUPLICATE_OBJECT,
                    format!("check constraint \"{n}\" already exists"),
                ));
            }
        }
        for n in &taken {
            if existing.contains(n) {
                return Err(CatalogError::DuplicateConstraint {
                    name: n.clone(),
                    table: table.to_owned(),
                }
                .into());
            }
        }
        taken.extend_from_slice(existing);
        let mut out = Vec::new();
        for d in defs {
            let (name, kind) = match d {
                ConstraintDef::PrimaryKey { name, columns } => {
                    (name.clone(), ConstraintKind::PrimaryKey(columns.clone()))
                }
                ConstraintDef::Unique { name, columns } => {
                    (name.clone(), ConstraintKind::Unique(columns.clone()))
                }
                ConstraintDef::ForeignKey {
                    name,
                    columns,
                    parent,
                    parent_columns,
                    on_delete,
                    on_update,
                } => {
                    if parent != table
                        && let Some(p) = cat.lookup_relation(txn, parent)?
                    {
                        check_user_relation(p.oid, parent)?;
                    }
                    let base = format!("{table}_{}_fkey", columns.join("_"));
                    let name = name.clone().unwrap_or_else(|| {
                        let mut n = base.clone();
                        let mut k = 0;
                        while taken.contains(&n) {
                            k += 1;
                            n = format!("{base}{k}");
                        }
                        taken.push(n.clone());
                        n
                    });
                    out.push(NewConstraint {
                        name,
                        kind: ConstraintKind::ForeignKey {
                            columns: columns.clone(),
                            parent: parent.clone(),
                            parent_columns: parent_columns.clone(),
                            on_delete: *on_delete,
                            on_update: *on_update,
                        },
                    });
                    continue;
                }
                ConstraintDef::Check { name, expr } => {
                    let bound =
                        new_stored(|| Binder::new(cat, txn).bind_check(table, columns, expr))?;
                    let mut used = Vec::new();
                    bound.walk(&mut |e| {
                        if let Expr::Column(c) = e
                            && !used.contains(c)
                        {
                            used.push(*c);
                        }
                    });
                    let base = match used.as_slice() {
                        [c] => format!("{table}_{}_check", columns[*c].name),
                        _ => format!("{table}_check"),
                    };
                    let name = name.clone().unwrap_or_else(|| {
                        let mut n = base.clone();
                        let mut k = 0;
                        while taken.contains(&n) {
                            k += 1;
                            n = format!("{base}{k}");
                        }
                        taken.push(n.clone());
                        n
                    });
                    out.push(NewConstraint {
                        name,
                        kind: ConstraintKind::Check(expr.to_string()),
                    });
                    continue;
                }
            };
            let name = match name {
                Some(n) => n,
                None => {
                    let base = match &kind {
                        ConstraintKind::PrimaryKey(_) => format!("{table}_pkey"),
                        ConstraintKind::Unique(cols) => format!("{table}_{}_key", cols.join("_")),
                        ConstraintKind::Check(_) => format!("{table}_check"),
                        ConstraintKind::ForeignKey { columns, .. } => {
                            format!("{table}_{}_fkey", columns.join("_"))
                        }
                    };
                    let mut n = cat.choose_relation_name(txn, &base)?;
                    let mut k = 0;
                    while taken.contains(&n) {
                        k += 1;
                        n = cat.choose_relation_name(txn, &format!("{base}{k}"))?;
                    }
                    taken.push(n.clone());
                    n
                }
            };
            out.push(NewConstraint { name, kind });
        }
        Ok(out)
    }

    fn optimize(&self, txn: &mut Transaction, plan: Plan) -> Result<Plan> {
        let cat = &self.db.catalog;
        planner::optimize(plan, &mut |t| Ok(cat.bound_indexes(txn, t)?))
    }

    /// The next `n` rows of `rows` as the result of a `verb`.
    pub fn take_rows(&self, verb: &str, rows: &mut Rows, n: usize) -> Result<QueryResult> {
        let mut out = RowStore::new(&self.memory());
        while out.len() < n
            && let Some(r) = rows.next_row()?
        {
            out.push(r)?;
        }
        Ok(QueryResult::rows(verb, out))
    }

    /// The memory of one statement.
    fn memory(&self) -> Memory {
        Memory::new(Limits {
            work_mem: self.settings.work_mem,
            ..self.db.defaults.lock().limits.clone()
        })
    }

    fn env(&self, txn: &mut Transaction) -> Arc<ExecEnv> {
        Arc::new(ExecEnv {
            pool: self.db.catalog.pool().clone(),
            tm: self.db.catalog.txn_manager().clone(),
            snap: txn.snapshot(),
            me: Me {
                xid: txn.xid(),
                cid: txn.command_id(),
            },
            interrupt: txn.interrupt().cloned(),
            mem: self.memory(),
            locker: (self.db.reader.is_none() && !txn.read_only()).then(|| txn.row_locker()),
        })
    }

    /// COPY. FROM STDIN takes the data written after the statement in
    /// its text if there is any, otherwise from `input`, and inserts each
    /// row as INSERT does (defaults, constraints, indexes, foreign keys).
    fn copy(
        &self,
        txn: &mut Transaction,
        stmt: &ast::Statement,
        input: Option<&dyn CopySource>,
    ) -> Result<QueryResult> {
        let ast::Statement::Copy {
            source,
            to,
            target,
            options,
            legacy_options,
            payload,
        } = stmt
        else {
            return Err(SqlError::internal("COPY expected"));
        };
        let fmt = copy::format(options, legacy_options)?;
        if *to {
            return self.copy_to(txn, source, target, &fmt);
        }
        let ast::CopySource::Table {
            table_name,
            columns,
        } = source
        else {
            return Err(SqlError::new(
                code::WRONG_OBJECT_TYPE,
                "COPY FROM needs a table, not a query",
            ));
        };
        let file;
        let input = match target {
            ast::CopyTarget::Stdin => input,
            ast::CopyTarget::File { filename } => {
                self.check_copy_file(txn, filename, "from")?;
                file = FileSource(RefCell::new(std::fs::File::open(filename).map_err(
                    |e| {
                        file_error(
                            &e,
                            &format!("could not open file \"{filename}\" for reading"),
                        )
                    },
                )?));
                Some(&file as &dyn CopySource)
            }
            other => return Err(SqlError::unsupported(format!("COPY FROM {other}"))),
        };
        let t = Binder::new(&self.db.catalog, txn)
            .with_env(self.env_for_binder())
            .copy_target(table_name, columns)?;
        let mut w = Writer::new(&self.db.catalog);
        let tw = w.table(txn, &t.table, Some(t.rules.clone()))?;
        let mut reader = copy::Reader::new(fmt);
        let input = match (payload, input) {
            (Some(p), _) => {
                reader.feed(p.data.as_bytes());
                None
            }
            (None, Some(i)) => {
                i.start(t.targets.len())?;
                Some(i)
            }
            (None, None) => {
                return Err(SqlError::unsupported(
                    "COPY FROM STDIN without a client to send the data",
                ));
            }
        };
        let name = &t.table.name;
        let mut n = 0u64;
        let mut at_end = input.is_none();
        loop {
            while let Some(rec) = reader.next_record(at_end).map_err(|e| {
                e.with_context(|| format!("COPY {name}, line {}", reader.line() + 1))
            })? {
                self.interrupt.check()?;
                let line = reader.line();
                let row = copy_row(&t, rec, line)?;
                w.insert(txn, &tw, &row)
                    .map_err(|e| e.with_context(|| format!("COPY {name}, line {line}")))?;
                n += 1;
            }
            let Some(i) = input else { break };
            if at_end {
                break;
            }
            match i.read()? {
                Some(data) => reader.feed(&data),
                None => at_end = true,
            }
        }
        w.finish(txn)?;
        Ok(QueryResult::tag(format!("COPY {n}")))
    }

    /// COPY TO STDOUT: the table's rows (the columns named, or all) or
    /// the query's, formatted.
    fn copy_to(
        &self,
        txn: &mut Transaction,
        source: &ast::CopySource,
        target: &ast::CopyTarget,
        fmt: &copy::CopyFormat,
    ) -> Result<QueryResult> {
        let path = match target {
            ast::CopyTarget::Stdout => None,
            ast::CopyTarget::File { filename } => {
                self.check_copy_file(txn, filename, "to")?;
                Some(filename)
            }
            other => return Err(SqlError::unsupported(format!("COPY TO {other}"))),
        };
        let query = match source {
            ast::CopySource::Table {
                table_name,
                columns,
            } => {
                let cols = if columns.is_empty() {
                    "*".to_owned()
                } else {
                    columns
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                let sql = format!("SELECT {cols} FROM {table_name}");
                Parser::parse_sql(&PostgreSqlDialect {}, &sql)
                    .map_err(|e| SqlError::new(code::SYNTAX_ERROR, e.to_string()))?
                    .pop()
                    .ok_or_else(|| SqlError::internal("COPY query"))?
            }
            ast::CopySource::Query(q) => ast::Statement::Query(q.clone()),
        };
        let bound = Binder::new(&self.db.catalog, txn)
            .with_env(self.env_for_binder())
            .bind(&query)?;
        if !matches!(bound, Bound::Query { .. }) {
            return Err(SqlError::internal("COPY source bound as DML"));
        }
        let r = self.execute_bound(txn, bound)?;
        let mut out = QueryResult::tag(r.tag.replacen("SELECT", "COPY", 1));
        out.notices = r.notices;
        let data = CopyOut {
            columns: r.columns,
            rows: r.rows,
            spilled: r.spilled,
            format: fmt.clone(),
        };
        match path {
            None => out.copy_out = Some(data),
            Some(path) => write_copy_file(path, &data, &self.interrupt)?,
        }
        Ok(out)
    }

    /// COPY to or from a file of the server: superusers only (PostgreSQL:
    /// pg_read/write_server_files), absolute paths only.
    fn check_copy_file(&self, txn: &mut Transaction, path: &str, dir: &str) -> Result<()> {
        if !self.is_superuser(txn)? {
            return Err(SqlError::new(
                code::INSUFFICIENT_PRIVILEGE,
                format!("permission denied to COPY {dir} a file"),
            ));
        }
        if !std::path::Path::new(path).is_absolute() {
            return Err(SqlError::new(
                code::INVALID_NAME,
                format!("relative path not allowed for COPY {dir} file"),
            ));
        }
        Ok(())
    }

    fn execute_bound(&self, txn: &mut Transaction, bound: Bound) -> Result<QueryResult> {
        let bound = self.optimize_statement(txn, bound)?;
        self.execute_optimized(txn, bound)
    }

    /// `bound` (or the statement an EXPLAIN shows) with its plan optimized.
    fn optimize_statement(&self, txn: &mut Transaction, bound: Bound) -> Result<Bound> {
        match bound {
            Bound::Explain {
                inner,
                analyze,
                columns,
            } => Ok(Bound::Explain {
                inner: Box::new(self.optimize_bound(txn, *inner)?),
                analyze,
                columns,
            }),
            bound => self.optimize_bound(txn, bound),
        }
    }

    /// Runs a statement [`Self::optimize_statement`] has optimized.
    fn execute_optimized(&self, txn: &mut Transaction, bound: Bound) -> Result<QueryResult> {
        if let Bound::Explain {
            inner,
            analyze,
            columns,
        } = bound
        {
            let mut inner = *inner;
            let analysis = match analyze {
                false => None,
                true => {
                    let mut nodes = exec::Instrument::default();
                    let start = Instant::now();
                    let rows = match self.run_optimized(txn, &mut inner, Some(&mut nodes))? {
                        Outcome::Rows(r) => r.len() as u64,
                        Outcome::Count(n) => n,
                    };
                    Some(explain::Analysis {
                        nodes,
                        rows,
                        total: start.elapsed(),
                    })
                }
            };
            let rows = explain::lines(&inner, analysis.as_ref())
                .into_iter()
                .map(|l| vec![Value::Text(l)])
                .collect();
            return Ok(QueryResult {
                columns,
                rows,
                ..QueryResult::tag("EXPLAIN")
            });
        }
        let mut bound = bound;
        let outcome = self.run_optimized(txn, &mut bound, None)?;
        Ok(match (bound, outcome) {
            (
                Bound::Query {
                    columns, signals, ..
                },
                Outcome::Rows(rows),
            ) if signals.is_empty() => QueryResult {
                columns,
                ..QueryResult::rows("SELECT", rows)
            },
            (
                Bound::Query {
                    columns, signals, ..
                },
                Outcome::Rows(rows),
            ) => {
                let mut rows = rows.into_vec()?;
                QueryResult {
                    notices: self.signal_rows(txn, &signals, &mut rows)?,
                    columns,
                    tag: format!("SELECT {}", rows.len()),
                    rows,
                    ..QueryResult::tag("")
                }
            }
            (bound, outcome) => {
                let verb = match &bound {
                    Bound::Insert { .. } => "INSERT 0",
                    Bound::Update { .. } => "UPDATE",
                    Bound::Delete { .. } => "DELETE",
                    _ => return Err(SqlError::internal("statement outcome")),
                };
                let result = match outcome {
                    Outcome::Rows(rows) => QueryResult::rows(verb, rows),
                    Outcome::Count(n) => QueryResult::tag(format!("{verb} {n}")),
                };
                QueryResult {
                    columns: bound.columns().map(<[OutCol]>::to_vec).unwrap_or_default(),
                    ..result
                }
            }
        })
    }

    /// Runs an optimized statement (timing its plan nodes into `ins`).
    fn run_optimized(
        &self,
        txn: &mut Transaction,
        bound: &mut Bound,
        mut ins: Option<&mut exec::Instrument>,
    ) -> Result<Outcome> {
        {
            // Subqueries first: the plan reads their results.
            let env = self.env(txn);
            let i = &mut ins;
            let Some((plan, exprs)) = bound.parts_mut() else {
                return Err(SqlError::internal("nested EXPLAIN"));
            };
            exec::run_subplans(plan, &env, i.as_deref_mut())?;
            for e in exprs {
                exec::run_expr_subplans(e, &env, i.as_deref_mut())?;
            }
        }
        let bound = &*bound;
        let run = |txn: &mut Transaction, plan: &Plan, ins: Option<&mut exec::Instrument>| {
            let env = self.env(txn);
            match ins {
                None => exec::run(plan, &env),
                Some(i) => exec::run_instrumented(plan, &env, i),
            }
        };
        Ok(match bound {
            Bound::Query { plan, .. } => Outcome::Rows(run(txn, plan, ins)?),
            Bound::Insert {
                table,
                source,
                rules,
                conflict,
                returning,
            } => {
                let rows = run(txn, source, ins)?;
                let mut w = Writer::new(&self.db.catalog);
                let tw = w.table(txn, table, Some(rules.clone()))?;
                let mut out = Written::new(returning, &self.memory());
                let first_cid = txn.command_id();
                let mut rows = rows.into_rows();
                while let Some(row) = &rows.next_row()? {
                    match conflict {
                        None => {
                            w.insert(txn, &tw, row)?;
                            out.add(row)?;
                        }
                        Some(c) => {
                            if let Some(r) = self.upsert(txn, &mut w, &tw, c, row, first_cid)? {
                                out.add_of(&tw, &r)?;
                            }
                        }
                    }
                }
                w.finish(txn)?;
                out.outcome()
            }
            Bound::Update {
                table,
                scan,
                assignments,
                rules,
                returning,
            } => self.modify(txn, table, scan, rules, Some(assignments), returning, ins)?,
            Bound::Delete {
                table,
                scan,
                rules,
                returning,
            } => self.modify(txn, table, scan, rules, None, returning, ins)?,
            Bound::Explain { .. } => return Err(SqlError::internal("nested EXPLAIN")),
        })
    }

    /// `bound` with its plan optimized as executing it would.
    fn optimize_bound(&self, txn: &mut Transaction, mut bound: Bound) -> Result<Bound> {
        let Some((plan, exprs)) = bound.parts_mut() else {
            return Err(SqlError::internal("nested EXPLAIN"));
        };
        let cat = &self.db.catalog;
        for e in exprs {
            planner::optimize_expr(e, &mut |t| Ok(cat.bound_indexes(txn, t)?))?;
        }
        let taken = std::mem::replace(
            plan,
            Plan::Values {
                rows: Vec::new(),
                width: 0,
            },
        );
        *plan = self.optimize(txn, taken)?;
        Ok(bound)
    }

    /// Inserts `row` or does what ON CONFLICT says with the row in its way.
    /// Returns the row written, if any. `first_cid`: the statement's first
    /// command id.
    fn upsert(
        &self,
        txn: &mut Transaction,
        w: &mut Writer<'_>,
        tw: &TableWriter,
        c: &OnConflict,
        row: &[Value],
        first_cid: CommandId,
    ) -> Result<Option<exec::Row>> {
        let arbiters: Vec<u32> = c.arbiters.iter().map(|a| a.0).collect();
        let again = || {
            SqlError::new(
                code::CARDINALITY_VIOLATION,
                "ON CONFLICT DO UPDATE command cannot affect row a second time",
            )
        };
        loop {
            let Some((tid, tuple)) = w.insert_unless_conflict(txn, tw, &arbiters, row)? else {
                return Ok(Some(row.to_vec()));
            };
            let h = TupleHeader::decode(&tuple)?;
            let own = Some(h.xmin) == txn.xid();
            // The conflicting row may be newer than our snapshot. Read
            // Committed goes on with it; a snapshot transaction must not
            // act on a row it cannot see.
            if !own && txn.isolation() == Isolation::SnapshotIsolation {
                let snap = txn.snapshot();
                let me = Me {
                    xid: txn.xid(),
                    cid: txn.command_id(),
                };
                if !satisfies_mvcc(&h, &snap, &me, txn.tm())?.visible {
                    return Err(SqlError::new(
                        code::SERIALIZATION_FAILURE,
                        "could not serialize access due to concurrent update",
                    ));
                }
            }
            let Some(u) = &c.update else {
                return Ok(None);
            };
            if own && h.cmin >= first_cid {
                return Err(again());
            }
            // Its large values stay unread where nothing looks at them.
            let old = deform_tuple(&tw.table.desc(), &tuple)?;
            let exprs = u.assignments.iter().map(|(_, e)| e).chain(&u.filter);
            let seen = tw.seen(&old, &exec::columns_of(old.len(), exprs))?;
            let both: exec::Row = seen.iter().chain(row).cloned().collect();
            if let Some(f) = &u.filter
                && !f.holds(&both)?
            {
                return Ok(None);
            }
            let mut new = old.clone();
            for (col, e) in &u.assignments {
                new[*col] = e.eval(&both)?;
            }
            match w.update(txn, tw, tid, &old, &new)? {
                TmResult::Ok(_) => return Ok(Some(new)),
                // Changed since we read it: look for a conflict again.
                TmResult::Updated { .. } | TmResult::Deleted { .. } => {}
                TmResult::SelfModified | TmResult::Invisible => return Err(again()),
                TmResult::BeingModified(_) => {
                    return Err(SqlError::internal("row still being modified after waiting"));
                }
            }
        }
    }

    /// TRUNCATE: every table is locked and checked before any is emptied.
    fn truncate(
        &self,
        txn: &mut Transaction,
        names: &[String],
        cascade: bool,
        restart: bool,
    ) -> Result<QueryResult> {
        let cat = &self.db.catalog;
        let mut result = QueryResult::tag("TRUNCATE TABLE");
        let mut names: Vec<String> = names.to_vec();
        let named = names.len();
        let mut tables: Vec<Arc<RelationInfo>> = Vec::new();
        let mut next = 0;
        while let Some(name) = names.get(next).cloned() {
            next += 1;
            if tables.iter().any(|t| t.name == name) {
                continue;
            }
            if next > named {
                result =
                    result.with_notice(format!("NOTICE: truncate cascades to table \"{name}\""));
            }
            let t = access::lock_to_truncate(cat, txn, &self.user, &name)?;
            for c in cat.referencing(txn, t.oid)? {
                let Some(child) = cat.lookup_oid(txn, c.table)? else {
                    continue;
                };
                if names.contains(&child.name) {
                    continue;
                }
                if !cascade {
                    return Err(SqlError::new(
                        code::FEATURE_NOT_SUPPORTED,
                        "cannot truncate a table referenced in a foreign key constraint",
                    ));
                }
                names.push(child.name);
            }
            tables.push(t);
        }
        for t in &tables {
            cat.truncate_table(txn, t)?;
            if restart {
                for s in cat.owned_sequences(txn, t.oid)? {
                    // The privilege is for the table, not for this.
                    if let Some(r) = cat.lookup_oid(txn, s.oid)? {
                        let what = format!("sequence {}", s.name);
                        Actor::new(cat, txn, &self.user)?.require_owner(&r, &what)?;
                    }
                    cat.restart_sequence(txn, &s)?;
                }
            }
        }
        Ok(result)
    }

    /// UPDATE (with `assignments`) or DELETE of the rows `scan` finds.
    ///
    /// A row changed by a concurrent transaction is waited for; under Read
    /// Committed, if that transaction committed an update, the newest
    /// version is fetched and the WHERE clause re-evaluated on it before
    /// retrying (EvalPlanQual). Under Snapshot Isolation the heap returns a
    /// serialization failure instead.
    #[allow(clippy::too_many_arguments)]
    fn modify(
        &self,
        txn: &mut Transaction,
        table: &RelationInfo,
        plan: &Plan,
        rules: &Rules,
        assignments: Option<&[(usize, Expr)]>,
        returning: &Option<Returning>,
        mut ins: Option<&mut exec::Instrument>,
    ) -> Result<Outcome> {
        let filter = match plan {
            Plan::Scan { filter, .. }
            | Plan::IndexScan { filter, .. }
            | Plan::GinScan { filter, .. } => filter.clone(),
            _ => return Err(SqlError::internal("DML plan is not a scan")),
        };
        let env = self.env(txn);
        // Timing only for EXPLAIN ANALYZE.
        let started = ins.is_some().then(Instant::now);
        let mut rows = exec::table_scan(plan, &env)?;
        let mut opened = started.map(|t| t.elapsed());
        let heap = HeapFile::open(table.rel, self.db.catalog.pool().clone())?;
        let mut w = Writer::new(&self.db.catalog);
        let tw = w.table(txn, table, Some(rules.clone()))?;
        let desc = table.desc();
        let mut out = Written::new(returning, &env.mem);
        // The columns whose large values have to be read: for the new values,
        // for RETURNING, and to look at a newer version of a row.
        let width = desc.attrs.len();
        let set = assignments.unwrap_or_default().iter().map(|(_, e)| e);
        let assigned = exec::columns_of(width, set);
        let filtered = exec::columns_of(width, &filter);
        loop {
            let start = started.map(|_| Instant::now());
            let next = rows.next_with_tid()?;
            if let (Some(i), Some(start)) = (ins.as_deref_mut(), start) {
                // Opening the scan (a sequential scan asks for the file size) is
                // part of the first call.
                let took = start.elapsed() + opened.take().unwrap_or_default();
                i.record(plan, took, next.is_some());
            }
            let Some((first_tid, first_row)) = next else {
                break;
            };
            let (mut tid, mut row) = (first_tid, first_row);
            loop {
                let new_row = match assignments {
                    Some(set) => {
                        let mut new_row = row.clone();
                        let seen = tw.seen(&row, &assigned)?;
                        for (col, e) in set {
                            new_row[*col] = e.eval(&seen)?;
                        }
                        Some(new_row)
                    }
                    None => None,
                };
                let result = match &new_row {
                    Some(new) => w.update(txn, &tw, tid, &row, new)?,
                    None => w.delete(txn, &tw, tid, &row)?,
                };
                match result {
                    TmResult::Ok(_) => {
                        out.add_of(&tw, new_row.as_ref().unwrap_or(&row))?;
                        break;
                    }
                    TmResult::Updated { ctid, .. } => {
                        // EvalPlanQual: recheck the newest version.
                        let Some(latest) = heap.latest_version(ctid, txn.tm())? else {
                            break; // deleted meanwhile
                        };
                        let Some(t) = heap.fetch(latest)? else {
                            break;
                        };
                        let r = deform_tuple(&desc, &t)?;
                        let passes = match &filter {
                            Some(f) => f.holds(&tw.seen(&r, &filtered)?)?,
                            None => true,
                        };
                        if !passes {
                            break;
                        }
                        (tid, row) = (latest, r);
                    }
                    // Deleted by a committed transaction, or already
                    // changed by this statement: skip it (PostgreSQL does).
                    TmResult::Deleted { .. } | TmResult::SelfModified | TmResult::Invisible => {
                        break;
                    }
                    TmResult::BeingModified(_) => {
                        return Err(SqlError::internal("row still being modified after waiting"));
                    }
                }
            }
        }
        w.finish(txn)?;
        Ok(out.outcome())
    }
}

/// What running a statement produced: a query's rows or the number of
/// rows a DML statement changed.
enum Outcome {
    Rows(RowStore),
    Count(u64),
}

/// The rows a DML statement has written so far: counted, and with
/// RETURNING, its result rows.
struct Written<'a> {
    returning: Option<&'a [Expr]>,
    count: u64,
    rows: RowStore,
}

impl<'a> Written<'a> {
    fn new(returning: &'a Option<Returning>, memory: &Memory) -> Self {
        Self {
            returning: returning.as_ref().map(|r| r.exprs.as_slice()),
            count: 0,
            rows: RowStore::new(memory),
        }
    }

    fn add(&mut self, row: &[Value]) -> Result<()> {
        self.count += 1;
        if let Some(exprs) = self.returning {
            self.rows
                .push(exprs.iter().map(|e| e.eval(row)).collect::<Result<_>>()?)?;
        }
        Ok(())
    }

    /// Adds a row of `tw`'s table whose large values may be unread.
    fn add_of(&mut self, tw: &TableWriter, row: &[Value]) -> Result<()> {
        match self.returning {
            Some(exprs) => self.add(&tw.seen(row, &exec::columns_of(row.len(), exprs))?),
            None => self.add(row),
        }
    }

    fn outcome(self) -> Outcome {
        match self.returning {
            Some(_) => Outcome::Rows(self.rows),
            None => Outcome::Count(self.count),
        }
    }
}

/// COPY FROM a server file: read in pieces as a client's data would come.
#[derive(Debug)]
struct FileSource(RefCell<std::fs::File>);

impl CopySource for FileSource {
    fn start(&self, _columns: usize) -> Result<()> {
        Ok(())
    }

    fn read(&self) -> Result<Option<bytes::Bytes>> {
        use std::io::Read;
        let mut buf = vec![0u8; 64 * 1024];
        let n = self
            .0
            .borrow_mut()
            .read(&mut buf)
            .map_err(|e| file_error(&e, "could not read from COPY file"))?;
        if n == 0 {
            return Ok(None);
        }
        buf.truncate(n);
        Ok(Some(buf.into()))
    }
}

/// Writes COPY TO output to the server file `path` (created with mode
/// 0644, or truncated).
fn write_copy_file(path: &str, data: &CopyOut, interrupt: &Interrupt) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let what = format!("could not open file \"{path}\" for writing");
    let f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o644)
        .open(path)
        .map_err(|e| file_error(&e, &what))?;
    let mut w = std::io::BufWriter::new(f);
    data.for_each_line(|l| {
        interrupt.check()?;
        w.write_all(l)
            .map_err(|e| file_error(&e, "could not write to COPY file"))
    })?;
    w.flush()
        .map_err(|e| file_error(&e, "could not write to COPY file"))
}

/// A file error as PostgreSQL reports it: `<what>: <reason>`, 58P01 for
/// a missing file.
fn file_error(e: &std::io::Error, what: &str) -> SqlError {
    let reason = e.to_string();
    let reason = reason.split(" (os error").next().unwrap_or(&reason);
    let c = if e.kind() == std::io::ErrorKind::NotFound {
        code::UNDEFINED_FILE
    } else {
        code::IO_ERROR
    };
    SqlError::new(c, format!("{what}: {reason}"))
}

/// The table row of a COPY FROM record read at `line`: its fields in the
/// target columns, defaults in the others.
fn copy_row(t: &CopyTarget, rec: copy::Record, line: u64) -> Result<Vec<Value>> {
    let name = &t.table.name;
    let context = |col: Option<&str>| match col {
        Some(c) => format!("COPY {name}, line {line}, column {c}"),
        None => format!("COPY {name}, line {line}"),
    };
    if rec.len() != t.targets.len() {
        let message = match t.targets.get(rec.len()) {
            Some(&c) => format!("missing data for column \"{}\"", t.table.columns[c].name),
            None => "extra data after last expected column".to_owned(),
        };
        return Err(
            SqlError::new(code::BAD_COPY_FILE_FORMAT, message).with_context(|| context(None))
        );
    }
    let mut row = vec![Value::Null; t.table.columns.len()];
    let mut given = vec![false; row.len()];
    for (field, &c) in rec.into_iter().zip(&t.targets) {
        given[c] = true;
        if let Some(text) = field {
            let col = &t.table.columns[c];
            row[c] = parse_value(col.ty, &text).map_err(|e| {
                e.with_context(|| format!("{}: \"{text}\"", context(Some(&col.name))))
            })?;
        }
    }
    for (c, slot) in row.iter_mut().enumerate() {
        if !given[c] {
            *slot = t.defaults[c].eval(&[])?;
        }
    }
    Ok(row)
}

/// Whether `kind`, run outside a block in a message group, opens the
/// group's implicit transaction: everything that needs a transaction.
fn starts_implicit(kind: &Kind<'_>) -> bool {
    match kind {
        Kind::Plannable(_) | Kind::Copy(..) => true,
        Kind::Utility(u) => matches!(
            u,
            Utility::CreateTable { .. }
                | Utility::DropTable { .. }
                | Utility::CreateView(_)
                | Utility::DropView { .. }
                | Utility::Truncate { .. }
                | Utility::CreateIndex { .. }
                | Utility::DropIndex { .. }
                | Utility::CreateSequence { .. }
                | Utility::AlterSequence(_)
                | Utility::DropSequence { .. }
                | Utility::CreateRole { .. }
                | Utility::AlterRole { .. }
                | Utility::DropRole { .. }
                | Utility::Grant(_)
                | Utility::AlterOwner { .. }
                | Utility::AlterTable { .. }
        ),
    }
}

/// 25P01 for a savepoint command outside an explicit block (PostgreSQL's
/// RequireTransactionBlock: an implicit transaction does not count).
fn savepoint_outside_block(u: &Utility) -> SqlError {
    let what = match u {
        Utility::Release(_) => "RELEASE SAVEPOINT",
        Utility::RollbackTo(_) => "ROLLBACK TO SAVEPOINT",
        _ => "SAVEPOINT",
    };
    SqlError::new(
        code::NO_ACTIVE_SQL_TRANSACTION,
        format!("{what} can only be used in transaction blocks"),
    )
}

/// 25001 for a command that cannot run in a transaction block, implicit
/// (a multi-statement message, or after other statements before Sync) or
/// explicit.
fn cannot_run_in_block(kind: Kind<'_>) -> SqlError {
    let what = match kind {
        Kind::Utility(Utility::Vacuum { .. }) => "VACUUM",
        _ => "tidemark_base_backup()",
    };
    SqlError::new(
        code::ACTIVE_SQL_TRANSACTION,
        format!("{what} cannot run inside a transaction block"),
    )
}

/// What sys_user stores for a PASSWORD given in SQL, and a notice: a SCRAM
/// verifier is stored as is (so verifiers move between servers, as in
/// PostgreSQL), any other text is hashed into a new verifier, and an empty
/// password removes the password (PostgreSQL's rule).
fn stored_password(given: Option<&str>) -> Result<(Option<String>, Option<String>)> {
    match given {
        None => Ok((None, None)),
        Some("") => Ok((
            None,
            Some("NOTICE: empty string is not a valid password, clearing password".to_owned()),
        )),
        Some(s) if Verifier::parse(s).is_some() => Ok((Some(s.to_owned()), None)),
        Some(s) => {
            let v = Verifier::new(s).map_err(|e| SqlError::internal(e.to_string()))?;
            Ok((Some(v.to_string()), None))
        }
    }
}

/// A system view's name is taken (the view would hide the relation).
pub(super) fn check_not_view(name: &str) -> Result<()> {
    if sysviews::is_view(name) {
        return Err(SqlError::new(
            code::DUPLICATE_TABLE,
            format!("relation \"{name}\" already exists"),
        ));
    }
    Ok(())
}

fn check_user_relation(oid: u32, name: &str) -> Result<()> {
    if oid < FIRST_OID {
        return Err(SqlError::new(
            "42501",
            format!("permission denied: \"{name}\" is a system catalog"),
        ));
    }
    Ok(())
}

/// The operator class of an inverted index on column `cols` of `table`: the
/// one named, or the default of the column's type. `None` if there is no
/// such column, which the creation of the index reports.
fn gin_class(
    cat: &Catalog,
    txn: &mut Transaction,
    table: &str,
    cols: &[&str],
    name: Option<&str>,
) -> Result<Option<GinOps>> {
    let undefined = |msg| SqlError::new(code::UNDEFINED_OBJECT, msg);
    let Some(t) = cat.lookup_relation(txn, table)? else {
        return Ok(None);
    };
    let column = t.columns.iter().find(|c| cols.contains(&c.name.as_str()));
    let Some(ty) = column.map(|c| c.ty) else {
        return Ok(None);
    };
    let ops = match name {
        None => GinOps::default_for(ty).ok_or_else(|| {
            undefined(format!(
                "data type {ty} has no default operator class for access method \"gin\""
            ))
        })?,
        Some(n) => {
            let ops = GinOps::from_name(n).ok_or_else(|| {
                undefined(format!(
                    "operator class \"{n}\" does not exist for access method \"gin\""
                ))
            })?;
            if !ops.takes(ty) {
                return Err(SqlError::new(
                    code::DATATYPE_MISMATCH,
                    format!("operator class \"{n}\" does not accept data type {ty}"),
                ));
            }
            ops
        }
    };
    Ok(Some(ops))
}
