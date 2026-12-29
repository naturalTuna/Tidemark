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

### Joins, types and session details (resume point 36)

Decided by recommendation (2026-12-29) in a batch the user approved, to
move into DESIGN when the user says so. It replaces these lines there:
"SET LOCAL은 0A000" (r15), ALTER SEQUENCE, OWNED BY and smallserial being
out of scope (r43), and timestamptz not existing.

- Joins: a scope column holds its value as an expression over the joined
  row. A column merged by USING is the left one, the right one in a RIGHT
  JOIN, COALESCE of both in a FULL JOIN. RIGHT and FULL are run by the
  same two nodes as LEFT, which remember the matched right rows.
  FULL JOIN on any condition works (PostgreSQL: 0A000 unless merge- or
  hash-joinable).
- IN lists: one key range per value; at most one list bounds a scan, so
  ranges do not multiply. PostgreSQL 17+ uses several.
- smallint, date, timestamptz, uuid, bytea keep PostgreSQL's OIDs, text
  and binary formats. date is days and timestamptz microseconds since
  2000-01-01. TimeZone stays fixed to UTC, so timestamptz prints `+00`,
  and casts between timestamp and timestamptz keep the number.
- A date converts to timestamp and timestamptz implicitly, timestamp to
  timestamptz too, back by assignment, as in PostgreSQL. `now()` and
  `current_timestamp` stay `timestamp` (r34): open whether they become
  timestamptz now that the type exists (PostgreSQL's type; it would
  change the result type clients see).
- Index keys: uuid as its bytes; bytea with 0x00 as 0x00 0xFF and the end
  as 0x00 0x01, which keeps prefixes first.
- gen_random_uuid() is version 4 from /dev/urandom, and volatile like
  nextval(). A CTE that calls it can be referenced once.
- ALTER SEQUENCE takes AccessExclusive (PostgreSQL ShareRowExclusive) and
  writes a new file unless only OWNED BY changes, so ROLLBACK restores
  the old state. sqlparser does not parse it: `sql::sequence` does, and
  carries it in an AlterTable node of a kind the dialect never gives.
- SET LOCAL ends with the transaction, and ROLLBACK TO undoes those since
  the savepoint. Plain SET stays non-transactional (r15). A changed
  application_name or DateStyle is reported before ReadyForQuery.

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
