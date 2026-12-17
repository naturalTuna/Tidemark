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

### Step 38: rewind (DESIGN r38 candidate, chosen by recommendation)

`tidemark rewind -D <target> (--source-dir <dir> | --source-address host:port) [--archive <dir>] [--dry-run]`
turns a diverged node (a crashed or stopped old primary, or a standby
that replayed past the fork point) into a standby of the source, copying
only what changed instead of a new base backup (PostgreSQL pg_rewind).

- Divergence: the newest timeline in both the target's and the source's
  history; the fork point F is the earlier of the two ends on it. Same
  timeline: nothing to do if the target's WAL ends at or before the
  source's, else an error.
- Last common checkpoint: the target's control-file checkpoint if its
  record ends at or before F, else walk back through `prev_lsn` to the
  first checkpoint record that does. The target's WAL is scanned from
  that checkpoint's **redo** point (PG starts at the checkpoint record)
  to its end: every block referenced, and every relation created
  (Smgr CREATE). Starting at the redo point also covers a page changed
  between the redo point and F whose later hint-bit change logged no
  image. WAL already removed on the target is an error (archive later).
- Target WAL ending at or before F: no copy, only the standby request.
- Files (only `rel/`, `wal/` and the control file; `tidemark.conf`,
  `access.conf`, secrets and TLS keys stay the target's own — PG copies
  the configuration over, a known pitfall):
  only on the target → removed; only on the source → copied whole;
  created in the scanned WAL → copied whole (both sides can reuse a
  relfile id after F); otherwise the scanned blocks that the source
  file has, the source's tail beyond the target's length, and a target
  longer than the source is truncated. Relation files never shrink
  otherwise, and CLOG is a relation with block references, so this
  covers every data file.
- WAL: the source's segments from F's segment on (per the source's
  history) and the source's history file are copied. The target's own
  diverged segments are kept: reading follows the source's history and
  never opens them, and an interrupted rewind can be run again because
  the target's WAL and control file are unchanged until the end.
- Control file, written last: timeline = the source's, checkpoint and
  redo = the common checkpoint, next_xid/next_oid = the source's,
  backup_end = the source's position after the copy (the target is not
  consistent before it, PG minRecoveryPoint), recovery request Standby
  (archive path from `--archive` or the target's existing request),
  epoch kept. The node starts as a standby and streams the rest.
- No crash recovery on the target first (PG 13+ runs single-user
  postgres): every page changed after the common checkpoint's redo point
  is in the flushed WAL (WAL before data), so the scan finds torn or
  half-written pages too. The target's server must not be running; there
  is no data-directory lock to check it (limitation; a lock conflicts
  with reader and writer sharing one directory).
- Sources: a cleanly shut down local data directory (unit 1, and tests),
  then a running node over the replication port (unit 2, same HMAC
  authentication): list relation files with lengths, read file ranges
  and WAL from disk (a page torn by a concurrent write is repaired by
  the full page image its first change after the common redo point
  logged, as in base backups), and the flushed position after the copy.
- Units: 1 core with a local source, 2 network source and a process
  test (kill -9 the old primary after divergent commits, rewind, follow
  the new primary), 3 SETUP.md and limits.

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
