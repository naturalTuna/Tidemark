# 비교 벤치마크 (29번)

Tidemark와 PostgreSQL 18.3을 같은 머신, 같은 설정으로 비교한 결과다. 측정 방법과 다시 돌리는 법은 `bench/README.md`, 원본 수치는 `bench/results/*.csv`.

## 환경과 조건 (2026-12-12)

- KVM VM 4 vCPU (i7-1165G7), 메모리 3.6GB, 디스크는 회전 디스크로 표시되는 가상 디스크(XFS). 결과의 절대값보다 두 시스템의 차이가 의미 있다.
- Tidemark: `make native`(glibc) release 빌드, 커밋 `5df0459` + now()/CURRENT_TIMESTAMP 추가.
- 공통 설정: shared_buffers 128MB, fsync·동기 커밋 on, full-page writes, 체크포인트 5분 또는 WAL 256MB, autovacuum on(기본 주기 1분). PG는 `--locale=C`, data checksums는 PG 18 기본(on).
- 큰 차이 하나: Tidemark는 데이터 파일을 O_DIRECT로 읽고 쓴다(OS 페이지 캐시를 쓰지 않음). PG는 OS 캐시를 거친다. 버퍼 풀보다 큰 데이터에서는 PG가 OS 캐시라는 두 번째 캐시를 덤으로 가진다.
- 데이터: pgbench 스키마(char 대신 varchar), 같은 INSERT 파일로 적재(1000행씩). scale 1 = 계좌 10만 행(버퍼 풀에 들어감), scale 10 = 100만 행(약 130MB, 들어가지 않음).

## 1. 처리량 (pgbench, 20초씩, TPS)

TPC-B 유사(`bench/tpcb.sql`: 계좌·창구·지점 갱신, 조회, 이력 삽입):

| scale | 클라이언트 | Tidemark simple | PG simple | Tidemark prepared | PG prepared |
|---|---|---|---|---|---|
| 1 | 1 | 105 | 235 | 80 | 178 |
| 1 | 4 | 72 | 269 | 70 | 226 |
| 1 | 8 | 73 | 235 | 94 | 247 |
| 10 | 1 | 184 | 218 | 110 | 200 |
| 10 | 4 | 221 | 432 | 226 | 452 |
| 10 | 8 | 242 | 687 | 227 | 707 |

기본키 점 조회(`bench/select.sql`):

| scale | 클라이언트 | Tidemark simple | PG simple | Tidemark prepared | PG prepared |
|---|---|---|---|---|---|
| 1 | 1 | 3,358 | 5,718 | 3,095 | 6,466 |
| 1 | 4 | 15,699 | 25,814 | 16,825 | 39,171 |
| 1 | 8 | 13,854 | 18,950 | 11,224 | 25,183 |
| 10 | 1 | 3,874 | 3,817 | 3,168 | 6,397 |
| 10 | 4 | 12,105 | 26,629 | 12,872 | 37,595 |
| 10 | 8 | 12,914 | 18,606 | 9,825 | 29,187 |

INSERT만(`bench/insert.sql`, 갱신이 몰리는 행 없음, scale 10, 15초): Tidemark 1 클라이언트 424 / 8 클라이언트 681, PG 240 / 1,055.

적재(INSERT 1000행씩): scale 1 Tidemark 3.2초 / PG 1.3초, scale 10 Tidemark 45.5초 / PG 13.2초.

### 읽는 법

