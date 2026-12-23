# 시간 의존 테스트 검토 (2026-12-15)

배경: 개발 VM(VirtualBox, 4 vCPU)에서는 잠든 스레드의 타이머 깨우기가 수 초에서 수백 초까지 늦는다. 측정 최대값은 248초이고, dmesg에 RCU stall과 soft lockup이 남았다. 이 문서는 그런 지연이 생겼을 때 각 테스트가 **느려지기만 하는지**, 아니면 **실패하거나 틀린 결과를 내는지** 분류한 것이다. 코드를 읽어서 분류했고, 실행해서 확인한 항목은 따로 적었다.

대상: 실제 시계를 쓰는 테스트 135개(`src/**` 단위 테스트와 `tests/*.rs` 통합 테스트).
- 시계를 쓰지 않는 테스트는 분류에서 뺐다. 설정 파싱(`server/config.rs`, `sql/settings.rs`), `now`를 인자로 받는 witness `Core` 테스트(14개)가 여기에 해당한다.
- 아래 표에 없는 테스트는 "sleep 뒤에 아직 끝나지 않았는지 확인"하는 패턴이다. 지연되면 검사가 약해질 뿐 실패하지 않는다.

## 유형

| 유형 | 지연되면 | 원칙 |
|---|---|---|
| A. 기한 안에서 조건 기다리기 | 기한(대부분 10초)을 넘을 때만 실패 | 기한을 공통 상수 하나로 크게 잡는다 |
| B. 상한 단언 (`elapsed < X`) | X를 넘으면 실패 | 같은 사실을 반환값이나 상태로 확인하고, 상한은 빼거나 크게 잡는다 |
| C. 순서 가정 (sleep 뒤 "상대가 이미 대기 중") | 다른 정당한 순서가 나와 실패 | 상태를 관찰하는 동기화 지점으로 바꾼다 |
| D. 제품의 시간 기반 동작(lease, 제외, timeout) | 설계대로 다른 동작을 해서 실패 | 테스트 설정의 시간을 크게 잡거나, 결과의 정확성만 단언한다 |

재시도는 넣지 않는다. 재시도는 실패를 숨기기 때문이다.

## C: 순서 가정 (지연되면 실패 가능)

| 테스트 | 문제 | 제안 |
|---|---|---|
| `lock::tests::queued_exclusive_is_not_starved_by_new_shares` | 30ms 뒤면 T2가 대기열에 있다고 가정한다. T2가 늦으면 T3의 공유 lock이 먼저 허용되어 순서가 바뀐다 | `lm.snapshot()`에서 T2, T3가 대기자로 보일 때까지 기다린다 |
| `cluster::fence::a_lease_holds_for_its_time_from_the_request` | 50ms lease를 grant한 직후 `check == Ok`를 단언한다. 그 사이 50ms 넘게 멈추면 실패한다 | 유효 확인에는 긴 lease를 쓴다. 만료 확인은 `Instant::now() - 70ms`처럼 과거 시각으로 grant한다 |
| `reader::replay::a_page_caught_mid_write_is_read_again` | 읽기 재시도 예산이 약 100ms(50회 × 2ms)다. 고쳐 쓰는 스레드가 그보다 늦으면 checksum 오류가 난다 | 테스트에서 재시도 예산을 주입하거나, "N번 읽은 뒤 고치기" 훅을 넣는다. 제품 쪽 결과는 틀린 값이 아니라 오류다 |
| `replication::attach::tests::an_attached_reader_reports_its_progress_and_is_never_synchronous` | `sent == end`, `flushed == end`라는 정확한 일치를 단언한다. attach 때 writer가 기록하는 running-xacts 레코드가 끼면 깨진다. **2026-12-15 실제로 1회 실패** | 그 레코드가 기록된 뒤에 `end`를 잡거나, `>= end`와 `replayed == flushed`로 단언한다 |
| `cluster::client::tests::a_closed_connection_drops_the_standby_from_the_candidates` (오늘 수정함) | 원래 race는 없앴다(재현 확인). 하지만 "c의 heartbeat 뒤 lease 안에 승격"이라는 1초 창이 남아 있다 | 결정적으로 바꾸려면, 연결이 닫힌 뒤 witness의 후보 목록에서 c가 빠졌는지를 직접 관찰한다(테스트용 조회 추가) |
| `cluster::client::tests::lease_then_failover_over_tcp`, `cluster::node::tests::a_reader_is_ordered_to_lead_before_a_synchronous_standby` (오늘 수정함) | 준비 단계가 lease(1~1.5초) 안에 끝나야 한다 | 창만 넓힌 상태다. 결정적으로 바꾸려면 heartbeat를 lease를 grant하기 전에 보내고, 만료 판단은 Core 단위 테스트로 넘긴다 |

