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

Steps 26-30 (catalog views, statement cancel, packaging, now() and the
native default build, catalog cache and plan reuse) moved into `DESIGN.md`
as r34 (2026-12-15). Benchmark results stay in `docs/BENCHMARK.md`.

Pruning on update, HOT updates, tm_wait_events, EXPLAIN, and subqueries
and CTEs moved to DESIGN.md r35 (2026-12-16).
COPY (step 35) and SSL/TLS with SCRAM channel binding (step 36) moved to
DESIGN.md r36 (2026-12-17): [COPY], [TLS], [인증과 접속].

Rewind (step 38) moved to DESIGN.md r38 [Rewind] (2026-12-18).

### Rewind reads the target's removed WAL from the archive (step 38 unit 3)

Decided by recommendation (2026-12-18), to move into DESIGN r38 [Rewind]
when the user says so. It replaces "--archive로 읽기는 이후" there.

- The archive given with `--archive` (or the target's existing standby
  request's) is also where the rewind reads target WAL segments missing
  from the data directory, for the common checkpoint lookup and the scan
  from its redo point. Local segments come first; archived ones fill the
  gaps only. Nothing is copied into the data directory (dry run stays
  read-only); the standby restores them from the same archive, which the
  control file's standby request names.
  Why one flag: in the setups of SETUP.md both nodes archive into the
  same directory and the standby restores from it. PG's `pg_rewind -c`
  uses the target's restore_command instead; here the target's
  tidemark.conf archive_dir is not read (it is the target's archive_mode
  output, which may be absent or another cluster's).
- Not covered: a source missing the fork segment is still refused (the
  running source's `Hold` refuses before anything is read; making the
  source side fall back to the archive would need the protocol to carry
  "missing" instead of an error).

### Faster promotion (unresolved item 6)

Decided 2026-12-22 (option B then C) and moved to DESIGN.md r40: no
restartpoint and no page writes at promotion, the replay pool becomes the
engine's pool, and fast promotion with an END_OF_RECOVERY record. The
measurements behind it are in docs/PROGRESS.md (resume point 24).

### Promote file check every 10ms (resume point 26)

Decided by recommendation (2026-12-22), to move into DESIGN.md
[전환과 타임라인] when the user says so. It replaces "대기 사본은 100ms마다
그 파일을 확인한다" there.

- The standby looks for the promote file, and `tidemark promote` reads the
  control file for the finished promotion, every 10ms
  (`wal::standby::PROMOTE_POLL`) instead of every 100ms. The two checks
  were about 100ms of a 0.5s promotion; a stat and a small file read every
  10ms cost nothing next to replay.
- PostgreSQL signals the postmaster (pg_ctl reads postmaster.pid). The
  data directory lock (below) now names the pid, but a signal handler
  could only set a flag that the standby would still poll, so polling
  stays.

### Data directory lock (resume point 27)

Decided by recommendation (2026-12-22), to move into DESIGN.md when the
user says so (it changes [전환과 타임라인] "pid 파일이 없어 신호를 보낼
대상이 없다" and the rewind limit "대상 서버 실행 여부 확인 없음").

- `<dir>/tidemark.pid`, held with an exclusive `flock` (std
  `File::try_lock`) for the life of the process; text: pid, role, port,
  start time (`server::pidfile`). The lock decides, the text is for
  messages. The file is never removed (unlinking a locked file would let a
  second server lock a new file of the same name). A probe takes a shared
  lock and never creates the file; `acquire` retries for about 100ms so a
  probe does not make a start fail.
- `tidemark server` (writer or standby) locks first, before reading
  anything; a second server stops with the holder's pid.
- Readers take no lock on the shared directory: on real shared storage
  `flock` does not reach across nodes, and epoch and lease fencing decide.
  A promoted reader takes the lock if it can and otherwise warns (a frozen
  old writer on the same host may still hold it). On one host the lock
  then refuses a restarted old writer before it asks the witness.
- restore, rewind and make-standby refuse a locked target and hold the
  lock while they change it (a rewind dry run only checks, leaving no
  file). rewind refuses a running source directory (use
  `--source-address`). promote fails at once when no server holds the
  lock, instead of waiting 60 seconds. walstats and initdb do not look.
- Comparison: PostgreSQL judges postmaster.pid by whether the pid is
  alive (plus a shared memory key), so a reused pid can fool it and a
  stale file needs cleanup; the kernel drops a `flock` when the process
  dies. Oracle locks `lk<SID>` the same way. Neither works across hosts
  on network file systems.

### Parallel bulk flush (resume point 28)

Decided by recommendation (2026-12-22); an implementation detail of the
buffer manager, listed here in case DESIGN should name it.

- A bulk flush (checkpoint, end-of-recovery checkpoint,
  `flush_relation`) with at least 256 dirty pages splits its sorted list
  into four slices and writes them on scoped threads
  (`buffer::pool::FLUSH_WORKERS`, `PARALLEL_MIN_PAGES`). A cut moves past
  consecutive blocks, so no combined write is split. Each slice leaves a
  failed run dirty; the first error is returned after all finish.
- Why: O_DIRECT writes go to the device one at a time per thread; on the
  dev VM four threads write scattered pages 2.3 times as fast. PostgreSQL
  writes into the OS cache and lets kernel writeback (or PG 18's
  `io_workers`, 3) overlap them.
- Not done: a spread checkpoint (PG's checkpoint_completion_target). A
  normal checkpoint now writes in a shorter, heavier burst.

### Signals from a query, standby epoch check, spread checkpoints

Decided by recommendation (2026-12-23), to move into DESIGN.md when the
user says so.

- `pg_cancel_backend(expr)` / `pg_terminate_backend(expr)` as items of the
  statement's own select list, e.g. `SELECT pg_terminate_backend(pid) FROM
  pg_stat_activity WHERE ...`: the plan computes the pids, and the session
  signals once all rows are there. So ORDER BY and LIMIT decide who is
  signalled, and a query that fails signals nobody (PostgreSQL calls the
  function per row as it runs). Anywhere else (WHERE, a subquery, inside
  an expression, ORDER BY or GROUP BY on it, DISTINCT, EXPLAIN ANALYZE):
  0A000. Replaces "정수 리터럴만" in [문장 취소와 statement_timeout].
- A standby leaves a primary of a past epoch. It knows the newest epoch
  from its control file, the EPOCH records it replays, and the witness's
  answers to its heartbeats, which name a new leader before any WAL does.
  The sender's first keepalive now precedes any WAL, so nothing is taken
  from such a primary; a frozen one is left without waiting for
  wal_receiver_timeout. Replaces "대기 사본은 보지 않는다" in [reader 승격].
  Replay raises the control file's epoch in an archive recovery too, so
  that a restored primary does not name an older epoch than its WAL.
  Left: a cluster restored to an earlier point under a new witness
  directory may lead a lower epoch than the WAL its old standbys have
  seen; they refuse it and need a new base backup.
- `checkpoint_completion_target` (default 0.9, reloadable, 0: as before):
  a checkpoint by time or WAL volume spreads its page writes, one run of
  up to 16 pages at a time, over that part of the interval, whichever of
  time and WAL is further along (PostgreSQL's rule). The shutdown, base
  backup and post-promotion checkpoints run at full speed and make a
  spread one under way finish. Oracle and InnoDB spread theirs all the time
  (incremental/fuzzy checkpoints driven by the redo age).
- With it max_wal_size is the WAL a recovery should at most replay, as in
  PostgreSQL: a checkpoint starts at max_wal_size / (1 + target), 135MB of
  the default 256MB, since recovery starts from the previous redo point
  until it is complete. DESIGN says "체크포인트 유발 WAL 양". The price is
  more frequent checkpoints and so more full-page images.

### SQL additions of 2026-12-23 (resume point 34)

Decided by recommendation, to move into DESIGN when the user says so.

- Row locks of SELECT FOR UPDATE follow [constraints] (in memory, keyed by
  unique index and key value, not by TID): Exclusive on every unique key of
  the row, so that new foreign key references (Share) wait as well. Hence a
  table without a primary key or a unique index on NOT NULL columns is
  refused. PostgreSQL writes xmax and needs MultiXact for shared locks;
  Oracle keeps the lock in the block. Ours dirties no page and logs nothing,
  but counts against max_key_locks.
- UPDATE and DELETE take RowShare on the key only for the moment of the
  change, and only if a counter of row-locking transactions, read under the
  page latch, is not zero. The locker counts itself, takes the key, then
  looks at the row under the latch, so one of the two always sees the other.
- LockRows sits above the sort and below LIMIT, as in PostgreSQL. A row
  changed meanwhile is re-evaluated in its newest version (40001 under
  Snapshot Isolation). One table only; no FOR SHARE.
- ON CONFLICT looks for the conflicting row first. A key inserted between
  the look and our index entry makes us undo our version (r37's Inserted
  undo) and look again: PostgreSQL's speculative insertion without its
  token, so others wait for our transaction instead of the insertion.
- TRUNCATE gives the table and its indexes new files; relfilenode then
  differs from the oid. The lock tag stays the oid. As in PostgreSQL an
  older snapshot sees the table empty. Owner only (no TRUNCATE privilege).
- INTERSECT/EXCEPT hash the right input; there is no sorted variant.
- Whether a version counts now (not in a snapshot) must be judged under the
  page latch, because ROLLBACK TO SAVEPOINT undoes versions of a
  transaction that later commits. Belongs in [Savepoint].
- A standby waits at most 10s for each message of a primary up to its first
  keepalive, whatever wal_receiver_timeout says.

### Window functions, ALTER TABLE and sequences (resume point 35)

Awaiting the user's review for DESIGN ([SQL 실행], [제약], [카탈로그], [WAL]).

Window functions
- `Plan::Window` holds its whole input in memory, sorted by PARTITION BY
  and ORDER BY; one node per distinct definition. PostgreSQL spills to disk;
  here memory is the limit.
- The default frame and other frames that only grow are aggregated once per
  partition. A frame whose start moves is aggregated again for each row:
  O(rows x frame), where PostgreSQL has inverse transition functions.
- ROWS frames with offsets, and RANGE with UNBOUNDED and CURRENT ROW. RANGE
  with an offset, GROUPS and EXCLUDE are 0A000.
- A condition on PARTITION BY columns is pushed below the node.

ALTER TABLE
- Actions run in the order written; PostgreSQL sorts them into passes. Each
  action that rewrites does so by itself.
- ADD COLUMN without a default changes the catalogs only: shorter rows read
  as NULL. With one the table is rewritten, where PostgreSQL 11+ keeps the
  value of a constant default in pg_attribute.attmissingval.
- DROP COLUMN rewrites and renumbers the columns; PostgreSQL only marks the
  column dropped and keeps its space. The last column cannot be dropped.
- A rewrite gives new files as TRUNCATE does: a Snapshot Isolation
  transaction older than it sees the table empty. That is true of ADD COLUMN
  in PostgreSQL too, but not of its DROP COLUMN.
- A transaction that changed the catalogs reads them with its own snapshot
  (r34). If under Snapshot Isolation that snapshot is older than a committed
  change of the table, ALTER TABLE fails with 40001.
- Not there: ALTER COLUMN TYPE, RENAME CONSTRAINT, NOT VALID, SET/DROP
  IDENTITY.

Sequences
- As in PostgreSQL one page per sequence is changed in place, outside
  transactions, and a WAL record covers the 32 calls after it. Redo always
  rebuilds the page, and the first call after a checkpoint logs. Oracle
  keeps the high-water mark in the row of SEQ$ and the cache in the SGA.
- A statement that took a value whose record is not flushed makes its
  transaction take an xid, so that the commit waits for the WAL (and for a
  synchronous standby). PostgreSQL does it only in the call that logs.
- How a sequence counts, and the column owning it, are in the new catalog
  sys_sequence (PostgreSQL: pg_sequence and pg_depend). CACHE is accepted and
  recorded, but a session takes one value at a time.
- The sequence functions resolve their name when bound, so the name must be
  a constant or a parameter. A DEFAULT keeps the name as text, and DROP
  SEQUENCE searches the defaults for it.
- Volatile expressions: evaluated after the sort, never pushed or copied. A
  CTE that calls one can be referenced only once (0A000), as CTEs are inlined.
- An identity column's default is `nextval` of its sequence, marked in
  sys_attribute.attidentity; it needs no privilege on the sequence.
- Not there: ALTER SEQUENCE, OWNED BY, TEMPORARY, pg_get_serial_sequence,
  smallint columns (smallserial).
- The data directory's format is 4.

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
