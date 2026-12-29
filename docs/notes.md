# Implementation notes

Items found during implementation that are not (yet) decisions in
`DESIGN.md`. Each one should be resolved in chat review and, once settled,
moved into `DESIGN.md`.

## Open

Implemented on 2026-12-29 and waiting to move into `DESIGN.md` (resume
points 41 and 42 of `docs/PROGRESS.md`):

- **Read-ahead.** Sequential passes read runs of 1, 2, 4 ... 64 pages in one
  request, in the caller's thread. On the test device a request costs about
  0.9 ms whatever its size, and a second thread gave only 1.1-1.5 times the
  speed, so there is no I/O worker and no read outlives the relation lock.
  Frames held by reads ahead are at most 1/8 of the pool.
- **Space reservation.** Relation files of 64 kB and more reserve as much
  again (4 MB at most) with `fallocate(KEEP_SIZE)`. The length of a file
  still says how many pages it has.
- **Read-only transactions.** The session refuses statements that write
  (25006), as on a reader node. VACUUM is allowed.
- **Parameter types.** Inferred at Describe, not at Parse, so a client that
  never asks pays nothing. Integer uses of different widths give the wider
  type; other mixed uses give text (PostgreSQL refuses them).
- **Sets in a select list.** A ProjectSet node above aggregation and window
  functions. Conditions on the input row are pushed below it.

To decide:

- **TimeZone.** Fixed to UTC by a decision, but pgjdbc sends the JVM's zone
  at startup and cannot connect with any other. A: real zones, from the
  system's tzdata. B: accept the value at startup, stay in UTC and report
  UTC. C: keep it; clients set UTC.
- **Array (and json) types.** Arrays are text by a decision. asyncpg's array
  parameters and SQLAlchemy's reflection need array types in `pg_type` and
  in RowDescription.
- **Large scans and the buffer pool.** A scan larger than the pool replaces
  its contents; PostgreSQL uses a small ring of buffers for these.

What was here before moved into `DESIGN.md`: steps 26-30 as
r34 (2026-12-15), pruning, HOT, tm_wait_events, EXPLAIN, subqueries and CTEs
as r35 (2026-12-16), COPY and TLS as r36 (2026-12-17), rewind as r38
(2026-12-18), faster promotion as r40 (2026-12-22), and as r44 (2026-12-29)
telling readers from standbys, rewind reading the archive, the promote file
check, the data directory lock, the parallel bulk flush, and the details of
resume point 36; and row processing (resume point 39) as r46 (2026-12-29).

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
