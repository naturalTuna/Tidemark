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

### Pruning on update (after step 30, not yet in DESIGN.md)

Chosen by recommendation (2026-12-16); to move into DESIGN.md as the next
rN once reviewed.

- Trigger: an MVCC update whose new version does not fit on the old
  version's page prunes that page under the page lock it already holds,
  then retries there (`HeapFile::prune_if_full`). The same PRUNE record as
  vacuum (with its conflict xid for readers); redo unchanged. Inserts and
  reads do not prune.
- Hint: page header flag `page_flags::PRUNABLE` (bit 0 of the flags field,
  unused until now). Set when a DELETE/UPDATE stamps xmax, also in redo.
  Cleared by any prune that leaves no version that may still die (recently
  dead, being deleted, being inserted); a clear without a removal is
  written like a hint bit (`mark_dirty_hint`). Flags are hints: replicas
  may differ in them (the reader page-comparison tests mask them).
- Limit: no prune on the way once a page has 256 line pointers (1/8 of the
  page, `PRUNE_MAX_SLOTS`); the update moves to another page as before.
  Without HOT every pruned version keeps a DEAD line pointer until vacuum,
  so a page holding one hot row filled with them and then pruned on every
  update: TPC-B scale 1 fell from 57-71 to 23-57 TPS without the limit.
- Measured (TPC-B scale 1, autovacuum off, 3000 transactions, 1 client):
  heap pages branches 1->20 / tellers 1->20 / accounts +20 before; 10 / 11
  / +8 with the limit; 2 / 2 / +8 without it. Indexes grow as before (a
  non-HOT update adds an entry each time). TPS with the limit is the same
  to 5-10% lower (VM is fsync-bound at ~70 TPS; within noise).
- Compared with PostgreSQL: pd_prune_xid (the oldest xmax, so a prune
  waits until the horizon passes it) where we keep one bit and rescan while
  a snapshot holds the versions; heap_page_prune_opt also prunes on reads
  when free space is under 10%; MaxHeapTuplesPerPage (291) caps line
  pointers for all inserts, where our limit only stops pruning. The large
  gain in PG comes with HOT (heap-only versions free their line pointers at
  prune time), the next item.

### HOT updates (after step 30, not yet in DESIGN.md)

Chosen by recommendation (2026-12-16), following "Pruning on update"; to
move into DESIGN.md with it once reviewed.

