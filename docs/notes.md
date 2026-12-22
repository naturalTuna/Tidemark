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
- PostgreSQL signals the postmaster (pg_ctl reads postmaster.pid). Here
  there is no pid file or data directory lock yet, so a signal has no
  target; polling stays.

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
