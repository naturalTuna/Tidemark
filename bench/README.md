# Comparison benchmarks (DESIGN tasks 29)

Tidemark against PostgreSQL 18 on the same machine, with matching settings.
Results and their reading are in `docs/BENCHMARK.md`; raw CSV files go to
`bench/results/`.

Requirements: a release build (`make native`, or `TIDEMARK=` pointing at a
binary), PostgreSQL 18 binaries with pgbench (`PGBIN`, default
`~/pg18/bin`), `bc`. Data directories go under `target/bench` (`WORK`), which
must be on an O_DIRECT-capable file system. Run one script at a time on an
otherwise idle machine.

| Script | Measures |
|---|---|
| `throughput.sh` | pgbench TPS and latency: TPC-B-like (`tpcb.sql`) and point SELECT (`select.sql`), simple and prepared protocol, 1/4/8 clients, scale 1 (fits in the buffers) and 10 (does not) |
| `latency.sh` | latency distribution (p50 to p99.9 and the maximum) of TPC-B-like and point SELECT, from every transaction of alternating runs |
| `order.sh` | single-client latency of `ORDER BY ... LIMIT`, paging, a top-N without an index, `min`/`max`; several Tidemark binaries at once (`TIDEMARKS="old=... new=..."`) |
| `rows.sh` | single-client latency of 14 queries that go through many rows (scans, filters, grouping, joins, sorts, LIKE), against PostgreSQL with and without parallel query; `ONLY=06` runs one, `KEEP=1` leaves the server up for `perf` |
| `large.sh` | single-client latency of reading, updating and replacing values of 4KB and 100KB, and the size of their tables, against PostgreSQL |
| `gin.sh` | inverted indexes on jsonb (both operator classes) and arrays: build time, size, latency of searches with and without them, writes and VACUUM with them, against PostgreSQL |
| `dups.sh` | ordinary indexes whose keys have many rows: size when built and when filled by inserts, builds, inserts, searches, VACUUM, against PostgreSQL; several Tidemark binaries at once (`TIDEMARKS=`) |
| `cold.sh` | whole-table reads right after a restart (count, sum, LIMIT 10, VACUUM, CREATE INDEX), against PostgreSQL with and without the OS page cache; several Tidemark binaries at once (`TIDEMARKS=`) |
| `recovery.sh` | crash recovery: the same number of TPC-B transactions after a checkpoint, kill -9, time until the server takes connections; balances checked afterwards. `WALSTATS=1` saves the run's WAL by record type (`tidemark walstats`, `pg_waldump --stats=record`), `KEEP=1` keeps the directories and server logs (the "redo done" line splits Tidemark's recovery time) |
| `overnight.sh` | unattended 4-vCPU batch (after hours, time-capped, results synced per run): point SELECT with CPU per query, a perf profile, repeated flaky-test runs; last results: item 33 of `docs/PROGRESS.md` |
| `client_cost.sh` | point SELECT with the CPU per query split into pgbench's own and the machine's (user, sys, irq, idle), at several clients:threads cells; tells a slow server from a machine busy waking threads |
| `rate.sh` | point SELECT at fixed rates: latency and CPU per query of both systems at the same load, stopping before the CPUs are full |
| `failover.sh` | failover RTO under load with synchronous replication: kill -9 of the primary until the standby commits a write; manual promote on both, and Tidemark's witness. `KEEP=1` keeps the last round's directories and logs (the standby's log times each promotion step) |

Common settings (`bench/lib.sh`): shared_buffers 128MB, fsync and
synchronous commit on, full-page writes, checkpoints every 5min or 256MB of
WAL (recovery: held off), autovacuum on, PostgreSQL initdb with `--locale=C`
(Tidemark compares bytes). Both load the same `INSERT` file (1000 rows per
statement): `pgbench -i` needs COPY and `char(n)`, which Tidemark lacks, so
the schema uses `varchar`.

Knobs are environment variables, e.g.

```sh
SCALES=1 CLIENTS="1 8" SECS=60 bench/throughput.sh
TIDEMARK=target/x86_64-unknown-linux-musl/release/tidemark SYSTEMS=tidemark TAG=musl bench/throughput.sh
SCALE=10 TXNS=5000 ROUNDS=3 bench/recovery.sh
LEASE=10s MARGIN=2s SCENARIOS=tm-auto bench/failover.sh
```