- When: an update whose index keys are all unchanged (the encoded key of
  every index of the table compares equal; PostgreSQL compares the indexed
  columns' binary values) and whose new version fits on the old one's page,
  if need be after pruning. Decided by `sql::writer` (`hot` argument of
  `HeapFile::update_mvcc`/`update_waiting`); the update is HOT exactly when
  it was asked for and the new TID is on the same page. Catalog updates
  never ask (they go through delete + insert anyway).
- Tuple flags: `HOT_UPDATED` (0x0020) on the old version, `HEAP_ONLY`
  (0x0040) on the new one. A later delete or update of a version whose
  updater aborted overwrites both ctid and the flag: a delete now sets
  ctid back to the tuple itself (before, an aborted update's ctid stayed
  and a later committed delete read as "updated").
- Line pointer state 2 (reserved until now) is `Redirect`: no storage,
  `off` holds the target slot. `SlottedPage::set_redirect`, `remove_item`
  (Normal -> Unused for heap-only tuples), `mark_dead` also from Redirect.
- Chain walk (`chain_slots`): through a redirect, then along ctid while
  the version is HOT-updated (xmax valid, not known aborted), the next
  slot is a heap-only tuple and its xmin is the previous xmax.
  `fetch_visible` returns the visible version and its own TID (index
  scans then update/delete the right version); `chain` returns all
  versions (RI checks and unique checks).
- Prune: per chain from its root, the versions up to the last DEAD one
  (walking past RECENTLY_DEAD, stopping at anything else) are removed: the
  root becomes a redirect to the next version, or DEAD if none is left;
  removed heap-only versions become unused at once, as do DEAD heap-only
  versions no chain reaches (aborted updates). New PRUNE block data:
  `nredirect u16 | ndead u16 | redirect pairs | dead slots | unused slots`
  (format change: no WAL version check exists, old WAL with the previous
  PRUNE layout does not replay). Vacuum is unchanged: it takes DEAD roots
  out of the indexes; redirects stay while the chain lives.
- Index builds over HOT chains: versions of one chain may differ in the
  new index's columns (no index covered them when they were HOT-updated).
  CREATE INDEX indexes every version some snapshot may still see at the
  chain's root, once per distinct key. Readers check the key of the version
  they reach: SQL index scans through the filter they keep anyway, plus a
  per-scan set of returned TIDs (two keys may lead to one version); unique
  checks count a version only under its own key; RI compares the key.
  Stale keys stay until the chain dies. PostgreSQL instead indexes one key
  per chain and hides the index from older snapshots (indcheckxmin); ours
  serves old snapshots at the price of the rechecks.
- Statistics: `n_tup_hot_upd` in `pg_stat_user_tables` (also counted in
  `n_tup_upd`, as in PostgreSQL).
- Measured (TPC-B scale 1, autovacuum off, 3000 transactions, 1 client,
  prepared; release build, the commit before as the baseline, run
  alternately): TPS 96 / 111 / 102 against 40 / 41 / 37. Heap pages
  branches 10 -> 1, tellers 11 -> 1; their primary keys 11 / 12 -> 2
  pages; accounts unchanged (645 pages, 276 index pages; 1826 of 3000
  updates HOT, the rest found the page full). All branch and teller
  updates were HOT.
- Compared with PostgreSQL: the same scheme (HEAP_HOT_UPDATED,
  HEAP_ONLY_TUPLE, LP_REDIRECT, heap_hot_search_buffer,
  heap_prune_chain). Not done: fillfactor (PG leaves room on pages for
  HOT), pruning on reads (heap_page_prune_opt also runs from scans),
  WARM/summarizing-index exceptions (PG 16 lets BRIN-only changes stay
  HOT).

### EXPLAIN (after step 30, not yet in DESIGN.md)

- `EXPLAIN <SELECT|INSERT|UPDATE|DELETE>` returns the optimized plan as
  rows of one text column `QUERY PLAN`, tag `EXPLAIN` (`sql::explain`,
  `Bound::Explain`). Binding takes the same locks as running the statement;
  DML is not run. Works in prepared statements (the plan shows each
  execution's parameter values) and on reader nodes.
- Layout follows PostgreSQL's text format (node, details indented under
  it, inputs with `->`), but no cost or row estimates: the planner is
  rule-based with no statistics (r11). Comparison point: PG and Oracle show
  estimated cost/rows; here the plan is fully determined by rules, so
  EXPLAIN shows which rule fired, not why it won.
- Own choices: projections are not nodes (as in PG); Limit shows
  `Count`/`Offset`; system views and VALUES show as `Values Scan` with
  `Rows: n`; a hash join prints its two inputs directly (no separate Hash
  node, the build side is always the right input); `Index Cond` is
  recomputed from the filter with the planner's rule (`planner::index_quals`:
  an equality on each leading column, then ranges on the next), and
  `Filter` shows the remaining conjuncts (the executor still rechecks the
  whole predicate). Column names are qualified with the table name when
  the plan scans more than one table (aliases are not kept in plans, so a
  self-join prints the same name twice).
- EXPLAIN ANALYZE runs the statement (DML too, as in PG: changes stay
  unless the block rolls back) and adds `(actual time=first..total rows=n)`
  to each node, `(never executed)` for one never asked for a row, and a
  last line `Execution Time: x ms`. Every operator is wrapped in a timer
  (`exec::Instrument`, keyed by plan node address); times include inputs
  and the work done when the node is built (nested loop inner side, hash
  table), as PG's inclusive times. No `loops` (inner sides are collected
  once) and no planning time (binding is not separated from execution in
  the session path). UPDATE/DELETE time their scan in `Session::modify`
  only when analyzing. Differences from PG: the DML node's rows are the
  rows changed (PG shows 0 without RETURNING); no buffer counts (BUFFERS
  option) yet. On a reader node EXPLAIN ANALYZE of DML is refused as the
  DML itself (25006).