- **갱신이 한 행에 몰리면 Tidemark가 시간이 갈수록 느려진다.** scale 1의 지점 행은 하나라 모든 트랜잭션이 같은 행을 갱신한다. Tidemark는 죽은 버전을 VACUUM에서만 정리하고(PG는 HOT 갱신과 페이지 접근 시 pruning), 인덱스 스캔이 그 행의 모든 버전을 확인한다. 같은 부하(4 클라이언트, 20초)에서 autovacuum 주기를 1분에서 1초로 줄이면 126 → 207 TPS, 측정 끝의 죽은 버전은 2,515 → 86개였다. 개선 후보: 페이지 접근 시 pruning, HOT 갱신, 인덱스 항목의 죽음 표시(PG의 kill_prior_tuple).
- **TPC-B가 클라이언트 수만큼 늘지 않는다 (원인 미확인).** scale 10, 8 클라이언트에서 Tidemark 242 대 PG 687. autovacuum 1초에서도 261이라 위의 원인만은 아니다. INSERT만 하는 부하에서는 8 클라이언트에서 681까지 늘어 그룹 커밋은 동작한다. 행 잠금 대기와 깨우기 경로(잠금 테이블 하나의 mutex와 condvar, 전부 깨우기)가 다음 분석 대상이다.
- **prepared가 Tidemark에는 이득이 없다.** PG는 prepared에서 점 조회가 1.5배 빨라진다(계획 캐시). Tidemark는 Bind마다 다시 바인딩·계획하고(DESIGN r15), 카탈로그 캐시도 없어 문장마다 카탈로그를 읽는다(DESIGN r10). 단순 조회의 1.7~2.3배 차이 대부분이 문장당 고정 비용이다. 개선 후보: 카탈로그 캐시, prepared 문장의 계획 재사용.
- **단일 클라이언트 커밋은 Tidemark가 빠르다.** INSERT 1 클라이언트 424 대 240. WAL을 O_DIRECT로 쓰고 커밋당 fsync 하나라서로 보인다(PG는 OS 캐시를 거친 fdatasync).
- **적재가 3.4배 느리다.** 문장 파싱·바인딩 비용과 행마다의 인덱스 삽입 경로. COPY가 없다.
- 실패한 트랜잭션은 양쪽 모두 0건.

## 2. 크래시 복구 (scale 10, TPC-B 2만 트랜잭션 후 kill -9)

체크포인트 직후(정상 재시작) 4 클라이언트 × 5,000 트랜잭션을 돌리고(그동안 체크포인트를 막음) kill -9, 재시작부터 접속을 받을 때까지의 시간. 3회.

| | 재생할 WAL | 복구 시간 | 처리 속도 | 복구 후 |
|---|---|---|---|---|
| Tidemark | 81~84 MB | 2.9 / 3.5 / 4.0초 | 20~29 MB/s | 3회 모두 커밋 2만 건 그대로, 잔액 일치 |
| PG 18 | 60~71 MB | 3.3 / 5.9 / 4.2초 | 10~22 MB/s | 3회 모두 커밋 2만 건 그대로, 잔액 일치 |

- 비슷한 수준이다. 같은 작업에 Tidemark의 WAL이 13~40% 많다(추정: 64비트 xid를 담는 35B 튜플 헤더, HOT이 없어 갱신마다 인덱스 레코드도 남음; 양쪽 모두 wal_compression 없음).
- 커밋된 트랜잭션은 모두 남았고 지점·창구·계좌 잔액 합이 이력 합과 같았다(양쪽).
- PG는 OS 캐시에 데이터 페이지가 남아 있을 수 있다(같은 VM에서 프로세스만 죽였으므로). Tidemark는 O_DIRECT라 해당 없음. 머신 전체 장애에서는 PG도 디스크에서 읽어야 한다.

## 3. 전환 RTO (TPC-B 부하 중 운영 노드 kill -9 → 대기 사본에서 쓰기 커밋까지)

양쪽 모두 동기 복제(Tidemark 기본 replication_mode = sync, PG synchronous_standby_names = '*'), scale 1, 4 클라이언트 부하 5초 뒤 kill -9. 3회.

| 시나리오 | RTO | 장애 감지 |
|---|---|---|
| Tidemark 수동 (`tidemark promote`를 kill 직후 실행) | 0.92 / 1.10 / 1.12초 | 포함 안 됨 (운영자) |
| PG 수동 (`pg_ctl promote`를 kill 직후 실행) | 0.15 / 5.23 / 0.14초 | 포함 안 됨 (운영자 또는 Patroni 등) |
| Tidemark 자동 (witness, lease 2초, margin 200ms) | 2.85 / 2.90 / 3.17초 | 포함 |
| Tidemark 자동 (witness 기본값, lease 10초, margin 2초) | 11.89 / 11.93 / 12.47초 | 포함 |

