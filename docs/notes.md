# Implementation notes

Items found during implementation that are not (yet) decisions in
`DESIGN.md`. Each one should be resolved in chat review and, once settled,
moved into `DESIGN.md`.

## Open

### Telling readers from standbys in pg_stat_replication (step 19)

A reader shows as a row with state 'streaming', sync_state 'async',
flush_lsn = replay_lsn (DESIGN r27). Nothing tells it from a standby yet:
open whether to add a column or a state value. The step 18-22 details
that were here moved into `DESIGN.md` as r26-r30.

### Catalog views and SHOW TABLES/DESCRIBE (step 26, proposed for DESIGN)

Chosen by recommendation; to move into `DESIGN.md` once approved.

- Views under Tidemark's own prefix `tm_` (computed when queried, like
  pg_stat_*): `tm_tables(table_oid, table_name, system, column_count,
  size_bytes)`, `tm_columns(table_name, position, column_name, data_type,
  not_null, default_value)`, `tm_indexes(index_oid, index_name, table_name,
  columns, is_unique, is_primary, size_bytes)`, `tm_constraints(
  constraint_name, table_name, constraint_type, columns, definition)`,
  `tm_users(user_oid, user_name, superuser, can_login, has_password)`.
  `sys_*` stays the storage layout; `tm_*` is the user-facing interface
  (Oracle: base tables obj$/col$ vs DBA_/USER_ views; PG: pg_class plus
  information_schema; MySQL: information_schema only). Not `sys_tables`
  etc.: one letter from `sys_constraint`/`sys_index` is too easy to mix up.
- tm_users is readable by everyone and has no verifier (sys_user stays
  superuser-only), as PG's pg_roles over pg_authid.
- Catalog views read with the statement's MVCC snapshot, so uncommitted
  DDL of the own transaction shows (PG same; Oracle's dictionary has no
  transactional DDL).
- size_bytes is blocks × 8192 from the file (NULL if the file cannot be
  read); no free-space accounting.
- View names are reserved: CREATE TABLE/INDEX with one fails 42P07 (before
  this, `CREATE TABLE pg_locks` succeeded and the view hid the table).
- SHOW TABLES (user tables, one column `table_name`, sorted), DESCRIBE /
  DESC t and SHOW COLUMNS FROM|IN t (`column_name, data_type, not_null,
  default_value`; a system view describes its columns). Bound in the
  binder as constant queries over the same rows as the tm_* views, so the
  extended protocol's Describe and reader nodes work; the table is locked
  AccessShare as a SELECT would (a missing one is 42P01). Tag is
  `SELECT n`. LIKE/STARTS WITH/LIMIT, FULL/EXTENDED, SHOW TABLES FROM,
  and EXPLAIN t are 0A000; `DESCRIBE TABLE t` is a syntax error
  (sqlparser takes it only in Snowflake's dialect). MySQL is the model
  (SHOW TABLES/DESCRIBE); PG has only psql's \dt/\d, Oracle SQL*Plus
  DESCRIBE.
- No schema-qualified names (`information_schema.tables`, `pg_catalog.*`):
  psql's `\d` still does not work; revisit when GUI tool compatibility is
  needed (DESIGN r32).

### Statement cancel and statement_timeout (step 27, proposed for DESIGN)

Chosen by recommendation; to move into `DESIGN.md` once approved
(replaces r15's "CancelRequest is accepted and the connection closed"
and "statement_timeout (0 only)").

- Each session owns an `Interrupt` (`src/interrupt.rs`): a cancel flag
  and a statement deadline. Code that runs long polls it at safe points
  and fails with 57014 "canceling statement due to user request" /
  "... due to statement timeout"; the error then aborts the statement like
  any other (a block fails, an implicit transaction rolls back). PG: the
  same messages via SIGINT / SIGALRM and CHECK_FOR_INTERRUPTS. No signals
  or timer thread here: another thread sets the flag, and the deadline is
  compared with the clock when polled (one atomic load + `Instant::now`).
- Safe points: each heap page of a sequential scan, each TID of an index
  scan (and every 1024 entries while collecting the range), every 1024
  inner rows of a nested loop, pg_sleep, and every lock wait (table, row
  via xid, key). Lock waits wake on cancel through
  `LockManager::wake_all` and bound their wait by the statement deadline.
  Commit is never interrupted.
- A cancel applies from the arrival of a query message to ReadyForQuery
  (simple query: the message; extended: each Execute). A cancel while idle
  is ignored, and a span counter makes a late cancel never hit the next
  statement (PG has this race; it ignores cancels while reading a
  command).
- statement_timeout is per statement, also within a multi-statement
  simple query (PG 13+). Extended protocol: per Execute (PG starts it at
  the first Parse/Bind and stops at Execute completion or Sync; here
  Parse/Bind/Describe are not timed). Settable by SET and in
  `tidemark.conf` (`statement_timeout`, default 0).
- CancelRequest: the cancel key in BackendKeyData is 4 random bytes from
  /dev/urandom per session, compared in constant time. The request is
  answered by closing the connection (PG same) and is not subject to
  access.conf (the key is the credential; PG same). A wrong key or pid is
  only logged. Standbys (no sessions) ignore it.
- `SELECT pg_cancel_backend(pid)` with an integer literal (no
  `... FROM pg_stat_activity` form yet: it is a statement, not an
  expression). A superuser cancels any session; others only sessions of
  their own user (PG also allows pg_signal_backend members; no role
  membership here). True if the session exists, even idle (PG: the signal
  was sent); unknown pid gives false with PG's WARNING.
- A commit waiting for a synchronous standby (sync / sync_strict) stops
  waiting on cancel or statement timeout: the commit stays (it is in the
  local WAL) and the client gets WARNING "canceling wait for synchronous
  replication due to user request|statement timeout; the transaction has
  already committed locally, but might not have been replicated to the
  standby" (PG: same text, as WARNING + DETAIL, and "user request" for
  both). The cancel is consumed, so later statements of the message run.
  The group's implicit commit gets its own statement_timeout window and
  is cancellable also at an extended-protocol Sync. This replaces DESIGN
  r24's "no statement cancel: only a standby releases a sync_strict wait".