- Not yet: VERBOSE, FORMAT, BUFFERS and option lists (0A000).

### Subqueries and CTEs (after step 30, not yet in DESIGN.md)

Order of units (recommended): 1 subqueries in FROM and non-recursive WITH,
2 uncorrelated subqueries in expressions (scalar, IN, EXISTS), 3 correlated
subqueries, 4 WITH RECURSIVE. DESIGN r11 had deferred all of them.

- Unit 1. A subquery in FROM is bound as its own plan; its output columns
  become a scope labeled with the alias (`AS t (c1, ...)` may rename the
  first columns). No alias is allowed (PostgreSQL 16+): the columns are
  then referenced unqualified. LATERAL and column definition lists: 0A000.
- WITH binds each CTE once where the clause is (later CTEs see earlier
  ones; a CTE hides a table of the same name; duplicates are 42712), so an
  unreferenced CTE is still checked and locked as in PG. Every reference
  copies the bound plan: CTEs are always inlined. `MATERIALIZED` /
  `NOT MATERIALIZED` are accepted and ignored. Comparison: PG 12+ inlines a
  side-effect-free CTE referenced once and materializes one referenced
  more than once (or marked MATERIALIZED); Oracle decides by heuristics
  (`/*+ MATERIALIZE */`, `/*+ INLINE */`). With no volatile functions and
  one snapshot per statement, inlining gives the same rows; the cost is
  running a CTE once per reference. WITH RECURSIVE and data-modifying
  CTEs: 0A000 for now.
- Planner: predicates above a projection are rewritten over its input
  (column references replaced by the projected expressions) and pushed
  on, and pass through Sort, so an outer WHERE reaches the subquery's scans
  and can pick an index (PG's qual pushdown into subqueries, and its
  subquery pull-up makes most of them disappear). They stop at Aggregate,
  Distinct and Limit. EXPLAIN shows no Subquery Scan node (projections are
  not nodes).
- Unit 2. Uncorrelated subqueries in expressions: scalar `(SELECT ...)`
  (one column; no row is NULL, a second row is 21000), `EXISTS`, and
  `x [NOT] IN (SELECT ...)` (both sides brought to a common type; the
  subquery's column is cast in a projection over its plan). Bound as
  `Expr::SubPlan` holding the subquery's plan (PG's InitPlan). Every
  subquery runs once per execution before the statement's plan
  (`exec::run_subplans`, innermost first, from `Session::run_optimized`;
  UPDATE assignments too), and its result is stored in the node in place:
  a value, or for IN a hash set of `group_key` encodings plus whether a
  NULL was seen (SQL's three-valued IN: empty is false, a NULL operand or a
  NULL in the set without a match is NULL). Storing in place keeps plan
  node addresses, so EXPLAIN ANALYZE times the subquery's nodes too; the
  prepared statement cache keeps the unrun copy. EXISTS stops at the first
  row; scalar stops at the second.
- Differences from PG: an InitPlan runs even when the outer plan never
  needs it (PG runs it at first use), so an error in it (21000, division
  by zero) is raised even for an empty outer table. The planner cannot use
  a subquery's value as an index key (PG passes InitPlan results as
  executor parameters into index scans), so `WHERE id = (SELECT ...)` is a
  sequential scan with a filter; IN is never turned into a semi-join.
  Comparison: PG hashes `IN (subquery)` (hashed SubPlan) or pulls it up
  into a semi-join; Oracle unnests subqueries into joins. `= ANY`/`ALL`,
  row-valued `(a, b) IN (...)` and subqueries in CHECK, DEFAULT and LIMIT
  are 0A000; a reference to an enclosing query's column is 0A000 until
  unit 3.
- EXPLAIN lists `InitPlan n` under the node whose expressions use it
  (UPDATE assignments under `Update on`), numbered in print order; in
  expressions `(InitPlan n)`, `EXISTS(InitPlan n)`, `(x IN (InitPlan n))`.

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
