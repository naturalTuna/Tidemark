# Implementation notes

Items found during implementation that are not (yet) decisions in
`DESIGN.md`. Each one should be resolved in chat review and, once settled,
moved into `DESIGN.md`.

## Open

To decide:

- **Large scans and the buffer pool.** A scan larger than the pool replaces
  its contents; PostgreSQL uses a small ring of buffers for these.

What was here before moved into `DESIGN.md`: steps 26-30 as
r34 (2026-12-15), pruning, HOT, tm_wait_events, EXPLAIN, subqueries and CTEs
as r35 (2026-12-16), COPY and TLS as r36 (2026-12-17), rewind as r38
(2026-12-18), faster promotion as r40 (2026-12-22), and as r44 (2026-12-29)
telling readers from standbys, rewind reading the archive, the promote file
check, the data directory lock, the parallel bulk flush, and the details of
resume point 36; row processing (resume point 39) as r46 (2026-12-29);
read-ahead, space reservation, read-only transactions, parameter types, sets
in a select list, time zones and arrays as r47 (2026-12-31); and the
memory of a statement and json (resume point 44) as r48 (2026-12-31); and
large values (resume point 45) and inverted indexes (46) as r49 (2026-12-31);
and faster queries (47) and lists of TIDs in indexes (48) as r50 (2026-12-31).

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