- CREATE INDEX checks between heap pages of the build (a cancel rolls
  back the index), VACUUM between pages of the prune pass and before the
  index pass (not after: once index entries go, the pass finishes).
  Autovacuum is not cancelled by conflicting lock requests (unchanged).
- pg_sleep(seconds) as a top-level `SELECT pg_sleep(n)` with a numeric
  literal (returns void shown as ''); used by tests and for comparison.
- Oracle: ALTER SYSTEM CANCEL SQL 'sid,serial#' and Resource Manager
  limits (MAX_EST_EXEC_TIME, CANCEL_SQL); MySQL: KILL QUERY and
  max_execution_time (SELECT only).

### Packaging (step 28, proposed for DESIGN)

Chosen by recommendation; to move into `DESIGN.md` once approved.

- `make static` (in step 28: `make`) builds a fully static binary for x86_64-unknown-linux-musl
  (static-pie, no shared libraries; runs on any x86_64 Linux whatever its
  glibc). The only C in the build is psm's assembly (sqlparser's stack
  guard), assembled by the host gcc (`CC_x86_64_unknown_linux_musl=gcc`),
  so no musl toolchain is needed beyond `rustup target add`.
  Rejected: static glibc (`+crt-static` on the gnu target) needs
  glibc-static and glibc warns about static NSS use.
- `make` (= `make native`, the default since step 29) builds against the host glibc. musl's malloc is slower
  under many threads; the comparison benchmarks (step 29) use native. No
  custom allocator (jemalloc/mimalloc would need a C toolchain for musl
  and a dependency).
- `make install` (PREFIX, DESTDIR; no cargo, so build as a user and
  install as root): bin/tidemark (stripped), share/tidemark/
  tidemark.service, share/doc/tidemark/SETUP.md. `make install-native`,
  `make uninstall`, `make check` (the four completion checks), `make dist`
  (tarball of the same layout, unit pointing at /usr/local/bin).
- systemd unit sample (`packaging/tidemark.service`): Type=simple,
  dedicated user, data in /var/lib/tidemark/data, SIGTERM stop with 60s
  timeout (checkpoint), logs on stderr to journald, Restart=on-failure,
  basic hardening. No reload (access.conf is re-read per connection; other
  settings need a restart). No sd_notify (Type=notify) yet.
- PG ships distro packages (postgresql-N-server, pg_ctl, systemd units
  per version); Oracle an installer (OUI/runInstaller) and dbca; MySQL
  tarballs and distro packages with mysqld.service. Tidemark: one static
  file, like CockroachDB or etcd.

### Catalog cache and plan reuse (step 30, proposed for DESIGN)

Chosen by recommendation (first item of the improvement order in
`docs/BENCHMARK.md`); to move into `DESIGN.md` once approved. Replaces
r10's "no catalog cache".