## B: 상한 단언

| 테스트 | 상한 | 제안 |
|---|---|---|
| `interrupt::tests::sleep_wakes_on_cancel_and_timeout` | `< 10s` (2곳) | 반환값(`Cancel` 또는 `Timeout`)이 이미 구분해 주므로 상한을 빼거나, sleep 길이(30초)보다 작은 선으로만 둔다 |
| `wal::syncrep::tests::sync_drops_standbys_that_do_not_flush_in_time` | `< 100ms "no wait"` | sync_timeout이 긴 별도 구성에서 확인하고, 상한은 timeout의 절반으로 잡는다 |
| `wal::background::tests::stop_returns_promptly` | `< 2s` | 기다릴 수 있는 시간(checkpoint_timeout 등)보다 충분히 작은 선, 예를 들어 30초로 잡는다 |
| `sql::tests` 문장 취소 테스트 5개 | `< 10s`, `< 20s` | 결과 코드 57014로 이미 확인하므로 상한은 pg_sleep 길이보다 작은 선으로만 둔다 |
| `tests/standby.rs` `commits_wait_for_the_standby_as_the_replication_mode_asks` | `fast < 1s` (3곳) | 대기했는지 안 했는지는 sync 상태나 WARNING 유무로 단언한다 |
| `tests/standby.rs` `a_reader_node_follows_the_writer_on_its_directory` | `attached < 5s` | A 유형 기한으로 바꾼다 |
| `tests/fencing.rs` `the_witness_promotes_the_synchronous_standby` | `< 10s` | A 유형 기한으로 바꾼다 |
| `tests/psql.rs`, `tests/witness.rs` | `< 30s` | 기한 공통 상수 |

하한 단언(`elapsed >= X`)은 지연이 생겨도 깨지지 않는다.

## D: 제품의 시간 기반 동작

| 테스트 | 동작 | 제안 |
|---|---|---|
| `replication::attach::tests::an_attached_reader_never_reads_a_page_from_its_future` | reader가 5초 넘게 멈추면 writer가 제외한다(r28). **실행해서 확인함**: 비고정 4/67, vCPU 2·3 고정 4/48 실패, vCPU 0·1 고정 0/870. 틀린 결과 0건 | `readers.configure(60s)`, `wait_until` 기한 60초 |
| `replication::attach::tests::a_checkpoint_waits_for_the_readers` | 흉내 reader가 5초 넘게 멈추면 제외된다 | `readers.configure(60s)` |
| `lock::tests`의 `fast_deadlock()`, `sql::tests::deadlocks_are_detected` | `lock_timeout` 10초. 대기 중에 10초 넘게 멈추면 Deadlock 대신 Timeout이 난다 | 테스트의 lock_timeout을 120초로 |
| `cluster::node::tests::the_keeper_renews_…` (오늘 lease 3초로 수정함) | lease 갱신 주기는 lease/3이다. 2초 넘게 멈추면 lease를 잃는다 | 그대로 둔다. lease 동작 자체를 검사하는 테스트다 |
| `tests/fencing.rs` 전체, `tests/standby.rs`의 전환·sync·reader 테스트 | lease 2초, margin 200ms, wal_sender_timeout 2초, sync_timeout 2초, reader_flush_timeout 500ms, checkpoint_timeout 1초 | 실제 시간에 따른 전환을 검사하므로 지연에 면역일 수 없다. 테스트 시간 배율(예: 환경 변수 `TIDEMARK_TEST_TIME_SCALE`)을 두어 느린 환경에서 모든 시간을 키우는 방안을 제안한다 |

## A: 기한

기한은 파일마다 따로 정해져 있다: `attach`·`receiver`·`background`·`sender`·`standby`·`recovery`·`archiver`는 10초, `client`·`node`는 20초, 통합 테스트는 30~60초. 공통 상수(예: 120초) 하나로 모으면 지연이 120초보다 짧은 한 느려지기만 한다.

## 오늘 확인한 것 (실행)

