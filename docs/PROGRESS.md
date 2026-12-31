# 진행 상황

마지막 갱신: 2026-12-31 (인덱스의 중복 키 목록: GIN과 일반 인덱스의 크기; 느린 질의 줄이기: 저장된 바이트로 읽는 jsonb, 정렬해서 짓는 인덱스, GIN 묶음 삽입, 쓰기 없는 파일 확장, 조인·정렬의 필요한 컬럼만; jsonb·배열 GIN 인덱스; 한 페이지보다 큰 값(TOAST); 질의 메모리 상한과 디스크 정렬·해시, json·jsonb; 세션별 시간대, 저장되는 배열 타입, 커서, advisory lock, set_config, to_char; 순차 읽기 미리 읽기와 파일 공간 예약, 실제 드라이버 확인: psycopg·asyncpg·SQLAlchemy·JDBC; pg_catalog·information_schema: psql `\d` 계열, 정규식, 배열 보조 기능, generate_series·unnest; 행 처리 비용 줄이기: 필요한 컬럼만 해석, 키 해시 테이블, 정렬, 인덱스 스캔 묶어 읽기; 인덱스 순서 활용: 정렬 생략, 역방향 스캔, LIMIT 조기 종료, top-N 정렬, min/max, PG와 지연 분포 비교; SQL·운영 10단위: CHAR(n), ALTER COLUMN TYPE, 뷰, 인덱스 DESC, 부분 인덱스, 비밀번호 만료·접속 한도, TRUNCATE 권한, 복제 역할 열, now() timestamptz, CI; 조인·타입·시퀀스 10단위: RIGHT/FULL JOIN, USING, IN 인덱스, smallint·date·timestamptz·uuid·bytea, ALTER SEQUENCE, SET LOCAL; 윈도 함수, ALTER TABLE, 시퀀스와 SERIAL/IDENTITY; 4 vCPU 측정 결과 검토, 멈춤에 실패하던 테스트 2개 수정; 테이블 권한 GRANT/REVOKE; 질의로 세션 끊기, 대기 사본의 epoch 확인, 체크포인트 분산 쓰기; 운영 기능 5개: 세션 강제 종료, idle-in-transaction 제한, sd_notify, 설정 reload, tm_settings; 새 VM 이전, 4 vCPU 측정 재예약; 대량 flush 4 스레드, 데이터 디렉터리 잠금 tidemark.pid, 복구 끝 페이지 묶어 쓰기, promote 확인 10ms, 원인 미확인 정리: 4 vCPU 측정, 페이지 열기 검사 축소, prepared generic plan, kill9 worker 진단, 계획 clone 축소, B-tree 루트 힌트·실행 할당·잠금 해제 비용, 승격 시간 분해·버퍼 풀 mmap, WAL 양 재측정·walstats, fast promotion r40)

## 진행률

| 기준 | 진행률 |
|---|---|
| 전체 로드맵 22개 항목 중 완료 | 22개 (100%) |
| 로드맵 이후 항목(23~29번) 7개 중 완료 | 7개 (23번 NUMERIC, 24번 묵시적 트랜잭션, 25번 SCRAM 인증, 26번 카탈로그 조회, 27번 문장 취소, 28번 패키징, 29번 비교 벤치마크) |
| 30번(카탈로그 캐시 + 계획 재사용) | 완료 (단위 1 공유 카탈로그 캐시, 단위 2 prepared 계획 재사용, 단위 3 실행마다 now()와 다시 측정) |
| 31~34번(DESIGN r35: pruning+HOT, tm_wait_events, EXPLAIN, 서브쿼리/CTE/UNION) | 4개 완료 |
| 다음 후보(COPY, SSL, savepoint, pg_rewind) | 4/4 (35번 COPY, 36번 SSL/TLS, 37번 savepoint, 38번 rewind) |
| 3단계(공유 스토리지 다중 reader, 19~22번) 4개 중 완료 | 4개 (100%) |
| 1단계(단일 노드, psql 접속까지) 13개 중 완료 | 13개 (100%) |
| 2단계(복제와 백업, 14~18번) 5개 중 완료 | 5개 (100%) |
| 작업량 가중 추정 (전체) | 100% (로드맵 기준; 아래 한계는 남아 있다) |

로드맵의 22개 항목을 모두 구현했다. 18~22번에서 추천대로 정한 세부는 DESIGN.md r26~r30으로 옮겼다. 남은 것은 아래 한계들이다.

## 다음에 이어서 할 일 (재개 지점)

작업 트리는 깨끗하고 모든 작업이 커밋되어 origin/main에 올라가 있다(2026-12-12, 30번까지; VM을 내리기 전 정리). 새 VM이나 새 세션에서는 이 절부터 읽는다 (환경 준비는 `docs/SETUP.md`의 "새 VM 준비": git, gcc, rustup stable, rustfmt·clippy, `rustup target add x86_64-unknown-linux-musl`, sqllogictest와 psql 테스트용 PG 18은 `~/pg18`).

**새 VM에서 재개 순서**
1. SETUP.md "새 VM 준비"대로 환경을 만들고 `git clone` 후 `make check`(네 가지 완료 조건)가 통과하는지 본다.
2. 실제 psql 테스트: PG 18을 SETUP.md대로 `~/pg18`에 빌드한 뒤 `TIDEMARK_PSQL=$HOME/pg18/bin/psql cargo test --test psql -- --ignored`.
3. 30번(카탈로그 캐시 + 계획 재사용) 완료. 다음은 아래 "원인 미확인 문제와 다음 순서"의 추천 순서(간헐 테스트 실패 → TPC-B 동시성 프로파일링 → 페이지 접근 시 pruning)를 사용자가 확정하면 시작한다. 벤치마크를 다시 돌리려면 `bench/README.md`(make native 후 `bench/throughput.sh` 등, 한 번에 하나씩).
4. (해소, 2026-12-15) DESIGN 반영: 26~30번(카탈로그 뷰, 문장 취소, 패키징, now()와 native 기본 빌드, 카탈로그 캐시와 계획 재사용)을 r34로 옮겼다.

0. **방향 (2026-12-09, 사용자)**: PG를 Rust로 다시 만드는 것이 아니라 자체 DB를 서비스 수준으로 만들고 상용·오픈소스 DB와 장단점을 비교하는 것이 목표다. 그에 맞춰 로드맵 이후 순서를 24~29번으로 정했다(DESIGN r32 tasks): 24 묵시적 트랜잭션(완료) → 25 SCRAM-SHA-256 인증 + 사용자 카탈로그 + 접속 규칙(완료) → 26 카탈로그 조회 뷰 + SHOW TABLES/DESCRIBE(완료) → 27 문장 취소 + statement_timeout(완료) → 28 패키징(완료) → 29 비교 벤치마크(완료). **다음은 정해지지 않음**: docs/BENCHMARK.md 요약의 개선 순서 제안(카탈로그 캐시·계획 재사용, 페이지 접근 시 pruning, TPC-B 동시성 분석, 정적 빌드 할당기) 중에서 사용자가 고른다. pg_catalog 호환은 GUI 도구 호환이 필요해질 때 다시 본다.
1. **로드맵 22개 항목 완료.** 마지막 항목인 3단계 22번(writer 장애 시 reader 승격)은 아래 "완료: 3단계 22번"에 있다. 다음 작업은 정해져 있지 않다: 사용자가 정한다(후보: 아래 한계 중 고를 것, open_questions, docs/notes.md의 미결).
2. (해소, 2026-12-15) `CLAUDE.md`의 "현재 단계" 줄을 사용자 지시로 갱신했다.
3. (해소) DESIGN 반영: 18번 세부는 r26, 19번은 r27, 20번은 r28, 21번은 r29, 22번은 r30 (2026-12-09). pg_stat_replication에서 reader를 구분하는 방법은 r44의 role 컬럼으로 정했다 (2026-12-29).
4. (해소) 20번 전에 결정할 것이던 "모든 victim의 flush가 보류될 때"는 20번 설계에서 정했다 (기다린 뒤 제외).
5. (해소 추정) 2026-12-07의 이름 모를 단위 테스트 실패: 2026-12-09 전체 실행에서 `replication::sender::tests::streams_the_stored_wal_and_follows_it`가 `flushed > sent` 상태를 보고 실패했다. sender가 WAL을 소켓에 쓴 뒤에 `sent`를 갱신해서, 대기 사본의 피드백이 그 사이에 반영될 수 있었다(pg_stat_replication에도 보일 수 있는 경쟁). 쓰기 전에 갱신하도록 고쳤다(reader 모드도). 같은 테스트가 다시 실패하면 다른 원인이다.
   2026-12-09 25번 3단위 확인 중 전체 `cargo test` 5회 중 1회에서 테스트 하나가 실패했다(이름은 기록하지 못함; 나머지 4회 통과). 다시 보이면 이름을 기록한다.
   2026-12-12 30번 마무리 중 전체 `cargo test` 3회 중 2회에서 `cluster::client::tests::a_closed_connection_drops_the_standby_from_the_candidates`가 "no promotion"(20초 안에 승격 없음)으로 실패했다(단독 5회와 나머지 전체 실행은 통과, 측정 직후 VM이 3시간 멈췄던 뒤). witness가 닫힌 연결을 후보에서 빼는 시점이 부하에 따라 늦어지는 것으로 추정; 원인은 확인하지 않았다.
6. 원격 저장: origin은 GitHub(SSH). 커밋과 push는 사용자가 요청할 때 세션에서 하거나, 사용자가 `git push origin main`으로 올린다. `git status -sb`의 "앞에: N"이 0이 아니면 아직 올라가지 않은 것이다.

## 재개 지점 (2026-12-16)

2026-12-15의 작업은 커밋됐다(05d263a, 94ec0bc). 2026-12-16에 `docs/test-timing-review.md`의 추천 1·2번을 반영했다: C 유형 4개를 결정적으로 고치고, 기한 공통 상수(`DEADLINE` 120초), 상한 정리, 단위 테스트의 시간 설정. 결과와 남은 것은 그 문서의 "수정 결과 (2026-12-16)".

VM 환경: 타이머 깨우기가 수 초~수백 초 늦는다(최대 248초 측정, dmesg에 RCU stall과 soft lockup). 간헐 테스트 실패의 원인이다. 실험 제한: 모든 vCPU를 채우지 않는다, 테스트 반복은 vCPU 2개(`taskset -c 0,1`, `-j 2`), 반복 루프는 10분 이내, 커널 파라미터 변경과 재부팅은 사용자에게 먼저 묻는다.

다음 순서:
1. (완료, 2026-12-16) C 유형 4개 수정, A·B·D 정리.
2. 위 변경을 커밋하고 push. 그다음 `/clear`.
3. (완료, 2026-12-16) cluster의 lease 창 테스트 3개를 결정적으로 바꿨다(witness 후보 조회 API, grant 전 heartbeat; `docs/test-timing-review.md` "lease 창 테스트").
3a. (완료, 2026-12-16) 통합 테스트 시간 배율 `TIDEMARK_TEST_TIME_SCALE`(`docs/test-timing-review.md` "테스트 시간 배율", 사용법은 SETUP.md "확인"). 이로써 간헐 테스트 실패(원인 미확인 4번) 정리를 마쳤다.
4. TPC-B 프로파일링은 VM 조치(vCPU 2개, Hyper-V 확인, paravirt KVM) 뒤로 보류.
5. (단위 완료, 2026-12-16) 갱신 시 pruning: 새 버전이 페이지에 안 들어가면 그 페이지를 prune하고 다시 시도(페이지 flag `PRUNABLE`, line pointer 256개 상한). 설계는 DESIGN r35 [갱신 시 pruning과 HOT]. 효과는 heap bloat 절반(scale 1 TPC-B, branches·tellers 20 → 10~11페이지), TPS는 같거나 약간 낮음. 큰 효과는 HOT가 있어야 한다: 다음 추천은 HOT 갱신.
6. (단위 완료, 2026-12-16) HOT 갱신: 인덱스 키가 하나도 안 바뀌고 같은 페이지에 들어가면 heap-only 튜플로 쓰고 인덱스 항목을 추가하지 않는다. prune은 체인의 죽은 앞부분을 지우고 root를 redirect로, heap-only 슬롯은 바로 unused로 만든다. HOT 체인 위의 CREATE INDEX는 root에 키마다 항목을 넣고 읽는 쪽이 키를 재검사한다(PG의 indcheckxmin 대신). `pg_stat_user_tables.n_tup_hot_upd` 추가. 설계는 DESIGN r35 [갱신 시 pruning과 HOT]. 효과(scale 1 TPC-B, 1 클라이언트, 3000 트랜잭션, 직전 커밋과 교대 측정): TPS 37~41 → 96~111, branches·tellers heap 10~11 → 1페이지, 그 PK 11~12 → 2페이지. PRUNE 레코드 형식이 바뀌었다(옛 WAL은 재생 안 됨). 다음 추천: TPC-B 동시성(원인 미확인 1번)을 VM 조치 뒤 다시 측정, 또는 fillfactor.
   (5번 관련) 같은 날 전체 `cargo test` 1회에서 `tests/fencing.rs`의 `a_reader_takes_over_the_shared_storage_after_the_writer_is_killed`가 "exited with"(158행, 프로세스 종료)로 실패했다. 출력을 걸러서 로그를 남기지 못했고, 이후 11회(fencing 9회, 전체 2회)는 통과했다. 이 테스트는 UPDATE가 없어 이번 변경의 경로를 타지 않는다. 원인 미확인(원인 미확인 표 4번에 추가). 다음에 보이면 전체 출력을 저장한다.

7. (단위 완료, 2026-12-16) 대기 이벤트 계측: 뷰 `tm_wait_events`(wait_event_type, wait_event, waits, total_us, max_us; 기동 뒤 누적, Oracle v$system_event 방식. PG는 pg_stat_activity의 현재 대기만 보여 주고 누적은 샘플링에 맡긴다). 이벤트: Lock relation/transactionid/key(실제로 막힌 요청만), LWLock WALWrite(다른 세션의 WAL 쓰기를 기다림), IO WALSync(자기 WAL 쓰기+fdatasync), IO DataFileRead(버퍼 미스 읽기), IO DataFileWrite(세션이 직접 쓴 dirty victim, 그 앞의 WAL flush 포함; checkpointer·bgwriter 쓰기는 제외). 코드 `stats::wait`, 테스트 `stats::wait::tests`, `sql::tests::tm_wait_events_counts_blocked_waits`.
   첫 측정(scale 10 TPC-B prepared, 서버와 pgbench 모두 vCPU 0,1 고정, 15초씩, 1회; VM 조치 전이라 참고용):
   | 클라이언트 | TPS | fsync당 커밋 | WALSync avg | WALWrite 대기 ms/초 | transactionid 대기 ms/초 | DataFileRead |
   |---|---|---|---|---|---|---|
   | 1 | 104 | 1.0 | 4.8ms | 0 | 0 | 0 |
   | 2 | 147 | 1.0 | 5.4ms | 315 | 68 | 0 |
   | 4 | 207 | 1.5 | 5.8ms | 1184 (avg 7.8ms) | 369 | 0 |
   읽기: (a) 그룹 커밋이 잘 묶지 못한다. 4 클라이언트에서 fsync 1회에 1.5커밋이고, WALWrite 대기 평균(7.8ms)이 fsync 한 번(5.8ms)보다 길다: 기다린 세션의 커밋 레코드가 앞 세션이 버퍼를 복사한 뒤에 들어와 다시 자기 fsync를 하는 경우가 많다고 추정. (b) 행 잠금 대기(branch 행)는 fsync 시간만큼 늘어난다(잠금을 쥔 채 fsync). (c) 1 클라이언트 지연 9.6ms 중 fsync 4.8ms, 나머지 약 4.8ms는 I/O 대기가 아니다(미스 0): CPU와 왕복. 점 조회는 문장당 약 0.23ms라 7문장으로 설명되지 않는다: 다음에 볼 것. lock manager 전역 mutex(원인 미확인 1번의 추정)는 이 측정에서 보이지 않는다(relation 대기 0, 짧은 mutex 경합은 계측 밖).
   다음 추천: 그룹 커밋 개선(flush 대기 후 다시 쓸 때 그때까지 들어온 WAL을 모두 쓰는지 확인, PG의 LWLockAcquireOrWait처럼 기다린 뒤 flush 위치 재확인, 필요하면 commit_delay류), 이어서 1 클라이언트의 CPU 4.8ms를 perf로 분해.

8. (단위 완료, 2026-12-16) 그룹 커밋 가설 확인과 heap 파일 크기 지연 조회.
   **그룹 커밋은 PG보다 약하지 않다(7번의 (a) 기각).** 같은 조건(scale 10 TPC-B prepared, 서버·pgbench·psql 모두 vCPU 0,1 고정, 15초씩, 2회)에서 PG 18과 fsync당 커밋을 비교했다. PG는 `pg_stat_io`(object='wal')의 fsyncs, Tidemark는 tm_wait_events의 WALSync 횟수.
   | 클라이언트 | TM TPS (1회/2회) | PG TPS | TM fsync당 커밋 | PG fsync당 커밋 | CPU ms/트랜잭션 TM 대 PG (2회, pgbench 포함) |
   |---|---|---|---|---|---|
   | 1 | 82 / 82 | 94 / 91 | 0.99 | 0.98 | 8.8 대 7.6 |
   | 2 | 114 / 124 | 133 / 150 | 1.00 | 1.00 | 8.0 대 6.5 |
   | 4 | 165 / 205 | 231 / 218 | 1.49 | 1.53~1.56 | 5.8 대 5.7 |
   | 8 | 220 / 251 | 306 / 275 | 2.13~2.23 | 2.30~2.34 | 5.4 대 4.8 |
   읽기: 2 vCPU에서 TPS 차이는 5~25%이고 같은 설정의 반복 간 변동(TM c=4 165→205)과 비슷한 크기다. 트랜잭션당 CPU가 실제 하드웨어보다 수십 배 크다(VM의 시스템 콜·fsync 비용): 서버만 보면 c=1에서 사용자 1.27ms, 커널 2.38ms. 사용자 시간은 특정 함수에 몰리지 않는다(perf cpu-clock:u, 1위 bgwriter_pass 4.9%, malloc/free 합 약 11%). 29번의 8 클라이언트 3배 차이(226~242 대 701)는 4 vCPU 전체를 쓴 측정이라 이 조건에서는 재현되지 않는다: 남은 가설은 vCPU가 늘 때의 확장성(전역 mutex 등)이고, 확인하려면 3~4 vCPU 측정이 필요하다: 사용자가 VM 조치 뒤로 미뤘다(2026-12-16). 다음은 로드맵 이후 후보(COPY, 서브쿼리/CTE/EXPLAIN, savepoint, SSL, pg_rewind)로 넘어간다.
   부수 발견과 수정: strace로 세면 TPC-B 트랜잭션당 `statx` 11회. 문장마다 `HeapFile::open`이 삽입 위치를 정하려고 파일 크기(fstat)를 읽었다. 첫 삽입 때 읽도록 바꿨다(`heap.rs` `UNKNOWN_TARGET`, `HeapFile::target`): 300 트랜잭션에 3310회 → 352회. CPU로는 1~2% 수준이라 TPS 차이는 측정 변동 안에 묻힌다. 나머지 시스템 콜은 문장당 recv·send 1회씩, 커밋당 pwrite·fdatasync 1회씩으로 PG와 같은 구조다.
   스크립트는 커밋하지 않았다(측정 방법은 위 설명대로; bench/lib.sh의 함수 사용).

9. (완료, 2026-12-16) EXPLAIN: 로드맵 이후 후보 중 운영성과 비교 가치가 크고 작은 것부터 골랐다(추천 순서: EXPLAIN → EXPLAIN ANALYZE → 서브쿼리/CTE → COPY → SSL → savepoint → pg_rewind). `EXPLAIN <SELECT|INSERT|UPDATE|DELETE>`가 최적화된 계획을 `QUERY PLAN` 한 열의 행으로 돌려준다(PG 텍스트 형식, 비용·행 추정 없음: 통계 없는 규칙 기반 플래너). 코드 `sql::explain`, `Bound::Explain`, `planner::index_quals`; 테스트 `sql::explain_tests` 4개, `sql::prepared_tests::explain_shows_each_executions_parameter_values`. 설계는 DESIGN r35 [EXPLAIN]. 단위 1(a68f821): 계획 표시.
   단위 2: EXPLAIN ANALYZE. 문장을 실제로 실행하고(DML 포함, PG와 같음) 노드마다 `(actual time=첫 행..전체 rows=n)`, 요청받지 못한 노드는 `(never executed)`, 끝에 `Execution Time`. 모든 연산자를 타이머로 감싼다(`exec::Instrument`, 시간은 입력 포함). DML 노드의 rows는 바뀐 행 수(PG는 RETURNING 없으면 0). reader 노드에서 DML의 ANALYZE는 25006. 테스트 `sql::explain_tests` 2개 추가, reader 거부 테스트에 추가. 실행 경로를 `Session::run_optimized`로 정리했다(DML마다 Rules 복제가 하나 늘었지만 측정은 안 함). VERBOSE·FORMAT·BUFFERS·옵션 목록은 0A000.
   다음 추천: 서브쿼리/CTE(SQL 범위의 가장 큰 공백), 이어서 COPY.

10. (완료, 2026-12-16) 서브쿼리/CTE. 단위 순서: 1 FROM 서브쿼리와 비재귀 WITH, 2 식 안의 비상관 서브쿼리(스칼라, IN, EXISTS), 3 상관 서브쿼리, 4 UNION과 WITH RECURSIVE. 설계는 DESIGN r35 [서브쿼리와 CTE].
   단위 1(완료): FROM의 서브쿼리(별칭과 컬럼 별칭, 별칭 없음 허용은 PG 16과 같음)와 WITH. CTE는 WITH 위치에서 한 번 바인딩해 검사하고(참조 안 된 CTE의 오류도 보고), 참조마다 계획을 복사한다(항상 inline; MATERIALIZED는 받아들이고 무시). 플래너가 Project를 넘어(식 치환) 그리고 Sort를 넘어 조건을 밀어 넣어 바깥 WHERE가 서브쿼리 안의 스캔과 인덱스에 닿는다(Aggregate·Distinct·Limit에서 멈춤). LATERAL, WITH RECURSIVE, DML CTE는 0A000. 테스트 `sql::subquery_tests` 4개.
   단위 2(완료): 식 안의 비상관 서브쿼리. 스칼라(행 없으면 NULL, 두 행이면 21000), EXISTS, `x [NOT] IN (SELECT ...)`(공통 타입, 3값 논리). `Expr::SubPlan`(PG의 InitPlan)으로 바인딩하고 실행마다 본 계획 전에 한 번 돌려 결과를 노드에 제자리 저장한다(IN은 해시 집합). EXPLAIN은 쓰는 노드 아래 `InitPlan n`, ANALYZE도 서브쿼리 노드 시간을 보인다. PG와 다른 점: 쓰이지 않아도 먼저 실행(오류도 남), 서브쿼리 값으로 index scan 못 함, semi-join 변환 없음. 테스트 `sql::subquery_tests` 5개 추가.
   단위 3(완료): 상관 서브쿼리(PG SubPlan). 바깥 컬럼 참조가 서브쿼리의 파라미터가 되고(여러 단계 밖이면 사이의 서브쿼리가 차례로 넘겨받음), 계획 안에서는 `Expr::OuterParam`. 실행 때 노드에 `SubResult::PerRow`(실행 환경)를 두고, 바깥 행마다 계획을 복사해 파라미터를 상수로 바꿔 실행한다(`exec::eval_correlated`). 플래너가 `컬럼 = 바깥 파라미터`로 인덱스를 고르고 범위는 실행마다 다시 계산한다(`planner::bind_index_bounds`). EXPLAIN은 `SubPlan n`과 `$outerN`, ANALYZE는 실행을 합산하고 `loops=n`. 바깥 컬럼을 읽는 CTE는 정의된 깊이에서만 참조(0A000). 테스트 `correlated_subqueries`, `correlated_subqueries_in_dml`, `correlated_subqueries_use_indexes_and_show_sub_plans`.
   단위 4(완료): UNION [ALL](공통 타입, 타입 없는 리터럴은 다른 쪽 타입, 결과 ORDER BY는 이름·위치만; `Plan::Append`, UNION ALL의 각 가지로 조건 밀어 넣기)과 WITH RECURSIVE(`Plan::RecursiveUnion`, `Plan::WorkTable`; 요청받는 만큼 회차를 돌려 LIMIT이 끝없는 재귀를 멈춤, UNION은 이미 낸 행을 버림; 재귀 참조는 재귀 항에서 한 번, 식 서브쿼리 밖, 아니면 42P19; 재귀 항이 타입을 넓히면 42804). INTERSECT/EXCEPT는 0A000. 테스트 `union_and_union_all`, `recursive_common_table_expressions`, `explain_recursive_union`.
   남은 한계(DESIGN r35): 상관 서브쿼리의 semi-join 변환·결과 캐시 없음(바깥 행마다 계획 복사와 실행), 상관 서브쿼리 안의 서브쿼리는 ANALYZE에서 시간 없음, 집계 안의 바깥 컬럼만 읽는 집계는 안쪽 질의의 것(PG와 다름), 재귀 참조의 외부 조인·집계 검사 없음.
   다음 추천: COPY(대량 적재, pg_dump/psql \copy 호환), 이어서 SSL, savepoint, pg_rewind.

11. (완료, 2026-12-16) 35번 COPY. 사용자 지시: COPY와 SSL/TLS를 진행하고, 원인 미확인 문제와 기능 한계는 아래 "보류 목록"에 기록만 한다. 설계는 DESIGN r36 [COPY](추천대로 정함, 2026-12-17에 docs/notes.md에서 이동). 단위 순서: 1 FROM STDIN(text, CSV), 2 TO STDOUT(테이블, 질의), 3 서버 파일(superuser).
   단위 1(완료, a3d6bf8): `COPY t [(cols)] FROM STDIN`. 옵션 검사는 PG ProcessCopyOptions와 같음(9.0 전 문법 포함), 파싱은 copyfromparse.c(`sql::copy::Reader`, 조각으로 온 입력 버퍼링, `\.` 끝 표시), 행은 INSERT 경로(`Writer::insert`, 빠진 컬럼은 행마다 DEFAULT). 오류 하나면 COPY 전체가 롤백. 프로토콜: 바인딩 뒤 CopyInResponse, `CopySource`(연결)를 `Kind::Copy`에 실어 기존 트랜잭션 처리를 그대로 탐, CopyFail은 57014, 실패 뒤 남은 CopyData는 버림. 오류에 CONTEXT(`SqlError::context`, ErrorResponse W 필드, `COPY t, line n, column c: "..."`). 테스트: `sql::copy` 단위 5개, `sql::copy_tests` 4개, tests/psql.rs에 COPY 성공·중간 실패(CONTEXT 확인)·이후 세션 정상. 같은 날 전체 `cargo test`(2 vCPU)에서 `replication::sender::tests::refusals`가 1회 실패(max_wal_senders 거절): 앞서 거절된 세션의 자리가 스레드 종료 때 비는데 다음 접속이 먼저 옴. 테스트가 자리가 빌 때까지 기다리게 고침(5회 통과). 한계: 행마다 삽입(PG의 1000행 묶음 삽입 없음), binary·PROGRAM·FORCE_*·ON_ERROR·WHERE는 0A000, pg_dump 출력 복원은 COPY 외 문장(SET, ALTER TABLE ONLY 등) 때문에 그대로는 안 됨.
   단위 2(완료): `COPY t [(cols)] | (질의) TO STDOUT`, text/CSV, HEADER. 결과를 다 만든 뒤 보냄(`QueryResult::copy_out`, 줄마다 CopyData), 확장 프로토콜은 max_rows 무시(PG와 같음). 테스트 `copy_to_stdout_from_tables_and_queries`(COPY TO 출력을 COPY FROM으로 되읽는 왕복 포함), psql 스크립트에 COPY (SELECT ...) TO STDOUT CSV HEADER. psql `\copy` 파일 양방향과 `COPY ... \bind \g`는 수동 확인.
   단위 3(완료): 서버 파일 `COPY ... FROM|TO '/절대경로'`, superuser만(42501), 상대 경로 거절(42602), 없는 파일 58P01. 테스트 `copy_with_server_files_needs_a_superuser`.
   다음: 36번 SSL/TLS(rustls). COPY 처리량(COPY 대 INSERT, PG 대비)은 아직 안 쟀다.

