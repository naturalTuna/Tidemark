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

### Decision needed: faster promotion (unresolved item 6, 2026-12-22)

Measured (bench/failover.sh tm-manual, scale 1 TPC-B 4 clients, vCPU 0,1,
after the two fixes below): about 1.4~1.5s from the kill to the first write
on the standby (PG 0.15s). Where it goes, from the new server log lines:

| part | ms |
|---|---|
| kill -> promote request seen (CLI start, 100ms file poll) | ~120 |
| standby's last restartpoint: ~350 replayed pages written and synced | 380~510 |
| normal start: replay the same ~2.7MB again from the restartpoint's redo | 43 |
| normal start: write the same ~350 pages again | 380~520 |
| new timeline: copy the switch segment (16MB written and synced) | 110~600 |
| end-of-recovery checkpoint | 23~83 |
| ready -> first write seen (CLI 100ms poll, psql) | ~110 |

Fixed without changing a decision: the buffer pool's 128MB was allocated
and zeroed frame by frame (120~160ms per pool, and a promotion makes two:
replay and engine) - now one anonymous mmap; the segment copy reads only
the bytes before the switch point. Together 1.6~2.0s -> 1.4~1.5s.

The rest is DESIGN [승격 절차] (r22): "restartpoint -> control file ->
normal start path (archive recovery, end-of-recovery checkpoint)". The pages
are written twice and the WAL since the last checkpoint record replayed
twice, because the start path rebuilds everything the standby had in
memory. PostgreSQL's startup process keeps its buffers (shared buffers),
writes an end-of-recovery record instead of a checkpoint and asks the
checkpointer for one in the background (fast promotion, 9.3+).

Options:
- A. Keep. Simple and crash safe by construction (every crash point ends
  in a plain archive recovery), ~1.4s.
- B. No restartpoint and no page writes at promotion: the standby drops
  its replayed pages (the WAL holds them, it is durable locally) and the
  start replays from the control file's checkpoint. Saves ~0.4s. Small
  change; cost: the start replays from the last restartpoint (at most
  checkpoint_timeout of WAL, replay here ~60MB/s) instead of the last
  checkpoint record.
- C. B plus fast promotion: the start of an archive recovery ending in a
  promotion keeps the replayed pages in the engine's pool (the replay pool
  becomes the engine pool with the WAL attached), writes an end-of-recovery
  record on the new timeline instead of the checkpoint and lets the
  background checkpointer write the pages. Saves another ~0.4s (to about
  0.3~0.5s, the segment copy and the CLI polls are left). A crash before
  that checkpoint replays from the old checkpoint across the timeline
  switch (history already allows it; PostgreSQL does the same).
  The control file's request must be cleared by the end-of-recovery record's
  control write instead of the checkpoint's.

Recommendation: B then C, as their own step (B is one unit; C two:
pool handover, then the end-of-recovery record and its recovery tests).
Not started: both change r22's procedure.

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