- 원래 실패한 테스트 (`a_closed_connection_drops_the_standby_from_the_candidates`): lease 200ms일 때 c의 heartbeat가 늦으면 c 자신이 승격된다. 지연을 넣어 재현하고 수정했다. 연결 종료 처리를 빼면 실패하는 것도 확인했다.
- `wal::background::tests::running_transactions_are_logged_between_checkpoints`: 커밋 fsync 중에 잡은 목록에는 이미 커밋된 xid가 들어갈 수 있다. reader는 이 경우를 설계대로 처리한다(PG와 같음). 재현한 뒤 단언을 수정했다.
- reader가 뒤처지고 WAL이 지워진 상황을 결정적으로 재현하는 테스트 2개를 추가했다 (`a_frozen_reader_left_behind_never_goes_back`, `a_reader_whose_wal_was_removed_never_goes_back`). 스캔은 명시적 오류("the WAL record at … is no longer available")를 내거나 이전 이상의 행을 돌려준다. 행이 줄어든 것처럼 보였던 기록은 테스트 헬퍼 `rows()`가 `Err`를 한 행으로 센 결과였다. 헬퍼는 수정했다.

## 제품 쪽 관찰 (버그 아님, 결정 후보)

- lock 대기 루프는 오래 멈춘 뒤 깨어나면 `lock_timeout`을 deadlock 검사보다 먼저 본다. 그래서 둘 다 기한이 지났을 때 Timeout을 보고한다. PG는 deadlock_timeout 시점에 감지하므로 Deadlock을 먼저 보고한다. 오류의 종류만 다르고, 트랜잭션이 중단되는 결과는 같다.
- reader의 찢어진 페이지(torn page) 재시도 예산은 약 100ms다. writer가 페이지를 쓰는 도중에 그보다 오래 멈추면 reader의 질의는 checksum 오류로 실패한다. 틀린 값은 돌려주지 않는다.

## 수정 결과 (2026-12-16)

추천 1·2번(C 4개, A·B·D)을 반영했다. vCPU 2개(`taskset -c 0,1`, `--test-threads=2`)로 전체 `cargo test`와 psql 테스트가 통과했다.

- C: lock 테스트는 `snapshot()`에서 대기자가 보일 때까지 기다린다. fence 테스트는 lease 안에서 한 검사만 `Ok`를 단언한다. torn page 테스트는 `MemBackend::repair_after`(읽기 N번 뒤 고쳐 쓰기)로 스레드 시간과 무관해졌다. attach 진행 보고 테스트는 `sent == replayed`인 보고를 기다리고 `>= end`로 단언한다(`replayed == end`를 기다리던 다른 두 곳도 `>=`).
- A: 기한 공통 상수 `DEADLINE` = 120초. 단위 테스트는 `src/test_util.rs`, 통합 테스트는 `tests/common/mod.rs`. read timeout과 `recv_timeout`도 같은 상수.
- B: 상한은 sleep 길이(600초로 늘림)의 절반 또는 `DEADLINE`으로 바꿨다. syncrep "no wait"는 timeout을 60초로 바꾼 뒤 확인한다. standby의 `fast < 1s` 3곳은 로그의 "degraded to async" 횟수가 늘지 않았는지로 확인한다. lock_timeout 테스트는 세션 기본값을 600초로 두고 50ms 설정이 끝냈는지 본다. 긴 스캔 취소 테스트는 행을 1000개로 늘려(10^9 조합) 기한을 `DEADLINE`으로 키워도 검사가 약해지지 않게 했다.
- D(단위): `fast_deadlock()`과 `deadlocks_are_detected`의 lock_timeout 120초, attach 테스트 2개는 `readers.configure(60s)`.

남은 것:
- `tests/standby.rs` reader 테스트의 `attached < 14s`: writer의 주기적 running-xacts 목록(15초, 설정 불가)과 구분하는 상한이라 15초 넘는 멈춤은 구분할 수 없다.
- `sql::tests::statement_timeout_and_pg_sleep`의 "pg_sleep(0.06) 두 번이 각각 100ms 안"은 40ms 넘게 멈추면 timeout이 날 수 있다(D 유형).
- `tests/psql.rs`의 취소는 1초 뒤 SIGINT를 보낸다. psql이 그때까지 질의를 보내지 못했으면 다르게 실패한다(C 유형, 수동 실행 테스트).

## lease 창 테스트 (2026-12-16)

