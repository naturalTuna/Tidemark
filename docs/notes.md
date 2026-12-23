# Implementation notes

Items found during implementation that are not (yet) decisions in
`DESIGN.md`. Each one should be resolved in chat review and, once settled,
moved into `DESIGN.md`.

## Open

### Unattended 4-vCPU run (rescheduled to 2026-12-23 12:30)

The VM limits allow all-vCPU load only unattended, with caps (user,
2026-12-22; the user chose the 12:30 slot on 2026-12-23). The first try
(2026-12-22 17:00, on the previous VM) never ran: the disk was full and
atd could not create the job's output file ("No space left on device"),
so there are no results from it. `bench/overnight.sh` now runs on the new
VM from a detached worktree `../tidemark-overnight` (commit fixed at
scheduling, so edits in this tree do not enter the measured binary),
started by `at 12:30` under `timeout -k 5m 150m`, and only with at least
10G free. Do not load the VM while it runs. Output:
`bench/results/overnight-20261223/` in this tree (`status.txt` is the
timeline, `heartbeat.txt` a line every 5s, `dmesg-start/end.txt`,
`logs/`), console in `../tidemark-overnight/target/bench/overnight.out`.

To review:
1. `status.txt` ends with "all phases done" and "end"; heartbeat gaps over
   ~10s mean a stall (check dmesg for soft lockups). If the VM froze, the
   lines before the gap are still valid.
2. `select.csv`: point SELECT Tidemark vs PG, scale 1 and 10, simple and
   prepared, 1/4/8 clients, 3 alternating rounds. Compare with
   `throughput-step30.csv` (PG 57~84% at 4~8 clients). `server_us_per_q`
   is the server's CPU per query: the question is whether the gap is cost
   (1.6x in step 19) or waiting.
3. `perf-flat.txt`, `perf-children.txt`: Tidemark under 4-client prepared
   scale 10 (Rust v0 symbols, not demangled).
4. `b1.csv` (instance,runs,failures) and `logs/b1-*.log`: the attach
   future-read test (failed twice on 4 vCPUs on 2026-12-16).
5. `logs/b2-*.log(.gz)`: two full `cargo test` runs on 4 vCPUs.
Then record the result in `docs/PROGRESS.md`, commit the CSVs and the
failure logs, and remove the worktree (`git worktree remove --force ../tidemark-overnight`).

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

### Operating the server: terminate, idle timeout, sd_notify, reload

Decided by recommendation (2026-12-23), to move into DESIGN.md when the
user says so. It replaces "reload 없음", "sd_notify 없음" and Type=simple in
[패키징], and adds to [문장 취소와 statement_timeout], [세션 설정] and [TLS].

- `SELECT pg_terminate_backend(pid)` (integer literal; the rules of
  pg_cancel_backend): the session's interrupt gets a second flag that is
  never cleared, so every later check fails with 57P01, and a waker that
  shuts down the read side of its socket ends a blocked read, as the
  server's shutdown does. The client gets one FATAL, no ERROR before it.
  PostgreSQL sends SIGTERM to the backend process; Oracle's ALTER SYSTEM
  KILL SESSION marks the session the same way. Not covered: a session
  blocked writing to a client that does not read (it ends once the write
  does), and the timeout argument of PG 14+.
- `idle_in_transaction_session_timeout` (0: off): FATAL 25P03, counted from
  ReadyForQuery inside a block, open or failed. It is a socket read
  timeout, set only for such a wait, so other statements pay no system
  call. Between extended protocol messages without a Sync it does not run.
- sd_notify is implemented here (one datagram, no libsystemd): READY after
  recovery when the port is open (also for a standby, a reader node and
  the witness), STOPPING at shutdown. The unit is Type=notify with
  TimeoutStartSec=infinity, since crash recovery has no upper bound.
- SIGHUP or `SELECT pg_reload_conf()` (superuser) reads tidemark.conf (with
  the -c options on top) and the TLS files again. An error anywhere changes
  nothing. Reloadable: the session timeouts, autovacuum*, checkpoint_timeout,
  max_wal_size, bgwriter_*, archive_timeout, sync_timeout, reader_*, ssl*.
  The rest is logged and waits for a restart; replication_mode is among
  them, as changing it under the witness's sync list needs a design of its
  own. A reader node applies the session timeouts and TLS. A standby keeps
  the request until it is promoted; the witness ignores it.
- Open sessions follow a reload at their next statement except for what
  they have SET (as PostgreSQL); an open transaction keeps its
  lock_timeout.
- `tm_settings` (name, setting, boot_val, context, pending_restart) shows
  the server's values, SHOW the session's. `Config::settings` is the one
  list behind the log, the view and what a reload takes over. Every user
  can read it, file paths included (PostgreSQL hides some of them).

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
