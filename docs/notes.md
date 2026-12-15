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
