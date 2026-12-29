# Implementation notes

Items found during implementation that are not (yet) decisions in
`DESIGN.md`. Each one should be resolved in chat review and, once settled,
moved into `DESIGN.md`.

## Open

### Row processing (resume point 39, for `DESIGN.md`)

Still the iterator model of DESIGN r11, one row at a time; what changed is
what a row costs.

- An operator tree is built with the columns each node's output is read
  for. Columns nobody reads hold any value in a row (not an error, not
  NULL). A scan decodes the columns of its filter first and the others only
  for rows that pass.
- `Operator::next_into` reuses the caller's row, `next_if` lets a top-N
  refuse a row by its sort key before the rest is decoded, and `skip`
  serves OFFSET. Each has a default, so an operator needs only `next`.
- `sql::keys::KeySet` numbers keys and keeps them in one buffer. Its hash
  is seeded at random per table, against keys chosen to collide; it is a
  multiply-and-fold hash, weaker than the SipHash used before.
- An index scan fetches consecutive entries on one heap page together, 1
  entry at first and up to 64. Rows may be copied before the caller asks
  for them, as a sequential scan always did.
- A top-N sort goes below a projection of plain columns, which shows in
  EXPLAIN.

What was here before moved into `DESIGN.md`: steps 26-30 as
r34 (2026-12-15), pruning, HOT, tm_wait_events, EXPLAIN, subqueries and CTEs
as r35 (2026-12-16), COPY and TLS as r36 (2026-12-17), rewind as r38
(2026-12-18), faster promotion as r40 (2026-12-22), and as r44 (2026-12-29)
telling readers from standbys, rewind reading the archive, the promote file
check, the data directory lock, the parallel bulk flush, and the details of
resume point 36.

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