남아 있던 C 유형 3개를 결정적으로 바꿨다. lease 길이는 다시 200~300ms로 줄였다(시간 창이 없어 짧아도 된다).
- 테스트용 조회 `Witness::candidates()`(`#[cfg(test)]`, heartbeat 중인 대기 사본·reader 이름).
- heartbeat는 lease grant **전에** 보낸다: leader가 없을 때의 heartbeat는 Leader{epoch 0}로 답하고 승격하지 않으므로, 준비 단계가 얼마나 걸려도 승격이 일어나지 않는다.
- `a_closed_connection_drops_the_standby_from_the_candidates`: 연결을 닫은 뒤 후보 목록에서 c가 빠지는 것을 직접 기다린다(시각 상한 단언 제거). 연결 종료 처리를 빼면 기한까지 기다리다 실패하는 것을 확인했다.
- `cluster::node`의 테스트는 `a_reader_is_ordered_to_lead_and_renews_on_the_same_connection`으로 이름을 바꿨다. 대기 사본 b를 sync 목록에서 빼 어떤 순서로도 승격되지 않게 했다. "reader가 sync 대기 사본보다 먼저"는 Core 단위 테스트 `a_reader_is_promoted_before_any_standby`가 맡는다.
- 하한 단언(`>= lease + margin`)의 기준을 grant 응답을 받은 시각에서 요청을 보낸 시각(`requested`, grant보다 앞섬)으로 바꿨다. 응답이 늦게 도착하면 "too early"로 실패했다(vCPU 2개 반복 3회 중 1회 재현).

## 테스트 시간 배율 (2026-12-16)

`TIDEMARK_TEST_TIME_SCALE=N`(양의 정수, 기본 1; 잘못된 값이면 테스트가 panic). 제품 코드는 바꾸지 않았다: `tests/common`의 `scaled(d)`와 `setting(name, d)`(`name=<ms>ms`)가 통합 테스트 쪽에서 곱한다.
- 늘리는 것: 마감 성격의 제품 시간(`tests/fencing.rs`의 lease 2초·margin 200ms, `tests/witness.rs`의 lease 1초·margin 200ms, `tests/standby.rs`의 sync_timeout·wal_sender_timeout·reader_flush_timeout)과, 그 시간에서 나온 sleep(갱신 대기 300ms, lease 만료 대기)과 하한 단언(승격이 lease 전에 일어나지 않음, sync_timeout만큼 기다림, sync_strict가 sync_timeout보다 오래 기다림).
- 늘리지 않는 것: `DEADLINE`(이미 120초), 주기 설정(checkpoint_timeout 1초: 키워도 느려지기만 한다), 제품에서 설정할 수 없는 시간(writer의 running-xacts 15초 주기와 그에 묶인 `attached < 14s`), 단위 테스트(앞 단위에서 정리; lease 동작 자체를 검사하는 keeper 테스트만 실제 시간 의존).
- `tests/witness.rs`의 하한도 요청을 보낸 시각(`requested`) 기준으로 바꿔 정확한 lease + margin으로 단언한다.
- 확인: 배율 1과 3에서 witness·fencing·standby 통과(배율 3: witness 1.7→4.1초, fencing 39→63초).
- 비교: PG의 TAP 테스트는 `PG_TEST_TIMEOUT_DEFAULT`로 대기 기한만 늘린다(제품 timeout은 각 테스트가 정함). 여기서는 기한은 이미 길게 두었고, 배율은 제품 시간을 늘리는 쪽이다.
- 한계: 배율은 확률을 낮출 뿐이다. 멈춤이 늘린 lease보다 길면 전환 테스트는 여전히 설계대로 다른 동작을 한다(D 유형).

## 4 vCPU 측정에서 실패한 2개 (2026-12-23)

VM이 최대 401초 멈춘 측정에서 단위 테스트 2개가 실패해 고쳤다(`docs/PROGRESS.md` 33번).
- `an_attached_reader_never_reads_a_page_from_its_future`: `readers.configure`만 늘려 두고 연결 timeout은 5초였다. 둘 다 `STALL_PROOF`(900초)로.
- `the_keeper_renews_reports_sync_standbys_and_gives_up_a_lost_lease`: 실제 시간 의존을 없애려고 `the_keeper_reports_sync_standbys_while_the_lease_holds`(lease 900초)와 `the_keeper_renews_until_stopped_and_gives_up_a_lost_lease`(lease 300ms, b는 갱신이 끝난 뒤에만 heartbeat, 끊기면 다시 연결)로 나눴다.
- SIGSTOP은 VM 멈춤과 같지 않다: 깨어난 socket read가 EINTR로 다시 시작되며 timeout을 새로 센다. read timeout으로 끊기는 경로는 지연을 넣어 확인한다.