- **수동 승격 자체는 PG가 약 6배 빠르다.** Tidemark의 약 1초는 `promote` 파일을 100ms마다 확인하는 것, 승격 전 받은 WAL을 끝까지 재생하고 restartpoint를 쓰는 것, 새 timeline과 history 파일을 만드는 것에 쓰인다(세부 시간은 재지 않음). PG는 체크포인트 없이 end-of-recovery 레코드만 쓰고 바로 쓰기를 받는다(fast promotion). 개선 후보: promote 신호를 파일 확인 대신 즉시 전달, 승격 시 restartpoint를 뒤로 미루기.
- PG 2회째의 5.2초는 이상값이다. 원인은 확인하지 못했다(대기 사본의 재생 지연이나 promote 신호 처리 시점으로 추정).
- **자동 전환은 Tidemark에만 내장되어 있다.** RTO ≈ lease + margin + 약 0.7~1초(승격). 기다리는 lease는 옛 운영 노드가 아직 쓰고 있을 가능성을 배제하는 값이라(fencing), 줄이면 RTO가 줄고 lease 갱신 실패에 더 민감해진다. PG는 외부 도구가 필요하다(Patroni 기본 ttl 30초, loop_wait 10초; 측정하지 않음).
- 동기 복제라 커밋을 확인받은 트랜잭션은 잃지 않는다(Tidemark는 18번 통합 테스트에서 확인; 이 측정에서는 쓰기 가능 시점만 쟀다).

## 4. 정적(musl) 빌드 대 native(glibc) 빌드

같은 Tidemark 코드, scale 1, 15초:

| 부하 | 클라이언트 | native | musl 정적 |
|---|---|---|---|
| 점 조회 | 1 | 4,417 | 2,347 |
| 점 조회 | 8 | 16,503 | 3,202 |
| TPC-B | 1 | 110 | 94 |
| TPC-B | 8 | 127 | 122 |

- **musl 정적 빌드는 CPU를 쓰는 부하에서 크게 느리다**(점 조회 8 클라이언트에서 5분의 1). musl의 malloc이 스레드 간 경합에 약한 것으로 추정한다(측정은 하지 않았다). 실행기가 행마다 `Vec`을 할당하는 등 할당이 잦다. fsync가 지배하는 TPC-B에서는 차이가 작다.
- 결정 필요(docs/notes.md): `make`의 기본을 native로 바꿀지, 정적 빌드에 할당기(예: 순수 Rust 할당기)를 넣을지, 실행기의 할당을 줄일지.

## 요약: 어디에 쓸 만하고 무엇이 모자라나

- **정합성과 복구는 PG와 같은 수준이다.** 크래시 복구 시간이 비슷하고, 크래시와 전환 뒤에 커밋된 데이터가 남았다.
- **HA는 Tidemark의 강점이다.** witness로 fencing과 자동 전환이 내장되어, 외부 도구 없이 lease 2초에서 약 3초 안에 쓰기가 재개된다. 수동 승격만 비교하면 PG가 빠르다.
- **처리량은 PG의 30~60%다.** 원인 셋:
  1. 문장당 고정 비용(계획·카탈로그 캐시 없음): 점 조회 1.7~2.3배.
  2. 갱신 몰림(HOT·pruning 없음): scale 1 TPC-B 3~4배.
  3. 동시 갱신 트랜잭션이 늘지 않음(원인 미확인): scale 10 TPC-B 8 클라이언트 2.8배.
- **단일 클라이언트 커밋 지연은 Tidemark가 낫다**(INSERT 1 클라이언트 1.8배).
- **다음 개선 순서 제안** (비교 가치와 효과 기준):
  1. 카탈로그 캐시와 계획 재사용
  2. 페이지 접근 시 pruning(HOT는 그다음)
  3. TPC-B 동시성 원인 분석(프로파일링)
  4. 정적 빌드의 할당기