12. (완료, 2026-12-17) 36번 SSL/TLS. 설계는 DESIGN r36 [TLS]와 [인증과 접속]의 채널 바인딩(추천대로 정함, 2026-12-17에 docs/notes.md에서 이동). 단위 순서: 1 클라이언트 포트 TLS, 2 access.conf의 ssl/nossl 조건과 tm_stat_activity의 TLS 버전·암호, 3 SCRAM-SHA-256-PLUS 채널 바인딩(DESIGN 결정 변경이라 확인 필요).
   단위 1(완료, 8d3f725): rustls 0.23 + aws-lc-rs(ring은 0.23.48부터 deprecated: X25519MLKEM768 없음; aws-lc는 cmake 없이 glibc·musl 빌드 확인, 클린 빌드 약 1분 증가). 설정 `ssl`, `ssl_cert_file`, `ssl_key_file`(데이터 디렉터리 기준, 그룹·기타 권한 있으면 기동 거부), `ssl_min_protocol_version`(TLSv1.2 기본). 인증서·키 오류는 복구 전에 기동 실패. SSLRequest에 'S'와 핸드셰이크(`server::tls::Stream`), SSLRequest 뒤에 이미 받은 평문이 있으면 거절(CVE-2021-23214), TLS 안의 두 번째 SSLRequest는 프로토콜 오류, 종료 시 close_notify. 테스트: `server::tls::tests` 2개, `config::tests::ssl_settings`, tests/server.rs `tls_connections`(TLS 1.3·1.2, 평문 병행, 신뢰 안 하는 CA 실패, 평문 끼워 넣기 거절, 두 번째 SSLRequest), `tls_minimum_version`. 수동: OpenSSL 3.5 `s_client -starttls postgres`로 OpenSSL이 만든 RSA 인증서 검증 성공(TLS 1.3 AES-256-GCM, TLS 1.2 ECDHE-RSA-AES256-GCM), `-groups X25519MLKEM768`이면 양자 내성 하이브리드로 협상(RHEL DEFAULT 정책의 openssl은 secp384r1을 고름), 키 0644는 FATAL. ~/pg18의 psql은 OpenSSL 없이 빌드되어 libpq sslmode 확인은 못 함(PG를 --with-openssl로 다시 빌드해야 함).
   단위 2(완료): access.conf 넷째 열 `ssl`/`nossl`(PG hostssl/hostnossl, 맞지 않으면 다음 규칙), ssl = on이면 거절 메시지 끝에 `, SSL encryption`/`, no encryption`(PG와 같은 문구), ssl = off인데 ssl 규칙이 있으면 기동 시 WARNING(PG는 hba 적재 오류). 뷰 `pg_stat_ssl`(pid, ssl, version, cipher, bits; 세션마다 한 행, 평문은 ssl = f와 NULL). 암호 이름은 IANA(`TLS_AES_256_GCM_SHA384`, `TLS_ECDHE_..._WITH_...`): PG는 OpenSSL 이름(`ECDHE-RSA-AES256-GCM-SHA384`)이라 TLS 1.2에서 다름. 클라이언트 인증서 열(client_dn 등)은 없음. 테스트 `access::tests::connection_type`, tests/server.rs `tls_access_rules_and_pg_stat_ssl`, `tls_connections`에 TLS 1.2 행 확인.
   단위 3(완료, 2026-12-17): SCRAM-SHA-256-PLUS와 tls-server-end-point 채널 바인딩(DESIGN r36, 사용자 지시로 추천대로 r33의 "-PLUS 없음"을 변경). TLS 연결이면 -PLUS를 먼저 알린다. 바인딩 데이터는 기동 시 인증서 DER을 서명 알고리즘의 해시로 계산(`server::tls::end_point_hash`, 작은 DER 파서로 signatureAlgorithm OID; MD5·SHA-1은 SHA-256). RSA-PSS·EdDSA 인증서는 -PLUS를 알리지 않음(PG는 알리고 교환 중 오류). gs2 플래그 규칙은 PG(-PLUS에 `n`/`y`는 malformed, 일반 메커니즘에 `p`는 malformed, -PLUS를 알린 연결의 `y`는 negotiation error, 다른 유형은 unsupported), 바인딩 불일치는 08P01 `SCRAM channel binding check failed`(mock 교환도 바인딩을 먼저 검사). 평문 연결에서 -PLUS 선택은 `client selected an invalid SASL authentication mechanism`. 테스트: `scram::tests::channel_binding`, `tls::tests` 3개(서명 알고리즘별 해시: rcgen P-256·P-384·RSA·Ed25519, OID 표, DER 길이), tests/server.rs `scram_channel_binding`(클라이언트가 받은 인증서로 계산; 테스트 CA는 rcgen 기본 P-384라 SHA-384임을 확인). libpq 확인(2026-12-17, openssl-devel 설치 후 ~/pg18을 `--with-openssl`로 다시 빌드): psql 18.3의 `sslmode=verify-full channel_binding=require`가 RSA(SHA-256)·ECDSA P-384(SHA-384) 인증서에서 로그인, 틀린 비밀번호는 28P01, Ed25519·RSA-PSS 서명 인증서는 libpq가 "server did not offer an authentication method that supports channel binding"으로 거절하고 `prefer`는 일반 SCRAM으로 로그인, 평문 연결의 `require`는 libpq가 거절. 테스트 tests/psql.rs `psql_channel_binding`(ignored, TIDEMARK_PSQL). 발견한 한계: 키 자체가 RSA-PSS(PKCS#8 rsassaPss)면 rustls가 키를 읽지 못해 기동 실패(PG는 지원).
   같은 날 `cargo test --lib`을 taskset 없이(4 vCPU) 돌렸을 때 `replication::attach::tests::an_attached_reader_never_reads_a_page_from_its_future`가 2회 실패(attach.rs:451, reader heap 스캔 중 읽기 오류; 한 번은 단독 실행에서 24.6초 뒤). 메시지는 저장하지 못함(실수로 출력을 남기지 않음). 이후 단독 4 vCPU 1회, 2 vCPU 40회 모두 통과. TLS와 무관한 코드: 보류 목록에 추가.
   한계: RSA-PSS 키 미지원(기동 실패), 복제·witness 포트는 평문(HMAC 인증만), 인증서 재적재 없음(재시작 필요), 클라이언트 인증서 인증(clientcert, cert 방식) 없음, PG 17 direct TLS(sslnegotiation=direct) 없음, 핸드셰이크 시간 제한 없음(인증 전 연결이 스레드를 잡음: 평문 startup과 같은 한계).

13. (완료, 2026-12-17) 37번 SAVEPOINT / RELEASE / ROLLBACK TO. 설계는 DESIGN r37 [Savepoint](사용자 지시로 추천안 B: 하위 트랜잭션 xid 없이 보상 undo, r7의 "SAVEPOINT 범위 밖"을 변경). 단위 순서: 1 txn + heap, 2 sql/session(세 명령, FailedInBlock, 오류 코드, sqllogictest), 3 psql ON_ERROR_ROLLBACK·reader 재생 확인과 문서.
   단위 1(완료): `txn::Transaction`에 savepoint 스택과 undo 목록(`UndoEntry { rel, blk, slot, kind: Inserted|Deleted }`, savepoint가 있을 때만 기록), `savepoint`/`release_savepoint`/`rollback_to_savepoint`(되돌린 범위의 relation 파일은 결과와 관계없이 삭제(`drop_always`), 되돌린 DROP은 유지, 통계는 abort처럼 반영, 카탈로그 변경이 있었으면 캐시 세대 증가), 오류 `NoSavepoint`. heap: `insert_for`(writer와 카탈로그 `insert_row_checked`가 사용), `update_mvcc`·`delete_mvcc`가 성공 시 기록, `HeapFile::undo`와 WAL `UNDO` 레코드(info 7, 페이지마다 (slot, kill|revive)), `tuple::kill_inserter`(xmin = INVALID + XMIN_INVALID)·`clear_deleter`(xmax 해제, ctid 자기 자신, HOT_UPDATED 해제). `access::undo::rollback_to_savepoint`가 페이지별로 묶어 적용. 되돌린 HOT 버전은 기존 prune 규칙(어느 체인도 닿지 않는 dead heap-only)으로 바로 회수된다. 테스트: heap mvcc 4개(삽입·비HOT·HOT 갱신·삭제 되돌리기와 prune·크래시 뒤 redo, 중첩·같은 이름·RELEASE, 되돌린 삽입의 unique 검사 무시와 진행 중 크래시, 통계·카탈로그 세대), recovery 1개(파일 삭제 목록).
   단위 2(완료): sql/session. `Utility::Savepoint/Release/RollbackTo`(이름은 식별자처럼 접힘), 태그 SAVEPOINT·RELEASE·ROLLBACK. 세션 상태 `Failed(Option<Box<Transaction>>)`: 블록 안 오류 때 savepoint가 있으면 트랜잭션을 들고 실패 상태가 된다(reader의 복구 충돌이면 savepoint가 있어도 abort: 스냅샷 충돌은 ROLLBACK TO로 풀리지 않음). 실패 상태에서 ROLLBACK TO는 되돌리고 블록을 되살린다, 없는 이름은 3B001(실패 유지), 그 밖은 25P02. 블록 밖·묵시적 트랜잭션은 25P01(묵시적 트랜잭션은 롤백). 정상 블록에서 없는 이름은 3B001로 블록 실패. 되돌리기 실패는 트랜잭션 abort. 테스트 `sql::savepoint_tests` 6개, `tests/slt/savepoint.slt`(PG 18로 결과 확인). 확인한 동작 차이: 되돌린 행 버전은 xmax가 지워져 새로 오는 갱신이 바로 진행된다(PG의 subxact abort와 같은 결과, InnoDB와 다름); 되돌린 DROP의 AccessExclusive 같은 테이블 lock은 트랜잭션 끝까지 유지(PG는 해제).
   단위 3(완료): 실제 클라이언트와 복제 경로 확인. tests/psql.rs `psql_on_error_rollback`(ignored, TIDEMARK_PSQL): psql 18의 `ON_ERROR_ROLLBACK on`이 문장마다 숨은 savepoint를 두고 오류 뒤 되돌려 블록의 나머지가 커밋됨(unique·CHECK·0 나누기 오류), `off`이면 25P02 뒤 COMMIT이 ROLLBACK. tests/standby.rs `a_reader_node_follows_the_writer_on_its_directory`에 writer의 ROLLBACK TO 시나리오 추가: reader가 진행 중에 읽어 캐시한 페이지에 UNDO 레코드를 재생하고 커밋 뒤 남긴 변경만 보임(UNDO를 건너뛰면 되돌린 버전이 보이는 경우). 대기 사본은 크래시 복구와 같은 redo 함수(단위 1의 크래시 테스트). DESIGN r37은 단위 1 전에 반영됨.
   한계(DESIGN r37): ROLLBACK TO 비용이 되돌릴 변경 수에 비례(PG는 O(1)), savepoint 이후 얻은 lock은 최상위 트랜잭션 끝까지 유지(PG·Oracle은 해제, 되돌린 행을 기다리던 세션도 그때 깨어남), undo 목록 상한 없음(항목당 약 24바이트), 되돌린 버전의 인덱스 항목은 vacuum까지 남음.
   다음 추천: 테스트 `free_port()`의 ephemeral 포트 경쟁 수정(원인 미확인 표 4번, 작고 완료 조건의 신뢰가 걸림), 이어서 마지막 후보 pg_rewind.

14. (완료, 2026-12-17) 테스트 포트 할당. 원인 미확인 표 4번의 "Address already in use": `free_port()`(bind :0 후 닫기)가 ephemeral 범위의 포트를 골라, 서버가 bind하기 전에 다른 outbound 연결이 source port로 가져갈 수 있었다. `tests/common/port.rs`의 `free_port()`가 ephemeral 범위 아래(20000부터 `/proc/sys/net/ipv4/ip_local_port_range` 하한 전까지)에서 프로세스마다 pid 해시로 시작점을 정하고 원자 카운터로 같은 포트를 두 번 주지 않으며, 이미 누가 listen 중인 포트는 건너뛴다. 통합 테스트 4곳의 복사본과 bind :0 인라인 6곳(server, psql, pitr, wal::standby, cluster::node, replication::attach)을 바꿨고, 단위 테스트는 `test_util`이 같은 파일을 `#[path]`로 포함한다. WAL sender처럼 listener를 열어 둔 채 쓰는 `127.0.0.1:0`은 경쟁이 없어 그대로 둔다. 확인: 전체 `cargo test`(vCPU 0,1, -j 2) 1회 통과. 한계: 동시에 도는 다른 프로세스와는 bind 확인과 시작점 분산으로만 피한다(그 사이 경쟁은 남음).
   다음 추천: 마지막 후보 pg_rewind.

15. (완료, 2026-12-18) 38번 rewind(PG pg_rewind). 설계는 DESIGN r38 [Rewind](추천대로 정함, 2026-12-18 사용자 지시로 docs/notes.md에서 이동). 단위 순서: 1 핵심 + 로컬 소스(정상 종료한 데이터 디렉터리), 2 네트워크 소스(복제 포트, 실행 중인 새 운영 노드), 3 SETUP.md·한계 정리(필요하면 --archive로 지워진 대상 WAL 읽기).
   단위 1(완료): `backup::rewind`. 분기점은 두 history가 공유하는 가장 새 timeline에서 먼저 떠난 지점. 공통 체크포인트는 대상 control 파일의 체크포인트(분기점 뒤면 prev_lsn으로 거슬러 감, `RecordFetcher::fetch_decoded`), 대상 WAL을 그 **redo 지점**부터 끝까지 읽어 블록 참조와 Smgr CREATE를 모은다(PG는 체크포인트 레코드부터: redo~분기점 사이에 바뀐 뒤 hint만 바뀐 페이지까지 덮으려고). 파일: 대상에만 있으면 삭제, 소스에만 있거나 읽은 WAL에서 만들어졌으면 통째 복사(relfile id 재사용 대비), 그 밖은 읽은 블록 중 소스에 있는 것 + 소스 꼬리 복사, 대상이 길면 truncate. 설정·access·비밀·키 파일은 건드리지 않는다(PG는 설정까지 덮어씀). 소스 WAL은 분기 세그먼트부터 소스 끝까지와 history 파일을 복사, 대상의 갈라진 세그먼트는 남긴다(history대로 읽으면 열리지 않고, control 파일을 마지막에 쓰므로 중간 실패 뒤 다시 실행 가능). control 파일: 소스 timeline, 공통 체크포인트, 소스 next_xid/next_oid, backup_end = 소스 끝, Standby 요청, epoch 유지. 크래시한 대상도 복구 없이 받는다(WAL-before-data로 디스크에 쓰인 페이지는 모두 flush된 WAL에 있음; PG 13+는 single-user 복구를 먼저 돌림). 대상 WAL이 분기점에서 끝나면 복사 없이 Standby 요청만. CLI `tidemark rewind -D <dir> --source-dir <dir> [--archive <dir>] [--dry-run]`. 테스트: `backup::rewind::tests` 8개(크래시·정상 종료한 옛 운영 노드가 페이지 단위로 새 운영 노드와 같아짐 — Patch 복사를 끄면 실패하는 것을 확인, 대상 WAL이 지워졌으면 아무것도 바꾸지 않고 거절, dry run, 같은 timeline의 뒤처진 대상·앞선 대상, 실행 중 소스 거절, history 분기 계산, 페이지 묶기), tests/standby.rs `a_killed_old_primary_is_rewound_into_a_standby`(B 승격 뒤에도 A가 쓰고 kill -9 → rewind → A가 B의 대기 사본으로 따라가고, 승격하면 A의 분기 쓰기(행·UPDATE·테이블)는 없고 B의 것은 있음). 전체 `cargo test`(vCPU 0,1, -j 2) 통과.
   발견한 한계: 옛 운영 노드가 분기 뒤 체크포인트(정상 종료 포함)를 하면 공통 체크포인트의 WAL이 지워져 rewind가 거절된다(PG도 같아 -c restore_command가 필요; 여기는 wal_keep_size류 보존이 없어 더 자주 생김 → 단위 3의 --archive 후보). 대상 서버가 실행 중인지 확인할 방법이 없다(데이터 디렉터리 잠금 없음). 로컬 소스는 정상 종료한 디렉터리만(실행 중인 새 운영 노드는 단위 2).
   단위 2(완료): 네트워크 소스. `tidemark rewind -D <dir> --source-address host:port [--secret-file <file>]`(비밀은 기본으로 대상 tidemark.conf의 replication_secret_file; `--secret-file`은 DESIGN에 없던 세부로 추천대로 추가). 복제 포트에서 HMAC 인증(r16) 뒤 `Start` 대신 `Rewind`로 세션을 연다: 서버가 `RewindInfo`(timeline, 세그먼트 크기, next_xid, next_oid, history)를 보내고, 클라이언트 요청 하나에 답 하나 — `Hold`(분기점부터 WAL 보존, 이미 지워졌으면 거절), `Relations`(목록과 길이), `ReadRel`(디스크의 페이지, 잘린 파일은 새 길이까지), `ReadWal`(flush된 WAL만, `read_flushed`), `End`(insert 위치까지 flush한 위치). 코드: 서버 `replication::rewind`, 클라이언트 `backup::rewind::RemoteSource`, `Source` trait을 `info()`/`hold()`로 정리하고 `read_wal`이 끝 위치 뒤를 0으로 채움(복사 중 소스가 더 쓴 WAL은 대기 사본이 스트리밍으로 받음). 대상 WAL 스캔이 소스의 wal_sender_timeout보다 오래 걸릴 수 있어 첫 교환 뒤 연결을 닫고 복사 때 다시 연다(timeline이 바뀌었으면 오류, hold는 새 연결마다 다시 요청). 세션은 max_wal_senders 한 자리를 쓰고 끝나면 hold를 푼다. 테스트: `backup::rewind::tests` 2개 추가(실행 중인 새 운영 노드에서 rewind — 버퍼 풀에만 있던 페이지도 WAL로 맞춰지고 복사 뒤 쓴 행은 없음, 틀린 비밀·세그먼트 크기 거절; 체크포인트가 분기 세그먼트를 지운 소스는 아무것도 바꾸기 전에 거절), 프로토콜 roundtrip, tests/standby.rs `a_killed_old_primary_is_rewound_from_the_running_new_primary`(B가 실행 중이고 rewind 동안 단건 INSERT 100개를 받는 중에 A를 rewind → A가 대기 사본으로 따라잡고 승격하면 400행, A의 분기 쓰기 없음). 전체 `cargo test`(vCPU 0,1, -j 2) 통과.
   발견한 한계: 실행 중인 소스가 분기 뒤 체크포인트로 분기 세그먼트를 지웠으면 거절된다(PG도 소스 pg_wal에 없으면 restore_command 필요; 단위 3의 --archive 후보와 같은 문제). 소스 디스크의 페이지를 그대로 읽으므로 rewind된 노드는 `End` 위치까지 재생해야 일관된다(backup_end로 강제). 남은 단위: 3 SETUP.md·한계 정리.
   단위 3(완료): 대상 WAL을 아카이브에서 읽기와 문서. `--archive`(또는 대상의 기존 Standby 요청의 아카이브)를 공통 체크포인트 찾기와 redo 지점부터의 스캔에도 쓴다: 로컬 세그먼트가 먼저이고 없는 것만 아카이브에서 읽으며 데이터 디렉터리에 복사하지 않는다(dry run도 읽기 전용; 대기 사본이 같은 아카이브에서 복원). 코드: `WalReader::with_archive_fallback`, `backup::rewind`의 `TargetWal`(RecordFetcher 대신 WalReader로 한 레코드씩 거슬러 감), 오류 `Archive`, TargetWalMissing 메시지에 --archive 안내. DESIGN에 없던 세부라 추천대로 정하고 `docs/notes.md`에 반영 대기로 기록(DESIGN r38의 "--archive로 읽기는 이후"를 대체할 내용). 테스트: `wal::log::tests::reader_falls_back_to_the_archive_without_restoring`, `backup::rewind::tests::removed_target_wal_is_read_from_the_archive`(정상 종료로 공통 체크포인트 세그먼트가 지워진 옛 운영 노드를 아카이브로 rewind → 새 운영 노드와 같은 행; fallback을 끄면 실패함을 확인). SETUP.md 장애 전환 절을 rewind 절차·오류별 대처로 바꿈, CLI 도움말 갱신. 전체 `cargo test`(vCPU 0,1, -j 2) 통과.
   남은 한계: 소스(실행 중인 새 운영 노드)가 분기 세그먼트를 지웠으면 여전히 거절(`Hold`가 먼저 거절; 아카이브로 대신하려면 프로토콜이 "없음"을 알려야 함), (해소, 재개 지점 27번) 대상 서버 실행 여부 확인, 대상의 다른 timeline history 파일은 남음, 대상 tidemark.conf의 archive_dir은 읽지 않음(--archive로 명시).
   다음 추천: 다음 후보 4개가 끝났으므로 보류 목록에서 고른다. 추천은 원인 미확인의 정합성 의심 2건(reader 페이지 미래 읽기 테스트 실패, reader CREATE INDEX의 indcheckxmin 부재) 재현 시도, 이어서 TPC-B 동시성 3~4 vCPU 측정(VM 조치 필요 여부 확인).

16. (완료, 2026-12-18~19) 원인 미확인 정리: 정합성 의심 2건(reader CREATE INDEX — 해소, 종료 체크포인트 뒤 running-xacts 기록 — 재현 후 수정), reader 미래 읽기 테스트는 재현 안 됨(실패 시 진단 정보를 남기게 함), witness 후보 테스트 간헐 실패 수정. 자세한 것은 보류 목록.
   다음 추천: TPC-B 동시성 3~4 vCPU 측정. VM 제한(2 vCPU까지)과 충돌하므로 사용자 확인이 먼저 필요하다. 그 대신 2 vCPU 안에서 할 수 있는 것: scale 10 TPC-B 1 클라이언트 prepared 대 simple 재측정(원인 미확인 2번).

17. (완료, 2026-12-20) 원인 미확인 2번 재측정: scale 10 TPC-B 1 클라이언트에서 prepared와 simple은 차이가 없다. 서버 하나에 데이터를 한 번 넣고 두 모드를 번갈아 15초씩 쟀다(같은 순서 편향을 없애려고 앞뒤를 바꿔 가며).
   | 조건 | simple TPS (회) | prepared TPS (회) | WALSync 평균 |
   |---|---|---|---|
   | vCPU 0,1 고정 | 54.8~118.7 (6; 한 번의 54.8은 fsync 평균 13ms 구간) | 108.9~120.7 (6) | 약 4ms |
   | 고정 안 함(29·30번 측정과 같은 조건) | 93.4~119.5 (4) | 97.5~120.5 (4) | 약 4~5ms |
   | PG 18, vCPU 0,1 고정, 같은 시간대 | 89.1~101.8 (2) | 108.7~118.4 (2) | - |
   읽기: 1 클라이언트 TPC-B는 커밋 fsync(약 4ms)가 지배하고, 두 모드 차이는 측정 변동 안에 있다. 30번 측정의 simple 230 TPS(지연 4.3ms)는 fsync가 지금의 절반쯤이던 순간에 걸린 1회 값으로 보인다(같은 측정에서 PG prepared도 229). 이전 측정은 모드 순서가 고정(simple 1/4/8 다음 prepared)이라 시간에 따른 디스크 상태 변화가 모드 차이처럼 보였다. 오늘은 Tidemark와 PG가 1 클라이언트에서 같은 수준이다. 원자료: `bench/results/tpcb-c1-modes-pinned.csv`, `bench/results/tpcb-c1-modes-unpinned.csv`(열: 순번, 모드, tps, 지연 ms, 실패, WALSync 횟수·총 us, DataFileRead·Write 횟수).
   한계: 디스크 fsync 시간이 몇 분 사이에도 2~3배 흔들리는 VM이라, 1회짜리 처리량 비교는 모드·시스템을 번갈아 여러 번 재야 한다(`bench/throughput.sh`는 순서가 고정이다).
   다음 추천: TPC-B 동시성 3~4 vCPU 측정(원인 미확인 1번). VM 제한(2 vCPU까지)과 충돌하므로 사용자 확인이 먼저 필요하다. 확인 전이라면 남은 원인 미확인 중 2 vCPU 안에서 할 수 있는 것: 4~8 클라이언트 점 조회가 PG의 57~84%(vCPU 0,1 고정, 번갈아 측정부터).

18. (완료, 2026-12-20) 점 조회 4~8 클라이언트가 PG의 57~84%인 문제(원인 미확인). 서버·pgbench 모두 vCPU 0,1 고정, scale 1, 두 서버에 같은 데이터를 넣고 시스템을 번갈아 측정.
   처리량(10초씩 3회)은 VM 잡음이 너무 커서 판단에 쓸 수 없었다: 같은 조건에서 PG prepared 4 클라이언트가 7.6k~17.4k, 1 클라이언트도 예전(약 5k)의 절반 이하(1.5k~2.7k). 그래서 잡음에 덜 민감한 질의당 서버 CPU 시간으로 바꿨다: 정해진 트랜잭션 수(2만)를 돌리고 서버의 `/proc/<pid>/stat` utime+stime(+cutime+cstime: PG는 끝난 backend가 postmaster에 회수되며 더해짐)을 질의 수로 나눔. 2회.
   | 모드, 클라이언트 | Tidemark us/질의 | PG us/질의 | 벽시계 Tidemark / PG (초) |
   |---|---|---|---|
   | simple, 1 | 156~170 | 142~148 | 11.2~13.1 / 10.7~11.4 |
   | prepared, 1 | 103 | 84~89 | 9.8 / 8.6~9.0 |
   | simple, 8 | 171~197 | 193~194 | 4.6~5.8 / 5.2~5.6 |
   | prepared, 8 | 103~112 | 111~113 | 3.7 / 4.1~4.4 |
   (이 시간대 VM은 전반적으로 느려 절대값은 예전 측정의 약 2배다. 비교는 같은 시간대 교대 측정끼리만.)
   읽기: 질의당 CPU는 1 클라이언트에서 Tidemark가 PG보다 5~20% 많고, 8 클라이언트에서는 같거나 적다. 2 vCPU 안에서는 8 클라이언트 prepared가 PG보다 오히려 빨리 끝난다. 즉 29·30번의 4~8 클라이언트 격차(4 vCPU, 고정 안 함)는 질의당 비용이 아니라 CPU가 2개를 넘을 때의 확장성(경합) 문제로 보이며, TPC-B 동시성(원인 미확인 1번)과 같은 질문으로 모인다. 1 클라이언트의 5~20%는 작은 차이로 남긴다(perf로 볼 후보).
   다음 추천: 남은 원인 미확인 두 건(TPC-B 동시성, 점 조회 확장성)은 모두 3~4 vCPU 측정이 있어야 진전된다. VM 제한(2 vCPU까지)과 충돌하므로 사용자 확인이 필요하다. 제안: 서버 vCPU 0~2, pgbench vCPU 3 고정, 1회 10초 이내, 전체 5분 이내, perf record(서버만) 포함, trap으로 정리.

19. (완료, 2026-12-22, 사용자 승인으로 4 vCPU) 원인 미확인 1번(TPC-B 동시성)과 점 조회 확장성. scale 10, prepared, 10초씩, Tidemark와 PG를 번갈아 2회.
   | 조건 | TPC-B c=8 Tidemark / PG | 점 조회 c=8 Tidemark / PG | 점 조회 서버 CPU us/질의 |
   |---|---|---|---|
   | 서버 vCPU 0~2, pgbench vCPU 3 | 273, 326 / 258, 329 | 3625, 3494 / 3498, 3574 (pgbench 1 vCPU가 병목) | 165~174 / 171~173 |
   | 고정 안 함(29·30번과 같은 조건) | 391, 299 / 222, 404 | 13277, 11079 / 28053, 28747 | 92~111 / 61~64 |
   (VM이 전반적으로 느린 시간대라 절대값은 예전보다 낮다. 한 번은 10초 실행이 47초 걸렸다: 타이머 지연.)
   읽기: **TPC-B 동시성 격차(예전 8 클라이언트 PG의 약 1/3)는 재현되지 않는다.** 원인 미확인 1번은 HOT 갱신(2026-12-16) 뒤로 해소된 것으로 본다(예전 측정은 HOT 전). 1 클라이언트도 76~87로 PG와 같음. 남은 차이는 점 조회: 4 vCPU를 서버와 pgbench가 같이 쓸 때 Tidemark의 질의당 CPU가 PG의 약 1.6배.
   perf(frame pointer 빌드 `RUSTFLAGS="-C force-frame-pointers=yes" CARGO_TARGET_DIR=target/fp`, 사용자 공간만; perf_event_paranoid=2): `SlottedPage::open` 11%(페이지를 열 때마다 line pointer 전부 검사; B-tree leaf는 수백 개), 그 루프의 `StorageError` drop 4.4%. 잠금 대기 함수(`lock_contended`)는 상위에 없다: 경합보다 질의당 비용이었다.
   수정(storage): release 빌드의 `SlottedPage::open`은 헤더만 검사하고 line pointer 전체 검사는 debug 빌드(테스트)에서만 한다. 디스크에서 읽은 페이지는 체크섬이 지키고, 페이지 밖을 가리키는 line pointer는 항목을 읽을 때 slice 경계 검사에서 멈춘다(PG의 PageGetItemId도 검사하지 않음). 테스트 `open_rejects_corrupt_line_pointers`는 debug 전용.
   효과(점 조회 c=8, 고정 안 함, 이전·이후 바이너리와 PG를 번갈아 3회): 서버 CPU 112~135 → 95~105 us/질의, TPS 8.8k~11.2k → 9.9k~12.3k (같은 시간대 PG 10.3k~19.2k, 61~121 us/질의로 흔들림).
   다음 프로파일 상위: prepared 실행마다의 계획 작업 약 20%(`optimize_bound` 11%, `instantiate` 4.4%, Bound·Plan clone), malloc/free 약 15%, 버퍼 pin 3.5%. 계획 작업은 DESIGN r34("항상 custom plan")를 바꿔야 해서 `docs/notes.md` "결정 필요: prepared 문장의 실행 계획 재사용"으로 올렸다.
   원자료: 이 표와 로그만(스크립트는 세션 임시 디렉터리).

20. (완료, 2026-12-22, 사용자 지시로 추천안 B, DESIGN r39) prepared 문장의 generic plan. 바인딩과 최적화를 한 번 하고 `Expr::Param`이 남은 물리 계획을 캐시한다. 플래너가 값을 보는 곳은 인덱스 key 범위뿐이라, `$n`을 상관 서브쿼리의 외부 파라미터처럼 "실행 때 아는 값"으로 다룬다: 인덱스는 최적화 때 고르고, 실행마다 파라미터를 값으로 바꾼 뒤(`params::instantiate`, 이제 제자리 치환) 범위를 정한다(`planner::bind_all_index_bounds`, 서브쿼리 계획 포함). 문장마다 custom/generic을 판별할 필요가 없어 노트의 판별 위험은 생기지 않았다. 테스트 `sql::prepared_tests::the_generic_plan_keeps_the_index_and_bounds_it_per_execution`.
   효과(scale 1 점 조회 prepared, 서버·pgbench vCPU 0,1 고정, 2만 질의, 이전·이후 바이너리 교대 3회, 질의당 서버 CPU us):
   | 클라이언트 | 이전 | 이후 |
   |---|---|---|
   | 1 | 108~136 | 109.5~110 |
   | 8 | 108~118.5 | 103~105 |
   읽기: 8 클라이언트에서 약 5~10% 감소, 1 클라이언트는 이전 쪽 변동이 커서 차이를 말할 수 없다. 노트의 기대(15~20%)보다 작다: 남은 계획 작업은 캐시된 계획의 clone(Bound·Plan 전체)과 치환·범위 계산이다. 다음 후보: 계획을 clone하지 않고 실행(파라미터 배열을 실행 환경으로 넘겨 `Expr::Param`을 실행 때 평가)하면 clone 몫(perf에서 약 5.7%)이 더 줄 것으로 추정. malloc/free(약 15%)가 다음 큰 몫.
   같은 날 전체 `cargo test` 1회(-j 2, vCPU 0,1)에서 `tests/crash.rs`의 `kill9_recovery`가 "worker made no progress"(209행)로 실패했다: worker 프로세스가 `tree.insert(..).unwrap()`(104행)에서 panic(메시지는 출력을 걸러서 잃음). 이 경로는 SQL 계층을 타지 않는다. 이후 crash 단독 26회와 전체 1회 통과. 원인 미확인(원인 미확인 표 4번에 추가할 것). 다음에 보이면 전체 출력을 저장한다.

21. (완료, 2026-12-22) 20번에서 본 `kill9_recovery` "worker made no progress" 재현 시도. vCPU 0,1에 세 인스턴스 동시 8분 323회, 전체 `cargo test`(-j 2) 3회 모두 통과: 재현 안 됨. 코드 확인: 이 경로(`SingleModeFlush`)는 flush를 미루지 않으므로 `Exhausted`는 32 frame이 연속으로 pin·읽기 중이어야 하고, worker의 동시 pin은 10개 아래라 후보가 약하다. 분할 미완료는 insert가 마무리한다. 디스크 부족도 아님(전체 테스트 중 최소 여유 2.39G). 원인 후보를 못 찾았다.
   수정(tests): 실패가 스스로 설명되게 했다. worker의 stderr를 파일로 받고, ACK가 없으면 worker를 정리한 뒤 round, 종료 상태, worker stderr 끝 40줄을 실패 메시지에 넣는다(예전에는 inherit라 출력을 거르면 잃었다). 주입한 panic으로 확인.
   다음 추천: 이 테스트가 다시 실패하면 메시지로 원인을 본다. 그 전까지 남은 원인 미확인 중 다음은 점 조회 질의당 CPU(20번 다음 후보: 계획 clone 없이 실행, malloc/free).

22. (완료, 2026-12-22) 점 조회 질의당 CPU: 실행마다의 계획 준비(`params::instantiate`) 비용 줄이기. 먼저 generic plan 뒤의 프로파일을 다시 쟀다(frame pointer 빌드, scale 1 점 조회 prepared 8 클라이언트, 서버 vCPU 0, pgbench vCPU 1, perf 10초): `instantiate` 10.5%(Bound clone 4.4%, 인덱스 범위 재계산 `bind_index_bounds` 6.3%, 그 안의 `choose_index` 3.7%), `IndexScan::new` 12.7%(B-tree 탐색, `BTree::meta` 3.1%), 할당기(malloc/free 계열) 약 20%, pgwire Bind 해석 5.9%.
   수정(sql): Plan의 `Scan`/`IndexScan`의 table·index와 Bound(Insert/Update/Delete)·CopyTarget의 table을 `Arc<RelationInfo>`/`Arc<IndexInfo>`로 바꿔, 계획 clone에서 컬럼 정의(이름 String)를 복사하지 않게 했다. `choose_index`는 필터를 clone해 쪼개지 않고 참조로 쪼개며(`conjunct_refs`, `Cond`는 값을 빌림), 고른 IndexInfo 대신 후보 안의 위치를 돌려준다(실행마다의 IndexInfo clone 없음).
   효과(perf 비중, 같은 조건): `instantiate` 10.5% → 9.1%, Bound clone 4.4% → 3.0%, `bind_index_bounds` 6.3% → 4.5%. 이전·이후 바이너리 교대 3회의 질의당 서버 CPU는 109/106/72 → 98/97/108 us로 VM 변동이 효과보다 크다(3회차는 반대).
   읽기: clone 몫은 줄었지만 이 방식(실행마다 계획을 복사하고 값을 넣음)으로 남은 몫은 약 9%이고, 실행기도 operator를 만들 때 식을 다시 clone한다. 계획을 아예 복사하지 않으려면 파라미터를 실행 환경으로 넘기고 index 범위를 scan을 열 때 계산하는 구조(PG의 runtime key)가 필요하다: `Expr::eval`의 문맥과 `run_subplans`의 계획 내 결과 저장을 바꾸는 큰 변경이라 효과(최대 약 9%) 대비 뒤로 둔다.
   다음 추천: 더 싼 몫부터. (a) `BTree::meta`(3.1%): 점 조회마다 meta 페이지를 pin해 root를 읽는다. root를 캐시하고 root가 바뀌면(분할) 다시 읽기(PG는 relcache `rd_amcache`에 metapage 사본). (b) `IndexScan::new`가 범위의 TID를 Vec으로 모두 모은 뒤 heap을 읽는다: 점 조회는 1개라 작지만 할당이 생김. (c) 할당기 약 20%: 큰 몫이지만 여러 곳에 흩어져 있어 호출자별 분해가 먼저.

23. (완료, 2026-12-22) 점 조회 질의당 CPU, 22번의 다음 추천 (a)~(c). 단위 4개.
   - `e87d350` btree: 루트 블록 힌트(`RootHint`, PG의 relcache `rd_amcache`). `IndexInfo.root`(카탈로그 캐시 항목이라 세션들이 공유)에 두고, 인덱스 스캔·인덱스 유지·RI가 `IndexInfo::open_tree`로 연다(페이지 안 읽음). 하강은 힌트 블록이 아직 ROOT 플래그를 가지면 거기서 시작하고, 아니면(루트 분할, 삭제 후 재사용) metapage를 다시 읽는다. 전에는 `BTree::open`과 하강에서 metapage를 두 번 pin했다. 테스트 `a_shared_root_hint_follows_root_splits_and_survives_bad_values`.
   - `8d385f4` sql: 실행마다의 할당 축소. 할당기 몫을 DWARF 콜그래프(`perf record --call-graph dwarf`)로 호출자별로 나눠 보니 한 곳에 몰리지 않았다(전체 18%: Conn::run 1.4%, 파라미터 값 복사 1.2%, Session::run_in 1.1%, pgwire Bind 해석 약 1.9%, 잠금 관리자 약 1.2%, 식 순회 Vec 약 1% 등). 고친 것: `Expr::children_mut`(Vec 생성)을 `try_for_each_child_mut`로, 타입 미지정 텍스트 파라미터를 복사하지 않고 그 자리에서 해석(`params::cast_param`), TID만 쓰는 인덱스 스캔이 항목마다 키를 복사하지 않음(`BTree::scan_tids`), 스캔 하한 clone 제거, IndexScan의 중복 검사 집합은 두 번째 행부터 만듦(`SeenTids`). Halloween 안전을 위해 TID를 먼저 모으는 동작은 유지.
   - `c9fc299` lock: 트랜잭션 종료(`release_all`)가 전역 mutex 아래에서 잠금 표 전체를 retain으로 훑었다(세션·키 잠금이 많을수록 커지는 비용). 소유자별 태그 목록(`Table::owned`, PG의 LOCALLOCK)을 같은 mutex 안에 두고 자기 잠금만 방문한다. 잠금마다의 holders HashMap(해시와 할당)을 짧은 Vec로 바꿨다. 테스트 `release_all_visits_only_the_owners_locks_and_forgets_failed_waits`.
   - `ca04759` tests: `a_closed_connection_drops_the_standby_from_the_candidates`가 전체 `cargo test`(-j 2) 1회에서 다시 실패했다(358행, 후보가 []: 설정 중 VM이 idle 한도 400ms보다 오래 멈춰 b·c 모두 끊김). lease를 1초(idle 2초)로 늘렸다(단독 3회 통과). 더 긴 멈춤에는 여전히 걸릴 수 있다.
   효과(scale 1 점 조회 prepared, 서버 vCPU 0, pgbench vCPU 1, 2만 질의, 03e8735와 교대 3회, 질의당 서버 CPU us):
   | 클라이언트 | 이전 | 이후 |
   |---|---|---|
   | 1 | 120.5~142 | 93.5~106.5 |
   | 8 | 60.5~83.5 | 60~82 |
   TPC-B scale 1 c=4(8초): 이전 130~134, 이후 133~148 TPS.
   읽기: 1 클라이언트에서 약 15~25% 감소(세 번 모두 이후가 낮음). 8 클라이언트와 TPC-B는 회차 간 변동(약 ±20%)이 커서 차이를 말할 수 없다. 잠금 해제 개선은 잠금 표가 클 때(많은 세션, 키 잠금) 효과가 나므로 이 측정으로는 보이지 않는다.
   다음 후보: pgwire Bind 해석과 `Conn::run`의 할당(외부 crate 경계, 약 3%), 계획을 clone하지 않는 실행(22번 읽기: 최대 약 9%), 관계 잠금의 fast path(PG처럼 약한 관계 잠금은 공유 표를 거치지 않음: 동시성이 높을 때의 전역 mutex 경합). 4 vCPU 점 조회 재측정으로 PG 대비 격차를 다시 볼 것.

24. (완료, 2026-12-22) 원인 미확인 6번(수동 승격 약 1초)과 7번(WAL 양). 단위 4개.
   - `51fcf82` wal: 기동과 승격의 시간을 로그로 남긴다. 기동은 "redo done at X: N records (B bytes of WAL from R) in A ms, P pages written in F ms, timeline switch in S ms, end-of-recovery checkpoint in C ms"(PG의 "redo done ... elapsed"와 같은 용도, `Engine::start_stats`). 대기 사본은 승격 때의 마지막 재생과 restartpoint마다 쓴 페이지 수·시간. `bench/failover.sh`에 `KEEP=1`(마지막 회차의 디렉터리와 로그를 남김).
   - 승격 분해(bench/failover.sh tm-manual, scale 1 TPC-B 4 클라이언트 부하 중 kill -9, vCPU 0,1, 1회씩 여러 번): kill→promote 요청 감지 약 120ms(CLI 기동, 100ms 파일 확인), 마지막 restartpoint(약 330페이지 쓰기+fsync) 305~510ms, 기동 경로에서 같은 WAL 2.5~2.9MB 다시 재생 147~310ms, 같은 페이지 다시 쓰기 287~374ms, 새 timeline(16MB 세그먼트 복사) 124~351ms, 종료 체크포인트 136~200ms, ready→첫 쓰기 약 110ms. 이날 합계 1.6~2.0초(29번 측정 0.92~1.12초보다 길다: 이날 VM 디스크의 동기 쓰기가 약 10ms).
     종료 체크포인트 안을 임시 계측으로 나누니 체크포인트 자체는 7ms이고 나머지는 엔진 버퍼 풀 생성(`BufferPool::new`) 121~164ms였다: 128MB를 프레임마다 정렬 할당하고 0으로 채웠다(Rust `alloc_zeroed`는 4096 정렬이면 할당 뒤 memset). 재생용 풀도 같아 승격 한 번에 두 번, 모든 기동에 한 번 든다.
   - `5b3d4b8` buffer: 프레임을 익명 mmap 하나(`storage::PageArena`)에서 나눠 쓴다(커널이 처음 쓸 때 0 페이지를 줌; PG 공유 메모리와 같음. 메모리가 사용한 만큼만 잡히는 것도 같음). 각 프레임 버퍼(`ArenaBuf`)가 arena의 `Arc`를 들고 있어 안전하다. wal: `fork_segment`가 이전 timeline 세그먼트를 분기 지점까지만 읽는다. 효과: 재생 150~310 → 43ms, 종료 체크포인트(풀 생성 포함) 136~200 → 23~26ms, 승격 1.6~2.0 → 1.43~1.46초(1회 1.89초는 세그먼트 복사가 604ms로 튄 VM 변동). 크래시 복구 A/B(변경 전 e9e7b8e와, scale 10 6,000 트랜잭션): 10.35초 대 10.38초로 회귀 없음.
     남은 시간(restartpoint와 기동 경로가 같은 페이지를 두 번 쓰고 같은 WAL을 두 번 재생)은 DESIGN r22 승격 절차를 바꿔야 줄어든다: 선택지 A 유지, B 승격 때 restartpoint와 페이지 쓰기 생략, C B + fast promotion. 사용자 지시로 B 다음 C(25번, DESIGN r40).
   - `f2195b8` wal: `tidemark walstats -D <dir> [--start X/Y] [--end X/Y]`(PG `pg_waldump --stats=record`): 종류별 레코드 수, 바이트, full page image 수·바이트(구멍 제외). `bench/recovery.sh`에 `WALSTATS=1`(kill -9 뒤 재기동 전에 그 실행의 WAL을 두 시스템 모두 분해해 `bench/results/walstats-*.txt`), `KEEP=1`.
   - WAL 양 재측정(scale 10, 4 클라이언트 × 5,000 TPC-B, 체크포인트 막음, vCPU 0,1, 1회): Tidemark 81.5MB, PG 75.0MB(pg_waldump 합계; LSN 차이 75.6MB) → **+8.6%**(HOT 전 13~40%). 둘 다 86%가 full page image.
     | | Tidemark | PG |
     |---|---|---|
     | full page image | 70.2MB (8,842개) | 64.6MB (PG는 대부분 FPI_FOR_HINT, 체크섬 켬) |
     | 그 밖의 레코드 | 11.4MB | 10.4MB |
     | non-HOT UPDATE / HOT UPDATE | 10,059 / 49,941 | 6,632 / 53,494 |
     | 평균 크기 HOT UPDATE / INSERT / COMMIT | 105 / 105 / 49B | 72 / 80 / 34B |
     읽기: 남은 차이의 대부분은 non-HOT 갱신(accounts)이 더 많아 image를 남기는 페이지와 인덱스 레코드가 더 많은 것이다(PG는 페이지 접근 시 prune이 있고 튜플이 작아 같은 페이지에 들어갈 여지가 더 있음). 나머지는 레코드 헤더 32B(PG 24B)와 64비트 xid 튜플 헤더 35B(PG 23B). 줄일 후보: fillfactor, 페이지 접근 시 prune, wal_compression.
   - 새로 본 것: 크래시 복구가 PG보다 느리다(2만 트랜잭션 13.8초 대 5.4초; 29번에서는 비슷했다). 새 로그로 보면 재생은 0.54초이고 끝의 페이지 쓰기(6,352페이지 9.6초, 한 페이지에 약 1.5ms)가 92%다. Tidemark는 O_DIRECT로 한 페이지씩 동기 쓰기, PG는 OS 캐시에 쓰고 fsync한다. 후보: 끝의 페이지 쓰기를 블록 순서로 정렬해 연속 블록을 묶어 쓰거나 여러 스레드로 쓰기(DESIGN 변경 없이 가능할 것).
   원자료: `bench/results/recovery-hot.csv`, `walstats-hot-*.txt`, `recovery-ab-*.csv`(A/B). 승격 회차 수치는 이 절에만 있다.
   다음 추천: (1) 승격 결정(notes)을 받으면 B → C(25번에서 완료). (2) 복구 끝의 페이지 쓰기 묶기(복구 시간, 승격의 페이지 쓰기에도 효과). (3) 점 조회 4 vCPU 재측정.

25. (완료, 2026-12-22, 사용자 지시로 추천안 B 다음 C, DESIGN r40) 승격을 빠르게. 단위 3개.
   - `ebd4b4b` wal(B): 승격 때 restartpoint와 재생한 페이지 쓰기를 하지 않는다. restartpoint는 마지막으로 재생한 체크포인트 레코드까지만 control 파일을 옮기므로 기동은 어차피 그 redo부터 다시 재생했다. 이제 재생한 페이지는 버리고(WAL은 로컬에 flush됨) 기동이 control 파일의 체크포인트부터 재생한다. 테스트 `promotion_ends_on_a_new_timeline`에 승격 뒤 control 체크포인트가 그대로인지 단언(예전 코드에서는 실패).
   - `9c1e69b` wal(C-1): 모든 기동이 재생에 쓴 버퍼 풀을 그대로 엔진의 풀로 쓴다(`BufferPool::with_control`, 그 뒤 WAL을 붙임). 재생 뒤 모든 페이지를 쓰고 같은 크기의 풀을 다시 만들던 것을 없앴다. 아카이브 복구는 넘기기 전에 일관 지점(backup_end)을 재생 끝으로 한 번 옮긴다(예전에는 페이지 쓰기마다 옮김): 종료 체크포인트가 control 파일보다 먼저 페이지를 쓰기 때문.
   - wal(C-2) fast promotion: 대기 사본의 승격으로 같은 프로세스에서 시작한 아카이브 복구(`StartOptions::promote`, `main`이 승격 뒤 기동에만 줌)는 새 timeline을 만든 뒤 running-xacts와 END_OF_RECOVERY 레코드(Xlog info 5, main = 새·이전 timeline)를 쓰고 flush한 다음 control 파일을 한 번 쓴다(새 timeline, 요청 삭제, backup_end 지움, InProduction; checkpoint/redo는 옛 값). 체크포인트는 `Engine::request_checkpoint`로 checkpointer에 맡긴다(50ms 안에 실행). 그 전에 크래시하면 크래시 복구가 옛 체크포인트부터 history를 따라 재생한다. 재기동의 End 요청, restore, 크래시 복구, reader 승격은 종래대로 종료 체크포인트. walstats에 이름 추가. 테스트 `a_fast_promotion_ends_recovery_without_a_checkpoint`(control 체크포인트 그대로, 새 timeline에 END_OF_RECOVERY 하나, 쓰기 뒤 체크포인트 전 크래시 → 크래시 복구로 380행 모두, 새 체크포인트), `background::tests::checkpoint_on_request`. 전체 `cargo test`(vCPU 0,1, -j 2) 통과(프로세스 승격·rewind·fencing 통합 테스트도 이 경로).
   효과(bench/failover.sh tm-manual, 24번과 같은 조건, 3회): **1.43~1.46초 → 0.47~0.59초**. 같은 시간대 PG 수동 승격 0.53초, 5.44초(2회째는 29번에서도 본 PG 이상값). 남은 몫: promote 요청 감지와 CLI 확인 주기(각 100ms), 재생 29~78ms, 세그먼트 복사 76~140ms, end-of-recovery 14~23ms, 그 밖에 control·history 열기 약 60ms.
   다음 추천: (1) 크래시 복구 끝의 페이지 쓰기 묶기(24번에서 발견, 복구 시간의 92%). (2) 점 조회 4 vCPU 재측정. (3) promote 요청을 100ms 파일 확인 대신 즉시 전달(남은 승격 시간의 몫이 이제 큼).

26. (완료, 2026-12-22) 25번의 다음 추천 (1)·(3). (2) 점 조회 4 vCPU 재측정은 VM 제한(모든 vCPU 부하) 때문에 사용자 지시로 나중에.
   - `6d097ce` buffer: 대량 flush(체크포인트, 복구 끝의 종료 체크포인트, `flush_relation`)가 frame 순서로 페이지마다 O_DIRECT 쓰기 한 번을 했다. 더러운 페이지를 (relation, block) 순으로 정렬하고 연속 블록을 최대 16페이지(128KB, PG `io_combine_limit` 기본값)씩 한 번에 쓴다(`DiskManager::write_pages`, 페이지마다 체크섬). 미룬(deferred) 페이지와 사이가 빈 블록에서 묶음이 끊긴다. 쓰기 실패면 묶음 전체를 다시 dirty로. PG checkpointer도 정렬하지만 묶기는 OS 페이지 캐시에 맡긴다(direct I/O라 직접 함). bgwriter와 victim 쓰기는 그대로 한 페이지씩. 테스트 `bulk_flush_writes_sorted_runs_of_consecutive_blocks`, `failed_bulk_write_keeps_the_run_dirty_and_unpinned`.
     효과(bench/recovery.sh scale 10, 4 클라이언트 × 5,000, vCPU 0,1, 직전 커밋 d5ad181과 1회씩): 크래시 복구 **13.7초 → 5.2초**(24번의 PG 5.4초). 로그: 재생 0.85~0.92초로 같고, 종료 체크포인트(9,145~9,150페이지) 12.7초 → 4.2초. 남은 쓰기는 accounts의 흩어진 블록이라 묶음이 짧다: 더 줄이려면 여러 스레드로 동시에 쓰기(이번에는 안 함).
   - `a838e95` wal: promote 파일 확인과 `tidemark promote`의 완료 확인 주기 100ms → 10ms(`PROMOTE_POLL`). DESIGN 878행 "100ms마다"와 달라 `docs/notes.md`에 추천대로 정한 항목으로 기록(DESIGN 반영 대기). PG는 pid 파일로 신호를 보내지만 여기는 pid 파일·데이터 디렉터리 잠금이 없다.
     효과(bench/failover.sh tm-manual, vCPU 0,1, 이전·이후 바이너리 교대 2회): 이전 0.64·0.42초, 이후 0.41·0.75초. 회차 간 변동(약 ±0.2초)이 기대 효과(약 0.1초)보다 커서 차이를 말할 수 없다. 남은 몫은 25번대로 세그먼트 복사와 재생.
   다음 추천: (1) (27번에서 완료) 데이터 디렉터리 잠금(pid 파일): rewind·promote가 대상 서버 실행 여부를 확인하지 못하는 한계(38번)와 promote 신호 전달을 함께 푼다. DESIGN에 없는 결정이라 먼저 설계 확인. (2) 복구 끝 페이지 쓰기 병렬화(효과 측정 뒤 판단). (3) 점 조회 4 vCPU 재측정(사용자가 정할 때).

27. (완료, 2026-12-22) 26번의 다음 추천 (1) 데이터 디렉터리 잠금. DESIGN에 없는 결정이라 설계를 먼저 제시하고 사용자 동의("추천대로")로 진행, `docs/notes.md` "Data directory lock"에 기록(DESIGN 반영 대기). 단위 3개.
   - `edb4f15` server: `server::pidfile`. `<dir>/tidemark.pid`에 flock 배타 잠금(std `File::try_lock`, unsafe 없음)을 프로세스 수명 동안 쥐고 pid·역할·포트·시작 시각을 적는다. 잠금이 기준이고 내용은 메시지용, 파일은 지우지 않는다. 확인은 공유 잠금으로 하고 파일을 만들지 않는다.
   - `6877c92` main: `tidemark server`(writer, 대기 사본)가 맨 먼저 잠근다: 같은 디렉터리의 두 번째 서버는 "a server (pid N, server) is running on data directory"로 끝난다. reader는 공유 디렉터리를 잠그지 않고(실제 공유 스토리지에서는 노드 사이에 flock이 없고 fencing이 기준), 승격한 reader는 잠글 수 있으면 잠그고 아니면 경고. 그래서 한 호스트에서는 다시 띄운 옛 writer를 witness보다 잠금이 먼저 거절한다(`tests/fencing.rs` 단언 변경, witness 거절은 다른 테스트가 계속 다룸).
   - `8bb5bdd` main: restore·rewind·make-standby는 대상이 잠겨 있으면 거절하고 작업 중 잠금을 쥔다(rewind --dry-run은 확인만). rewind는 실행 중인 소스 디렉터리를 거절하고 `--source-address`를 안내. promote는 서버가 없으면 60초 기다리지 않고 바로 실패. 테스트 `tests/server.rs` `binary_initdb_server_and_sigterm`(두 번째 서버, 도구 5개, 서버 없는 promote), `tests/standby.rs` 단언 변경(실행 중인 primary·standby의 make-standby가 잠금으로 거절).
   전체 `cargo test`(vCPU 0,1, -j 2, --test-threads=2) 651개 통과.
   PG와 비교: postmaster.pid는 pid 생존과 공유 메모리 키로 판단해 pid 재사용에 속을 수 있고 남은 파일 정리가 필요하다. flock은 프로세스가 죽으면 커널이 푼다. Oracle `lk<SID>`와 같은 방식. 둘 다 네트워크 파일시스템의 여러 호스트 사이에서는 쓸 수 없다.
   promote 신호 전달은 하지 않았다: 신호 처리기는 플래그만 세울 수 있어 10ms 확인과 차이가 없다.
   다음 추천: (1) 복구 끝 페이지 쓰기 병렬화(효과 측정 뒤 판단). (2) 점 조회 4 vCPU 재측정(사용자가 정할 때). (3) 대기 사본이 writer epoch를 보지 않는 한계(38번)나 sd_notify 같은 운영 항목.

28. (완료, 2026-12-22) 27번의 다음 추천 (1) 복구 끝 페이지 쓰기 병렬화. 단위 2개. `docs/notes.md` "Parallel bulk flush"에 추천대로 정한 항목으로 기록.
   - 측정 먼저(Python O_DIRECT 스크립트, 200MB 파일에 흩어진 8kB 쓰기 4,000번, vCPU 0,1): 1 스레드 1.20ms/페이지, 2 스레드 0.81, 4 스레드 0.53, 8 스레드 0.47(마지막 1 스레드 반복 1.20). 장치가 동시 쓰기를 겹쳐 처리한다.
   - `17b5390` buffer: 더러운 페이지 256개 이상인 대량 flush(체크포인트, 종료 체크포인트, `flush_relation`)는 정렬한 목록을 4조각으로 나눠 scoped 스레드로 쓴다(`FLUSH_WORKERS`, `PARALLEL_MIN_PAGES`). 자르는 위치는 연속 블록을 넘겨서 묶음 쓰기가 갈라지지 않는다. 실패한 묶음은 조각마다 dirty로 남고 모두 끝난 뒤 첫 오류를 돌려준다. 테스트 `a_large_bulk_flush_writes_in_parallel_without_splitting_runs`(쓰기 횟수 = 묶음 수, 실패 시 모두 dirty·unpin), `split_at_runs_keeps_runs_whole`.
   - 효과(bench/recovery.sh scale 10, 4 클라이언트 × 5,000, vCPU 0,1, 직전 커밋과 교대 각 3회, 결과 `bench/results/recovery-par-*.csv`):
     | | 이전 (8d54082) | 이후 |
     |---|---|---|
     | 복구 시간 | 5.64 / 4.32 / 5.81초 | 3.71 / 3.25 / 4.26초 |
     | 종료 체크포인트(약 9,150페이지) | 4.47 / 3.23 / 4.48초 | 2.59 / 2.13 / 2.86초 |
     | 재생 | 0.96~1.17초 | 0.98~1.29초 |
     읽기: 체크포인트 약 1.6배(쓰기만의 2.3배보다 작다: 연속 블록 묶음과 fsync는 그대로). 같은 조건 PG 5.4초(24번)보다 빠르다. 남은 몫은 재생 약 1초와 쓰기.
   - 하지 않은 것: 분산 체크포인트(PG의 checkpoint_completion_target). 평상시 체크포인트도 더 짧고 굵게 쓴다.
   전체 `cargo test`(vCPU 0,1, -j 2) 653개 통과.
   다음 추천: (1) 점 조회 4 vCPU 재측정(사용자가 정할 때). (2) 대기 사본이 writer epoch를 보지 않는 한계(38번). (3) sd_notify(Type=notify) 같은 운영 항목. (4) 체크포인트 분산 쓰기(평상시 지연 영향 측정 뒤).

29. (2026-12-23) 새 VM으로 이전(Rocky 9.9, VirtualBox, 4 vCPU, 메모리 11GB, 디스크 35GB; 작업 폴더 `~/work/tidemark`). 코드 변경 없음.
   - 확인: 빌드, clippy, fmt 통과. 전체 `cargo test`(테스트 파일별로 나눠 병렬 실행) 653개 중 652개 통과. PG 18.3을 `~/pg18`에 빌드하고 실제 psql 테스트 3개 통과.
   - 실패: `tests/fencing.rs`에서 `a_primary_writes_only_under_the_witness_lease`(376행), 재실행에서 `a_frozen_writer_on_shared_storage_is_left_by_its_readers_and_aborts`(1049행)가 각각 1회 "connection closed". 첫 실패 무렵 dmesg에 52초 멈춤("Long readout interval"), 재실행 중 10ms sleep이 최대 3.76초 늦음(lease 2초). 이 VM도 타이머가 늦어 lease가 만료된 것으로 추정. 첫 테스트는 단독 3회 통과, `TIDEMARK_TEST_TIME_SCALE=5`로 fencing 7개 모두 통과했지만 그때는 지연도 최대 0.88초로 작아 확정은 아니다.
   - 2026-12-22 17:00에 예약한 4 vCPU 측정은 실행되지 않았다: 이전 VM의 디스크가 가득 차 atd가 출력 파일을 만들지 못했다. 결과 없음. 새 VM에서 2026-12-23 12:30으로 다시 예약(`docs/notes.md` "Unattended 4-vCPU run").

30. (완료, 2026-12-23) 운영 기능 묶음. 단위 5개. 추천대로 정한 설계는 사용자 승인으로 DESIGN r41 [운영 기능]에 반영했다.
   - `fdf137d` `pg_terminate_backend(pid)`: idle, 실행 중, 잠금 대기, TLS 세션을 모두 끊는다(FATAL 57P01, 트랜잭션 롤백, 잠금 해제). 권한은 pg_cancel_backend와 같다.
   - `0974657` `idle_in_transaction_session_timeout`(기본 0): 트랜잭션을 연 채 노는 세션을 FATAL 25P03으로 끊는다.
   - `30daacd` sd_notify: 복구가 끝나고 포트가 열린 뒤 READY, 종료 시 STOPPING. unit은 Type=notify.
   - `32d203c` SIGHUP reload: 설정 파일과 TLS 인증서를 다시 읽는다. 오류가 있으면 아무것도 바꾸지 않고, 재시작이 필요한 설정은 로그로 알린다. 열린 세션도 SET하지 않은 값은 따라온다.
   - `47b938f` `pg_reload_conf()`와 뷰 `tm_settings`(현재 값, 기본값, reload/restart, 재시작 대기 여부).
   - `369f565` 테스트 수정: `catalog::tests::a_lock_waiter_reads_the_definition_committed_before_it`가 전체 실행 중 1회 실패했다. 50ms sleep 안에 다른 스레드가 첫 조회를 마친다는 가정 때문(제품 문제 아님). 잠금 대기 상태를 확인하고 진행하게 고쳤다.
   각 단위에서 전체 테스트(vCPU 0,1; fencing은 `TIDEMARK_TEST_TIME_SCALE=5`), clippy, fmt 통과. 마지막 단위 666개.
   남은 한계: 읽지 않는 클라이언트에 쓰느라 막힌 세션은 쓰기가 끝나야 종료된다. replication_mode, 포트, 메모리 설정은 재시작이 필요하다. 대기 사본은 승격이나 재시작 때 설정을 다시 읽는다.
   다음 추천: (1) 12:30 4 vCPU 측정 결과 검토(29번). (2) 대기 사본이 writer epoch를 보지 않는 한계(38번). (3) GRANT(테이블 권한). (4) 체크포인트 분산 쓰기.

31. (완료, 2026-12-23) 후속 묶음. 단위 4개(DESIGN r41 반영 포함). 설계는 사용자 지시로 DESIGN r43에 반영.
   - `232e78f` 30번의 설계를 DESIGN r41 [운영 기능]으로 옮김.
   - `07c0cfb` `SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE ...`: 행을 모두 계산한 뒤 신호를 보내므로 ORDER BY/LIMIT이 대상을 정하고, 질의가 실패하면 아무도 끊기지 않는다.
   - `d147849` 대기 사본이 지난 epoch의 운영 노드를 떠난다(WAL의 EPOCH 레코드와 witness 응답으로 앎). 얼어 있는 운영 노드도 wal_receiver_timeout을 기다리지 않고 떠난다. 프로세스 테스트: `a_standby_leaves_a_frozen_writer_for_the_promoted_reader`.
   - `6b0562b` `checkpoint_completion_target`(기본 0.9): 체크포인트의 페이지 쓰기를 간격에 나눠서 한다.
     측정(TPC-B scale 10, 클라이언트 2, vCPU 2개, max_wal_size=24MB로 체크포인트를 자주 돌림, 30초씩 2회): p99.9 98.5/68.2 → 49.4/46.3 ms, 최대 189.8/109.5 → 66.9/65.0 ms, TPS 169/192 → 183/194(차이 없음으로 본다). 회차가 적어 방향만 참고. 기본값(256MB)의 장시간 측정은 하지 않았다.
   - `e4cc6c6` 테스트 수정: `a_frozen_reader_left_behind_never_goes_back`가 전체 실행 중 1회 실패했다. reader가 제외된 뒤 sender가 WAL 보존을 놓기까지의 틈을 테스트가 기다리지 않았다(제품 문제 아님, 재현 713회 0번).
   전체 테스트 672개, clippy, fmt 통과.
   다음 추천: (1) 12:30 4 vCPU 측정 결과 검토(29번). (2) GRANT(테이블 권한, 설계 필요). (3) 기본 설정에서 PG와 지연 분포(p99, 최대) 비교.

32. (완료, 2026-12-23) GRANT(테이블 권한). 단위 5개, 설계는 사용자 승인 뒤 DESIGN r42 [테이블 권한]에 반영.
   - `2ecf903` catalog: `sys_class.relowner`, 시스템 테이블 `sys_privilege`((테이블, 받은 역할)마다 한 행), 역할 lock. 소유한 테이블이나 받은 권한이 있는 역할은 DROP ROLE이 거절한다(2BP01). **control 파일 버전 3: 이전 데이터 디렉터리는 열리지 않는다(initdb 다시).**
   - `2ad0c52` sql: GRANT/REVOKE(테이블 목록, ALL TABLES IN SCHEMA public, PUBLIC), `ALTER TABLE ... OWNER TO`. 테이블은 만든 사용자가 소유한다.
   - `cbc112b` sql: 바인딩 때 권한 검사. superuser가 아닌 사용자는 이제 남의 테이블에 접근하려면 권한이 필요하다. prepared 계획은 GRANT/REVOKE/ALTER ROLE 뒤 다시 바인딩되며 검사된다.
   - `6ad7b2c` sql: DROP TABLE, CREATE/DROP INDEX는 소유자만, VACUUM은 남의 테이블을 경고와 함께 건너뛴다.
   - `55c7bcf` sql: 뷰 `tm_privileges`, `tm_tables.owner`.
   단위마다 전체 테스트(vCPU 0,1; fencing은 `TIDEMARK_TEST_TIME_SCALE=5`), clippy, fmt 통과. 마지막 단위 683개. 실제 psql(PG 18) 테스트 3개 통과. 이전 바이너리로 만든 디렉터리가 버전 오류로 거절되는 것도 확인했다.
   권한 검사가 점 조회 성능에 주는 영향은 재지 않았다(prepared는 캐시된 계획이라 추가 비용이 없을 것으로 보고, simple 질의는 문장마다 캐시 조회 1~2번이 늘었다).
   남은 한계: 컬럼 권한, WITH GRANT OPTION, 역할 멤버십, REASSIGN/DROP OWNED, CREATE TABLE 권한 구분(모든 사용자가 만들 수 있음) 없음. 카탈로그 업그레이드 경로 없음.
   다음 추천: (1) 12:30 4 vCPU 측정 결과 검토(29번; 측정 바이너리는 GRANT 이전 커밋 `024d4e4`). (2) 기본 설정에서 PG와 지연 분포(p99, 최대) 비교. (3) simple 질의에서 권한 검사 비용 확인.

33. (완료, 2026-12-23) 12:30 4 vCPU 측정(29번) 결과 검토와 테스트 실패 2개 수정. 원자료 `bench/results/overnight-20261223/`(측정 커밋 `024d4e4`, GRANT 이전).
   - VM이 측정 내내 멈췄다: 5초 heartbeat의 8초 넘는 틈이 71번, 최대 401초, dmesg에 RCU stall. timeout으로 빠진 측정이 PG 36개 중 12개, Tidemark 1개. 절대값과 비율은 방향만 참고한다. 멈추는 원인은 모른다(VirtualBox 호스트 의심, 확인 안 함).
   - 점 조회 TPS(천, 성공한 회차의 범위. 괄호는 성공 회차 수, 없으면 3회 모두):
     | scale, 모드 | c=1 Tidemark / PG | c=4 Tidemark / PG | c=8 Tidemark / PG |
     |---|---|---|---|
     | 1 simple | 12.6~14.9 / 11.0~12.7 | 34.9~41.6 / 23.9~49.4 (2) | 9.6~11.1 / 15.5~30.1 (2) |
     | 1 prepared | 21.0~26.3 / 21.3 (1) | 24.6~40.6 / 84.2 (1) | 18.1~20.1 / 41.3~52.8 |
     | 10 simple | 10.1~12.2 / 10.2~10.5 | 34.7~36.7 / 없음 (0) | 11.0~11.6 / 25.5~29.5 |
     | 10 prepared | 20.8~22.1 (2) / 18.1~19.1 (2) | 33.9~46.5 / 43.6~96.0 (2) | 17.7~18.8 / 44.2~50.8 (2) |
     읽기: 1 클라이언트는 PG와 같거나 조금 빠르다. **8 클라이언트에서 Tidemark의 TPS가 4 클라이언트보다 떨어진다**(prepared 약 절반, simple 약 1/3)는 것이 모든 회차에서 같았고, PG의 약 40% 수준이다. prepared 8 클라이언트의 질의당 서버 CPU는 58~64us로 PG(46~128us)와 비슷해, 19번의 "경합이 아니라 비용"과 달리 대기나 경합이 의심된다. 원인은 조사하지 않았다.
   - 테스트 실패 2개의 원인은 VM 멈춤이었다(제품 문제 아님):
     `an_attached_reader_never_reads_a_page_from_its_future`(반복 33회 중 23회, 전체 2회 모두 실패): 멈춤이 연결 timeout 5초를 넘겨 reader가 끊기고, 슬롯이 없으므로 WAL 보존이 풀려 체크포인트가 필요한 세그먼트를 지웠다. 반복의 실패 로그 23개 모두에 timeout 끊김이 있고 시각이 멈춤의 끝과 맞는다. 이전 바이너리를 SIGSTOP으로 7초 멈춰 재현했고, 수정 뒤 같은 조건에서 통과했다. 2026-12-16의 실패 2회도 같은 원인으로 추정(메시지가 없어 확인 불가).
     `the_keeper_renews_reports_sync_standbys_and_gives_up_a_lost_lease`(전체 2회 모두 실패): 멈춤이 witness의 idle 한도(lease × 2 + margin)를 넘겨 b의 연결이 끊겼다. 지연을 넣어 같은 EOF를 재현했다(SIGSTOP으로는 재현되지 않음).
   - 수정(테스트만): reader 테스트는 연결 timeout과 flush 대기를 900초로. keeper 테스트는 둘로 나눔: 긴 lease(900초)로 sync 목록 보고, 짧은 lease(300ms)로 갱신·만료·승격·회수. 갱신 사이에 lease가 한순간도 비지 않는다는 단언은 멈춤과 구분할 수 없어 없앴다.
   전체 테스트 684개(vCPU 0,1; fencing은 `TIDEMARK_TEST_TIME_SCALE=5`), clippy, fmt 통과. 4 vCPU 반복은 다시 하지 않았다.
   다음 추천: (1) 8 클라이언트 점 조회 TPS 하락의 원인(2 vCPU 안에서 클라이언트 수를 늘려 대기 이벤트와 잠금 확인부터). (2) 기본 설정에서 PG와 지연 분포(p99, 최대) 비교. (3) simple 질의에서 권한 검사 비용 확인.

34. (완료, 2026-12-23) SQL 기능 10단위와 8 클라이언트 점 조회 조사. 설계는 사용자 지시로 DESIGN r43에 반영.
   - 단위 1: 8 클라이언트 점 조회 하락(33번)의 원인 조사. `bench/client_cost.sh`(질의당 CPU를 서버·pgbench·irq로 나눔). vCPU 0,1에서 짧게 측정해 변동이 크다: Tidemark c8은 pgbench `-j8`에서 약 6~9천 TPS, `-j2`에서 약 1.1~2.8만. PG도 같이 떨어진다(각각 약 7~9천, 0.9~2.3만). 잠금 futex 대기는 스레드 표본의 3~6%뿐이고, 스레드를 재우고 깨우는 irq 시간이 질의당 100~200us로 대부분이다. 결론: 2 vCPU에서는 전역 잠금이 아니라 VM의 스레드 깨우기 비용이며 클라이언트 스레드 수에 달렸다. 4 vCPU에서 PG의 약 40%였던 격차가 전부 이것인지는 확인하지 않았다.
   - 단위 2·3: 문자열·수학·날짜 함수(`sql/funcs.rs`; replace, substring, trim, position, lpad, split_part, floor, ceil, power, greatest, concat, extract, date_trunc 등). numeric의 sqrt/power/exp/ln/log는 0A000.
   - 단위 4: 집계 `FILTER`, `string_agg`(ORDER BY·DISTINCT 포함), `bool_and`/`bool_or`/`every`.
   - 단위 5: `INTERSECT`/`EXCEPT` [ALL] (해시, `Plan::SetOp`).
   - 단위 6: `RETURNING`(INSERT·UPDATE·DELETE). 커밋은 5와 하나(`15a3259`).
   - 단위 7·8: `ON CONFLICT DO NOTHING` / `DO UPDATE`(대상은 컬럼 목록 또는 제약 이름).
   - 단위 9: `SELECT ... FOR UPDATE [OF t] [NOWAIT | SKIP LOCKED]`(`sql/lock_rows.rs`). 테이블 하나만.
   - 단위 10: `TRUNCATE [CASCADE]`. relfilenode가 oid와 달라지는 첫 경우.
   검증: PG 18과 같은 문장을 실행해 비교하고 그 답을 `sql/func_tests.rs`에 고정. 세션 간 동작은 `sql/lock_tests.rs`. 커밋된 TRUNCATE와 열린 TRUNCATE를 두고 `kill -9` 뒤 복구 확인.
   찾아서 고친 버그:
     (a) savepoint(37번) 이후: unique 검사, FK 부모·자식 검사, Read Committed 재확인(`latest_version`)이 복사한 튜플 헤더로 판정했다. 그 사이 상대가 ROLLBACK TO로 그 버전을 되돌리고 커밋하면, 없는 행을 있다고(또는 있는 행을 지워졌다고) 볼 수 있었다. 동시 upsert 테스트의 "tuple not found"로 발견. 이제 페이지 latch 안에서 판정한다(`HeapFile::visit_chain`).
     (b) `wal_receiver_timeout = 0`인 대기 사본이 멈춘 옛 운영 노드에 다시 붙으면 첫 응답을 끝없이 기다렸다. 첫 keepalive까지는 10초로 제한. 전체 테스트에서 `a_standby_leaves_a_frozen_writer_for_the_promoted_reader`가 1회 실패해 코드를 읽다 발견했다. 증상은 맞지만 그 실패의 로그에 대기 사본 쪽이 없어 같은 원인인지는 확정하지 못했다(반복 16회 재현 안 됨). 이제 실패하면 모든 노드의 로그를 출력한다.
     (c) VACUUM과 FK 검사가 테이블 잠금을 기다린 뒤 옛 파일 번호를 쓰던 것(TRUNCATE가 생겨 드러남).
   남은 한계: FOR UPDATE는 PRIMARY KEY나 NOT NULL unique 인덱스가 있는 테이블 하나만(조인, FOR SHARE, UNION 뒤 없음). ON CONFLICT 대상의 표현식 없음(WHERE는 37번에서 해소). WITH 안의 DML 없음. UPDATE/DELETE에 더해진 검사의 비용은 측정하지 않았다.
   전체 테스트 702개(vCPU 0,1; fencing은 `TIDEMARK_TEST_TIME_SCALE=5`), clippy, fmt 통과.
   다음 추천: (1) 윈도 함수(row_number, rank, lag/lead, sum over), (2) ALTER TABLE ADD/DROP COLUMN·CONSTRAINT, (3) 시퀀스와 SERIAL/IDENTITY, (4) 기본 설정에서 PG와 지연 분포 비교.

35. (완료, 2026-12-29) SQL 기능 10단위: 윈도 함수, ALTER TABLE, 시퀀스. 설계는 사용자 지시로 DESIGN r43에 반영. **데이터 디렉터리 형식 4: initdb를 다시 해야 한다.**
   - 단위 1~4: 윈도 함수. `row_number`, `rank`, `dense_rank`, 집계 `OVER`(FILTER 포함), `lag`/`lead`/`first_value`/`last_value`/`nth_value`/`ntile`/`percent_rank`/`cume_dist`, `WINDOW w AS`, `ROWS` 프레임.
   - 단위 5~8: `ALTER TABLE` RENAME TO/COLUMN, SET·DROP DEFAULT, SET·DROP NOT NULL, ADD·DROP COLUMN, ADD·DROP CONSTRAINT(CHECK, UNIQUE, PRIMARY KEY, FOREIGN KEY; 기존 행 검사).
   - 단위 9: `CREATE`/`DROP SEQUENCE`, `nextval`, `currval`, `lastval`, `setval`, `GRANT ... ON SEQUENCE`, 뷰 `tm_sequences`. 새 WAL rmgr `Sequence`, 새 카탈로그 `sys_sequence`.
   - 단위 10: `SERIAL`/`BIGSERIAL`, `GENERATED {ALWAYS | BY DEFAULT} AS IDENTITY`, `OVERRIDING`, `TRUNCATE ... RESTART IDENTITY`, `ALTER COLUMN ... ADD GENERATED`. 시퀀스는 컬럼·테이블과 함께 지워지고 소유자도 따라간다.
   검증: PG 18의 답을 고정한 비교 테스트(`window_tests.rs`, `alter_tests.rs`, `sequence_tests.rs`). 실제 서버에 ALTER TABLE과 `nextval`을 걸어 두고 `kill -9`와 복구를 42회 반복(2회 실행, 확인된 ALTER 문장 46개, 시퀀스 값 752개): 컬럼은 마지막 ALTER의 앞 또는 뒤 상태였고 행 수는 그대로였으며, 시퀀스 값은 되풀이되지 않았다. 제약은 따로 40회 반복(ADD/DROP CONSTRAINT 352개): 복구 뒤 통째로 있거나 없었고, 있으면 위반 행을 거절했다. 프로세스 종료만 본 것이고 전원 차단은 시험하지 않았다.
   동작이 바뀐 것: 중복 행 위의 CREATE UNIQUE INDEX는 이제 PG 문구(`could not create unique index`, 23505)로 실패한다.
   테스트 수정: `statement_timeout_and_pg_sleep`이 전체 테스트 중 1회 실패했다. timeout까지 여유가 40ms뿐이었고 단독 69회는 모두 통과했다. 부하 중 지연으로 추정하고(실패 순간의 지연은 재지 못함) 여유를 900ms로 넓혔다. `concurrent_user_changes`도 1회 실패했다. 둘째 스레드가 50ms 안에 시작한다고 가정한 테스트였다(80ms 늦추면 같은 값으로 실패, 대기를 확인하고 진행하면 365회 모두 통과). 같은 방식의 테스트 5곳이 이제 잠금 대기가 보일 때까지 기다린다.
   남은 한계: 윈도 입력은 전부 메모리, 시작이 움직이는 프레임은 행마다 다시 계산. RANGE offset·GROUPS·EXCLUDE 없음. 기본값 있는 ADD COLUMN과 DROP COLUMN은 테이블을 다시 쓰고, 그보다 오래된 Snapshot Isolation 트랜잭션은 빈 테이블을 본다(DROP COLUMN은 PG와 다름). NOT VALID 없음(ALTER SEQUENCE, OWNED BY, smallserial은 36번, ALTER COLUMN TYPE은 37번에서 해소). 시퀀스 함수를 부르는 CTE는 한 번만 참조할 수 있다.
   전체 테스트 728개(vCPU 0,1; fencing은 `TIDEMARK_TEST_TIME_SCALE=5`), clippy, fmt 통과.
   다음 추천: (1) pg_catalog/information_schema 일부와 `pg_get_serial_sequence`(도구·ORM 접속), (2) 기본 설정에서 PG와 지연 분포 비교, (3) RIGHT/FULL JOIN과 USING, (4) ALTER COLUMN TYPE.

36. (완료, 2026-12-29) 빨리 끝나는 SQL 기능 10단위. 세부 규칙은 DESIGN r44([조인과 IN 목록], [데이터 타입]). 데이터 디렉터리 형식은 그대로다.
   - 조인: `RIGHT`/`FULL JOIN`, `USING`, `NATURAL`, 괄호로 묶은 조인. FULL JOIN은 어떤 조건이든 된다(PG는 merge·hash가 안 되는 조건을 거절).
   - `IN (상수, ...)`이 인덱스를 쓴다(값마다 범위 하나, 인덱스마다 목록 하나). 정수 컬럼은 더 넓은 정수와 비교해도 인덱스를 쓴다.
   - 타입: `SMALLINT`/`SMALLSERIAL`, `DATE`(`date ± 정수`, `date - date`, `current_date`), `TIMESTAMPTZ`(UTC 고정, 입력의 `+09`·`Z` 등을 변환), `UUID`(`gen_random_uuid()`), `BYTEA`(hex·escape 입력, `encode`/`decode`, `||`, `substring`). 모두 인덱스 키, 바이너리 프로토콜, COPY 텍스트에서 쓸 수 있다.
   - `ALTER SEQUENCE`(RESTART와 CREATE의 모든 옵션, `OWNED BY`)와 `CREATE SEQUENCE ... OWNED BY`. 트랜잭션을 롤백하면 되돌아간다.
   - `SET LOCAL`(savepoint 롤백 포함), `SHOW ALL`.
   검증: PG 18.3의 답을 고정한 비교 테스트(`join_tests.rs`, `type_tests.rs`, `sequence_tests.rs`); 뺀 문장은 PG와 다른 것뿐이다(아래 한계). 부하·크래시 반복은 따로 하지 않았다.
   원인 미확인: 전체 검사 중 `commits_wait_for_the_standby_as_the_replication_mode_asks`가 1회 실패했다(얼린 대기 사본을 기다려야 할 커밋이 sync_timeout보다 일찍 끝남, tests/standby.rs). `kill -STOP`이 스레드가 다 멈추기 전에 돌아오는 것은 측정했다(771회 중 765회, 최대 44ms). 그러나 같은 상황을 124회 반복해도 이른 커밋은 없어서 이것이 원인인지는 모른다. 테스트는 이제 다 멈춘 것을 확인하고 진행하며, 실패하면 두 서버의 로그를 출력한다.
   남은 한계: `date`·`timestamp`의 infinity, `today` 같은 입력, 시간대 이름(UTC·GMT 제외), `12:00 PM`·`1200` 같은 시각 표기, `AT TIME ZONE`, interval 없음. `uuid`의 min/max 없음(PG 18도 없음). bytea와 정수의 변환, bytea의 LIKE·string_agg·reverse 없음. 배열 없음. `ALTER SEQUENCE`의 RENAME·OWNER TO·SET 없음.
   전체 테스트 744개(vCPU 0,1; fencing은 `TIDEMARK_TEST_TIME_SCALE=5`), clippy, fmt 통과.
   다음 추천(묶음 2, 37번에서 완료): CHAR(n), ALTER COLUMN TYPE, CREATE/DROP VIEW, 인덱스 DESC, 부분 인덱스, VALID UNTIL·접속 수 제한, TRUNCATE 권한, pg_stat_replication에서 reader 구분, GitHub Actions CI.

37. (완료, 2026-12-29) SQL·운영 기능 10단위. 설계는 DESIGN r44. **데이터 디렉터리 형식 5: initdb를 다시 해야 한다.**
   - 단위 1 `CHAR(n)`. 단위 2 `ALTER COLUMN TYPE`(`USING` 포함). 단위 3 뷰(`CREATE [OR REPLACE] VIEW`, `DROP VIEW [CASCADE]`, `tm_views`)와 `DROP TABLE ... CASCADE`.
   - 단위 4 인덱스 `DESC`·`NULLS FIRST/LAST`. 단위 5 부분 인덱스와 `ON CONFLICT (...) WHERE ...`.
   - 단위 6 `VALID UNTIL`, `CONNECTION LIMIT`. 단위 7 `TRUNCATE` 권한. 단위 8 `pg_stat_replication.role`(standby, reader). 단위 9 GitHub Actions CI. 단위 10 `now()`류가 `timestamptz`(`LOCALTIMESTAMP`만 `timestamp`).
   함께 고친 것: `smallint` 컬럼과 `int`·`bigint` 컬럼 사이의 외래 키가 거절되던 것(36번에서 smallint를 넣을 때 빠뜨림).
   검증: PG 18.3의 답을 고정한 비교 테스트(`type_tests.rs`, `alter_tests.rs`, `view_tests.rs`, `index_tests.rs`). DESC는 정렬 조합 16가지에서 조건 13개의 결과가 순차 스캔과 같은지 본다. 부하·크래시 반복과 성능 측정은 하지 않았다.
   남은 한계:
   - (해소, 38번) 플래너가 인덱스 순서로 정렬을 대신하지 않는다.
   - 부분 인덱스는 질의에 조건이 그대로 있을 때만 쓴다(함의는 모른다). 표현식 인덱스 없음.
   - 뷰는 읽기 전용이고, 뷰가 쓰는 테이블·컬럼의 이름은 바꿀 수 없다. 뷰의 소유자 변경 없음.
   - `ALTER COLUMN TYPE`의 PG와 다른 점은 DESIGN [ALTER TABLE]. `to_char` 없음.
   - 접속 한도는 노드마다 따로 센다.
   전체 테스트 762개(vCPU 0,1; `TIDEMARK_TEST_TIME_SCALE=5`), clippy, fmt 통과.
   다음 추천: (1) 인덱스 순서로 `ORDER BY`·`LIMIT` 처리, (2) pg_catalog/information_schema 일부(도구·ORM 접속), (3) 기본 설정에서 PG와 지연 분포(p99) 비교, (4) 4 vCPU 8 클라이언트 점 조회 격차의 원인.

38. (완료, 2026-12-29) 인덱스 순서 활용 10단위. 설계와 규칙은 DESIGN r45 [인덱스 순서](언제 쓸지는 사용자가 A안으로 결정). 데이터 디렉터리 형식은 그대로다.
   - 스캔: B+Tree 역방향 스캔(`ScanCursor`), 인덱스 스캔이 leaf 하나씩 읽어 LIMIT이 차면 멈춤.
   - 플래너: 인덱스 순서(정·역방향, 등호로 고정된 컬럼 제외)로 `ORDER BY`의 정렬 생략, `IS NOT NULL` 범위, GROUP BY 없는 `min`/`max`.
   - 실행기: LIMIT 아래 정렬은 LIMIT + OFFSET개만 남김(top-N). EXPLAIN에 `Index Scan Backward`, `Top-N`.
   막은 함정: HOT 체인 위에 만든 인덱스는 옛 키의 항목으로도 새 버전에 이르므로, 정렬만 빼면 행이 옛 키의 자리에 나온다. 순서에 기대는 스캔은 행의 키를 다시 확인한다(`order_tests.rs`의 `a_row_comes_at_the_place_of_its_own_key`; 확인을 빼면 실패하는 것도 봄).
   검증: 인덱스 순서 16가지 × ORDER BY 16가지 × LIMIT 3가지와 조건 12가지가 인덱스 없는 테이블의 정렬과 같은지, PG 18.3의 답 35개, 역방향 스캔의 모델 비교와 동시 삽입·split·페이지 삭제. `kill -9` 24회(약 1분): 36~38번 기능(ALTER TYPE, 뷰 교체, DESC·부분 인덱스 재생성, VACUUM)을 걸어 두고 죽인 뒤 확인된 행 1460개가 모두 있었고 인덱스 순서의 결과가 테이블과 같았다. 프로세스 종료만 본 것이고 전원 차단은 시험하지 않았다.
   측정(vCPU 0,1; `docs/BENCHMARK.md` 6절): 최신 20건 307 → 0.32 ms, min/max 105 → 0.31 ms(PG 0.74, 0.71). 점 조회는 퇴보 없음(scale 1 평균 11,966 → 12,196 TPS, scale 10 번갈아 6회 1,253 → 1,511).
   테스트 수정: `lease_then_failover_over_tcp`가 다른 빌드와 겹쳐 돈 전체 테스트에서 1회 실패(witness가 연결을 끊은 EOF; 단독 88회 통과). lease 200 ms라 0.5초 멈추면 idle 한도에 걸린다. 멈춤 때문으로 추정하고(그 순간의 지연은 재지 못함) lease를 1초로 늘렸다.
   남은 한계: LIMIT 없는 `ORDER BY 인덱스 컬럼`은 전체 스캔과 정렬. 조인 위의 정렬, GROUP BY, DISTINCT에는 인덱스 순서를 쓰지 않는다. 큰 OFFSET도 인덱스를 따라간다.
   전체 테스트 771개(vCPU 0,1; `TIDEMARK_TEST_TIME_SCALE=5`), clippy, fmt 통과.
   다음 추천: (1) 행 처리 비용: 많은 행을 읽는 질의가 PG보다 7~9배 느리다(전체 스캔 top-N 163 대 23.5 ms, 인덱스로 1만 행 16.5 대 1.8 ms). 행마다의 `Vec` 할당과 모든 컬럼 해석이 의심되지만 프로파일은 하지 않았다. (2) pg_catalog/information_schema 일부(도구·ORM 접속), (3) 4 vCPU 8 클라이언트 점 조회 격차의 원인.

39. (완료, 2026-12-29) 행 처리 비용 줄이기. 실행 모델은 그대로 Volcano(행 단위)이고 데이터 형식도 그대로다. 설계는 DESIGN r46 [행 처리].
   원인(perf): 행마다의 할당·해제, 쓰지 않는 컬럼까지 해석(`count(*)`도 모든 컬럼을 만들었다), 값 복제, 그룹이 하나여도 하던 SipHash, 비교마다 키 `Vec`을 따라가는 정렬.
   - 스캔: 위 연산자가 읽는 컬럼만 해석하고, 조건의 컬럼을 먼저 해석해 떨어지는 행은 거기서 끝낸다. 보이는 튜플은 페이지 단위로 재사용 버퍼에 복사한다.
   - 연산자: `next_into`(행 버퍼 재사용), `next_if`(top-N이 남길 행만 나머지 컬럼을 해석), `skip`(OFFSET).
   - 식: 컬럼과 상수를 빌려서 비교(`eval_ref`, `truth`). LIKE는 바이트 단위, 최악 시간이 두 길이의 곱(전에는 `%`가 여럿이면 지수적).
   - `KeySet`: GROUP BY, DISTINCT, 집합 연산, hash join, 집계 DISTINCT가 함께 쓰는 해시 테이블. 정수의 sum·avg는 128비트 정수로 더한다.
   - 정렬: 첫 키의 앞 8바이트를 옆에 둔 행 번호를 정렬한다.
   - 인덱스 스캔: 같은 heap 페이지를 가리키는 연속 엔트리를 한 번에 읽는다(1개부터 두 배씩, 최대 64개).
   측정: 14개 질의가 1.6~8.2배 빨라져 PG 직렬의 0.4~2.7배(`docs/BENCHMARK.md` 7절).
   검증: LIKE는 정의와, `KeySet`은 `HashMap`과, 정렬은 표준 안정 정렬과, 부분 해석은 전체 해석과 무작위 비교. 여러 HOT 체인을 묶어 읽은 결과가 하나씩 읽은 결과와 같은지, OFFSET·LIMIT 조합. 읽기 경로만 바꿨으므로 크래시 반복은 하지 않았다.
   남은 한계: 버퍼 풀에 없는 테이블의 전체 스캔은 한 페이지씩 읽는다(미리 읽기 없음). 인덱스로 많은 행을 읽으면 아직 PG의 약 2.6배. 병렬 질의 없음. 쓰지 않는 컬럼의 손상된 값은 그 질의에서 드러나지 않는다(PG도 같다).
   전체 테스트 781개(vCPU 0,1; `TIDEMARK_TEST_TIME_SCALE=5`), clippy, fmt 통과.
   다음: `pg_catalog`/`information_schema` 1차 범위(사용자가 별도 작업으로 정함). 그 뒤 후보: 순차 스캔 미리 읽기, 4 vCPU 8 클라이언트 점 조회 격차.

40. (완료, 2026-12-29) `pg_catalog`/`information_schema` 1차 범위. 설계는 DESIGN r46 [pg_catalog와 information_schema].
   - 정규식 `~ ~* !~ !~*`(자체 엔진), `OPERATOR(pg_catalog.~)`, `COLLATE`(C 계열만).
   - 배열 보조 기능(배열은 텍스트): `= ANY`, `<> ALL`, `ARRAY[...]`, `ARRAY(SELECT ...)`, 첨자, `||`, array_to_string 등. FROM의 generate_series와 unnest.
   - pg_catalog 뷰 32개와 함수(format_type, pg_get_indexdef, pg_get_constraintdef 등), `regclass`·`regtype`·`regnamespace`, 스키마 한정 이름.
   - information_schema 뷰 12개: 소유하거나 권한이 있는 relation만 보인다.
   검증: 같은 DDL을 PG 18과 Tidemark에 넣고 psql 명령 35개의 출력과 information_schema 11개 뷰를 비교(남은 차이는 아래 한계와 서버 자체의 차이). 정규식은 무작위 6,000쌍을 PG와 비교해 판정이 모두 같음(역참조가 든 틀린 패턴 7개는 오류 코드만 다름). 실물 psql 테스트 `psql_describe` 추가.
   남은 한계: 배열·oid 타입 없음. array_agg, current_setting, pg_settings, has_table_privilege, `ANY`의 `=` 외 연산자(`<> ALL` 제외) 없음. `\df`는 비어 있음. `\d+`에 NOT NULL 제약 이름 없음, 기본값·CHECK·뷰 정의는 입력한 그대로. constraint_column_usage에 CHECK의 컬럼 없음. LATERAL 함수 인자 없음. JDBC·GUI 도구는 실물로 확인하지 않았다.
   성능: 점 조회(simple, 1 클라이언트)의 트랜잭션당 서버 CPU는 전 97.5, 후 94.6 µs로 차이를 볼 수 없다(회차 편차가 더 큼).
   전체 테스트 795개(vCPU 0,1; `TIDEMARK_TEST_TIME_SCALE=5`), 실물 psql 테스트 4개, clippy, fmt 통과.
   다음 추천: (1) 순차 스캔 미리 읽기(재기동 뒤 첫 전체 스캔이 느림), (2) JDBC·psycopg·GUI 도구 실물 확인과 빠진 함수, (3) 4 vCPU 8 클라이언트 점 조회 격차.
41. (완료, 2026-12-29) 순차 읽기 미리 읽기. 설계 메모는 `docs/notes.md`(DESIGN 반영 전). 데이터 디렉터리 형식은 그대로다.
   - 순서대로 읽는 작업(순차 스캔, VACUUM, CREATE INDEX, 외래 키 검사)이 앞의 페이지를 1, 2, 4 … 64개(512KB)씩 요청 하나로 읽는다. 별도 스레드 없음. 미리 읽기가 고정하는 프레임은 풀의 1/8까지, 깨진 페이지는 실제로 읽을 때 보고한다. reader 노드도 같다.
   - relation 파일은 64KB부터 지금 크기만큼(최대 4MB) 미리 공간을 잡는다(`fallocate(KEEP_SIZE)`, 파일 길이는 그대로). 전에는 25MB 테이블이 807조각이라 큰 읽기가 여러 요청으로 쪼개졌다.
   - 측정(`bench/cold.sh`, 20만 행 25MB, 재기동 직후): `docs/BENCHMARK.md` 8절. count(*) 약 2.6초 → 0.16~0.28초(OS 캐시를 비운 PG 0.24~0.26초), VACUUM 2.6~3.6초 → 0.22초, CREATE INDEX 4.0~4.5초 → 1.7~1.9초.
   남은 한계: CREATE INDEX는 PG(0.34초)의 5배 이상. 남은 시간은 읽기가 아니라 삽입과 8KB씩 늘리는 쓰기로 보인다(프로파일 안 함). 큰 스캔이 버퍼 풀을 밀어낸다(PG의 ring buffer 없음).
42. (완료, 2026-12-29) 실제 드라이버 확인과 빠진 기능. 대상: psycopg 3.2.9, psycopg2, asyncpg 0.30, SQLAlchemy 2.0.41, pgjdbc.
   - 세션: READ ONLY 트랜잭션, `SET SESSION CHARACTERISTICS`, `default_transaction_read_only`, DEALLOCATE, DISCARD, 실패한 블록을 확장 프로토콜로 끝내기(JDBC·asyncpg의 ROLLBACK).
   - 확장 프로토콜의 오류를 Sync를 기다리지 않고 바로 보낸다. 전에는 Flush만 보내고 기다리는 클라이언트(asyncpg)가 오류마다 멈췄다.
   - 매개변수: Describe가 문장에서 추론한 타입을 알려 주고 그 타입의 binary 값을 받는다. binary 배열 매개변수.
   - SQL: `schema.table.column`, current_setting, pg_settings, to_regtype·to_regnamespace, pg_is_in_recovery, array_agg, select 목록의 집합 반환 함수(generate_series, unnest, generate_subscripts, `_pg_expandarray`), 비트 연산 `& | #`.
   동작 확인: psycopg 3·psycopg2의 기본 기능(COPY, pipeline 포함), SQLAlchemy의 create_all·DML·drop_all과 테이블·외래 키·PK·CHECK 조회, asyncpg의 접속·매개변수·executemany, JDBC의 prepared·batch·savepoint·fetchSize·COPY와 DatabaseMetaData 대부분(getTables, getColumns, getPrimaryKeys, getIndexInfo, 외래 키).
   남은 한계:
   - **JDBC는 JVM 시간대가 UTC가 아니면 접속하지 못한다**(`-Duser.timezone=UTC` 필요). TimeZone은 UTC로 고정이라는 결정 때문이며 결정이 필요하다.
   - **배열·json 타입이 없어** asyncpg의 배열 매개변수와 SQLAlchemy의 get_columns·get_indexes·reflect가 안 된다. 배열이 text로 가므로 드라이버가 목록으로 받지 못한다. 결정이 필요하다.
   - 없음: DECLARE CURSOR(psycopg의 named cursor), set_config, has_table_privilege, txid_current, to_char, pg_advisory_lock, LISTEN, pg_get_serial_sequence, JDBC의 getTypeInfo·getSQLKeywords·수정 가능한 ResultSet.
   - Django와 GUI 도구(DBeaver 등)는 확인하지 않았다.
   전체 테스트 815개(vCPU 0,1; `TIDEMARK_TEST_TIME_SCALE=5`), 실물 psql 테스트 4개, clippy, fmt 통과.
   다음 추천: (1) TimeZone과 배열 타입 결정, (2) DECLARE CURSOR·set_config·has_table_privilege·to_char·advisory lock, (3) 4 vCPU 8 클라이언트 점 조회 격차.

43. (완료, 2026-12-31) 시간대, 배열, 커서와 빠진 함수. 결정은 DESIGN r47 [시간대], [배열], [커서], [세션에 작용하는 함수]. 41·42번의 메모도 r47로 옮겼다. 데이터 디렉터리 형식은 그대로다(배열 컬럼을 만든 디렉터리는 이전 바이너리로 읽을 수 없다).
   - 시간대: 시스템 tzdata, 세션별 TimeZone, `AT TIME ZONE`, TIMESTAMPTZ 입출력·변환·date_trunc·extract.
   - 배열: 모든 타입의 1차원 배열 컬럼, 인덱스, `ANY`/`ALL`의 모든 비교 연산자, `@> <@ && ||`, 첨자와 구간, 함수 18개쯤(array_append, array_position, array_sort 등), pg_type의 배열 행, text·binary 양쪽 프로토콜, COPY.
   - 커서: DECLARE [SCROLL] ... [WITH HOLD], FETCH·MOVE의 모든 방향, CLOSE, pg_cursors. 프로토콜 포털의 MOVE·FETCH·CLOSE.
   - 함수: pg_advisory_* 전부(pg_locks에 classid·objid·objsubid), set_config, has_table_privilege·has_schema_privilege·has_sequence_privilege·has_any_column_privilege, txid_current·pg_current_xact_id(와 _if_assigned), pg_get_serial_sequence(setval·nextval의 인자로도), to_char(날짜·시각·숫자).
   - 그 밖에: `RESET TIME ZONE`, 매개변수의 `::regclass`, 빈 pg_range.
   검증: 시험의 기대값은 PG 18.3의 답이다. to_char는 숫자 78개 형식 × 값 32개 × 타입 3개와 날짜 37개 형식 × 값 13개 × 타입 3개(약 8,500줄)를 PG와 한 줄씩 비교했다.
   드라이버: psycopg 3·psycopg2·asyncpg의 배열(text, binary, COPY), 시간대, 서버 커서(scroll, WITH HOLD), advisory lock. JDBC는 JVM 시간대 Asia/Seoul·America/New_York으로 접속하고 배열·TIMESTAMPTZ·커서가 된다.
   남은 한계:
   - **json 타입이 없어** SQLAlchemy는 asyncpg로 접속하지 못하고, psycopg로도 get_columns·reflect가 안 된다.
   - 시간대: 다른 지역의 약어(서울이 아닌 세션의 `KST`), `SET TIME ZONE INTERVAL`, `AT LOCAL` 없음. UTC가 아닌 세션에서 시간대 없는 TIMESTAMPTZ 상수를 저장되는 식에 쓸 수 없음.
   - 배열: 다차원, 원소 대입(`SET a[1] = ...`), GIN, 윈도 함수로 쓴 array_agg 없음.
   - 커서: SCROLL 없이 뒤로 가기, BINARY, `WHERE CURRENT OF` 없음. WITH HOLD와 SCROLL의 행은 메모리에 둔다.
   - set_config: `app.x` 같은 사용자 정의 설정 없음.
   - to_char의 PG와 다른 답: `9.99EEEE`에서 반올림이 자리를 올리면 `1.00e+02`(PG는 `10.00e+01`), int4의 EEEE는 numeric처럼 반올림(PG는 float8). TM은 영어. to_date, to_timestamp(text, text), interval 없음.
   - 질의 하나의 메모리 상한이 없다: 큰 조인의 안쪽을 통째로 메모리에 올린다(시험 중 10억 행 generate_series로 서버가 9.8GB까지 커지는 것을 봄).
   - 없음: LISTEN, JDBC의 getTypeInfo·getSQLKeywords·수정 가능한 ResultSet. Django와 GUI 도구는 확인하지 않았다.
   전체 테스트 852개(vCPU 0,1; `TIDEMARK_TEST_TIME_SCALE=5`), clippy, fmt 통과.
   다음 추천: (1) 질의 메모리 상한(work_mem과 디스크 정렬·해시), (2) json 타입, (3) 4 vCPU 8 클라이언트 점 조회 격차.

44. (완료, 2026-12-31) 질의 메모리 상한과 디스크를 쓰는 정렬·해시, json·jsonb. 설계 판단은 `docs/notes.md`의 "Open"에 있고 DESIGN에는 아직 옮기지 않았다(r11의 "디스크로 넘기지 않는다"와 다르다). 데이터 디렉터리 형식은 그대로다(json 컬럼을 만든 디렉터리는 이전 바이너리로 읽을 수 없다).
   - 메모리: `work_mem`(기본 32MB, SET 가능)은 문장 하나 전체의 예산이다. 넘으면 정렬은 외부 병합, 해시 조인·집계·UNION류는 분할, DISTINCT·결과·커서·윈도·재귀는 임시 파일을 쓴다. 디스크로 옮길 수 없는 것(array_agg의 상태, IN 목록, 재귀 UNION의 키)은 `statement_mem_limit`(512MB)에서 53200으로 실패한다. 임시 파일은 `temp_file_limit`(8GB)에서 53400, 디스크가 차면 53100. EXPLAIN ANALYZE가 노드별 Memory·Disk를 보인다.
   - json: `json`은 원문 그대로, `jsonb`는 PG 순서의 트리. 연산자, 첨자, 만들고 다루는 함수, 집계, `jsonb_array_elements`·`jsonb_each` 등과 FROM의 LATERAL 함수(앞 항목의 컬럼을 읽는 generate_series·unnest 포함), jsonb의 인덱스·GROUP BY·정렬, text·binary 프로토콜, 오류의 DETAIL.
   - 드라이버를 위해: pg_enum, "char" 컬럼의 타입(oid 18), pg_type의 oid·"char" 행, 행마다 다른 `::regclass`와 pg_get_serial_sequence, 설정 `jit`(받기만 함), pg_typeof.
   검증: json 문장 약 180개의 기대값은 PG 18의 답이다. 모든 연산자가 첫 행부터 디스크를 쓰는 시험 모드(`TIDEMARK_TEST_SPILL=1 cargo test --lib sql::`)로 SQL 테스트 전체가 통과한다.
   드라이버: psycopg 3·psycopg2·asyncpg의 json·jsonb, SQLAlchemy 2.0(psycopg, asyncpg)의 create_all·JSON 조회·get_columns·get_indexes·reflect, Django 4.2의 JSONField 조회(키 경로, contains, has_key, 정렬). 시험한 범위에서 모두 된다.
   성능(2 vCPU, 20만 행, 이전 빌드 대비): 디스크를 쓰지 않으면 해시 조인은 차이 없음. 기본 32MB에서는 20만 행 해시 조인이 조금 넘쳐 디스크를 쓰며 약 1.1~1.3배. 메모리의 행이 필요 없는 컬럼 자리까지 갖고 있어(행당 약 300바이트) PG보다 일찍 넘친다. 다른 질의는 VM 잡음(±30%) 안이라 작은 차이는 가리지 못했다.
   남은 한계:
   - 메모리: 인덱스 스캔이 모으는 TID와 VACUUM의 죽은 TID는 예산에 들지 않는다. 같은 키의 행이 아주 많은 조인은 그 부분을 여러 번 읽는다. 서버 전체의 상한은 없다(접속 수 × work_mem).
   - json: jsonpath(`@?`, `860개 이상`), GIN, json_to_record·populate_record, WITH ORDINALITY, UPDATE의 첨자 대입, `IS JSON`, 윈도 함수로 쓴 json 집계 없음. 중첩 256단계까지. (한 페이지 제한은 45번에서 해소) `json_agg(t)`에서 외부 조인의 없는 행은 null이 아니라 null만 든 객체가 된다.
   - LATERAL은 FROM의 함수만. 서브쿼리의 LATERAL은 없다.
   전체 테스트 880개(단위 788, 통합 92; vCPU 3개까지), clippy, fmt 통과.
   다음 추천: (1) TOAST(8KB보다 큰 값; json에서 바로 부딪힌다), (2) jsonb GIN 인덱스, (3) 조인·정렬에서 필요한 컬럼만 메모리에 두기, (4) 4 vCPU 8 클라이언트 점 조회 격차.

45. (완료, 2026-12-31) 한 페이지보다 큰 값(TOAST). 설계 판단은 `docs/notes.md`의 "Open"에 있다.
   - 저장: 페이지 1/4을 넘는 행은 큰 값부터 LZ4로 압축하고, 그래도 크면 `sys_toast_<oid>` 테이블에 나눠 넣는다. 값은 1GB까지. INSERT, COPY, UPDATE, ON CONFLICT, ALTER TABLE, TRUNCATE, VACUUM, CREATE INDEX가 다룬다.
   - 읽기: 스캔은 문장이 보는 컬럼의 큰 값만 읽는다. 다른 컬럼만 바꾸는 UPDATE는 값을 다시 쓰지 않는다. 읽은 값은 문장의 메모리 예산에 든다.
   - 보기: `EXPLAIN ANALYZE`의 `Large values: N`, `tm_tables.large_values_bytes`, pg_table_size·pg_total_relation_size에 포함. 값이 손상되면 XX001.
   - 이전 디렉터리: 그대로 열린다. 이전에 만든 테이블은 VACUUM(autovacuum 포함) 뒤부터 큰 값을 받고, 그 전에는 전처럼 54000이다. 큰 값이 든 디렉터리는 이전 바이너리로 읽을 수 없다.
   - 함께 고친 것: 배열 타입(43번) 이후 실제 psql의 `\d 테이블`이 오류였다(카탈로그 컬럼 3개의 타입). psql 테스트가 `--ignored`라 그동안 몰랐다. `\d`가 쓰는 식을 평소 테스트에도 넣었다.
   검증: kill -9, 대기 사본, rewind 뒤의 큰 값, 디스크를 쓰는 시험 모드의 SQL 테스트 전체, 실제 psql 테스트 4개, psycopg·asyncpg로 300KB text·json·1MB bytea(text·binary, COPY)와 60MB bytea, 이전 바이너리로 만든 디렉터리.
   성능: `docs/BENCHMARK.md`의 "큰 값". PG보다 느린 것: 압축 안 되는 100KB 쓰기(약 1.8배), 4KB 값 읽기(2~3배, 원인 미확인), 적재(약 1.4~1.7배). 나머지는 비슷하거나 잡음 안이다.
   남은 한계: 인덱스 키 약 2KB, 시스템 카탈로그의 행, pg_column_size 없음, pg_class.reltoastrelid는 0, 큰 값 하나를 읽는 중에는 취소되지 않음, 압축 방식 선택(SET STORAGE/COMPRESSION) 없음.
   전체 테스트 901개(단위 808, 통합 93). 그중 `a_standby_leaves_a_frozen_writer_for_the_promoted_reader`는 병렬 전체 실행 5회 중 4회 실패, 단독으로는 매번 통과: 무관한 감시 프로세스도 네 vCPU에서 동시에 최대 16.9초 늦게 깨어났고, 마지막 실패는 그 지연이 끝난 순간(05:13:01.41 UTC) 두 노드의 heartbeat가 함께 끊긴 것이다(lease 2초). VM 문제로 분류. 지연이 없던 단독 실행에서 fencing 8개 모두 통과. clippy, fmt 통과.
   다음 추천: 아래 후보의 2번(jsonb GIN)부터.

46. (완료, 2026-12-31) jsonb·배열 GIN 인덱스. 결정은 DESIGN r49 [GIN 인덱스](A안은 사용자 승인). 45번의 메모도 r49 [큰 값]으로 옮겼다. 데이터 디렉터리 형식은 그대로다(GIN을 만든 디렉터리는 이전 바이너리로 읽을 수 없다).
   - `USING gin (컬럼 [jsonb_ops | jsonb_path_ops | array_ops])`, 부분 인덱스 가능. jsonb의 `@>`, `?`, `?|`, `?&`, 배열의 `@>`, `&&`, `값 = ANY(컬럼)`과 이들의 AND·OR.
   - 저장은 기존 B+Tree에 `(키, TID)` 여러 개다. 검색은 TID 목록들의 교집합·합집합을 메모리에 모으지 않고 구한다(`src/access/gin.rs`).
   - 계획과 다르게 한 것: 빈 값에 표시용 엔트리를 두지 않는다. 키가 없는 조건(`@> '{}'`)은 인덱스 전체를 읽는 대신 테이블을 스캔한다(prepared 문장은 실행할 때 정함).
   - GIN만 걸린 컬럼의 큰 값은 행 밖으로 옮겨지고, 새 엔트리가 필요할 때만 읽는다.
   - `\d`, pg_indexes, pg_am, `tm_indexes.method`(새 컬럼)에 보인다.
   검증: 무작위 문서 3,000개와 조건 400개(368개는 결과가 있음)의 답이 두 연산자 클래스 모두 PG 18과 같다. 이 비교가 무한 루프 하나를 찾았다(한 키의 엔트리가 leaf 끝에서 끝나고 그 뒤를 찾을 때); 고친 뒤 옛 코드에서 실패하는 테스트를 넣었다. kill -9, rewind와 승격, reader 노드, HOT 체인 위의 생성, 디스크를 쓰는 시험 모드의 SQL 테스트 전체, 실제 psql 테스트 4개.
   성능: `docs/BENCHMARK.md`의 "GIN 인덱스". 드문 키 조회는 PG와 같거나 빠르고, 많은 행을 찾으면 2~4배 느리다. 생성은 8~9배, 대량 삽입은 3.5~9배 느리고, 크기는 1.9~7배다.
   남은 한계: 여러 컬럼·식 인덱스 없음, 통계가 없어 흔한 키에도 인덱스를 고른다(모든 행에 있는 키는 스캔과 비슷하거나 느림), 한 질의에 GIN 하나만, jsonpath(`@?`, `@@`) 없음, 배열의 `<@`·`=`는 쓰지 않음, 조인 조건(`a.doc @> b.x`)에는 쓰지 않음.
   전체 테스트 916개 통과(ignored 5개 중 psql 4개는 따로 실행해 통과), clippy, fmt 통과.
   다음 추천: (1) B+Tree 중복 키 압축과 정렬된 엔트리의 묶음 생성(GIN의 크기·생성 시간, 일반 인덱스의 CREATE INDEX에도 이득), (2) 인덱스 없는 jsonb 조건의 행당 비용(PG의 약 9~10배), (3) 아래 후보의 3번부터.

47. (완료, 2026-12-31) 느린 질의 줄이기. 데이터 디렉터리 형식은 그대로지만, 새 WAL 레코드(B+Tree BUILD, INSERT_MANY)가 있는 WAL은 이전 바이너리가 재생하지 못한다. 대기 사본과 reader를 먼저 바꾼다.
   - jsonb를 트리로 풀지 않고 저장된 바이트 그대로 읽고 비교한다(`src/types/jsonb.rs`). 트리는 만들고 고칠 때만 쓴다.
   - CREATE INDEX는 엔트리를 정렬해(64MB, 넘으면 임시 파일) B+Tree를 아래에서 위로 짓는다. 일반·UNIQUE·GIN 모두(`src/access/btree/{sort,build}.rs`).
   - INSERT·COPY·UPDATE 한 문장의 GIN 엔트리는 모아서(16MB마다, 문장 끝에) 정렬해 leaf마다 한 번에 넣는다.
   - 파일 확장이 0을 쓰지 않는다(`StorageBackend::extend`, `fallocate`; 지원하지 않으면 0을 쓴다). 모든 테이블과 인덱스의 확장에 해당한다.
   - 해시 조인과 정렬은 읽는 컬럼의 값만 한 벡터에 둔다. 20만 행 조인이 기본 work_mem(32MB)에 들어간다(27.5MB).
   함께 고친 버그: 분할과 부모 갱신 사이에 크래시가 난 leaf의 오른쪽으로 가는 삽입은 그 분할을 마무리하지 않고 지나갔고, 오른쪽 페이지가 다시 분할될 때 `downlink to split page not found`로 계속 실패했다. 이제 지나가는 삽입이 마무리한다(PG의 `_bt_moveright`와 같음). 옛 코드에서 실패하는 테스트를 넣었다.
   성능: `docs/BENCHMARK.md`의 "느린 질의 줄이기". 인덱스 없는 jsonb 조건 3.6~4.7배, GIN 생성 5~7.5배, GIN 대량 삽입 3~4배, 재기동 직후 CREATE INDEX 약 8배, 해시 조인 약 1.8배, 정렬 약 1.7배 빨라졌다.
   남은 한계: GIN 크기는 그대로(PG의 1.9~7배), 모든 행에 있는 키의 GIN 조회 약 5배, GIN 대량 삽입 2~3배 느림. 일반 인덱스의 엔트리는 모으지 않는다(외래 키가 문장 중간에 본다).
   검증: GIN 삽입과 CREATE INDEX가 도는 서버를 kill -9로 죽이고 다시 띄워, 인덱스로 찾은 답과 스캔한 답이 같음을 5회 확인. 디스크를 쓰는 시험 모드의 SQL 테스트 전체, 실제 psql 테스트 4개.
   전체 테스트 926개 통과(단위 831, 통합 95; ignored 5개 중 psql 4개는 따로 실행해 통과), clippy, fmt 통과. `statement_timeout_and_pg_sleep`은 릴리스 빌드와 겹친 실행에서 2회 실패했고(1.1초 문장이 2초 제한을 넘김), 겹치지 않은 실행에서는 모두 통과했다: 부하로 본다.
   다음 추천: B+Tree 중복 키 압축(GIN 크기와 흔한 키 조회, 일반 인덱스에도 이득; 디스크 형식이 바뀌어 설계 결정이 먼저 필요하다), 그다음 아래 후보의 4번.

48. (완료, 2026-12-31) B+Tree 중복 키 목록. 결정은 DESIGN r50 [B+Tree](B안은 사용자 승인). 47번의 메모도 r50으로 옮겼다. 이전 디렉터리는 그대로 열린다. 목록이 있는 페이지는 이전 바이너리가 `unknown page kind`로 거절하므로 대기 사본과 reader를 먼저 바꾼다.
   - 키가 같은 엔트리를 `키 + 압축한 TID 목록` 하나로 묶는다(`src/access/btree/list.rs`). 일반·UNIQUE·GIN 모두. 중복이 없는 인덱스는 형식도 크기도 그대로다.
   - 묶는 때: 인덱스를 지을 때, GIN의 묶음 삽입, leaf가 꽉 찼을 때(자리가 충분히 나면 분할하지 않는다). 이미 있는 인덱스는 leaf가 꽉 찰 때마다 조금씩 줄고, 다시 만들면 바로 준다.
   - WAL: INSERT_MANY를 EDIT로 넓혔고(이전 WAL도 읽는다), PACK(묶은 페이지의 이미지)이 새로 있다.
   크기: `docs/BENCHMARK.md`의 "중복 키 목록". GIN 15.2MB → 2.4MB(PG 4.0MB), 값이 10가지인 컬럼의 인덱스 7.6MB → 0.6MB(PG 1.3MB).
   대가: 지운 자리를 다시 쓰는 행처럼 목록 사이에 드는 삽입은 일반 인덱스에서 약 1.4배 느리다. 조회와 GIN 삽입의 시간은 전과 구별되지 않는다.
   검증: 모델과 비교하는 무작위 테스트(생성, 단건·묶음·UNIQUE 삽입, 삭제, VACUUM, 양방향 스캔, WAL 재생), kill -9, 대기 사본, reader 노드, rewind, 이전 바이너리로 만든 디렉터리와 새 디렉터리를 연 이전 바이너리. 무작위 테스트가 버그 하나를 찾았다(개발 중, 커밋 전): 한 엔트리를 지울 때 같은 행의 다른 키도 지웠다.
   남은 한계: 모든 행에 있는 키의 GIN 조회 약 3배, GIN 대량 삽입 약 2배 느림(PG 대비). REINDEX가 없어 기존 인덱스를 한 번에 줄이려면 지우고 다시 만들어야 한다. 키가 약 640바이트를 넘으면 묶지 않는다. 내부 페이지의 키는 줄이지 않는다(PG의 suffix truncation).
   전체 테스트 935개 통과(단위 839, 통합 96; ignored 5개 중 실제 psql 4개는 따로 실행해 통과), 디스크를 쓰는 시험 모드의 SQL 테스트 299개, clippy, fmt 통과.
   다음 추천: 아래 후보의 4번(서버 전체의 메모리 상한)과 5번.

## 다음 작업 후보 (기록만, 2026-12-31 사용자 지시)

44번을 마친 시점의 추천 순서(1번은 45번에서 해소)와 조치 방향. 방향은 제안이며 설계는 시작할 때 정한다. 한계 전체는 44번의 "남은 한계".

1. (해소, 재개 지점 45번) TOAST: 행이 한 페이지(약 8KB)를 넘지 못한다. json에서 먼저 부딪힌다. 방향: 큰 값의 압축과 별도 테이블 분할 저장. 디스크 형식이 바뀔 수 있어 설계 결정이 먼저 필요하다.
2. (해소, 재개 지점 46번) jsonb GIN 인덱스: `@>`, `?` 조회가 지금은 전체 스캔이다. 배열의 `@>`, `&&`에도 쓸 수 있다.
3. (해소, 재개 지점 47번) 조인·정렬의 행에 필요한 컬럼만 두기: 지금은 안 쓰는 컬럼 자리까지 행당 약 300바이트라, 20만 행 해시 조인이 32MB를 넘어 디스크를 쓴다(약 1.1~1.3배).
(B+Tree 중복 키 압축은 재개 지점 48번에서 해소)

4. 서버 전체의 메모리 상한: 지금은 문장마다의 상한뿐이라 동시 문장 수만큼 곱해진다. 방향: 모든 문장의 합을 세고, 넘으면 일찍 디스크로 보내거나 53200.
5. 예산에 들지 않는 메모리: 인덱스 스캔의 TID, VACUUM의 죽은 TID(나눠서 처리).
6. json의 빠진 기능: jsonpath, json_to_record·populate_record, 첨자 대입, `IS JSON`, WITH ORDINALITY, 윈도 함수로 쓴 json 집계. 서브쿼리의 LATERAL.
7. 4 vCPU 8 클라이언트 점 조회 격차(아래 "원인 미확인"). 2026-12-31: 속도를 고정해 CPU 78%까지 재니(`bench/rate.sh`) 초당 6,000까지 질의당 CPU가 PG와 같고 격차가 없다. 남은 의문은 CPU가 꽉 찬 때뿐이다.

(메모리·json은 r48, 큰 값과 GIN은 r49로 옮김)

## 보류 목록 (기록만, 2026-12-16 사용자 지시)

COPY와 SSL/TLS를 먼저 하고, 아래는 나중에 고른다. 자세한 수치는 "원인 미확인 문제와 다음 순서" 표와 각 단계의 "남은 한계".

원인 미확인:
- (해소, 2026-12-22) TPC-B 동시성(8 클라이언트 PG의 약 1/3): 4 vCPU 재측정에서 재현 안 됨(PG와 같은 수준, 재개 지점 19번). HOT 갱신 전 측정이었다.
- (해소, 2026-12-20) scale 10 TPC-B 1 클라이언트에서 prepared가 simple보다 느림: 번갈아 재측정하니 차이 없음(재개 지점 17번). 순서 고정 1회 측정과 VM의 fsync 변동 때문이었다.
- 4~8 클라이언트 점 조회가 PG의 57~84%: 4 vCPU에서 질의당 CPU가 PG의 약 1.6배(경합이 아니라 비용). 페이지 열기 검사 축소로 약 20% 줄임(재개 지점 19번). prepared 계획 작업은 generic plan(20번)과 clone 축소(22번), 루트 힌트·실행 할당 축소(23번, 1 클라이언트 약 15~25%)로 줄임. 4 vCPU 재측정(2026-12-23, 재개 지점 33번): 8 클라이언트가 PG의 약 40%이고 4 클라이언트보다도 낮음. 질의당 CPU는 PG와 비슷해 대기·경합 의심. 2 vCPU 조사(재개 지점 34번): 잠금 경합이 아니라 스레드를 깨우는 VM 비용이 대부분이고 PG도 같이 떨어진다. 4 vCPU 격차 전부를 설명하는지는 미확인.
- fencing reader 승격 테스트 "exited with" 1회(다시 보이면 전체 출력 저장).
- `tests/crash.rs`의 `kill9_recovery` "worker made no progress" 1회(2026-12-22, worker의 `tree.insert(..).unwrap()` panic, 메시지 잃음). 재현 안 됨(재개 지점 21번). 이제 실패 메시지에 worker stderr가 들어간다.
- (해소, 2026-12-23: VM 멈춤으로 연결 timeout, 테스트 수정; 재개 지점 33번) `replication::attach::tests::an_attached_reader_never_reads_a_page_from_its_future` 4 vCPU에서 2회 실패(2026-12-16, reader 스캔 읽기 오류, 메시지 미저장). 2026-12-18 재현 시도: vCPU 0,1에 두 인스턴스 동시 9분 2754회 모두 통과. 코드 확인: WAL 보존은 reader index floor 기준(trim 뒤에만 세그먼트 삭제), trim 중 디스크 읽기와 세그먼트 삭제는 floor 비교로 다시 시도, MemBackend 읽기·쓰기는 잠금으로 원자적이라 원인 후보를 못 찾음. 실패 메시지에 reader 재생 위치·index floor·future reads·writer flushed를 남기게 테스트를 바꿈. 4 vCPU 반복은 VM 제한(2 vCPU까지) 때문에 하지 않음.
- (해소, 2026-12-18) `cluster::client::tests::a_closed_connection_drops_the_standby_from_the_candidates` 전체 테스트 중 1회 실패(120초 대기 초과, 메시지 미저장): 대기 중 b가 heartbeat를 보내지 않아, 대기 스레드가 idle 끊김(lease×2 = 400ms)보다 늦게 깨면 b도 끊겨 후보가 비게 됨. 승격될 때까지 b가 heartbeat를 보내게 고침(2 vCPU 30회 통과).
- (해소, 2026-12-22) 수동 승격 약 1초(PG 0.15초): 단계별로 재고(재개 지점 24번) 버퍼 풀 mmap과 DESIGN r40(승격 때 restartpoint 없음, 재생 풀 이어받기, fast promotion)으로 0.47~0.59초, 같은 시간대 PG 0.53초(재개 지점 25번).
- (원인 확인, 2026-12-22) WAL 양: HOT 뒤 PG보다 8.6% 많음(예전 13~40%). 둘 다 86%가 full page image. 차이는 non-HOT 갱신이 많아 생기는 image(+5.5MB)와 레코드·튜플 헤더(+1MB). 재개 지점 24번.
- (해소, 2026-12-22) 크래시 복구가 PG보다 느림(2만 트랜잭션 13.8초 대 5.4초): 끝의 페이지 쓰기(O_DIRECT로 한 페이지씩)가 92%였다. 정렬과 연속 블록 묶어 쓰기로 13.7초 → 5.2초(재개 지점 26번).
- (해소, 2026-12-19) 종료 체크포인트 뒤 running-xacts 기록: 서버는 종료 체크포인트를 쓴 뒤에 WAL sender를 멈추므로, 그 사이 붙은 reader 때문에 sender가 체크포인트 뒤에 레코드를 쓰고 flush했다(재현: 종료 뒤 `log_running_xacts`가 성공). 기동은 WAL 끝까지 재생하므로 덮어쓰기는 없었지만, rewind의 로컬 소스는 "정상 종료한 WAL은 종료 체크포인트에서 끝난다"고 가정하고, 종료 뒤 체크포인트(base backup)는 control을 다시 InProduction으로 바꿀 수 있었다. 수정: 종료 체크포인트 레코드를 넣는 것과 같은 잠금(`Engine::closed`, checkpoint_lock과 별개)에서 WAL을 닫고, 그 뒤의 running-xacts와 체크포인트는 `RecoveryError::ShutDown`으로 거절(PG는 종료 뒤 삽입이 PANIC). sender는 이 오류를 조용히 건너뜀. 종료 control 쓰기도 한 번으로 줄임. 테스트 `wal::recovery::tests::nothing_is_logged_after_the_shutdown_checkpoint`. (reader의 CREATE INDEX 의심은 2026-12-18 해소: reader는 카탈로그 캐시가 없어 트랜잭션 스냅샷으로 카탈로그를 읽고 prepared 계획도 재사용하지 않으므로, 인덱스보다 오래된 스냅샷은 그 인덱스를 모른다. 테스트 `sql::tests::a_reader_snapshot_older_than_an_index_does_not_use_it`.)

기능 한계(SQL·운영):
- 상관 서브쿼리의 semi-join 변환·결과 캐시 없음, LATERAL은 FROM의 함수만(44번). (INTERSECT/EXCEPT는 재개 지점 34번, 윈도 함수는 35번에서 해소)
- pg_catalog는 psql `\d` 계열과 기본 information_schema까지(재개 지점 40번). 드라이버와 ORM은 재개 지점 42번의 범위까지. GUI 도구는 실물로 확인하지 않았고 pg_dump는 되지 않는다.
- SASLprep, VALID UNTIL, 접속 수 제한 없음. 권한은 테이블 단위만(컬럼 권한, WITH GRANT OPTION, 역할 멤버십 없음). (테이블 권한 GRANT는 재개 지점 32번, pg_terminate_backend, idle_in_transaction_session_timeout, 설정 reload는 재개 지점 30번에서, savepoint는 37번에서 해소)

빌드·배포(사용자 지적, 2026-12-16):
- x86_64만(aarch64 타깃 없음), rpm/deb 패키지 없음, musl 정적 빌드는 동시 조회에서 최대 5배 느림(할당기 교체 후보), 컨테이너 이미지 없음, CI 없음.

HA 고도화(사용자 지적, 2026-12-16):
- 승격 시 reader 세션이 끊김(PolarDB는 유지), 전환 시간 = lease 만료 + 크래시 복구(버퍼 풀 이어 쓰기 없음).
- 스토리지 레벨 fencing 없음(fence 검사 뒤 멈췄던 옛 writer의 쓰기 하나가 공유 스토리지에 떨어질 수 있음).
- 새 writer 주소 등록소 없음(primary_address 목록에 없으면 못 찾음), 클라이언트 쪽 전환(target_session_attrs류 안내, 프록시) 없음.
- (38번에서 해소) pg_rewind. 남은 것: 소스가 분기 세그먼트를 지웠으면 거절(아카이브로 대신하지 않음). (대상 서버 실행 여부 확인은 27번 데이터 디렉터리 잠금으로 해소)
- witness가 하나(DESIGN 645행: witness가 죽어 있으면 운영 노드는 lease 만료 때 멈춘다 — 단일 장애점, 이중화는 범위 밖으로 둠).
- 시험 안 한 구성: reader 여럿 + 대기 사본, 승격한 대기 사본 쪽으로 공유 스토리지 노드 되돌리기, 공유 스토리지 고장 프로세스 테스트.

원격 저장소 이름이 바뀌었다: `git@github.com:naturalTuna/Tidemark.git` (옛 StampDB).

## 원인 미확인 문제와 다음 순서 (2026-12-12 정리)

원인을 모른 채 느리거나 실패하는 것:

| # | 증상 | 수치·상황 | 추정 (확인 안 됨) |
|---|---|---|---|
| 1 | (해소, 2026-12-22: 4 vCPU 재측정에서 PG와 같은 수준, HOT 전 측정이었음; 재개 지점 19번) TPC-B가 클라이언트 수만큼 늘지 않음 | scale 10, 8 클라이언트 Tidemark 226~242 대 PG 701 TPS. autovacuum 1초에서도 261 | (2026-12-16 재개 지점 8번) 그룹 커밋 약함 가설은 기각: 2 vCPU 고정에서 fsync당 커밋이 PG와 같고 TPS 차이 5~25%(측정 변동 수준). 남은 가설: vCPU가 늘 때의 확장성(lock manager 등 전역 mutex). 3~4 vCPU 측정 필요 |
| 2 | (해소, 2026-12-20) scale 10 TPC-B 1 클라이언트에서 prepared가 simple보다 느림 | 118 대 230 (29번에서도 110 대 184) | 측정 문제: 번갈아 재측정하면 두 모드 모두 약 95~120 TPS, PG도 같은 시간대 89~118. 순서 고정 1회 측정과 fsync 변동 (재개 지점 17번) |
| 3 | 4~8 클라이언트 점 조회가 PG의 57~84% | 30번으로 문장당 고정 비용은 해소 | 프로토콜 처리, 실행기의 행마다 `Vec` 할당 |
| 4 | 간헐 테스트 실패 (정리함, 2026-12-16: VM 타이머 지연이 원인, 시간 의존 테스트 수정과 테스트 시간 배율. 이후 fencing reader 승격 테스트 "exited with" 1회; 2026-12-17 `a_frozen_writer_on_shared_storage_is_left_by_its_readers_and_aborts`에서 다시 보였고 로그로 원인 확인: 승격한 reader의 replication listener가 "could not bind 127.0.0.1:42215: Address already in use". 테스트의 `free_port()`(bind :0 후 닫기)가 ephemeral 범위(32768~60999)의 포트를 몇 초 먼저 고르고, 그 사이 outbound 연결이 같은 포트를 source port로 가져갈 수 있다. 2026-12-17 수정: 테스트 포트를 ephemeral 범위 아래(20000~ip_local_port_range 하한)에서 프로세스별 시작점과 카운터로 할당, `tests/common/port.rs`를 단위 테스트도 `test_util`에서 같이 씀) | `cluster::client::tests::a_closed_connection_drops_the_standby_from_the_candidates`가 전체 `cargo test` 3회 중 2회 "no promotion" (단독 5회 통과). 12-09의 이름 모를 실패 1회 | 부하 시 witness가 닫힌 연결을 후보에서 빼는 시점이 늦어짐 |
| 5 | 측정 중 VM이 3시간 멈춤 | 30번 재측정 중. 4번 실패가 그 직후 | 모름 (VM/호스트 쪽일 수 있음) |
| 6 | (해소, 2026-12-22) 수동 승격 약 1초 (PG 0.15초) | 분해(재개 지점 24번): restartpoint, 같은 WAL 다시 재생·같은 페이지 다시 쓰기, 세그먼트 복사, 버퍼 풀 할당 | 버퍼 풀 mmap, DESIGN r40으로 0.47~0.59초(같은 시간대 PG 0.53초), 재개 지점 25번 |
| 7 | (원인 확인, 2026-12-22) 같은 작업의 WAL이 PG보다 13~40% 많음 | HOT 뒤 재측정: 81.5MB 대 75.0MB(+8.6%) | `tidemark walstats`로 분해: full page image +5.5MB(non-HOT 갱신 10,059 대 6,632), 헤더 +1MB(레코드 32B, 튜플 35B). 재개 지점 24번 |

확인하지 않은 정합성 의심: 없음. (reader CREATE INDEX 건은 2026-12-18, 종료 체크포인트 뒤 running-xacts 기록은 2026-12-19 해소, 보류 목록 참고.)
원인을 아는 것(참고): 갱신이 한 행에 몰리면 느려짐(scale 1 TPC-B 약 3배) — HOT 없음. 2026-12-16 갱신 시 pruning(heap bloat 절반)과 HOT 갱신(scale 1 1 클라이언트 TPS 약 2.5배)으로 해소; PG와 다시 비교는 안 함.

다음 순서 (추천, 사용자 확정 전):
1. 간헐 테스트 실패(4) 수정 — 작고, 완료 조건의 신뢰가 걸림.
2. TPC-B 동시성 프로파일링(1) — perf로 잠금 대기 확인. 결과에 따라 lock manager 분할이 3보다 앞설 수 있음.
3. 페이지 접근 시 pruning(갱신 시 pruning으로 완료, 2026-12-16), 이어서 HOT 갱신(완료, 2026-12-16).
4. (완료, 2026-12-15) 문서: 26~30번 DESIGN r34 반영, CLAUDE.md 현재 단계 갱신.
5. 그 뒤 후보: COPY, 서브쿼리/CTE/EXPLAIN(완료, 2026-12-16, DESIGN r35), savepoint, SSL, pg_rewind.

상용 DB와 비교한 장단점과 강점은 docs/BENCHMARK.md 끝 "상용 DB와 비교: 강점과 약점".

## 완료: 30번 (카탈로그 캐시 + 계획 재사용)

docs/BENCHMARK.md 개선 순서의 1번을 추천대로 골랐다. 설계는 docs/notes.md "Catalog cache and plan reuse" (DESIGN 반영 대기: r34 후보, r10의 "캐시 없음" 대체).

완료한 단위:
- 단위 1 (이 문서와 같은 커밋) catalog: 노드 공유 카탈로그 캐시(`catalog::cache`; 이름·OID별 relation, 테이블의 인덱스·제약·참조 FK, 사용자; 없음도 캐시). 최신 커밋 정의를 새 카탈로그 스냅샷으로 읽는다. 무효화는 세대 번호 하나: 카탈로그를 쓴 트랜잭션이 끝날 때 결과가 보인 뒤, 잠금 해제 전에 올린다(`Transaction::mark_catalog_changed`). 카탈로그를 바꾼 트랜잭션은 캐시를 건너뛰고 자기 스냅샷으로 읽는다. reader 노드는 캐시 없음. 동작 변화: SI 트랜잭션도 스냅샷 뒤에 생성·삭제된 테이블을 본다(PG와 같음). 효과(점 조회, scale 1, 10초): simple 1/4 클라이언트 3,572/23,675 → 4,388/35,553 TPS, prepared 4,285/16,211 → 5,584/26,785 TPS. 테스트: cache 단위 1개, catalog 2개(최신 커밋 정의·미커밋 DDL·롤백·SI, 잠금 대기자가 DROP을 봄).

- 단위 2 (이 문서와 같은 커밋) sql: prepared 문장의 바인딩 결과 재사용(`params::PlanCache`). 질의·DML은 첫 Execute에서 `$n`을 `Expr::Param`으로 두고 바인딩해 카탈로그 세대, 바인딩 중 잡은 relation 잠금(`Transaction::record_locks`)과 함께 저장한다. 다음 실행은 잠금을 다시 잡고 세대를 확인한 뒤 파라미터를 상수로 바꿔(`params::instantiate`) 매번 최적화한다(PG의 custom plan, 분석 단계는 생략). Describe도 캐시에서 답한다. 캐시하지 않는 것: LIMIT/OFFSET 파라미터, now()류와 pg_current_wal_lsn(), 시스템 뷰, reader 노드. 유틸리티 문장은 예전처럼 리터럴 치환. 효과(점 조회 prepared, scale 1, 10초, 옛/새 바이너리 교대 2회): 1 클라이언트 4,185/4,935 → 5,707/7,801 TPS, 4 클라이언트는 잡음 범위. 테스트: `sql::prepared_tests` 4개(값 바꿔 재사용·타입 규칙·DML, 캐시 안 하는 문장, 다른 세션 DDL 뒤 재바인딩과 자기 DDL, 캐시 경로가 잠금을 기다림).

- 단위 3 (이 문서와 같은 커밋) sql: prepared 문장의 now()/CURRENT_TIMESTAMP류를 `Expr::TxnStart`로 바인딩해 실행마다 트랜잭션 시작 시각으로 바꾼다(`params::instantiate`). TPC-B의 INSERT도 캐시된다. simple query는 예전처럼 바인딩 시 상수. 테스트 `sql::prepared_tests::cached_statements_take_each_transactions_start`. PG 18 대비 처리량 다시 측정(docs/BENCHMARK.md 5절, `bench/results/throughput-step30.csv`): prepared 점 조회가 PG의 34~50% → 57~105%, TPC-B는 거의 그대로(갱신 몰림과 동시 갱신 확장성이 지배).

남은 단위: 없음. 남은 한계: reader 노드는 캐시 없음, 무효화가 전체 단위(DDL마다 모든 계획 다시 바인딩), 4~8 클라이언트 점 조회가 PG의 57~84%(원인 미확인), scale 10 TPC-B 1 클라이언트에서 prepared가 simple보다 느림(원인 미확인), DESIGN 반영 대기(r34 후보).

같은 날 별도 커밋: MIT 라이선스(`LICENSE`, 저작권자 naturalTuna; Cargo.toml `license`, `make install`/`dist`가 문서 디렉터리에 설치). 바이너리 배포용 의존성 고지문(THIRD_PARTY_LICENSES)은 아직 없다.

## 완료: 29번 (비교 벤치마크)

결과와 해석은 docs/BENCHMARK.md, 스크립트는 bench/(README.md, lib.sh, throughput.sh, recovery.sh, failover.sh, pgbench 스크립트 tpcb/select/insert.sql), 원본 수치는 bench/results/*.csv.

완료한 단위:
- (이 문서와 같은 커밋) sql: pgbench TPC-B 스크립트용 now()/transaction_timestamp()/CURRENT_TIMESTAMP/LOCALTIMESTAMP(트랜잭션 시작 시각, timestamp 타입; 테스트 `sql::tests::now_is_the_transaction_start`). 측정 도구와 PG 18.3 대비 측정(같은 VM, 같은 설정): 처리량(TPC-B·점 조회·INSERT, simple/prepared, 1/4/8 클라이언트, scale 1/10), 크래시 복구(2만 트랜잭션 후 kill -9, 잔액 일관성 확인), 전환 RTO(수동 양쪽, Tidemark witness 자동 lease 2초·10초), musl 대 native.

핵심 결과: 처리량은 PG의 30~60%(문장당 고정 비용, 갱신 몰림 시 죽은 버전, 동시 갱신 확장성), 단일 클라이언트 커밋은 Tidemark가 1.8배, 크래시 복구는 비슷(양쪽 데이터 무손실), 수동 승격은 PG 0.15초 대 Tidemark 약 1초, 자동 전환은 Tidemark만(lease 2초에서 약 3초), musl 정적 빌드는 동시 조회에서 최대 5배 느림.

남은 한계: 측정은 회전 디스크로 표시되는 VM 하나에서만, 각 조건 1회(처리량) 또는 3회, TPC-B 동시성 저하의 원인 미확인, 전환 시 데이터 손실은 이번 측정에서 재지 않음.

## 완료: 28번 (패키징)

설계는 docs/notes.md "Packaging" (DESIGN 반영 대기: r34 후보).

완료한 단위:
- (이 문서와 같은 커밋) Makefile: `make`(musl 정적 바이너리, psm의 어셈블리는 호스트 gcc), `make native`(glibc 동적, 벤치마크용), `make install`/`install-native`/`uninstall`(PREFIX, DESTDIR, strip, cargo 호출 없음), `make check`, `make dist`(tar.gz). `packaging/tidemark.service`(systemd 유닛 예시). 확인: 정적 바이너리로 initdb·서버·실제 psql 질의와 statement_timeout, DESTDIR 설치·제거, dist 내용, native 빌드. docs/SETUP.md에 musl 타깃 준비와 빌드·설치 절.

남은 단위: 없음. 남은 한계: x86_64만(aarch64 타깃 없음), 배포판 패키지(rpm/deb) 없음, sd_notify(Type=notify) 없음, 설정 reload(SIGHUP) 없음, musl malloc이 native보다 느릴 수 있음(측정은 29번).

## 완료: 27번 (문장 취소 + statement_timeout)

설계는 docs/notes.md "Statement cancel and statement_timeout" (DESIGN 반영 대기: 사용자 지시가 있으면 r34로 옮긴다).

완료한 단위:
- interrupt: 세션별 `Interrupt`(취소 플래그, 문장 deadline, span 카운터로 늦은 취소가 다음 문장에 닿지 않음), 안전 지점의 검사(seq scan 페이지마다, index scan TID마다·범위 수집 1024개마다, nested loop 안쪽 1024행마다, 모든 잠금 대기), `LockManager::wake_all`, 57014(user request / statement timeout), statement_timeout을 SET과 tidemark.conf로 설정(문장마다), `Database::cancel_backend(pid)`, `SELECT pg_sleep(n)`. 테스트: interrupt 단위 3개, sql `statement_timeout_and_pg_sleep`, `statement_timeout_ends_lock_waits`, `cancel_backend_stops_the_running_statement`.

- server: CancelRequest 처리(세션별 /dev/urandom 키, 상수 시간 비교, 틀린 키·pid는 로그만, access.conf 대상 아님, pgwire가 키를 바이트로 디코드하므로 4바이트 big-endian으로 읽음), `SELECT pg_cancel_backend(pid)`(정수 리터럴; superuser는 모두, 그 밖은 같은 사용자 세션만, 42501; 없는 pid는 false + WARNING). 테스트: sql `pg_cancel_backend_function`, 서버 `cancel_request`(유휴 취소 무시, 틀린 키·pid 무시, 실행 중 취소, statement_timeout), 실제 psql에서 SIGINT(Ctrl-C) 취소 확인(통과).

- wal/sql: 동기 복제 커밋 대기(sync/sync_strict)의 취소·statement_timeout — 커밋은 로컬에 남고 클라이언트에 WARNING(PG 문구), 취소는 소비되어 메시지의 뒤 문장은 계속, 묵시적 커밋은 자기 timeout 구간을 받고 extended Sync에서도 취소 가능(`SyncRep::wait_interruptible`, `TransactionManager::commit_interruptible`, `Interrupt::consume`). CREATE INDEX 색인 생성은 heap 페이지마다, VACUUM은 prune 페이지마다와 인덱스 단계 전에 검사(SQL VACUUM의 트랜잭션에도 세션 interrupt 연결). 테스트: syncrep `cancel_and_timeout_end_a_strict_wait`, sql `cancel_and_timeout_end_a_commit_waiting_for_a_standby`, `create_index_and_vacuum_can_be_canceled`.

- (이 문서와 같은 커밋) 문서: docs/SETUP.md 서버 절에 취소·statement_timeout·pg_sleep, 복제 모드 절에 sync_strict 대기 취소.

남은 단위: 없음. 남은 한계: pg_cancel_backend는 정수 리터럴 인자만(행마다 부르는 형태 없음), pg_terminate_backend 없음, Parse/Bind/Describe는 timeout 대상 아님, 정렬·해시 집계의 메모리 내 처리 자체(입력 스캔 뒤)는 중간에 멈추지 않음, autovacuum이 충돌 잠금 요청에 스스로 물러나지 않음, idle_in_transaction_session_timeout 없음. DESIGN 반영 대기(r34 후보): r15의 CancelRequest·statement_timeout 문구, r24의 "문장 취소가 없으므로" 문구.

## 완료: 26번 (카탈로그 조회 뷰 + SHOW TABLES/DESCRIBE)

설계는 docs/notes.md "Catalog views and SHOW TABLES/DESCRIBE" (DESIGN 반영 대기: 사용자 지시가 있으면 r34로 옮긴다).

완료한 단위:
- sql: 조회 시 계산하는 카탈로그 뷰 tm_tables, tm_columns, tm_indexes, tm_constraints(정의를 SQL로), tm_users(verifier 없음, 누구나 읽음). 시스템 뷰 이름(pg_stat_*, pg_locks, tm_*)으로 CREATE TABLE/INDEX는 42P07. 테스트 `sql::tests::catalog_views`.

- (이 문서와 같은 커밋) sql: SHOW TABLES, DESCRIBE/DESC t, SHOW COLUMNS FROM|IN t를 바인더에서 상수 질의로 응답(extended Describe, reader 노드 동작, AccessShare 잠금, 없는 테이블 42P01, 인덱스 42809, 시스템 뷰도 설명). LIKE/LIMIT/FULL/FROM 스키마, EXPLAIN t는 0A000. 테스트 `sql::tests::show_tables_and_describe`, reader 테스트에 조회 추가, 실제 psql 테스트에 SHOW TABLES/DESCRIBE/tm_constraints(extended) 추가(통과). docs/SETUP.md에 안내.

남은 단위: 없음. 남은 한계: 스키마 붙은 이름(information_schema, pg_catalog) 없음이라 psql `\d`와 GUI 도구의 스키마 탐색은 동작하지 않음, SHOW의 LIKE 필터 없음, 크기는 파일 블록 수(빈 공간 구분 없음).

## 완료: 25번 (SCRAM-SHA-256 인증 + 사용자 카탈로그 + 접속 규칙)

설계는 DESIGN r33 ([인증과 접속], [서버 실행]).

완료한 단위:
- auth: 새 모듈 `auth` — `base64`(RFC 4648, 정규형만 받음), `scram`(PBKDF2-HMAC-SHA256, PG 형식 verifier `SCRAM-SHA-256$iter:salt$StoredKey:ServerKey`의 생성·파싱, 서버 쪽 교환 `ServerExchange`(gs2 `n`/`y`만, `p`는 거절, authzid 거절, mock 교환), 테스트·도구용 `Client`), `random_bytes`(/dev/urandom). 테스트: RFC 7677 벡터(서버·클라이언트), PG 18이 만든 verifier와 같은 값, 틀린 비밀번호·mock·변조된 메시지.

- catalog: 시스템 테이블 `sys_user`(rel 1260: oid, usename, usesuper, usecanlogin, passwd; usename unique 인덱스 2676), initdb가 부트스트랩 superuser(oid 10)를 만듦(`catalog::initdb_with` + `BootstrapUser`; `catalog::initdb`는 비밀번호 없는 `tidemark`), `lookup_user`/`users`/`create_user`/`alter_user`(행 삭제 후 다시 삽입)/`drop_user`(부트스트랩 사용자는 55006 거절), 새 오류 DuplicateUser(42710)·UndefinedUser(42704)·ConcurrentUpdate("tuple concurrently updated", 카탈로그 행 동시 변경 전체에 적용). `tidemark initdb -U <user> --pwfile <file>`(기본 사용자는 $USER, 비밀번호 파일의 첫 줄을 SCRAM verifier로 저장). 테스트: 부트스트랩 사용자, 트랜잭션 안의 생성·변경·삭제와 재시작, 동시 생성 대기, 동시 변경 실패.

- sql: CREATE ROLE/USER(USER는 LOGIN 포함; sqlparser가 PG 방언에서도 CREATE USER를 Snowflake 문법으로 읽어서 `session::parse`가 `CREATE USER`를 `parse_create_role` + LOGIN으로 읽는다), ALTER ROLE/USER(SUPERUSER, LOGIN, PASSWORD, PASSWORD NULL), DROP ROLE/USER [IF EXISTS] 여러 이름. 옵션: 모든 역할이 이미 그런 값(INHERIT, NOCREATEDB, NOCREATEROLE, NOREPLICATION, NOBYPASSRLS; pg_dumpall이 쓰는 형태)은 받고, 나머지(CREATEDB, REPLICATION, VALID UNTIL, CONNECTION LIMIT, IN ROLE, RENAME, SET 등)는 0A000. PASSWORD는 SCRAM verifier 형식이면 그대로, 아니면 새 verifier로 저장, 빈 문자열은 비밀번호 제거 + PG NOTICE. 권한(42501, PG 문구): 역할 관리는 superuser만, 일반 사용자는 자기 비밀번호만 변경, 부트스트랩 사용자의 NOSUPERUSER 거절, pg_switch_wal()·tidemark_base_backup()은 superuser만("permission denied for function ..."), sys_user 읽기는 superuser만("permission denied for table sys_user"; 바인더가 sys_user를 만날 때만 조회해서 다른 질의에는 비용 없음). 현재 사용자 DROP은 55006. superuser 여부는 캐시 없이 문장의 트랜잭션에서 sys_user를 조회(같은 트랜잭션의 변경이 바로 반영). reader에서는 세 명령 모두 25006. 바이너리로 initdb하는 통합 테스트(pitr, standby, fencing, replication)는 접속 사용자와 같게 `-U tester`. 테스트: sql 단위 4개(생성·변경·삭제와 오류 코드, 트랜잭션 롤백, 권한, CREATE USER 파싱), reader 거절 목록에 3개 추가.

- server: 접속 규칙 파일 `<dir>/access.conf`(새 모듈 `server::access`: `<user|all> <IP|CIDR|loopback|all> <trust|scram-sha-256|reject>`, 첫 일치, 일치 없음·reject는 28000 "no access.conf entry for ..."/"access.conf rejects connection for ..."), `allowed_clients` 설정 제거(기존 파일에 있으면 알 수 없는 설정으로 기동 오류). 파일은 접속마다 mtime+크기를 보고 바뀌었으면 다시 읽고, 틀린 새 버전은 로그 후 이전 규칙 유지(파일 없음도 같음). 기동 시 파일이 없거나 틀리면 기동 오류. writer·reader 모두 데이터 디렉터리의 파일(reader는 writer와 같은 디렉터리라 같은 규칙). startup: trust는 사용자 존재(28000 role does not exist)·LOGIN(28000 not permitted to log in) 검사, scram은 SASL 교환(SCRAM-SHA-256만 제시), 없는 사용자·비밀번호 없는 사용자는 mock 교환(프로세스별 비밀)으로 틀린 비밀번호와 같은 28P01, 이유는 서버 로그에만. 인증 뒤 max_connections 검사(PG처럼). is_superuser를 실제 값으로 보고. 클라이언트가 비밀번호 요청에서 끊으면(psql) 조용히 끝. `initdb --auth trust|scram-sha-256`(기본 trust, scram은 --pwfile 필요)이 기본 access.conf(`all loopback <auth>`, `all all scram-sha-256`)를 씀. 베이스 백업이 access.conf도 복사(복원한 디렉터리가 기동 가능하도록). 대기 사본(standby)은 어차피 모든 클라이언트를 57P03으로 거절하므로 규칙을 읽지 않음. 테스트: access 단위 4개(첫 일치, 기본 파일, 틀린 줄, 다시 읽기·오류 시 유지), 통합 2개(SCRAM 성공·실패·mock·NOLOGIN·중도 종료, 규칙 reject·일치 없음·편집 반영·틀린 편집 유지), 바이너리 테스트는 `-U tester`.

- (이 문서와 같은 커밋) 확인과 문서: 실제 psql 테스트(tests/psql.rs)를 `initdb -U alice --pwfile --auth scram-sha-256`으로 바꿔 libpq의 SCRAM 교환, CREATE USER 후 그 사용자로 로그인, 일반 사용자의 DROP ROLE 거절(42501), 틀린 비밀번호와 없는 사용자가 같은 28P01인지 확인(통과). docs/SETUP.md 서버 절에 사용자, access.conf, 기존 데이터 디렉터리(initdb 다시) 안내.

남은 단위: 없음. 남은 한계: SASLprep 없음(비ASCII 비밀번호), 테이블 권한(GRANT) 없음, TLS 없음(SCRAM이 비밀번호는 보호하지만 내용은 평문), 비밀번호 만료(VALID UNTIL)·접속 수 제한 없음, 카탈로그 업그레이드 경로 없음.

## 완료한 단계

| 단계 | 내용 | 주요 커밋 |
|---|---|---|
| 1-1 | 디스크 매니저 + 페이지 포맷: aligned buffer, 페이지 헤더, slotted page, CRC32C 체크섬, 파일 접근 trait(fencing 토큰), O_DIRECT 로컬 백엔드, DiskManager | `9b86420`..`ca7a42f` |
| 1-2 | 버퍼 풀: 파티션 매핑, PinGuard/PageRef/PageMut, clock-sweep(PG give-up 규칙), 복사 후 체크섬 flush, FlushControl, extend/flush/drop | `e561e5a`..`ad98a09` |
| 1-3 | Heap + 튜플: 데이터 타입과 varlena, 35B 튜플 헤더(64비트 xid, cmin/cmax 분리), null bitmap, heap insert/fetch/delete/update/scan, 기회적 hint bit | `b65d811`..`48e6358` |
| 1-4 | B+Tree: memcomparable 키 + TID 접미사, Lehman-Yao(right-link, high key), split/루트 split, 90:10, 범위 스캔, 삭제, 동시성 테스트 | `6fb5b00`..`9a805ec` |
| 3-22 | writer 장애 시 reader 승격: WAL의 EPOCH 레코드, witness의 reader heartbeat와 reader 우선 승격, 같은 프로세스에서 크래시 복구로 writer 기동(새 timeline 없음), primary_address 목록과 keepalive의 epoch로 새 writer 찾기, 프로세스 통합 테스트(kill -9, kill -STOP/-CONT, 대기 사본 동반) | `22cb52d`..(이 커밋) |
| 2-18 | fencing + 자동 전환: writer lease와 쓰기 직전 검사(FencedBackend, abort), 자체 failpoint, witness 프로세스(lease 승인, 상태 파일, 승격 판단), 운영 노드의 lease 획득·갱신과 control 파일 epoch, 대기 사본 heartbeat와 자동 승격, 정상 종료 시 resign(계획 전환), witness 확인 뒤 sync 강등, 프로세스 통합 테스트(kill -9, kill -STOP/-CONT, TOCTOU 재현) | `94f18f8`..`66f36d5` |
| 2-17 | sync / sync_strict 복제 모드: 커밋의 대기 사본 flush 대기, sync의 강등과 복귀, sync_strict의 차단, pg_stat_replication.sync_state | `7ef33b5` |
| 2-16 | 수동 전환 + timeline: history 파일, history를 따르는 WAL 읽기·쓰기, `tidemark promote`, 새 timeline을 따라가는 대기 사본, `make-standby` | `8b12619`..`421fe15` |
| 2-15 | WAL 전송 + 대기 사본 재생(async): 세그먼트 hold와 WAL 바이트 읽기/이어 붙이기, 복제 프레임과 HMAC 상호 인증, WAL sender(주소 검사, max_wal_senders, keepalive/피드백, 연결 중 hold, timeout, 종료 시 남은 WAL), 운영 노드 복제 설정, WAL 수신기(재접속), 대기 사본 모드(control 복구 요청 Standby, 재생 스레드), restartpoint(next_oid/next_xid 포함), `restore --standby`와 대기 사본 기동(57P03 거절), pg_stat_replication, 두 프로세스 통합 테스트 | `0ca92cd`..(이 커밋) |
| 30 | 카탈로그 캐시 + 계획 재사용: 노드 공유 카탈로그 캐시(세대 번호 무효화), prepared 문장의 바인딩 결과 재사용, 실행마다 now(), PG 대비 다시 측정 | `7f854ec`..(이 커밋) |
| 29 | 비교 벤치마크: bench/(pgbench 기반 처리량, 크래시 복구, 전환 RTO, musl 대 native), docs/BENCHMARK.md, now()/CURRENT_TIMESTAMP | (이 커밋) |
| 28 | 패키징: Makefile(musl 정적 바이너리, native, install/uninstall/dist/check), systemd 유닛 예시 | `44214ae` |
| 27 | 문장 취소: 세션별 Interrupt(취소 플래그, 문장 deadline), 실행기·잠금 대기·CREATE INDEX·VACUUM의 검사 지점, statement_timeout, pg_sleep, CancelRequest(랜덤 키, 상수 시간 비교), pg_cancel_backend, 동기 복제 커밋 대기의 취소(WARNING), 실제 psql Ctrl+C 확인 | `924c282`..`ec8d13c` |
| 26 | 카탈로그 조회: tm_tables/tm_columns/tm_indexes/tm_constraints/tm_users 뷰, 시스템 뷰 이름 예약, SHOW TABLES, DESCRIBE, SHOW COLUMNS | `1b3c469`..(이 커밋) |
| 25 | SCRAM-SHA-256 인증: auth 모듈(base64, PBKDF2, PG 형식 verifier, 서버 교환), sys_user와 부트스트랩 superuser, CREATE/ALTER/DROP ROLE·USER와 superuser 검사, access.conf(첫 일치, 자동 다시 읽기), mock 교환으로 사용자 이름 숨김, 실제 psql 확인 | `3d27943`..(이 커밋) |
| 2-14 | WAL 아카이브 + 백업 + PITR: 세그먼트 전환(SWITCH, pg_switch_wal), 커밋 시각 기록, control v2(백업 끝, 복구 요청), 아카이브 디렉터리와 archiver 스레드(내용 비교로 충돌 검출, r17), 아카이브 복구(목표 LSN/xid/시각/끝, 일관 지점, 새 timeline 분기), 서버 쪽 베이스 백업(tidemark_base_backup), `tidemark restore`, 이름 변경(mydb → Tidemark, r18), 바이너리 PITR 통합 테스트 | `0fc3c57`..(이 커밋) |
| 1-13 | 서버: 설정(tidemark.conf, -c, 단위, 검증), pgwire 코덱만 쓰는 동기 프로토콜 루프(세션당 스레드, startup/SSL 거절/3.0 협상/trust, simple query, extended query 텍스트·바이너리·max_rows, Sync까지 오류 복구), allowed_clients·max_connections, SET/SHOW/RESET, version()/current_user 등, pg_stat_activity·pg_locks, 파라미터 리터럴 치환과 Describe, `tidemark initdb/server` 바이너리, SIGTERM 종료(57P01 + 체크포인트), 자체 stderr 로그, 통합 테스트(자체 클라이언트, 바이너리, 실제 psql) | `b83878a`..(이 커밋) |
| 1-12 | 테이블 통계 + autovacuum: stats 모듈(메모리 카운터, 트랜잭션 종료 시 pgstat 규칙으로 반영, 시스템 테이블 포함), prune의 live/recently dead 집계, SQL VACUUM [테이블](25001, 테이블별 트랜잭션), autovacuum 스레드(50 + 0.2 × live 임계식, lock 즉시 실패 시 건너뜀, 삭제된 테이블 통계 정리), pg_stat_user_tables 가상 뷰, 동시 DML + 크래시 통합 테스트 | `ee55ba0`..`4206b10` |
| 1-11 | 키 잠금 + FOREIGN KEY: lock manager의 Key 태그(상한, 53200), sys_constraint FK 컬럼, 참조 unique 인덱스 해석·컬럼 순서·타입 호환, 참조되는 테이블/인덱스 DROP 거부, Writer(제약·인덱스·FK 일원화), 자식 Share/부모 Exclusive 키 잠금과 검사(RC 최신 상태, SI 직렬화 오류), CASCADE/SET NULL/SET DEFAULT(재귀, 동시 갱신 추적), foreign_keys.slt | `e05041c`..`79b7d1b` |
| 1-10 | 제약조건: sys_constraint, attdefault, CREATE TABLE의 컬럼/테이블 제약(PK=unique 인덱스+NOT NULL, UNIQUE, CHECK 텍스트 저장 후 재바인딩), PG 제약 이름 규칙, NOT NULL→CHECK(이름 순)→인덱스 순서의 검사(EPQ 재계산 행 포함), DEFAULT(키워드, DEFAULT VALUES), 제약 인덱스 DROP 거부, constraints.slt | `f5c0dfb`..(이 커밋) |
| 1-9 | SQL 계층: SQLSTATE 오류, PG 텍스트 입출력(float8 최단 표현, timestamp), 식 평가(3값 논리, overflow, 캐스트), 바인더(PG 타입 규칙, unknown/numeric 리터럴, 집계·GROUP BY·HAVING·ORDER BY·DISTINCT·LIMIT, INNER/LEFT/CROSS JOIN), Volcano 실행기(seq/index scan, nested loop/hash join, hash 집계, 정렬), 세션과 트랜잭션 블록(25P02), DDL, INSERT/UPDATE/DELETE(RC EvalPlanQual, SI 직렬화 오류), 규칙 기반 플래너(push-down, 인덱스 범위, hash join), sqllogictest(PG 18로 기대값 생성), SQL 크래시 테스트 | `12479e5`..(이 커밋) |
| 1-8 | 카탈로그: 부트스트랩 xid, OID 할당(NEXTOID WAL), pending file deletes(COMMIT/ABORT 레코드의 relation 목록), B+Tree unique 검사(10단계에서 앞당김), sys_class/sys_attribute/sys_index와 인덱스, catalog::initdb, MVCC 조회, 트랜잭션 CREATE/DROP TABLE, CREATE/DROP INDEX(기존 행 색인), DML용 인덱스 유지 헬퍼, 카탈로그 vacuum | `73bdc31`..(이 커밋) |
| 1-7 | 수동 VACUUM: xmin horizon 등록, HeapTupleSatisfiesVacuum, heap prune/vacuum(DEAD→UNUSED), 메모리 FSM과 insert 재사용, B+Tree bulk delete(물리 순서 스캔), 빈 leaf 2단계 삭제(HALF_DEAD→DELETED), vacuum 진입점, 통합 테스트 | `522717c`..(이 커밋) |
| 1-6 | 트랜잭션 + MVCC + lock manager: TxnId/ProcArray/스냅샷/trait, CLOG(버퍼 풀 relation)와 커밋·abort WAL, 가시성 판단(스냅샷 우선), PG 8모드 lock manager, deadlock 검출, lock_timeout, Transaction(RC/SI), heap MVCC DML(TM_Result, xid 대기, SI 직렬화 오류, 갱신 체인), 가시 스캔과 hint 일괄 설정, 격리 수준 시나리오 테스트 | `0ecc010`..(이 커밋) |
| 1-5 | WAL + 복구: 레코드 형식, 세그먼트/control 파일, FPW, hint FPI, WAL-before-data, heap/btree physiological 로깅과 redo, INCOMPLETE_SPLIT 마무리, 복구, 체크포인트, pending sync, 체크포인트 스레드, bgwriter, 세그먼트 삭제, kill -9 테스트 | `1f9ca23`..`a9432b5` |

DESIGN.md 변경 이력: r3(블록 크기 sysfs, CRC32C, sync 토큰) / r4(hint bit 설정 방식, cmin/cmax, 패딩 없음, NUMERIC·타입 OID) / r5(B+Tree 키·TID·NULL·split) / r6(WAL 방식, abort 정책, control 파일, 세그먼트, kill -9 테스트) / r7(CLOG, lock 모드, 행 대기, xid 발급 시점, 동기 커밋, SAVEPOINT 제외) / r8(vacuum horizon, ShareUpdateExclusive, 메모리 FSM, B+Tree 페이지 삭제 범위) / r9(트랜잭션 DDL) / r10(카탈로그 이름·캐시 없음·relname unique·부트스트랩 xid·pending deletes·OID·CREATE INDEX lock) / r11(SQL 범위, 규칙 기반 플래너, 메모리 내 처리, 타입 규칙과 NUMERIC 전 처리, 출력 형식, 세션 규칙, sqllogictest용 PG) / r12(sys_constraint, CHECK·DEFAULT 텍스트 저장, PK 구성, 10단계 범위) / r13(키 잠금, FK 검사 방식, CASCADE/SET NULL/SET DEFAULT를 open_questions에서 이동) / r14(테이블 통계, VACUUM 명령, autovacuum, pg_stat_user_tables, 플래너 통계 제외) / r15(서버 실행·설정, 프로토콜 범위, 접속 제어, 세션 설정, 통계 뷰, 종료, 로그) / r16(채널 인증 결정, 세그먼트 전환, 아카이브, 베이스 백업, 복원과 PITR, 커밋 시각) / r17(아카이브 세그먼트 내용 비교) / r18(이름 Tidemark) / r19(WAL 스트리밍 복제 채널·sender·대기 사본 모드·restartpoint) / r20(대기 사본 기동·클라이언트 거절·설정) / r21(pg_stat_replication, 뒤처진 대기 사본) / r22(수동 전환과 timeline) / r23(승격 세부: 대기 조건, 남은 promote 파일, 목표 timeline 고정, 일관 지점 전 거절) / r24(복제 모드와 sync/sync_strict 세부) / r25(fencing과 자동 전환) / r26(witness 프로토콜과 노드 동작) / r27(reader 노드) / r28(flush 제약과 reader 지연 한도) / r29(reader 스냅샷, xmin 피드백, 복구 충돌) / r30(reader 승격) / r31(NUMERIC 세부) / r32(로드맵 이후 항목, 묵시적 트랜잭션) / r33(SCRAM 인증, sys_user, access.conf).

## 모듈 지도

```
src/storage   페이지, slotted page, 체크섬, 파일 접근 trait, O_DIRECT 백엔드, DiskManager
src/buffer    버퍼 풀, PinGuard, FlushControl
src/types     데이터 타입과 직렬화 (varlena)
src/access    tuple(튜플 형식), heap(MVCC DML 포함), btree(key/page/tree), visibility, redo 분기
src/txn       Xid/TxnId, ProcArray, Snapshot, CLOG, LocalTxnManager, Transaction(RC/SI)
src/reader    reader 노드(공유 스토리지): index(페이지별 WAL 인덱스), replay(LazyReplay: 읽기 전용 풀의 페이지 소스와 레코드 반영), node(Reader: WAL 따라가기 스레드), redo_for_page
src/lock      lock manager (PG 8모드, FIFO, xid 대기, deadlock 검출, lock_timeout)
src/stats     테이블 통계 (메모리 카운터, 트랜잭션별 집계 반영, vacuum 결과)
src/vacuum    수동 VACUUM 진입점 (prune → 인덱스 bulk delete → UNUSED → 빈 leaf 삭제)
src/catalog   시스템 카탈로그 (schema, initdb, 조회, CREATE/DROP TABLE/INDEX, 인덱스 유지)
src/auth      base64, scram(PBKDF2, verifier, ServerExchange, 테스트용 Client), random_bytes
src/server    config(tidemark.conf), access(access.conf 규칙), conn(프로토콜 루프, 인증), log, 리스너와 종료 (mod.rs); src/main.rs는 tidemark 바이너리
src/interrupt 문장 취소와 statement_timeout (세션별 플래그와 deadline, pg_sleep의 대기)
src/sql       error(SQLSTATE), datum(텍스트 입출력), expr(식 평가), binder, plan, planner, exec(Volcano), session(트랜잭션 블록, DML),
              writer(행 쓰기: 제약, 인덱스, FK와 연쇄 동작), ri(FK 검사와 키 잠금), autovacuum(백그라운드 스레드), sysviews(pg_stat_*, pg_locks), settings(SET/SHOW), activity(세션 목록), params(프로토콜 파라미터)
src/wal       record, log(WAL 쓰기/읽기), control, recovery(Engine, initdb, checkpoint, 아카이브 복구), archive(아카이브 디렉터리), background
src/backup    archiver(아카이브 스레드), base(베이스 백업), restore(복원 준비와 목표 해석)
src/replication protocol(복제 프레임), auth(HMAC 상호 인증, 비밀 파일), sender(WAL sender, reader 모드, pg_stat_replication 상태), receiver(WAL 수신기), attach(reader의 writer 연결)
src/cluster   fence(Lease, FencedBackend, LeaseFlush), failpoint, witness(판단 로직, 상태 파일, 리스너), client(WitnessClient), node(lease 받기, 갱신 스레드)
tests/        O_DIRECT 통합 테스트, WAL, 버퍼 풀 스트레스, kill -9, 격리 수준 시나리오, vacuum, 카탈로그, SQL 크래시, 베이스 백업, PITR(바이너리),
              sqllogictest(tests/slt/*.slt, 기대값은 PostgreSQL 18 C locale이 생성; docs/SETUP.md)
docs/         SETUP.md(환경), PROGRESS.md(이 문서), notes.md(구현 중 미결 사항), BENCHMARK.md(PG 18 대비 측정 결과)
bench/        비교 벤치마크 스크립트(README.md), results/(CSV)
```

테스트: 542개 통과 (단위·통합·sqllogictest 9개 파일), ignored 2개 (PG 기대값 생성, 실제 psql로 서버 확인).

## 완료: 2단계 16번 (수동 전환 + timeline)

결정은 DESIGN.md r22, r23 (ha_and_backup_design [전환과 timeline]). 15번 결정은 r19~r21, 대기 사본 구성은 docs/SETUP.md.

완료한 단위:
- `8b12619` wal: timeline history 파일(timeline.rs — PG 형식, FileKey::History, 읽기/쓰기/아카이브에서 가져오기, 세그먼트·LSN의 timeline 찾기), 백업에서의 복구 분기 시 history 작성(새 timeline 번호에 로컬 history 포함), archiver가 세그먼트보다 먼저 history 아카이브(내용 비교), 베이스 백업에 현재 timeline의 history 포함

- `89284e4` wal: history를 따르는 읽기 — reader는 세그먼트마다 후보 timeline을 새 것부터(아카이브 → 로컬) 시도하고 옛 timeline 파일은 분기점 뒤를 버림, sender 읽기와 체크포인트 삭제도 history 기준, fork_segment(분기 세그먼트 만들기, 복구 분기와 대기 사본 공용), 분기 후 쓰지 않는 세그먼트만 삭제, control 파일 목표 timeline(0 = latest), `restore --target-timeline N|latest`, 대기 사본도 기동 시 latest를 따름(데이터 파일이 분기점을 넘었으면 따르지 않음). tests/pitr.rs: 기본 latest가 다른 복원본의 timeline을 따라가는 것과 `--target-timeline 1`, 실패 시 서버를 남기지 않도록 Drop 추가


- `a03e94d` server: `tidemark promote -D <dir>`(대기 사본인지 확인 → `promote` 파일 생성 → control 파일의 복구 요청이 사라질 때까지 최대 60초 대기 → 새 timeline 출력), `Standby::promote`(flush된 로컬 WAL 끝까지 재생 → restartpoint → 복구 요청을 Standby에서 End로, 목표 timeline은 현재 timeline 고정), 대기 사본이 100ms마다 promote 파일 확인 → 수신기 정지 → 승격 → 리스너 닫기 → 같은 프로세스에서 일반 기동 경로(새 timeline, history, sender·archiver는 설정대로). 기동 시 남아 있던 promote 파일은 지운다(PG와 같음). 일관 지점 전의 승격은 거절하고 대기 사본으로 남는다(프로세스는 오류로 종료). tests/standby.rs: 두 프로세스 승격 테스트

- `c1075a5` replication: 새 timeline을 따라가는 대기 사본 — History{timeline, 내용} 메시지(tag 'T'), sender는 Start의 timeline이 자기 history의 조상이고 시작 LSN이 분기점 이하이면 History를 보내고 연결을 닫음(아니면 PG 문구의 Error), 수신기는 History를 받으면 끝나고 `timeline_switch()`로 알림, `Standby::switch_timeline`(history가 로컬 timeline을 포함하고 분기점이 로컬 WAL 끝 이상인지 검사 → 마지막 restartpoint → history 파일 작성; 넘었으면 Diverged 오류로 대기 사본 그대로), 서버는 같은 프로세스에서 대기 사본을 다시 기동(기동 경로가 latest를 따라 control 파일 timeline 갱신, 전환 뒤에도 timeline이 다르면 오류로 종료). WAL 쓰기도 history 기준: 분기 세그먼트 앞의 바이트는 조상 timeline 파일에 이어 쓰고(`Wal::open_on`), fork_segment는 로컬 WAL 끝이 분기 세그먼트 안일 때만 복사 — 이전에는 뒤처진 대기 사본이 받은 WAL을 reader가 찾지 못했다. 테스트: 뒤처진/갈라진 대기 사본(wal::standby), 두 번째 대기 사본이 승격된 대기 사본을 따라가는 세 프로세스 테스트(tests/standby.rs)

- `421fe15` server: `tidemark make-standby -D <dir> [--archive <dir>]`(backup::restore::make_standby — 정상 종료(Shutdown)이고 복구 요청이 없는 클러스터에만 Standby 요청 기록; 실행 중·크래시·이미 대기 사본·복구 진행 중은 거절). 서버 종료가 control 파일을 Shutdown으로 표시하도록 고침(이전에는 종료 체크포인트만 쓰고 InProduction으로 남았다). tests/standby.rs: 계획 전환 왕복(A→B→A→B, timeline 1→4, 새 베이스 백업 없이), kill -9 후 승격(옛 운영 노드의 make-standby 거절, timeline 2의 베이스 백업으로 대기 사본 재구성 후 다시 승격), 승격을 넘는 PITR(두 노드가 한 아카이브에 기록; latest, timeline 2의 목표 LSN, `--target-timeline 1`). docs/SETUP.md에 전환 절차.

남은 단위: 없음. DESIGN r22 문구 정리는 r24로 반영했다.

## 완료: 2단계 17번 (sync / sync_strict 모드)

결정은 DESIGN.md r24 (decisions [복제 모드]). 기본 모드는 sync(목표 RPO/RTO 결정, 추천 A).

- `7ef33b5` replication: `wal::syncrep::SyncRep`(Wal이 소유; 모드, 따라잡은 대기 사본 집합, 확인된 flush 위치, 조건 변수) — 커밋은 로컬 flush 뒤 실행 중 목록에서 빠지기 전에 `wait(커밋 LSN)`(txn::manager). sender는 flush된 WAL을 모두 보낸 시점의 끝을 목표로 잡고 대기 사본의 flush가 거기 닿으면 `join`, 이후 피드백마다 `report`, 끝날 때 `leave`. sync는 따라잡은 대기 사본이 없으면 기다리지 않고(강등), sync_timeout을 넘긴 커밋이 집합을 비운다(다시 따라잡아야 복귀). sync_strict는 강등 없이 대기, 서버 종료(STOP 플래그)가 WARNING과 함께 해제. 설정 `replication_mode`(기본 sync), `sync_timeout`(기본 10s), sync_strict에 max_wal_senders = 0이면 기동 거부. pg_stat_replication.sync_state가 'sync'/'async'. 테스트: SyncRep 단위 6개, sender 2개(따라잡기 전에는 대기 없음, timeout 뒤 재합류), tests/standby.rs 세 프로세스 시나리오(kill -STOP으로 얼린 대기 사본 → 2초 뒤 강등 → kill -CONT 뒤 복귀, 대기 사본 종료 시 즉시 강등, sync_strict에서 커밋 차단과 다른 세션에 보이지 않음, 대기 사본 복귀로 완료, 종료 시 해제 후 로컬에 커밋됨)

남은 단위: 없음.

## 완료: 2단계 18번 (epoch + lease fencing, failpoint 테스트, witness 자동 전환)

결정은 DESIGN.md r25 (ha_and_backup_design [fencing과 자동 전환 세부]). 공유 스토리지 방식은 미결로 두고 진행한다(추천 A). CLAUDE.md의 현재 단계는 사용자가 18번으로 갱신한다.

완료한 단위:
- `94f18f8` cluster: 새 모듈 `cluster` — `fence::Lease`(epoch와 만료 시각, 요청 시각 기준의 단조 시계, FenceSource 구현), `fence::FencedBackend`(StorageBackend를 감싸 write/create/remove/truncate 직전에 epoch와 lease를 검사; 서버용은 abort, 테스트용은 `StorageError::Fenced` 반환), `failpoint`(TIDEMARK_FAILPOINTS=`이름=동작;...`, 동작 abort/sleep:ms/wait:파일, debug 빌드에만). 검사 직후의 failpoint `fence-checked`로 TOCTOU 창을 단위 테스트에서 재현. 아직 서버에는 연결하지 않았다.

- `097a31f` cluster: witness — 복제 프레임에 메시지 5개 추가(Renew{name, epoch, sync 목록} → Lease{epoch, time} 또는 Leader{epoch, leader}; Beat{name, flushed} → Leader 또는 Promote{epoch, time}), `witness::Core`(시각을 인자로 받는 판단 로직: 첫 요청 노드가 leader, leader의 현재 epoch 갱신만 승인, lease + margin 뒤 동기 상태였던 대기 사본 중 flush가 가장 앞선 것을 승격, 재시작 뒤 lease + margin 대기, 승격 지시 뒤 대기 사본으로 돌아온 leader에게 다시 지시), 상태 파일 `witness.state`(임시 파일 → fsync → rename → 디렉터리 fsync, 응답 전에), `Witness`(리스너와 연결당 스레드, HMAC 인증, allowed_nodes), `tidemark witness -D <dir>`(witness.conf: listen_addresses, port 5434, secret_file, allowed_nodes, lease_time, lease_margin, failover_allow_data_loss), 노드 쪽 `WitnessClient`(renew/heartbeat, 요청을 보낸 시각을 함께 돌려줌, 실패 시 다음 요청에서 재접속). 테스트: Core 단위 11개, TCP 4개, tests/witness.rs(프로세스 재시작 뒤 상태 유지와 승격). 노드에는 아직 연결하지 않았다. 구현 중 정한 세부는 DESIGN r26.

- `146b8c5` cluster: 운영 노드 연결 — 설정 `witness_address`(있으면 ha 모드; cluster_name과 replication_secret_file 필수, 비밀은 복제 채널과 같은 파일), control 파일에 epoch(오프셋 2128, 0 = lease를 가진 적 없음; 이전 파일은 0으로 읽힘), `cluster::node::acquire`(기동 복구 전에 control 파일의 epoch로 lease 요청; witness에 닿지 못하면 1초마다 다시 시도하고 신호로 끝남; 다른 leader나 거절이면 기동 거부), `LeaseKeeper`(lease 시간의 1/3마다 갱신, 실패 뒤에는 1/10마다; 요청 timeout도 1/3; 갱신마다 `SyncRep::sync_standbys()`를 sync 목록으로 보고; 다른 leader라는 응답이면 lease를 버리고 FATAL 뒤 abort), `LeaseFlush`(토큰이 lease의 epoch인 flush gate). 서버의 운영 노드 경로는 lease를 받은 뒤 갱신 스레드를 먼저 띄우고(복구가 lease보다 길 수 있음) `FencedBackend`로 감싼 저장소로 기동하며, 받은 epoch가 control 파일과 다르면 그것을 첫 쓰기로 기록한다. 테스트: node 단위 4개, 설정 1개, tests/fencing.rs(프로세스: 첫 기동의 epoch 1 기록, 다른 노드 기동 거부, 여러 lease 시간 동안 쓰기, 재시작 시 같은 epoch, witness 종료 뒤 다음 쓰기에서 SIGABRT와 그 커밋이 없는 것, witness 복귀 뒤 복구). 구현 중 정한 세부는 DESIGN r26.

- `c075efe` cluster: 자동 승격과 계획 전환 — 대기 사본은 일관 지점에 닿은 뒤 1초마다 heartbeat(`node::Heartbeats`, flush 위치 포함)를 보내고, Promote 응답을 받으면 함께 온 lease를 바로 갱신하기 시작한 뒤(남은 재생이 lease보다 길 수 있음) 16단계의 승격 절차를 같은 프로세스에서 실행한다. `Standby::promote(Some(epoch))`는 복구 요청 교체와 새 epoch를 control 파일 쓰기 한 번에 기록한다. 정상 종료: 종료 체크포인트 뒤 갱신을 멈추고, sender가 남은 WAL을 보낸 뒤 Resign{이름, epoch, sync 목록, WAL 끝}을 보낸다 — witness는 lease 만료를 기다리지 않고, 그 WAL 끝까지 flush한 sync 대기 사본만 다음 heartbeat에서 승격한다(상태 파일은 그때까지 그대로라 먼저 재기동한 leader는 lease를 되찾는다). sync 강등: `SyncRep`의 대기 사본 집합에 세대 번호를 두고, ha 모드에서는 빈 집합을 witness가 확인(갱신 응답)한 뒤에만 Degraded로 커밋을 푼다; keeper는 집합이 바뀌면 다음 갱신을 기다리지 않고 50ms 안에 보고한다. `tidemark promote`는 설정 파일에 witness_address가 있으면 거절하고, 서버는 ha 모드에서 promote 파일을 무시한다(WARNING). 테스트: witness resign 단위 1개, SyncRep 게이트 1개, node(keeper 보고·resign·heartbeat), tests/fencing.rs 두 번째 시나리오(kill -9 뒤 lease + margin 이후 자동 승격과 커밋 보존, 옛 운영 노드 기동 거부와 새 베이스 백업으로 대기 사본 재구성, 정상 종료에 의한 전환과 make-standby 복귀, 대기 사본 종료 뒤 강등된 커밋). 구현 중 정한 세부는 DESIGN r26.

- `66f36d5` cluster: 통합 테스트와 문서 — tests/fencing.rs에 두 시나리오 추가: kill -STOP으로 얼린 운영 노드 → 대기 사본 자동 승격 → kill -CONT 뒤 옛 운영 노드는 커밋하지 못하고 SIGABRT; failpoint(`fence-checked=wait:파일`, 새 지점 `lease-lost=sleep`)로 fence 검사를 지난 쓰기를 붙잡아 둔 채 전환한 뒤 깨우면 그 쓰기가 옛 운영 노드의 WAL에 그대로 들어가는 것(TOCTOU 한계, 사본을 witness 없이 기동해 확인하고 새 운영 노드에는 없음). docs/SETUP.md에 witness 구성, 자동 승격, 계획 전환, failpoint 사용법.

남은 단위: 없음. 구현 중 정한 세부는 DESIGN r26 [witness 프로토콜과 노드 동작]으로 옮겼다.

1단계 마무리 후보였던 항목은 DESIGN r32 tasks 24~29번으로 옮겼다(pg_catalog는 보류).

## 완료: 3단계 19번 (reader 노드: WAL 인덱스 + 지연 재생)

설계는 DESIGN r27 [reader 노드] (추천대로 정함). reader는 공유 스토리지의 WAL을 직접 읽고 복제 채널로는 위치만 주고받는다(PolarDB 방식).

- `1f498ed` reader: `reader::WalIndex`(페이지 → 레코드 시작 LSN 목록; full page image나 초기화 레코드가 앞선 항목을 대체; 체크포인트 redo로 trim), `reader::redo_for_page`, 복구·대기 사본과 공유하는 `access::redo_page`.
- `2ca651c` reader: 읽기 전용 버퍼 풀(`BufferPool::with_source`, `PageSource`, `apply_if_resident`; dirty 표시와 extend는 동작하지 않음), `reader::LazyReplay`(풀에 없는 페이지는 fetch 때 rebuild 레코드 또는 디스크 + 인덱스의 레코드로 만들고, 풀에 있는 페이지는 레코드가 올 때 따라가기 스레드가 바로 적용), 체크섬 불일치 재읽기(2ms × 50), trim 경쟁 검출(`Pending::floor`), `wal::RecordFetcher`.
- `63fc7cb` reader: `reader::Reader` — `ControlFile::read`로 redo를 찾아 WAL 인덱싱, 따라가기 스레드, 체크포인트 레코드에서 trim, `notify_flushed`/`replayed`/`needed`/`wait_replayed`.
- `75d305a` replication: `Msg::Attach`, sender의 reader 모드(`serve_reader`: flush 위치만 알림, `needed`부터 세그먼트 hold, 동기 대상 아님), `replication::attach::ReaderLink`.
- (이 문서와 같은 커밋) server: `tidemark server -D <공유 디렉터리> --role reader --config <파일>`. 클라이언트는 57P03으로 거절(스냅샷은 21번). tests/standby.rs에 두 프로세스 시나리오(같은 디렉터리의 writer와 reader, writer kill -9 후 재기동, reader 재시작, writer 정상 종료 후 재기동).

남은 단위: 없음.

## 완료: 3단계 20번 (writer의 flush 제약 + reader 지연 한도)

설계는 DESIGN r28 [flush 제약과 reader 지연 한도] (추천대로 정함).

- `a4f1ade` wal: `wal::ReaderSet`(reader별 재생 위치, 최소값 이하 LSN의 페이지만 flush 허용, `wait_for`가 `reader_flush_timeout` 뒤 뒤처진 reader 제외, `reader_max_lag` 초과 시 보고 시점에 제외), 버퍼 풀의 flush 검사와 victim 대기, 체크포인트의 대기 후 재시도, sender의 join/report/leave와 제외된 reader 끊기, reader 보고 주기 10ms, `Reader::future_reads`.
- (이 문서와 같은 커밋) reader: 설정 `reader_flush_timeout`(기본 5s)·`reader_max_lag`(기본 0)를 tidemark.conf로 노출하고 서버가 `ReaderSet::configure` 호출. 안전 지점: 붙은 뒤 writer가 처음 알려 준 flush 위치(`Reader::attached`)까지 재생하면 `Reader::is_safe()`, 연결이 끊기면 해제(`detached`). 제외된 reader는 프로세스를 유지하고 알고 있는 WAL을 따라잡은 뒤 다시 붙는다. 필요한 WAL이 지워졌다는 거절을 받으면 `ReaderLink::failed` → 프로세스가 FATAL로 종료. reader link가 EINTR(SIGCONT)에 연결을 끊던 문제 수정. 테스트: link 단위 3개(안전 지점, 제외 뒤 재부착, WAL 삭제 시 실패), 설정 1개, tests/standby.rs 프로세스 시나리오(kill -STOP으로 얼린 reader가 한도 뒤 제외되고 writer는 계속 진행, kill -CONT 뒤 재부착과 안전 지점).

남은 단위: 없음.

## 완료: 3단계 21번 (running-xacts 기록과 reader 스냅샷, xmin 피드백)

설계는 DESIGN r29 [reader 스냅샷과 xmin 피드백] (추천대로 정함).

- `226fac6` txn: running-xacts 레코드(`txn::RunningXacts`, Xact rmgr info 3, 블록 없음, `next_xid`와 실행 중 xid 목록; redo 없음). `Engine::log_running_xacts`: 체크포인트가 redo 지점을 정한 직후 기록하고(기동·종료 체크포인트 포함), checkpointer가 15초마다(`BackgroundConfig::running_xacts_interval`) 그 뒤로 WAL이 쓰였을 때만 기록 후 flush한다. 테스트: 레코드 단위 3개, 체크포인트의 redo 지점 레코드와 재기동 뒤 빈 목록, 주기 기록과 유휴 시 무기록.

- (이 문서와 같은 커밋) reader: `reader::KnownXids`(WAL을 따라가는 스레드가 유지: 처음 보는 xid까지를 실행 중으로 추가, COMMIT/ABORT로 제거, running-xacts 레코드가 빠뜨린 xid 제거; 안전 지점을 지난 뒤 처음 만난 running-xacts 레코드와 CLOG로 시작), `reader::ReaderTxnManager`(`TransactionManager` 구현: 스냅샷, known xids 우선 뒤 CLOG로 상태 판단, 결과 없이 빠진 xid는 aborted, 쓰기는 `TxnError::ReadOnly`, 피드백용 `oldest_xmin`), `Reader::txn`/`has_snapshots`. `Clog::get`은 페이지 수를 다시 읽는다(writer가 늘린 CLOG). 테스트: known xids 단위 5개, writer와 함께 3개(스냅샷이 커밋·abort를 따라감, 목록보다 앞서 끝난 xid, writer 크래시로 사라진 xid).

- (이 문서와 같은 커밋) sql/catalog/server: reader의 읽기 전용 SQL과 접속. `Catalog`는 `Engine` 대신 버퍼 풀과 `TransactionManager` 위에서 열린다(`Catalog::open_read_only`, `pool()`, `txn_manager()`; `engine()`은 reader에서 `CatalogError::ReadOnly`). `Database::open_reader(reader, opts)`가 reader의 풀과 `ReaderTxnManager`로 세션을 만든다. 세션: INSERT/UPDATE/DELETE, DDL, VACUUM, pg_switch_wal(), tidemark_base_backup()은 25006 "cannot execute X in a read-only transaction"; 질의는 `Reader::begin_read`(WAL을 따라가고 있고, 안전하고, 스냅샷이 있음)를 통과해야 시작하고, 끝난 뒤 `end_read`(여전히 안전하고 그동안 재생 위치보다 새로운 페이지를 읽지 않음)를 통과해야 결과를 돌려준다. 아니면 57P03이고 열린 블록은 실패 상태가 된다. 접속: reader 프로세스가 `Server::bind`로 세션을 받고, `Database::accepting()`이 실패하는 동안은 FATAL 57P03 "the database system is not yet accepting connections"(DETAIL에 이유). pg_current_wal_lsn()은 reader에서 재생 위치. 테스트: sql 단위 3개(writer와 함께: 커밋·롤백·DDL을 따라가는 조회와 인덱스 스캔, REPEATABLE READ 블록의 스냅샷 유지, 쓰기 10종 거절과 블록 실패, 끊긴 reader와 미래 페이지를 읽은 질의의 실패), tests/standby.rs의 reader 프로세스 시나리오에 실제 접속(스냅샷 전 거절, 조회, writer의 미커밋 비가시, DELETE 거절, writer 크래시·재기동 뒤 같은 세션으로 조회).

- (이 문서와 같은 커밋) replication: xmin 피드백과 부착 시 기록. `Msg::Feedback`에 `xmin`(대기 사본은 `Xid::INVALID`). reader link는 열린 스냅샷의 최소 xmin(없으면 지금 잡을 스냅샷의 xmin)을 재생 위치와 함께 보고하고, 값이 바뀌면 다시 보낸다(주기 10ms). writer의 sender는 그 값을 `ProcArray`의 reader별 xmin(`set_remote_xmin`, 연결 id별)에 넣어 `oldest_xmin`(vacuum·autovacuum·카탈로그 vacuum의 horizon)에 반영하고, 연결이 끝나면 지운다(슬롯 없음). 부착 시 기록: reader는 writer의 첫 Keepalive(안전 지점)를 받기 전에는 보고하지 않고, writer는 reader의 첫 보고를 받으면 running-xacts를 기록하고 flush한다 — 기록이 안전 지점 뒤에 오고, reader가 안전 지점을 알고 난 뒤에 읽게 된다. 테스트: ProcArray 1개, link 2개(체크포인트·주기 기록 없이 부착만으로 스냅샷, 재부착 때 새 목록; reader 스냅샷이 writer horizon을 붙잡고 해제·연결 종료 시 풀림), tests/standby.rs의 reader 시나리오는 부착 뒤 5초 안에 스냅샷이 생기는 것을 확인(이전의 "스냅샷 전 거절" 확인은 뺐다).

- (이 문서와 같은 커밋) reader/access/buffer/sql: 재생과 질의의 충돌. 재생은 질의를 기다리지 않고, 질의가 40001 "canceling statement due to conflict with recovery"로 실패한다(열린 블록은 실패 상태). (1) vacuum 충돌: heap PRUNE 레코드의 main data에 "지운 버전을 죽게 만든 가장 새로운 xid"(`heap::prune_conflict_xid`; 아무도 볼 수 없던 버전뿐이면 0)를 싣는다(레코드 형식 변경, redo는 무시). reader의 follow 스레드는 레코드를 적용하기 전에 xmin이 그 xid 이하인 열린 스냅샷을 표시하고(`KnownXids::conflict`/`has_conflict`), 세션은 문장이 끝난 뒤 표시를 확인한다(`Session::checked_for_conflict`; 새 스냅샷은 표시가 없다). (2) DROP 충돌: `WalIndex`가 삭제된 relation을 기억하고(`is_dropped`), `PageSource::dropped`/`LazyReplay::load`와 읽기 전용 풀의 `nblocks`가 그 relation과 없는 파일을 `BufferError::Dropped`로 거절한다(→ 40001). 재생은 pin된 버퍼를 건너뛰고 버린다(`BufferPool::discard_relation_buffers`; 이전에는 재생이 FATAL로 멈췄다). reader는 재생한 DROP의 파일 핸들을 닫는다(`StorageBackend::forget`). 테스트: heap 1개 확장(PRUNE 레코드의 xid), known xids 1개, 풀 1개, 인덱스 1개 확장, sql 2개(vacuum이 지운 행이 필요한 스냅샷의 실패와 새 스냅샷, DROP된 테이블과 pin된 페이지), tests/standby.rs 1개(두 프로세스: reader 스냅샷이 writer의 vacuum을 붙잡았다가 풀림, DROP 충돌 뒤에도 재생 계속). 프로세스 테스트가 찾은 문제: DROP 뒤에도 reader가 열어 둔 파일에서 옛 페이지를 읽어 옛 스냅샷이 0행을 돌려주었다(삭제된 relation을 기억해 거절하도록 고침).

남은 단위: 없음. 설계 세부는 DESIGN r29.

## 완료: 24번 (묵시적 트랜잭션)

설계는 DESIGN r32 ([프로토콜]의 묵시적 트랜잭션).

- (이 문서와 같은 커밋) sql/server: `Session::begin_group`/`end_group`과 `State::Implicit`. simple query 메시지 하나, extended는 첫 Execute부터 Sync까지가 그룹이다. 오류는 그룹의 묵시적 트랜잭션을 롤백하고 idle로(실패 상태 없음), BEGIN은 명시 블록으로 승격, COMMIT/ROLLBACK은 WARNING과 함께 끝내고 뒤 문장은 새 트랜잭션, 여러 문장 메시지의 SET TRANSACTION은 그 트랜잭션에 적용, VACUUM/tidemark_base_backup()은 여러 문장 메시지나 묵시적 트랜잭션 뒤에서 25001. `Session::execute`(내장 API)도 같은 규칙. Sync 뒤 pg_stat_activity를 idle로. 테스트: sql 1개(`implicit_transactions`), tests/server.rs 확장(Sync 전 오류가 앞 Execute를 롤백, Sync 전에는 다른 세션에 보이지 않음). 실제 psql 테스트 통과.

남은 단위: 없음.

## 완료: 23번 (NUMERIC)

설계는 DESIGN r31 (decisions [데이터 타입], [B+Tree]). 사용자가 로드맵 이후 첫 항목으로 선택.

- `2c7c06b` replication: sender가 WAL을 쓰기 전에 `sent`를 갱신 (간헐 실패하던 `streams_the_stored_wal_and_follows_it`의 원인, PROGRESS 재개 지점 5번).
- `40c1748` types: `types::numeric` — PG NumericVar 표현, numeric_in/out, 사칙연산과 나머지(PG 18 스케일 규칙), round/trunc, typmod 적용, 정수·float8 변환, 디스크 long format. 기대값은 PG 18에서 확인.
- `a6190b7` types: 저장 계층 — `DataType::Numeric(typmod)`/`Value::Numeric`, heap varlena, B+Tree 키(dscale 제외), atttypmod, 텍스트·binary 와이어, 파라미터 OID 1700, GROUP BY 키.
- (이 문서와 같은 커밋) sql: 소수 리터럴과 bigint를 넘는 정수 리터럴은 numeric 상수(`Ty::Numeric` 제거), 승격 int4 < int8 < numeric < float8, NUMERIC/DECIMAL(p,s) 컬럼(범위 검사 22023), 저장·명시적 캐스트의 typmod 반올림, 연산 결과는 typmod 없음, 캐스트(정수·float8 ↔ numeric, NaN/Infinity → 정수는 0A000, float8 범위 초과는 22003), sum(int8|numeric)·avg(int4|int8|numeric)는 numeric(정확한 누적), abs/round/trunc, 정수↔numeric FK(키 비교는 typmod 없는 타입으로). r11의 "정수와 소수 리터럴은 float8로 비교" 한계 해소. tests/slt/numeric.slt(PG 18 기대값), sql 단위 테스트 갱신, 실제 psql로 typmod(RowDescription)와 binary bind 확인.

남은 단위: 없음.

## 완료: 3단계 22번 (writer 장애 시 reader 승격)

설계는 DESIGN r30 [reader 승격]: witness가 지시하면 reader가 같은 프로세스에서 일반 기동(크래시 복구)으로 writer가 된다, 새 timeline 없음, WAL의 EPOCH 레코드, witness는 reader를 대기 사본보다 먼저 승격, primary_address 목록.

- 단위 1 `22cb52d` wal/reader: EPOCH 레코드(Xlog rmgr info 4, main data = epoch u64 LE, redo 없음, `wal::record_epoch`). `StartOptions::epoch`가 있으면(ha 모드: 서버가 lease의 epoch를 넘김) `Engine::start_with`가 복구 뒤, 복구 종료 체크포인트 전에 매 기동마다 기록하고 control 파일의 epoch도 그 체크포인트로 기록한다. reader는 본 것 중 가장 높은 writer epoch를 유지한다(`Reader::writer_epoch`: 기동 때 control 파일 값, 이후 EPOCH 레코드). 테스트: recovery 1개(lease 없으면 무기록, 매 기동 기록, redo 지점 앞, control 파일), reader 1개(control 파일과 WAL에서 배움).

- 단위 2 `51eb377` cluster/replication: `Msg::Beat`에 `reader`(공유 스토리지의 reader). `Core::reader_beat`: lease와 margin이 지나면 처음 요청한 reader를 승격한다(sync 목록·WAL 위치 무관, resign 뒤에는 즉시). 대기 사본은 lease 시간 안에 heartbeat한 reader가 있으면 승격되지 않는다. reader를 승격할 때는 옛 leader의 sync 목록을 그 reader의 첫 갱신까지 유지한다(스토리지 고장으로 reader가 갱신 전에 실패하면 lease 만료 뒤 sync 대기 사본이 승격). `WitnessClient::reader_heartbeat`, `Heartbeats::start_reader`. 테스트: witness 3개(reader 우선, reader가 사라진 뒤의 대기 사본과 갱신 전후 차이, resign 뒤 즉시), node 1개(TCP로 reader가 sync 대기 사본보다 먼저 지시받음), 프로토콜 roundtrip 확장.

- 단위 3 `44bce8d` main: witness_address가 있는 reader 프로세스는 기동 때부터 `Heartbeats::start_reader`로 heartbeat한다. 승격 지시를 받으면(재생·link 실패보다 먼저 확인) 첫 갱신을 보내 확인받고(실패하면 승격 실패로 종료), lease 갱신 스레드를 시작한 뒤 link·세션·listener·reader를 내리고 같은 프로세스에서 `primary()`로 기동한다(공유 디렉터리의 크래시 복구, 같은 timeline, reader의 설정 파일 그대로; control 파일 epoch와 EPOCH 레코드 기록). reader의 세션은 끊긴다. 테스트: tests/fencing.rs 1개(witness + writer + reader 세 프로세스: 미커밋 트랜잭션을 남긴 writer를 kill -9 → lease와 margin 뒤 reader가 epoch 2의 writer가 됨, 커밋된 행만 보이고 쓰기 가능, 새 timeline 없음, 옛 writer의 writer 기동은 거절, 옛 writer가 reader로 다시 붙어 새 writer를 따라감).

- 단위 4 `731dc8d` replication/server: `primary_address`는 쉼표로 구분한 목록을 받는다(reader와 대기 사본 공통). 연결은 지난번 주소의 다음 주소부터 차례로 시도한다(`receiver::connect`의 `turn`; 연결은 되지만 writer가 아닌 노드가 다른 주소를 가리지 않게 세션이 끝날 때마다 넘긴다). `Msg::Keepalive`에 writer의 `epoch`(control 파일 값, fencing 없으면 0). reader link는 keepalive마다, 그리고 붙어 있는 동안 10ms마다 그 epoch가 `Reader::writer_epoch()`보다 낮으면 연결을 끊고(안전 지점 해제) 다음 주소로 간다. 대기 사본은 epoch를 보지 않는다. 테스트: 설정 1개 확장, 프로토콜 roundtrip, link 1개(없는 주소·옛 epoch의 writer·새 writer 목록에서 새 writer에 붙어 머무름), tests/fencing.rs 1개(witness + writer + reader 둘: writer를 kill -STOP → reader 하나만 승격, 다른 reader는 WAL의 epoch 2를 보고 얼어 있는 writer를 떠나 새 writer에 붙어 따라감, kill -CONT 한 옛 writer는 SIGABRT, 그 INSERT는 없음). tests/fencing.rs의 공유 디렉터리 준비를 `SharedCluster`로 묶었다.

- 단위 5 (이 문서와 같은 커밋) 테스트/문서: tests/fencing.rs 1개(witness + 공유 디렉터리의 writer와 reader + 자기 저장소의 동기 대기 사본: writer를 kill -9 → 동기 대기 사본이 아니라 reader가 승격, 대기 사본은 주소 목록에서 새 writer를 찾아 timeline 1 그대로 이어 받음, 새 writer도 kill -9 → reader가 없으므로 대기 사본이 epoch 3으로 승격하고 두 writer의 커밋이 모두 있음, 미커밋 행은 없음). WAL 수신기 로그가 주소 목록 전체가 아니라 실제로 붙은 주소를 찍도록 고쳤다. docs/SETUP.md에 "writer 장애 시 reader 승격" 절.

22번의 한계: 승격하는 reader의 세션은 끊긴다(PolarDB는 유지). 전환 시간은 lease 만료 대기에 크래시 복구 시간을 더한 것이다(버퍼 풀을 이어 쓰지 않는다). 스토리지 레벨 fencing이 없어, fence 검사를 지난 뒤 멈췄던 옛 writer의 쓰기 하나는 공유 스토리지에 떨어질 수 있다(18번의 TOCTOU 창; 공유 스토리지에서는 새 writer의 데이터를 덮을 수 있다). 새 EPOCH 레코드를 읽기 전의 reader는 깨어난 옛 writer에 잠깐 붙을 수 있다. 대기 사본은 writer의 epoch를 보지 않는다: 얼어 있는 옛 writer와의 연결이 수신 timeout으로 끊긴 뒤 다음 주소로 가는 경로는 시험하지 않았다. 새 writer의 주소 등록소가 없어 primary_address 목록에 없는 노드는 찾지 못한다. 공유 스토리지 자체가 고장이면 reader가 먼저 승격해 실패하고, 대기 사본은 그 reader의 lease까지 지난 뒤 승격한다(witness 단위 테스트만 있고 프로세스 테스트는 없다). reader가 둘 이상일 때 대기 사본까지 있는 구성, 승격한 대기 사본 쪽으로 공유 스토리지 노드들을 되돌리는 절차는 시험하지 않았다.

## 이전 단계에서 넘어온 한계와 미결 사항

- reader(19~21번): 읽기 전용 질의만 받는다. 붙어 있지 않거나 안전 지점 전인 reader, 그리고 얼었다 깨어나 끊긴 것을 아직 모르는 reader는 재생 위치보다 새로운 페이지를 디스크에서 읽을 수 있다: 그런 질의는 57P03으로 실패한다(검사는 문장 단위이고 미래 페이지 수는 reader 전체의 것이라, 다른 세션이 읽은 미래 페이지로도 실패한다; primary_address 없는 reader는 접속을 받지 못한다). 붙은 뒤 안전 지점까지 재생하고 writer가 부착 때 기록한 running-xacts를 읽을 때까지 접속을 거절한다. writer의 vacuum은 reader가 보고한 xmin을 지키지만, 보고가 닿기 전(부착 직후, 끊겨 있던 동안)에 horizon이 이미 지나간 튜플은 지워질 수 있다: 그 튜플이 필요한 스냅샷의 문장은 40001(recovery conflict)로 실패한다. 충돌 검사는 문장이 끝난 뒤 한 번이라 긴 문장은 끝까지 돈 뒤 실패한다(PG는 도중에 취소). 재생은 질의를 기다리지 않는다(max_standby_streaming_delay 같은 유예 없음). writer가 DROP한 테이블을 옛 스냅샷으로 읽는 문장도 40001이고, writer가 파일을 지운 뒤 reader가 그 커밋을 재생하기 전의 짧은 순간에는 아직 DROP을 모르는 새 스냅샷의 문장도 같은 오류를 받을 수 있다(다시 시도하면 된다). reader는 삭제된 relation의 id를 재시작 전까지 기억한다(DROP 하나에 4바이트). writer의 CREATE INDEX는 이미 죽은 버전을 색인하지 않으므로, 그 버전이 보이는 reader 스냅샷이 새 인덱스로 찾으면 빠질 수 있다(PG의 indcheckxmin에 해당하는 처리 없음; 확인하지 않음). 떠나 있는 reader의 xmin은 잡아 두지 않는다(슬롯 없음). 오래 열린 reader 스냅샷은 writer의 vacuum을 그만큼 막는다(PG hot_standby_feedback과 같음; 한도 없음). writer 종료 체크포인트 뒤에 붙은 reader는 running-xacts 기록을 받지 못한다(종료 뒤 WAL은 닫힘, 2026-12-19). Describe(extended 프로토콜)는 안전 검사 없이 카탈로그를 읽는다. reader의 pg_stat_activity·pg_locks는 그 reader의 세션만 보이고, 테이블 통계(pg_stat_user_tables)는 writer의 메모리에 있어 reader에서는 writer의 값을 보여 주지 않는다. 제외 통지는 유실될 수 있다(끊김으로 처리). 제외 판단은 재생 위치만 본다(reader의 질의 부하는 모름). 시작한 timeline에 머문다(reader 승격은 timeline을 바꾸지 않는다; 공유 디렉터리의 timeline이 바뀌면 reader를 다시 띄운다). writer에 붙지 않은(primary_address 없음, 또는 끊긴) reader가 필요한 WAL 세그먼트는 보존되지 않는다: 인덱스가 가리키는 레코드가 지워졌으면 그 페이지 load가 오류이고, 아직 읽지 않은 세그먼트가 지워졌으면 알아채지 못하고 멈춘다(primary_address가 있으면 다시 붙을 때 거절되어 FATAL로 끝나고, 재시작하면 새 redo부터 다시 시작). reader도 max_wal_senders 한 자리를 쓴다. pg_stat_replication에서 대기 사본과 구분되는 컬럼이 없다(application_name으로 구분). `--role`은 writer와 reader만 받는다(대기 사본은 control 파일이 정한다).

- (6단계에서 해소) 미커밋 행 비가시, 커밋 flush 후 hint, 동시 delete/update 보호.
- B+Tree 엔트리에는 가시성 정보가 없다: 인덱스 스캔은 heap에서 다시 확인해야 한다 (`fetch_visible`). unique 검사는 10단계.
- (9단계에서 해소) Read Committed의 EvalPlanQual.
- (7단계에서 해소) xmin horizon 추적.
- vacuum은 죽은 TID를 전부 메모리에 담는다 (PG는 maintenance_work_mem 단위 배치).
- FSM은 메모리 기반이라 재시작 후 다음 vacuum까지 비어 있다 (r8). update의 새 버전은 FSM을 쓰지 않는다.
- 삭제된 B+Tree 페이지는 재사용하지 않는다. 부모의 마지막 자식인 빈 leaf와 빈 내부 페이지는 삭제하지 않는다 (r8).
- 빈 leaf 삭제는 부모를 찾으려고 부모 레벨을 왼쪽부터 훑는다 (큰 인덱스에서 느림).
- CLOG 잘라내기 없음.
- (30번에서 해소) 카탈로그 캐시: writer에 공유 캐시(r34). reader 노드에는 아직 없어 조회마다 카탈로그를 읽는다. 캐시 미스 때 인덱스의 sys_index 행 찾기는 sys_index 스캔.
- 크래시 당시 진행 중이던 CREATE의 파일은 고아로 남는다 (PG와 같은 한계).
- unique 오류 후 트랜잭션은 abort해야 한다 (넣은 heap 행이 남음). (37번에서 완화) savepoint가 있으면 ROLLBACK TO로 되돌리고 블록을 이어 간다.
- (9단계에서 해소) SQL DDL.
- SQL: `USING (...) AS 별칭` 없음, 한 인덱스에 IN 목록 둘 이상은 쓰지 않음. (RIGHT/FULL JOIN, USING/NATURAL은 재개 지점 36번에서 해소, 윈도 함수·ALTER TABLE·시퀀스는 재개 지점 35번에서 해소, 서브쿼리·CTE·UNION·EXPLAIN은 r35, RETURNING은 재개 지점 34번에서 해소)
- 제약: (ALTER TABLE ADD/DROP CONSTRAINT는 재개 지점 35번에서 해소) CHECK/DEFAULT는 문장마다 텍스트를 다시 파싱·바인딩한다 (캐시 없음). 이름 길이 63바이트 절단 없음. UNIQUE NULLS NOT DISTINCT 미지원.
- 열 목록 없는 `INSERT INTO t SELECT * FROM 더 좁은 테이블`은 PG와 달리 오류 (VALUES와 명시적 select 목록은 PG처럼 앞 컬럼만 채움).
- FK: NO ACTION도 행 단위 즉시 검사 (PG는 문장 끝 검사라 `UPDATE p SET id = id + 1`처럼 키를 밀어내는 문장이 PG에서는 되고 여기서는 실패할 수 있음, r13). 자식 쪽 검사도 행 단위라 한 INSERT 안에서 뒤 행을 참조하는 앞 행은 실패. MATCH FULL, DEFERRABLE 없음. 자식 인덱스가 없으면 부모 삭제마다 자식 전체 스캔.
- (13단계에서 해소) 키 잠금 상한, lock_timeout, autovacuum 설정은 tidemark.conf로 노출.
- 통계(r14): 메모리에만 있어 재시작(정상 종료 포함)하면 초기화된다 (PG는 정상 종료 시 보존). vacuum이 덮어쓰는 동안 반영된 변경 일부가 사라질 수 있다(PG와 같은 경쟁). seq_scan/idx_scan 등 읽기 통계, n_mod_since_analyze, pg_stat_all_tables/sys 뷰 없음. 시각은 timestamp(UTC).
- VACUUM은 테이블 하나 또는 전체만 (sqlparser가 `VACUUM a, b`와 `VACUUM (옵션)`을 파싱하지 못함). FULL 등 옵션 0A000. pg_stat_user_tables는 쓰기 시도 시 42P01(PG는 뷰 변경 오류).
- autovacuum: 스레드 하나가 테이블을 순서대로 처리, 실행 중 충돌 lock 요청이 와도 스스로 취소하지 않음 (DDL이 기다림). 삽입 기반 autovacuum과 테이블별 설정 없음. 설정은 구조체로만 받음 (13단계에서 노출). 오류는 stderr.
- 플래너 통계 없음: 규칙 기반 플래너 유지 (r14). 부모의 다른 컬럼만 바꾸는 UPDATE는 키 잠금을 잡지 않는다 (PG의 FOR NO KEY UPDATE와 같은 효과).
- 커밋 `e05041c`(DESIGN r13 문서 커밋)에 키 잠금 코드가 함께 들어갔다 (다음 커밋 `a48db1b`가 그 설명).
- NUMERIC(r31, 23번): DETAIL 줄 없음(SqlError에 DETAIL 필드가 없다). 입력의 `0x`/`0o`/`0b` 접두사 없음. 수만 자리끼리의 나눗셈은 느리다(digit마다 이진 탐색). numeric 함수는 abs/round/trunc/ceil/floor/sign/mod (sqrt, power, ln, exp, div, to_char 없음). `round(x)`/`trunc(x)`의 정수·unknown 인자는 PG처럼 float8 버전.
- SI 트랜잭션의 첫 스냅샷은 테이블 lock 대기 전에 잡힌다 (PG는 lock 후).
- 인덱스 스캔은 시작할 때 범위의 TID를 모두 모은다. (44번에서 해소) hash join/집계/정렬/nested loop의 내부 입력은 전부 메모리 (r11).
- (44번에서 메모리는 해소: work_mem을 넘으면 디스크에 둔다) 결과는 문장 단위로 모두 모은 뒤 반환한다 (extended의 max_rows도 다 실행한 결과를 나눠 보냄).
- NOTICE/WARNING은 문자열 목록을 서버가 NoticeResponse로 바꾼다 (SQLSTATE는 01000/00000 고정).
- 플래너는 Project/Aggregate 위의 조건을 내려보내지 않는다. 인덱스 선택은 `컬럼 op 상수`와 `컬럼 IN (상수, ...)`(인덱스마다 목록 하나, 재개 지점 36번)만. IS NULL과 타입 변환된 컬럼은 제외하되, 정수 컬럼을 더 넓은 정수와 비교하는 것은 된다.
- (해소, 2026-12-16) HOT 갱신(DESIGN r35). 인덱스 키가 바뀌거나 같은 페이지에 자리가 없으면 모든 인덱스에 새 엔트리를 넣는다.
- lock manager는 전역 mutex 하나 (PG는 16 파티션). 행 갱신 대기는 공정성 보장 없음 (r7).
- 크래시 한 번마다 인덱스 엔트리 없는 미커밋 heap 행이 남을 수 있음 (보이지 않음, vacuum 대상).
- (해소, 재개 지점 45번) TOAST 없음. 인덱스 키(약 2KB)와 시스템 카탈로그의 행은 여전히 제한이 있다.
- smgr DROP 레코드 없음.
- 복제 모드(r24): 동기 대상은 따라잡은 대기 사본 중 아무나 하나(이름별 우선순위 없음). 커밋 대기는 문장 취소·statement_timeout으로 멈출 수 있다(27번, 커밋은 로컬에 남고 WARNING). 기다리던 중 운영 노드가 죽으면 그 커밋은 재기동 뒤 로컬에 커밋되어 있다(PG와 같음). 강등된 동안의 커밋은 대기 사본에 없을 수 있다. replication_mode는 재시작해야 바뀐다.
- fencing(r25, 18번 단위 3까지): 검사는 StorageBackend를 지나는 쓰기만 본다 — 아카이브 디렉터리와 베이스 백업 디렉터리 쓰기는 검사하지 않는다(옛 운영 노드의 아카이브는 r17의 내용 비교가 검출). 대기 사본은 lease 없이 쓴다(받은 WAL의 재생). lease 없이는 종료 체크포인트도 쓰지 못해, witness가 죽은 채 lease가 만료된 운영 노드의 정상 종료는 abort로 끝난다(다음 기동이 복구). ha 모드에서는 수동 승격이 없다(`tidemark promote` 거절, promote 파일 무시): 전환은 운영 노드의 정상 종료로 한다. 따라서 sync 대기 사본이 붙은 운영 노드는 설정 변경을 위한 재시작도 전환이 된다. 대기 사본의 heartbeat 주기는 1초 고정이다. witness가 재시작하면 sync 목록과 resign을 잊어, leader가 다시 갱신할 때까지 자동 승격이 없다. 강등 확인을 기다리는 커밋은 witness에 닿지 못하면 lease 만료(다음 쓰기의 abort)까지 풀리지 않는다.
- 전환(r22, r23): 수동만(자동 전환과 fencing은 18단계). 크래시한 옛 운영 노드와 분기점을 넘은 대기 사본은 `tidemark rewind`(38번)나 새 베이스 백업으로 만든다. 실행 중 primary_address 변경 없음(재시작). 운영 노드의 종료는 연결된 대기 사본만 기다린다. replay_lsn 피드백은 메시지에 답할 때만 가서 한가한 운영 노드에서는 keepalive 주기만큼 늦다.
- 백업·PITR(r16): 베이스 백업은 서버 쪽 디렉터리에만 쓴다(네트워크 백업은 15단계 이후), 한 번에 하나. pg_current_wal_lsn()·pg_switch_wal()은 pg_lsn이 없어 text. `SELECT tidemark_base_backup('x')`는 PG의 레코드 한 컬럼 대신 세 컬럼. 아카이브 복구 중 세그먼트는 아카이브를 우선한다. 아카이브 정리(오래된 세그먼트 삭제)는 운영자가 한다. `--archive` 없이 복원한 두 클러스터는 같은 timeline이 될 수 있다 (같은 아카이브에 쓰면 r17로 검출만 함).
- WAL: insert lock 하나, flush 시 버퍼 복사, 메모리 버퍼 상한 없음.
- 버퍼 풀 크기 검사는 세션당 16 pin 추정에 기댄다 (측정한 상한 아님; B+Tree insert는 레벨당 약 2개 pin).
- (20번에서 해소) ha 모드에서 모든 victim의 flush가 보류될 때의 동작.
- 관측성: 자체 stderr 로그(r15). tracing 도입 여부는 open_questions에 남아 있다.
- 복제(r19~r21): async만 (sync는 17단계). 전송은 암호화하지 않는다. 슬롯 없음: 끊긴 대기 사본의 세그먼트는 보존하지 않고, 실행 중인 대기 사본은 아카이브로 출처를 바꾸지 않는다(재시작 필요). 대기 사본은 읽기 질의를 받지 않는다(hot standby는 3단계). 대기 사본 쪽 아카이브·연쇄 복제 없음. restartpoint 동안 재생이 멈춘다. pg_stat_replication의 LSN은 text이고 sender는 pg_stat_activity에 없다.
- 서버(r15, r33, r34, r36): TLS는 ssl = on일 때만, 클라이언트 포트만(36번). 프로토콜 3.0만. 인증은 trust/SCRAM(25번). 문장 취소·statement_timeout은 27번에서 해소. COPY는 35번(r36 [COPY]: binary·PROGRAM 없음, 행 단위 삽입). pg_catalog·information_schema 없음(tm_* 뷰와 SHOW TABLES/DESCRIBE만, psql `\d`와 JDBC 메타데이터 조회 불가). prepared 문장은 바인딩 결과를 재사용(30번). 파라미터 타입은 추론하지 않음(ParameterDescription은 지정 없으면 text). 완료된 포털 재실행은 EmptyQueryResponse. 남은 행이 정확히 max_rows면 PG와 달리 바로 CommandComplete.
- `listen_addresses='*'`는 0.0.0.0만 받는다 (IPV6_V6ONLY를 설정할 수 없어 [::] bind가 실패, 로그만 남김). startup의 알 수 없는 파라미터는 FATAL 42704. database/user 이름은 검사하지 않음.
- SET은 롤백되지 않음(SET LOCAL과 SHOW ALL은 재개 지점 36번에서 해소). pg_locks의 FK 키 잠금은 locktype 'key'(PG에 없음). pg_stat_activity에 backend_type 등 없음. 내장 세션(db.session())도 목록에 보인다.
- 종료 시 실행 중인 문장은 끝날 때까지 최대 5초 기다리고, 그 뒤에는 남겨 둔 채 체크포인트 후 종료 (미완료 트랜잭션은 다음 기동 시 복구가 abort).
- 커밋 `f6fbe37`은 컴파일되지 않는 tests/psql.rs를 담았다 (검사 실패를 확인하지 않고 커밋; 다음 커밋 `ce2a1ab`이 수정).
