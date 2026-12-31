# Implementation notes

Items found during implementation that are not (yet) decisions in
`DESIGN.md`. Each one should be resolved in chat review and, once settled,
moved into `DESIGN.md`.

## Open

To decide:

- **Memory of a statement (resume point 44).** r11 says that nothing goes to
  disk. Now `work_mem` (32MB) is one budget for all of a statement, not one
  for each operator as in PostgreSQL: the memory of a session is known, and a
  query with many operators goes to disk earlier. An operator may always
  keep an eighth of it. What cannot go to disk fails at
  `statement_mem_limit` (512MB). Each statement has one unnamed temporary
  file, so a crash leaves nothing. There is no limit for the whole server.
- **json (resume point 44).** `json` is its text and `jsonb` a tree, decoded
  as a whole (PostgreSQL can reach into its binary form). Nesting ends at 256
  levels, where PostgreSQL has the depth of its stack. Without TOAST a value
  has to fit in a page.
- **Large scans and the buffer pool.** A scan larger than the pool replaces
  its contents; PostgreSQL uses a small ring of buffers for these.

What was here before moved into `DESIGN.md`: steps 26-30 as
r34 (2026-12-15), pruning, HOT, tm_wait_events, EXPLAIN, subqueries and CTEs
as r35 (2026-12-16), COPY and TLS as r36 (2026-12-17), rewind as r38
(2026-12-18), faster promotion as r40 (2026-12-22), and as r44 (2026-12-29)
telling readers from standbys, rewind reading the archive, the promote file
check, the data directory lock, the parallel bulk flush, and the details of
resume point 36; row processing (resume point 39) as r46 (2026-12-29); and
read-ahead, space reservation, read-only transactions, parameter types, sets
in a select list, time zones and arrays as r47 (2026-12-31).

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
