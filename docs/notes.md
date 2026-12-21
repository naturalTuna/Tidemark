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

## 결정 필요: prepared 문장의 실행 계획 재사용 (2026-12-22)

문제: 4 vCPU, 8 클라이언트 prepared 점 조회의 서버 CPU 중 약 20%가 실행마다 하는 계획 작업이다
(perf, frame pointer 빌드: `Session::optimize_bound` 11%, `params::instantiate` 4.4%, `Bound`·`Plan` clone 약 5.7%).
DESIGN r34는 "항상 custom plan"(실행마다 파라미터를 상수로 바꾸고 최적화)이라, 이를 바꾸려면 결정 변경이 필요하다.

선택지:
- A. 결정 유지, 비용만 줄임: clone을 줄이고(최적화를 제자리에서), 인덱스 목록 조회를 캐시. 효과는 일부(clone 몫, 약 5%)에 그침.
- B. (추천) 값과 무관한 계획은 최적화 결과까지 캐시(generic plan): 규칙 기반 플래너의 선택(인덱스, 조인 방식)은
  술어의 모양(`col = $1`)으로 정해지고 값으로 바뀌지 않으므로, `Expr::Param`을 남긴 채 최적화한 물리 계획을 캐시하고
  실행 때 파라미터 배열로 평가한다. 값을 보는 최적화(상수 접기로 술어가 사라지는 경우, LIKE 접두사의 범위 변환 등)가
  있는 문장은 지금처럼 custom. 무효화는 지금의 카탈로그 세대 그대로. 기대 효과: 점 조회 서버 CPU 약 15~20% 감소.
- C. PG 방식: 처음 다섯 번 custom 뒤 비용 비교로 generic. 비용 모델이 없는 규칙 기반 플래너에는 비교 기준이 없어 맞지 않음.

트레이드오프: B는 값을 보는 최적화를 문장 단위로 판별해야 한다(판별이 틀리면 계획이 값에 맞지 않음; 결과는 같고 성능만 다름).
비교 자료: PG(5회 custom 후 generic), Oracle(bind peeking + adaptive cursor sharing)과 다른 "모양으로 판별" 방식.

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