- Unit 1, shared catalog cache (`catalog::cache`): one cache per writer
  node, shared by all sessions, of relation by name and by OID, the
  indexes, constraints and referencing foreign keys of a table, and users.
  Entries are the latest committed definitions, read on a miss with a
  fresh catalog snapshot (PostgreSQL's catalog snapshot), not the
  transaction's snapshot. Negative entries too (no such name).
- Invalidation is coarse: a generation counter. A transaction that writes
  a catalog row marks itself; when it ends (commit or abort) it advances
  the counter after its outcome is visible and before its locks are
  released, so a session that waited on its lock never reads a definition
  from before it. A lookup under a newer generation empties the cache; a
  load that began before a change stores nothing. 10,000 entries empty
  it too (bound on negative entries).
- A transaction that has changed the catalogs bypasses the cache and reads
  with its own snapshot (sees its own uncommitted DDL). Reader nodes have
  no cache yet: replay does not tell which commits changed catalogs.
- Behavior change: a Snapshot Isolation transaction now sees tables
  created or dropped after its snapshot (as PostgreSQL does; before, it
  saw the catalogs as of its snapshot, and a dropped table's file could be
  gone). The data in them is still read with its snapshot.
- Comparison: PostgreSQL keeps a catcache/relcache per backend and
  invalidates single entries with shared-invalidation messages processed
  at lock acquisition; Oracle's dictionary cache (row cache) is shared in
  the SGA with per-object invalidation. Tidemark: shared like Oracle,
  whole-cache invalidation (simpler; DDL is rare).
- Effect (point SELECT, scale 1, 10s, native release): simple 1/4
  clients 3,572/23,675 -> 4,388/35,553 TPS, prepared 4,285/16,211 ->
  5,584/26,785 TPS.
- Unit 2, plan reuse for prepared statements (replaces r15's "parameters
  substituted as literals" for queries and DML; utility statements still
  get literals). Parse classifies the statement; the first Execute binds
  it with `$n` as `Expr::Param` and caches the bound form with the
  prepared statement (`params::PlanCache`, shared with its portals), with
  the catalog generation read before binding and the relation locks
  binding took (`Transaction::record_locks`, which also catches the FK
  tables locked for the rules). Later executions retake those locks,
  retake the statement snapshot, check the generation again, replace the
  parameters by constants (`params::instantiate`) and optimize. A changed
  generation, or a transaction that has changed the catalogs, binds again.
- Parameter typing: a declared type converts the value at Execute; an
  unspecified type is text, converted where the parameter is used
  (`CAST(param)` folded at instantiation), exactly as the literal it used
  to be. So `$1` may still be used in two contexts of different types
  (PostgreSQL fixes one type per parameter at Parse and would refuse).
  Input errors now come from Execute (they did before too: binding ran at
  Execute), not from Bind as in PostgreSQL.
- Not cached (bound again each time, as before): LIMIT/OFFSET with a
  parameter (the plan holds the count), pg_current_wal_lsn() (folded to a
  constant at bind), system views and SHOW TABLES/DESCRIBE (rows computed
  at bind), reader nodes (no generation).
- Unit 3: now()/CURRENT_TIMESTAMP and synonyms in a prepared statement
  bind to `Expr::TxnStart`, replaced by the transaction's start at each
  instantiation like a parameter, so pgbench's TPC-B (CURRENT_TIMESTAMP
  in its INSERT) is cached too. Simple queries still fold it at bind.
- Describe of a prepared statement or portal answers from the cache while
  its generation holds (libpq sends Describe portal with every
  PQexecPrepared); otherwise it binds a probe as before.
- Comparison: PostgreSQL's plancache keeps the analyzed query and builds
  custom plans for the first five executions, then a generic plan if it is
  not costlier; invalidation per relation by sinval. Oracle shares cursors
  in the library cache across sessions (bind peeking, adaptive cursor
  sharing). Tidemark: per-session cache of the bound statement, always a
  custom plan (the planner is rule-based and cheap, and sees the values),
  whole-cache invalidation by the catalog generation.
- Effect (point SELECT, prepared, scale 1, 10s, native release, same VM,
  old and new binaries alternated twice): 1 client 4,185/4,935 ->
  5,707/7,801 TPS; 4 clients 20,012/28,671 -> 27,896/25,875 (within the
  noise). `bench/results/throughput-plancache-ab.csv`.

### Comparison benchmarks (step 29)

Results and reading in `docs/BENCHMARK.md`, scripts in `bench/`.

- Added for pgbench's TPC-B script: now(), transaction_timestamp(),
  CURRENT_TIMESTAMP, LOCALTIMESTAMP, all the transaction's start time as
  in PostgreSQL, of type timestamp (no timestamptz; TimeZone is UTC).
  statement_timestamp()/clock_timestamp() are not there.
- Decided by recommendation (2026-12-12): `make` builds native, `make
  static`/`install-static`/`dist` the static file. Was: the musl static
  build (`make`, step 28) is up to 5x
  slower than native on CPU-bound concurrent queries (musl malloc,
  presumably). Options: (a) make `make` build native and keep `make
  static` for portability (recommended: speed is what a server is judged
  by; the static file stays available), (b) a Rust-only global allocator
  for the static build (a dependency, and still slower than glibc's in
  general), (c) fewer allocations in the executor (worth doing anyway,
  does not remove the gap).

## Constraints to enforce later

### Buffer pool size vs. concurrent pins

- The clock hand is shared by all sweepers, so a thread's consecutive steps
  are not consecutive frames. With a pool barely larger than the number of
  concurrent pins, the PG give-up rule can report Exhausted while an
  unpinned frame exists (observed in tests with frames == threads).
- PostgreSQL has the same property and relies on shared_buffers being much
  larger than the number of concurrent pins.
- Done in step 13 (DESIGN r15): the server refuses to start unless
  shared_buffers >= max_connections × 16 + 64 pages. The 16 pins per
  session is an estimate, not a measured bound.
  Tests size pools as `threads × max pins per thread + slack` and treat
  Exhausted under that sizing as a failure.
