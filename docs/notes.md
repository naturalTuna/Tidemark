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

### COPY (step 35, not yet in DESIGN.md)

Chosen by recommendation (2026-12-16); to move into DESIGN.md as the next
rN once reviewed.

- Scope by unit: 1 `COPY table [(cols)] FROM STDIN` in text and CSV
  formats; 2 `COPY table|(query) TO STDOUT`; 3 server-side files
  (superuser only). All three done 2026-12-16. Binary format, `PROGRAM`, `FORCE_QUOTE`/`FORCE_NULL`/
  `FORCE_NOT_NULL`, `HEADER MATCH`, `ON_ERROR`, and `WHERE` are 0A000.
  `FREEZE` is accepted and has no effect; `ENCODING` accepts UTF8 only.
- Options are checked as PostgreSQL's ProcessCopyOptions does (defaults:
  text tab and `\N`; CSV comma, empty NULL, `"` quote and escape), and
  the pre-9.0 syntax (`CSV HEADER`, `DELIMITER`, `NULL`) is read too.
- Parsing (`sql::copy::Reader`) follows copyfromparse.c: text escapes
  `\b \f \n \r \t \v`, octal, `\xHH`, any other byte stands for itself
  (an escaped delimiter or newline included); NULL is recognized on the
  raw field, before de-escaping; CSV quotes with the escape doubling the
  quote by default, NULL only for an unquoted field. A line `\.` ends the
  data. Differences from PostgreSQL: a carriage return before every
  newline is dropped (PG fixes the newline style from the first line and
  rejects a mix); records are counted, so a CSV line number is a record
  number.
- Rows go through the INSERT path (`Writer::insert`: NOT NULL, CHECK,
  unique indexes, foreign keys), defaults for the columns left out are
  evaluated per row. One statement, one command id: an error rolls the
  whole COPY back (PG likewise, before ON_ERROR in 17). Row by row, not
  PG's multi-insert buffering of 1000 rows: no batching of WAL records or
  index inserts.
- Protocol: the statement is bound (table, columns, RowExclusive lock)
  before CopyInResponse, so binding errors arrive as ordinary errors.
  The connection hands the session a `CopySource` (`&self` methods, kept
  in `Kind::Copy` so the statement keeps its transaction handling);
  CopyFail is 57014 `COPY from stdin failed: ...`; Flush and Sync are
  ignored during COPY; after a failed COPY the main loop drops the
  client's remaining CopyData/CopyDone/CopyFail, as PostgreSQL does. The
  data may also follow the statement in the query text (sqlparser keeps
  it as the payload), which tests use; a script sending
  `COPY ... FROM STDIN;` and another statement on the next line in one
  Query message would have that statement read as data.
- COPY TO STDOUT (unit 2): a table (`COPY t [(cols)]`, read as
  `SELECT cols FROM t`, views included where PG refuses them) or a query
  `COPY (SELECT ...)`. The output is built whole before it is sent, as a
  query's rows are (no streaming), one CopyData per line; text escapes as
  CopyAttributeOutText (`\b \f \n \r \t \v`, backslash, delimiter),
  CSV quotes a field holding the delimiter, quote, CR/LF, equal to the
  NULL text, or starting `\.`. HEADER writes the column names. Over the
  extended protocol Execute's max_rows is ignored (PG likewise).
- Server files (unit 3): `COPY ... FROM|TO '/abs/path'` for superusers
  only (PG: pg_read/write_server_files roles; 42501 `permission denied to
  COPY from a file`). Relative paths are refused both ways (42602; PG
  reads a relative FROM path against the data directory). TO creates or
  truncates with mode 0644 and does not fsync (PG likewise). Errors as
  PG words them: `could not open file "x" for reading: <reason>`, 58P01
  for a missing file, 58030 otherwise.
- Errors carry a context (`SqlError::context`, ErrorResponse field W):
  `COPY t, line n, column c: "text"` for input errors, `COPY t, line n`
  otherwise, as PostgreSQL words it.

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
