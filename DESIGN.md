# 설계 문서 (Single Source of Truth)

이 문서는 채팅(설계 리뷰)과 Claude Code(구현) 양쪽에서 같은 내용으로 사용한다.
decisions의 변경은 채팅 리뷰를 거친 뒤에만 반영하고, 반영 시 아래 변경 이력에 남긴다.

## 변경 이력
- r50 (2026-12-31)
  - [추가] [B+Tree]의 중복 키 목록 (재개 지점 48번): 같은 키의 TID를 차이값으로 압축해 한 항목에 둔다(B안). [GIN 인덱스]의 "키를 행마다 반복 저장해 PG보다 크고"를 대체. (B안은 사용자 승인, 세부는 구현 중 추천대로 정함)
  - [수정] [GIN 인덱스]의 "생성: 엔트리를 64MB씩 정렬해 넣는다"를 정렬해서 짓는 [인덱스 생성]으로 대체. (재개 지점 47번, 사용자 승인으로 docs/notes.md에서 이동)
  - [추가] [인덱스 생성], jsonb를 저장된 바이트로 읽기, GIN 엔트리의 문장 단위 묶음, fallocate 파일 확장, 조인·정렬의 필요한 컬럼만. (위와 같음)
- r49 (2026-12-31)
  - [추가] [GIN 인덱스] (재개 지점 46번): 기존 B+Tree에 `(추출한 키, TID)`를 여러 개 넣는 역색인(A안). [배열]의 "GIN은 없어"를 대체. (A안과 범위는 사용자 승인, 세부는 구현 중 추천대로 정함)
  - [추가] [큰 값] (재개 지점 45번): [스토리지]의 "overflow 처리(TOAST 유사)를 둔다"를 구체화. (구현 중 추천대로 정함, 사용자 승인으로 docs/notes.md에서 이동)
- r48 (2026-12-31)
  - [수정] hash join, 집계, 정렬, DISTINCT를 메모리 안에서만 처리한다는 결정([SQL 실행] r11)을 문장 단위 메모리 예산과 임시 파일로 대체: [질의 메모리] 추가 (재개 지점 44번). (구현 중 추천대로 정함, 사용자 승인으로 docs/notes.md에서 이동)
  - [추가] [json] (재개 지점 44번). (위와 같음)
- r47 (2026-12-31)
  - [수정] TimeZone을 UTC로 고정한다는 결정([세션 설정] r15, [데이터 타입] r44)을 세션별 실제 시간대로 대체: [시간대] 추가. (사용자 승인)
  - [수정] 배열은 텍스트이고 컬럼 타입이 될 수 없다는 결정([pg_catalog와 information_schema] r46)을 저장되는 1차원 배열 타입으로 대체: [배열] 추가. json은 별도 작업. (사용자 승인)
  - [추가] [커서], [세션에 작용하는 함수](advisory lock, set_config) (재개 지점 43번). (범위는 사용자 승인, 세부는 구현 중 추천대로 정함)
  - [추가] [버퍼 풀]에 순차 읽기 미리 읽기, [스토리지]에 파일 공간 예약(재개 지점 41번). [프로토콜]에 매개변수 타입 추론과 오류를 바로 보내기, [세션 설정]에 읽기 전용 트랜잭션, [SQL 실행]에 select 목록의 집합 반환 함수(42번). (구현 중 추천대로 정함, 사용자 지시로 docs/notes.md에서 이동)
- r46 (2026-12-29)
  - [추가] [행 처리] (재개 지점 39번): 필요한 컬럼만 해석, 행 버퍼 재사용, 키 해시 테이블, 인덱스 스캔 묶어 읽기. (구현 중 추천대로 정함, 사용자 승인으로 docs/notes.md에서 이동)
  - [추가] [pg_catalog와 information_schema] (재개 지점 40번): 범위는 psql의 `\d` 계열과 기본 information_schema(A안). open_questions의 "pg_catalog 호환 범위"를 이 항목으로 옮김. (범위는 사용자 승인, 세부는 구현 중 추천대로 정함)
  - [수정] [카탈로그 조회 뷰]의 "스키마 한정 이름은 없다: psql `\d`는 여전히 동작하지 않는다"(r34)를 위 항목으로 대체.
- r45 (2026-12-29)
  - [추가] [인덱스 순서] (재개 지점 38번): 정렬을 인덱스 순서로 대신하는 규칙(A안), 역방향 스캔, top-N 정렬, min/max. (사용자 승인)
  - [수정] [B+Tree]의 "플래너는 아직 인덱스 순서로 정렬을 대신하지 않으므로"(r44)를 대체.
- r44 (2026-12-29)
  - [추가] [뷰], [조인과 IN 목록], [CI] (재개 지점 36·37번). [데이터 타입]에 SMALLINT, DATE, TIMESTAMPTZ, UUID, BYTEA, CHAR(n). [B+Tree]에 DESC와 NULLS FIRST, 부분 인덱스. [ALTER TABLE]에 ALTER COLUMN TYPE. [인증과 접속]에 VALID UNTIL과 CONNECTION LIMIT. [테이블 권한]에 TRUNCATE. [시퀀스와 IDENTITY]에 ALTER SEQUENCE와 OWNED BY. (사용자 승인)
  - [수정] now()류의 타입(r34의 timestamp)을 timestamptz로 바꿈: 클라이언트가 보는 결과 타입이 바뀐다. LOCALTIMESTAMP만 timestamp. (사용자 승인)
  - [수정] [세션 설정]의 "SET LOCAL은 0A000"(r15), [reader 노드]의 "reader를 구분하는 열 없음"(r27), [전환과 timeline]의 "100ms마다"와 "pid 파일이 없어"(r22), [Rewind]의 "--archive로 읽기는 이후"(r38)를 대체.
  - [추가] [서버 실행]에 데이터 디렉터리 잠금(재개 지점 27번), [버퍼 풀]에 대량 flush의 병렬 쓰기(28번). (구현 중 추천대로 정함, 사용자 지시로 docs/notes.md에서 이동)
  - [수정] control 파일 버전 5: 이전 데이터 디렉터리는 기동을 거부한다 (initdb 다시).
- r43 (2026-12-29)
  - [추가] [윈도 함수], [ALTER TABLE], [시퀀스와 IDENTITY] (재개 지점 35번). (구현 중 추천대로 정함, 사용자 지시로 docs/notes.md에서 이동. 아래 항목도 같음)
  - [추가] [행 잠금과 ON CONFLICT] (재개 지점 34번): SELECT ... FOR UPDATE, INSERT ... ON CONFLICT, TRUNCATE. [서브쿼리와 CTE]의 "INTERSECT/EXCEPT는 0A000"을 해시 방식으로 대체. [Savepoint]에 판정을 페이지 latch 안에서 한다는 규칙 추가. [WAL 스트리밍 복제]에 첫 keepalive까지의 10초 제한 추가.
  - [수정] (재개 지점 31번) [문장 취소와 statement_timeout]의 "정수 리터럴만"을 질의가 고른 pid로 확장. [reader 승격]의 "대기 사본은 보지 않는다"를 대기 사본도 지난 epoch의 운영 노드를 떠나는 것으로 대체. [체크포인트]에 checkpoint_completion_target(분산 쓰기), [서버 실행]의 max_wal_size 의미를 "복구가 재생할 WAL의 목표 상한"으로 변경.
  - [수정] [SQL 실행]의 "윈도 함수는 이후로 미룬다"(r35)와 [제약조건]의 "ALTER TABLE ADD/DROP CONSTRAINT는 이후로 미룬다"(r12)를 위 항목으로 대체. [내구성]의 rmgr에 sequence 추가.
  - [수정] control 파일 버전 4: 이전 데이터 디렉터리는 기동을 거부한다 (initdb 다시).
- r42 (2026-12-23)
  - [추가] [테이블 권한] (재개 지점 32번): 테이블 소유자, 시스템 테이블 sys_privilege, GRANT/REVOKE, ALTER TABLE ... OWNER TO, 문장별 권한 검사와 소유자 검사, 뷰 tm_privileges. (사용자 승인)
  - [수정] [인증과 접속]의 "GRANT/객체 권한은 없다"를 위 항목으로 대체. [카탈로그 조회 뷰]에 tm_privileges와 tm_tables.owner 추가.
  - [수정] control 파일 버전 3: 이전 데이터 디렉터리는 기동을 거부한다 (initdb 다시).
- r41 (2026-12-23)
  - [추가] [운영 기능] (재개 지점 30번): pg_terminate_backend, idle_in_transaction_session_timeout, sd_notify, SIGHUP·pg_reload_conf()로 설정과 TLS 파일 reload, 뷰 tm_settings. (구현 중 추천대로 정함, 사용자 지시로 docs/notes.md에서 이동)
  - [수정] [패키징]의 "Type=simple, reload 없음, sd_notify 없음", [TLS]의 "재적재 없음", [세션 설정]의 고정 목록을 위 항목으로 대체.
- r40 (2026-12-22)
  - [수정] [전환과 timeline]의 승격 절차(r22): 승격 때 restartpoint와 재생한 페이지 쓰기를 하지 않는다. 기동은 재생에 쓴 버퍼 풀을 그대로 엔진의 풀로 쓰고, 대기 사본의 승격으로 시작한 아카이브 복구는 종료 체크포인트 대신 END_OF_RECOVERY 레코드와 control 파일 쓰기 한 번으로 새 timeline에 들어간 뒤 체크포인트를 checkpointer에 맡긴다 (PG fast promotion). (사용자 지시로 추천안 B 다음 C, docs/notes.md "Decision needed: faster promotion"에서 이동)
- r39 (2026-12-22)
  - [수정] [프로토콜]의 파라미터 항목(r34): prepared 문장은 "항상 custom plan" 대신 바인딩과 최적화를 한 번 하고 그 물리 계획(generic plan)을 캐시한다. 실행마다 파라미터를 값으로 바꾸고 인덱스 key 범위만 그 값으로 정한다 (사용자 지시로 추천안 B, docs/notes.md "결정 필요: prepared 문장의 실행 계획 재사용"에서 이동).
- r38 (2026-12-18)
  - [추가] [Rewind] (38단계, PG pg_rewind): 분기점과 공통 체크포인트, 대상 WAL을 공통 체크포인트의 redo 지점부터 읽어 바뀐 블록 모으기, 파일 처리(설정 파일은 대상 것 유지), 소스 WAL과 history 복사, control 파일을 마지막에, 크래시한 대상도 복구 없이, 로컬·네트워크 소스. (구현 중 추천대로 정함, 사용자 지시로 docs/notes.md에서 이동)
  - [수정] [fencing과 자동 전환 세부]의 옛 운영 노드 처리와 [전환과 timeline]의 "pg_rewind 없음"·"범위 밖: pg_rewind"를 [Rewind]로 대체.
  - [추가] tasks에 38번.
- r37 (2026-12-17)
  - [수정] [트랜잭션과 동시성 제어]의 "SAVEPOINT와 하위 트랜잭션은 지원하지 않는다"(r7)를 [Savepoint](37단계)로 대체: 하위 트랜잭션 xid 없이 savepoint 이후 변경 튜플 목록을 보상 undo로 되돌린다 (사용자 지시로 추천안 B, PG subxid 방식 대신).
  - [추가] [Savepoint] (37단계): undo 목록과 savepoint 스택, heap kill/revive와 UNDO WAL 레코드, 세션의 FailedInBlock 상태와 오류 코드, lock 유지, PG·Oracle·InnoDB와 비교.
  - [추가] tasks에 37번.
- r36 (2026-12-17)
  - [수정] [인증과 접속]: TLS 연결(36단계)에서 SCRAM-SHA-256-PLUS와 tls-server-end-point 채널 바인딩을 지원한다. r33의 "TLS가 없으므로 채널 바인딩(-PLUS)은 없다"를 대체. 해시를 정할 수 없는 인증서는 -PLUS를 알리지 않는다. (사용자 지시로 추천대로 변경)
  - [추가] [TLS] (36단계): rustls + aws-lc-rs, 클라이언트 포트만, ssl 설정 네 가지와 키 파일 권한 검사, SSLRequest 협상과 버퍼 끼워 넣기 거절, access.conf 넷째 열 ssl/nossl, pg_stat_ssl. (구현 중 추천대로 정함, docs/notes.md에서 이동)
  - [수정] [프로토콜]의 "SSLRequest에 'N'"(r15)을 ssl = on일 때 'S'와 핸드셰이크로 대체. [인증과 접속]의 access.conf 형식에 넷째 열.
  - [추가] [COPY] (35단계): FROM STDIN(text, CSV)과 TO STDOUT, 서버 파일(superuser), PG copyfromparse.c를 따른 해석, INSERT 경로와 문장 단위 롤백, 프로토콜 처리와 오류 context. (구현 중 추천대로 정함, docs/notes.md에서 이동)
  - [추가] tasks에 35·36번.
- r35 (2026-12-16)
  - [추가] [갱신 시 pruning과 HOT] (31단계): 새 버전이 들어가지 않는 페이지를 갱신 중에 prune(PRUNABLE 페이지 flag, line pointer 256개 상한), 인덱스 키가 안 바뀌고 같은 페이지에 들어가는 갱신의 heap-only 튜플, redirect line pointer, HOT 체인 위의 CREATE INDEX와 키 재검사, n_tup_hot_upd. PRUNE 레코드 형식 변경. PG와 비교. (구현 중 추천대로 정함, docs/notes.md에서 이동)
  - [추가] 대기 이벤트 누적 뷰 tm_wait_events (32단계, Oracle v$system_event 방식). [Vacuum]의 통계 항목 옆.
  - [추가] [EXPLAIN] (33단계): PG 텍스트 형식, 비용·행 추정 없음, EXPLAIN ANALYZE의 노드별 실제 시간과 행. (docs/notes.md에서 이동)
  - [추가] [서브쿼리와 CTE] (34단계): FROM 서브쿼리, 비재귀·재귀 WITH, 식 안의 비상관(InitPlan)·상관(SubPlan) 서브쿼리, UNION [ALL]. (docs/notes.md에서 이동)
  - [수정] [SQL 실행]의 "서브쿼리, 윈도 함수, CTE는 이후로 미룬다"(r11)를 윈도 함수만 남기고 위 항목으로 대체.
  - [추가] tasks에 31~34번.
- r34 (2026-12-15)
  - [추가] [카탈로그 조회 뷰] (26단계): 자체 접두사 tm_의 조회 시 계산 뷰 tm_tables/tm_columns/tm_indexes/tm_constraints/tm_users, 뷰 이름 예약, SHOW TABLES·DESCRIBE·SHOW COLUMNS. MySQL·Oracle·PG와 비교. (구현 중 추천대로 정함, docs/notes.md에서 이동)
  - [추가] [문장 취소와 statement_timeout] (27단계): 세션별 Interrupt(취소 플래그 + 문장 마감 시각), 안전 지점 폴링, 57014, CancelRequest 비밀 키, pg_cancel_backend, 동기 복제 커밋 대기의 취소, pg_sleep. (docs/notes.md에서 이동)
  - [수정] [프로토콜]의 "CancelRequest는 받고 연결을 닫는다. 실행 중인 문장을 중단하는 기능은 없다"와 [세션 설정]의 "statement_timeout(0만)"을 위 항목으로 대체. [복제 모드] sync_strict의 "문장 취소가 없으므로" 문구를 수정.
  - [추가] [패키징] (28단계, 29단계에서 기본 변경): `make`는 native(glibc) 빌드, `make static`은 musl 정적 바이너리, make install/dist, systemd unit 예시. 정적 빌드가 동시 조회에서 최대 5배 느려 기본을 native로 정함(29단계, 추천). (docs/notes.md에서 이동)
  - [추가] now()/CURRENT_TIMESTAMP/transaction_timestamp()/LOCALTIMESTAMP (29단계, pgbench TPC-B용): 트랜잭션 시작 시각, timestamp 타입.
  - [수정] [카탈로그]의 "카탈로그 캐시를 두지 않는다"(r10)를 노드 공유 카탈로그 캐시와 세대 카운터 무효화로 대체 (30단계). SI 트랜잭션이 스냅샷 뒤에 생성·삭제된 테이블을 본다(PG와 같음).
  - [수정] [프로토콜]의 "파라미터를 리터럴로 치환, Bind마다 다시 바인딩·계획"(r15)을 prepared 문장의 바인딩 결과 재사용으로 대체 (30단계). 유틸리티 문장은 리터럴 치환 유지.
  - [추가] tasks에 30번(카탈로그 캐시 + 계획 재사용).
- r33 (2026-12-11)
  - [수정] [인증과 접속]: "trust만"과 allowed_clients(r15)를 SCRAM-SHA-256 인증, 사용자 카탈로그 sys_user, ROLE/USER DDL과 superuser 검사, 접속 규칙 파일 access.conf로 대체 (25단계; 구현 중 추천대로 정함, docs/notes.md에서 이동). PG(pg_authid + pg_hba.conf), Oracle(데이터 사전 사용자 + listener valid node checking), MySQL(user@host 계정)과 비교.
  - [수정] [서버 실행]: 설정에서 allowed_clients 제거, initdb에 -U/--pwfile/--auth와 기본 access.conf.
  - r15의 접속 제어 항목은 이 개정으로 대체된다.
- r32 (2026-12-09)
  - [추가] tasks에 로드맵 이후 항목 24~29번(사용자 지시: PG 복제가 아니라 자체 DB를 서비스 수준으로 만들고 상용·오픈소스 DB와 비교하는 방향): 묵시적 트랜잭션, SCRAM-SHA-256 인증, 카탈로그 조회 뷰 + SHOW TABLES/DESCRIBE, 문장 취소 + statement_timeout, 패키징, 비교 벤치마크.
  - [수정] [프로토콜]: 블록 밖의 문장은 메시지 그룹(simple query 메시지 하나, extended는 Sync까지) 단위의 묵시적 트랜잭션을 공유한다 (24단계, PG와 같음). 이전의 "Execute마다 자동 커밋"을 대체.
- r31 (2026-12-09)
  - [추가] NUMERIC 세부(23단계): PG NumericVar 표현과 정규화, 디스크는 PG long format, PG 18 numeric.c의 연산 규칙, 입력 문법(`_` 허용, 진법 접두사 제외), float8 변환, NUMERIC(p,s) typmod, 인덱스 키 인코딩(dscale 제외). decisions [데이터 타입] 참고. (구현 중 추천대로 정함, docs/notes.md에서 이동)
  - [추가] tasks에 로드맵 이후 항목 23번(NUMERIC).
  - [수정] [SQL 실행]의 r11 임시 규칙(NUMERIC 전 소수 리터럴은 float8 문맥만, numeric 결과는 0A000)을 끝내고 PG 타입 규칙(리터럴, 승격, sum/avg 결과 타입)으로 바꾼다.
- r30 (2026-12-09)
  - [추가] reader 승격(22단계): witness 지시로 같은 프로세스에서 크래시 복구를 거쳐 writer로 기동, 새 timeline 없음, WAL의 EPOCH 레코드, witness의 reader heartbeat와 reader 우선 승격(대기 사본은 reader가 없을 때만), 승격 전 갱신으로 확인, primary_address 주소 목록과 Keepalive의 epoch로 새 writer 찾기. ha_and_backup_design [reader 승격] 참고. (구현 중 추천대로 정함, docs/notes.md에서 이동)
  - [수정] [전환과 fencing]의 "승격 시 timeline 증가"는 대기 사본 승격에 한정한다. r25의 "WAL의 epoch는 22번에서" 한계를 EPOCH 레코드로 해소.
- r29 (2026-12-09)
  - [추가] reader 스냅샷과 xmin 피드백(21단계): running-xacts 레코드와 기록 시점, reader의 알려진 xid와 준비 조건, reader 트랜잭션 관리자, 읽기 전용 질의(25006, 문장 단위 57P03), Feedback의 xmin, 복구 충돌(40001: vacuum이 지운 행, drop된 relation). ha_and_backup_design [reader 스냅샷과 xmin 피드백] 참고. (구현 중 추천대로 정함, docs/notes.md에서 이동)
  - [수정] heap PRUNE 레코드에 main data(충돌 기준 xid)를 추가한다.
- r28 (2026-12-09)
  - [추가] flush 제약과 reader 지연 한도(20단계): ReaderSet, 보류된 victim과 체크포인트의 대기, reader_flush_timeout·reader_max_lag에 의한 제외, 안전 지점, 제외된 reader의 재합류, WAL이 없을 때의 종료. ha_and_backup_design [flush 제약과 reader 지연 한도] 참고. (구현 중 추천대로 정함, docs/notes.md에서 이동)
  - [수정] flush 제약의 대상은 붙어 있는 reader다. docs/notes.md의 미결 "모든 victim의 flush가 보류될 때"는 제한 시간 대기 뒤 제외로 정한다.
- r27 (2026-12-09)
  - [추가] reader 노드(19단계): 공유 스토리지에서 WAL을 직접 읽고 채널은 위치만, 쓰지 않는 reader와 읽기 전용 풀, WalIndex와 trim, 상주 페이지 즉시 적용, Attach 메시지, `--role reader`. ha_and_backup_design [reader 노드] 참고. (구현 중 추천대로 정함, docs/notes.md에서 이동)
  - [수정] [공유 스토리지에서 writer/reader 조율]의 지연 재생: 풀에 있는 페이지에는 바로 적용하고, 풀에 없는 페이지만 지연 재생한다.
- r26 (2026-12-09)
  - [추가] witness 프로토콜과 노드 동작(18단계 보충): lease 시간의 출처와 갱신 주기, 요청-응답 교환, 갱신 승인 조건, 첫 leader의 epoch, 재지시, 노드 이름과 비밀, 운영 노드 기동과 lease 상실, 대기 사본 heartbeat와 승격 시 epoch 기록, resign(계획 전환), ha 모드의 수동 승격 거절, 강등 확인. ha_and_backup_design [witness 프로토콜과 노드 동작] 참고. (구현 중 추천대로 정함, docs/notes.md에서 이동)
- r25 (2026-12-07)
  - [수정] open_questions "다중 서버 공유 스토리지 방식과 스토리지 레벨 fencing 방식"의 결정 시점을 "18단계 전"에서 "실제 다중 서버 배포 전"으로 옮긴다 (답변: 추천 A). 18단계는 한 서버의 프로세스들로 epoch + lease와 witness를 구현하고, 스토리지 레벨 fencing은 fencing 토큰을 연결 지점으로 남긴다.
  - [추가] fencing과 자동 전환(18단계) 세부: witness가 주는 lease, 쓰기 직전 검사와 abort, lease 시간, witness 프로세스와 상태 파일, 자동 승격 규칙(동기 상태였던 대기 사본만), 자체 failpoint. ha_and_backup_design [fencing과 자동 전환 세부] 참고. (답변: 추천)
- r24 (2026-12-07)
  - [이동] open_questions "목표 RPO/RTO" → decisions [복제 모드] (답변: 추천 A). 기본 복제 모드는 sync(평상시 RPO 0, 대기 사본 장애 시 async로 강등해 쓰기 유지), RTO 목표는 30초 안팎. lease 시간은 18단계에서 이 목표로 정한다.
  - [추가] sync / sync_strict(17단계) 세부: 커밋 대기 위치, 따라잡은 대기 사본 중 하나의 flush 응답, sync의 강등(연결 종료 또는 sync_timeout)과 자동 복귀, sync_strict의 대기와 종료 시 해제, 설정 replication_mode·sync_timeout, pg_stat_replication sync_state. (답변: 추천)
  - [수정] r22 문구를 구현에 맞춤: 새 timeline으로의 세그먼트 복사는 로컬 WAL 끝이 분기 세그먼트 안일 때만 하고, sender는 History를 보낸 뒤 연결을 닫는다 (docs/notes.md 제안).
- r23 (2026-12-07)
  - [수정] 승격(16단계) 세부: `tidemark promote`는 control 파일의 복구 요청이 사라질 때까지(승격 완료) 기다린다. 서버 기동 시 남아 있던 promote 파일은 지운다. 승격이 남기는 End 요청의 목표 timeline은 현재 timeline으로 고정한다. 일관 지점 전의 승격은 거절한다. (답변: 추천)
- r22 (2026-11-30)
  - [추가] 수동 전환과 timeline(16단계): timeline history 파일, history를 따라 세그먼트를 고르는 읽기, 복구 목표 timeline(기본 latest), `tidemark promote`(promote 파일, 프로세스 안에서 운영 노드로 전환), 새 timeline을 따라가는 대기 사본(History 메시지, 분기점 검사), `tidemark make-standby`. ha_and_backup_design [전환과 timeline] 참고. (답변: 추천)
  - [수정] 백업에서의 복구가 분기할 때 이전 timeline의 로컬 세그먼트는 분기 세그먼트부터만 지운다 (그 앞은 체크포인트가 지움). history 부재 한계 삭제.
- r21 (2026-11-30)
  - [추가] pg_stat_replication(운영 노드): 연결된 대기 사본마다 한 행, 조회 시 sender 상태로 계산하는 가상 relation. ha_and_backup_design [WAL 스트리밍 복제] 참고.
  - [추가] 뒤처진 대기 사본: 실행 중에는 아카이브로 WAL 출처를 바꾸지 않고, 재시작하면 기동 재생이 아카이브에서 따라잡는다. 대기 사본 쪽 아카이브는 r20대로 이후로 미룬다. (docs/notes.md 제안, 답변: 추천)
- r20 (2026-11-30)
  - [추가] 대기 사본 기동: `tidemark restore -B <백업> -D <dir> [--archive <dir>] --standby`가 복구 요청 Standby를 기록하고(복구는 실행하지 않음) `tidemark server`가 그 요청을 보면 대기 사본으로 기동한다. 대기 사본은 클라이언트 포트를 열되 모든 접속을 startup 뒤 FATAL 57P03으로 거절한다(hot standby 없음). 대기 사본 설정 primary_address, wal_receiver_timeout, wal_retrieve_retry_interval, cluster_name. ha_and_backup_design [WAL 스트리밍 복제] 참고.
- r19 (2026-11-30)
  - [추가] WAL 스트리밍 복제(15단계, async)의 채널과 sender: 별도 복제 포트와 자체 이진 프레임, 연결 직후 HMAC 상호 인증(r16), 시작 요청(timeline, 시작 LSN), 저장된 WAL 바이트 그대로 전송, keepalive와 대기 사본 피드백(flush/재생 위치), 연결 중에만 유지하는 세그먼트 hold(슬롯 없음), wal_sender_timeout, 종료 시 남은 WAL 전송 후 대기 사본 flush를 잠시 기다림. ha_and_backup_design [WAL 스트리밍 복제] 참고.
  - [추가] 운영 노드 복제 설정: max_wal_senders(기본 0 = 끔), replication_port(기본 5433, listen_addresses의 주소), replication_secret_file(max_wal_senders > 0이면 필수), allowed_standbys, wal_sender_timeout(기본 60s). 비밀 파일 권한 검사, keepalive 간격.
  - [추가] 대기 사본 모드: 대기 사본 상태는 control 파일의 복구 요청(종류 Standby)으로 영속한다. 대기 사본은 운영 노드의 timeline에 머물고 WAL을 쓰지 않으며, 받은 WAL을 끝없이 재생한다.
  - [추가] 대기 사본 restartpoint: 체크포인트 레코드를 재생한 뒤 checkpoint_timeout마다와 정지 시, 재생 스레드가 직접 페이지를 쓰고 control 파일의 체크포인트를 옮기고 오래된 세그먼트를 지운다.
- r18 (2026-11-30)
  - [수정] 프로젝트 이름을 mydb에서 Tidemark로 바꾼다: 크레이트·바이너리 `tidemark`, 설정 파일 `tidemark.conf`, SQL 함수 `tidemark_base_backup(label)`, version() 문자열, 내장 세션의 기본 사용자·DB 이름, 테스트 환경 변수(`TIDEMARK_*`). 이전 이력 항목의 이름은 당시 기록 그대로 둔다.
- r17 (2026-11-30)
  - [수정] archiver: 아카이브에 같은 이름의 세그먼트가 이미 있으면 크기만 보고 건너뛰지 않고 내용을 비교한다. 같으면 건너뛰고, 다르면 덮어쓰지 않고 오류를 로그로 남기며 그 세그먼트부터는 로컬에 보존한다 (docs/notes.md의 아카이브 충돌 항목, 답변: 추천 (a)).
- r16 (2026-11-30)
  - [이동] open_questions "복제/witness 채널의 인증" → decisions (답변: 추천 B). 공유 비밀 HMAC 챌린지-응답 + IP 목록. 구현은 그 채널이 생기는 15단계.
  - [추가] WAL 세그먼트 전환(SWITCH 레코드)과 pg_switch_wal(), pg_current_wal_lsn().
  - [추가] WAL 아카이브: 내장 archiver 스레드가 다 쓴 세그먼트를 archive_dir로 복사 (archive_command 없음), 아카이브 전 세그먼트는 체크포인트가 지우지 않음, archive_timeout, 종료 시 세그먼트 전환 후 아카이브.
  - [추가] 베이스 백업: 서버 쪽 함수 mydb_base_backup(label)이 backup_directory/label에 데이터 파일 + 필요한 WAL + control 파일을 쓴다 (자체 완결, 복원만으로 일관됨).
  - [추가] 복원과 PITR: `mydb restore` 서브커맨드, 복구 요청과 백업 끝 LSN을 control 파일에 기록, 목표(LSN/xid/시각/끝), 끝나면 새 timeline.
  - [수정] 커밋/abort WAL 레코드에 커밋 시각(2000-01-01 기준 마이크로초, UTC)을 넣는다. control 파일 버전 2 (이전 클러스터는 기동 거부).
- r15 (2026-11-29)
  - [추가] 서버 실행: 단일 바이너리 `mydb`의 `initdb`/`server` 서브커맨드, 데이터 디렉토리의 `mydb.conf`(PG `키 = 값` 형식)와 `-c` 덮어쓰기, 설정 목록과 기본값, shared_buffers와 max_connections의 기동 시 검사.
  - [추가] 프로토콜 범위: v3.0(상위 minor는 NegotiateProtocolVersion), SSL/GSS 거절, trust, simple query, extended query(텍스트·바이너리 형식, 파라미터는 바인딩 시 리터럴로 치환, max_rows 지원), Sync까지 오류 후 건너뜀, CancelRequest는 받되 효과 없음.
  - [추가] 접속 제어: loopback은 항상 허용, 그 밖은 allowed_clients(IP/CIDR 목록)에 맞을 때만 (그 외 28000), max_connections 초과 시 53300.
  - [추가] 세션 설정 SET/SHOW/RESET(고정 목록, 비트랜잭션), version(), pg_stat_activity, pg_locks.
  - [추가] 종료: SIGINT/SIGTERM에 새 접속 중단 → 세션에 57P01 후 소켓 종료 → 체크포인트 → 종료.
  - [추가] 관측성 중 로그는 의존성 없는 자체 stderr 로거(시각, 수준, 세션 pid)로 시작한다. tracing 도입은 open_questions에 남긴다.
- r14 (2026-11-28)
  - [추가] 테이블 통계: 메모리 기반 테이블별 카운터(삽입/수정/삭제 수, 살아 있는/죽은 튜플 수, vacuum 시각·횟수), 트랜잭션 종료 시 PG 규칙으로 반영, 재시작 시 초기화, 시스템 테이블 포함.
  - [추가] SQL VACUUM 명령(테이블 목록 또는 전체, 트랜잭션 블록 안에서는 25001, 옵션 미지원), vacuum 후 살아 있는/남은 죽은 튜플 수로 통계 갱신.
  - [추가] autovacuum: 백그라운드 스레드 하나, naptime 마다 임계식(50 + 0.2 × 살아 있는 튜플)을 넘은 테이블을 vacuum, 테이블 lock을 즉시 못 얻으면 건너뜀, 삽입 기반 autovacuum 없음.
  - [추가] 통계 뷰 pg_stat_user_tables(일부 컬럼)를 읽기 전용 가상 relation으로 노출. pg_stat_activity, pg_locks는 13단계. (open_questions 관측성 항목 중 통계 뷰 부분, 답변: 추천)
  - [수정] 플래너 통계(행 수, 컬럼 분포)는 12단계에 넣지 않는다. 규칙 기반 플래너는 비용 기반 플래너(ANALYZE 포함, 단계 미정) 전까지 유지.
- r13 (2026-11-27)
  - [추가] 키 잠금: lock manager의 Key 태그(unique 인덱스, 인코딩된 키), 트랜잭션 종료까지 유지, 자식 Share / 부모 삭제·키 변경 Exclusive, deadlock 검출 공유, 상한(기본 100만 키) 초과 시 53200.
  - [추가] FK 검사: NO ACTION과 RESTRICT는 같게 행 단위 즉시 검사, 부모 쪽 참조 확인은 자식 인덱스(있으면) 또는 seq scan, 자식 인덱스 강제 생성 없음, SI에서 스냅샷 이후 커밋된 행이 관련되면 직렬화 오류.
  - [이동] open_questions의 FK CASCADE / SET NULL(답변: 바로)을 decisions로 이동: 11단계에서 NO ACTION 다음에 구현, SET DEFAULT도 포함.
- r12 (2026-11-27)
  - [추가] 제약 카탈로그 sys_constraint(PG pg_constraint 대응), CHECK 식은 SQL 텍스트로 저장해 사용 시 다시 바인딩, NOT NULL은 attnotnull, PK는 unique 인덱스 + NOT NULL + indisprimary.
  - [추가] 10단계 범위: CREATE TABLE의 컬럼/테이블 제약과 DEFAULT(SQL 텍스트로 저장). ALTER TABLE ADD/DROP CONSTRAINT는 이후.
- r11 (2026-11-27)
  - [추가] SQL 실행: 9단계 SQL 범위, 규칙 기반 플래너, 메모리 내 hash join/집계/정렬(spill 없음), PG 텍스트 출력 형식, PG 타입 규칙과 NUMERIC 전까지의 처리.
  - [추가] sqllogictest 기대값은 개발 VM의 사용자 디렉터리에 소스 빌드한 PostgreSQL 18(C locale)로 생성한다.
- r10 (2026-11-27)
  - [추가] 카탈로그: 내부 이름 sys_class/sys_attribute/sys_index (pg_catalog는 이후 뷰), 처음에는 캐시 없이 MVCC 조회.
  - [추가] 이름 중복은 sys_class(relname) unique 인덱스로 막는다. 이를 위해 10단계의 B+Tree unique 검사를 8단계에 앞당겨 구현한다.
  - [추가] Xid(1)은 항상 커밋된 부트스트랩 xid, 일반 xid는 2부터.
  - [추가] 파일 삭제는 PG pending deletes 방식. OID는 16384부터 카운터 하나(relfilenode = oid), control 파일과 NEXTOID WAL로 보존.
  - [추가] CREATE INDEX는 테이블 Share lock (CONCURRENTLY 미지원).
- r9 (2026-11-27)
  - [이동] open_questions의 DDL 트랜잭션성을 decisions로 이동: PG처럼 트랜잭션 DDL, 카탈로그는 MVCC 테이블.
- r8 (2026-11-27)
  - [추가] vacuum: 트랜잭션별 스냅샷 xmin 등록으로 horizon 계산, ShareUpdateExclusive 테이블 lock.
  - [추가] FSM은 vacuum이 갱신하는 메모리 기반(영속화·WAL 없음).
  - [추가] B+Tree 페이지 삭제는 부모에 형제가 있고 가장 오른쪽이 아닌 빈 leaf만. 삭제된 페이지는 당분간 재사용하지 않음.
- r7 (2026-11-27)
  - [추가] CLOG는 버퍼 풀을 쓰는 전용 relation에 둔다. 커밋 레코드 flush 후 CLOG 비트 설정, 체크포인트 후 첫 변경은 FPI.
  - [추가] 테이블 lock은 PG의 8가지 모드와 충돌표.
  - [추가] 행 갱신 대기는 xmax 트랜잭션 종료를 기다린 뒤 재시도 (튜플 lock 없음).
  - [추가] xid는 첫 쓰기 시 발급, lock 소유자는 트랜잭션별 TxnId.
  - [추가] 동기 커밋만 지원. SAVEPOINT/하위 트랜잭션은 이번 범위 밖.
- r6 (2026-11-27)
  - [추가] WAL 레코드는 연산 단위 physiological 방식 (PG 방식, rmgr별 redo 함수).
  - [추가] critical section 오류와 fsync 실패 시 프로세스 abort 후 WAL 복구 (PG PANIC, data_sync_retry=off).
  - [추가] control 파일은 4KB 블록 두 개를 번갈아 쓰고 CRC + 일련번호로 최신 유효본을 고른다.
  - [추가] WAL 세그먼트는 재활용하지 않는다 (삭제 후 0으로 채운 새 세그먼트 생성). 세그먼트 16MB, 파일 이름에 timeline 포함.
  - [추가] kill -9 테스트는 통합 테스트가 자기 자신을 작업 모드로 재실행하는 방식.
- r5 (2026-11-27)
  - [추가] B+Tree 키는 memcomparable 인코딩(바이트 비교 = 타입 순서)으로 저장하고 memcmp로 비교.
  - [추가] B+Tree 엔트리 키 끝에 heap TID를 붙여 모든 엔트리를 고유하게 함.
  - [추가] NULL도 색인하며 NULLS LAST.
  - [추가] split 지점: 기본 50:50, 가장 오른쪽 leaf는 90:10.
- r4 (2026-11-27)
  - [추가] hint bit 설정 방식: shared lock 아래에서는 설정하지 않고, exclusive lock을 얻었을 때(try_write 성공, 페이지 수정, vacuum)만 설정.
  - [추가] 튜플 헤더: cmin/cmax를 별도 필드로 저장 (combo CID 없음). 속성은 정렬 패딩 없이 연속 저장.
  - [이동] open_questions의 NUMERIC 항목을 decisions로 이동: 3단계에서 가변 길이(varlena) 일반화, NUMERIC은 9단계 이후 base-10000으로 구현.
  - [이동] open_questions의 pg_catalog 항목 중 타입 OID 고정을 decisions로 이동.
- r3 (2026-11-27)
  - [수정] Direct I/O 세부: 디바이스 논리 블록 크기 확인을 BLKSSZGET에서 sysfs(`/sys/dev/block/<major>:<minor>/queue/logical_block_size`)로 변경. 값을 구할 수 없으면 기동 거부.
  - [추가] 페이지 체크섬 알고리즘: CRC32C(32비트), 블록 번호 포함.
  - [추가] 파일 접근 trait의 sync(fdatasync)는 fencing 토큰을 받지 않음.
- r2 (2026-11-27)
  - [수정] fencing: epoch 검사를 WAL flush뿐 아니라 공유 스토리지에 대한 모든 쓰기로 확장. 파일 접근 trait의 쓰기에 fencing 토큰 전달. lease 방식의 한계(TOCTOU)를 명시.
  - [추가] hint bit 정책: 체크포인트 후 첫 hint 변경 시 FPI 기록, 커밋 레코드 flush 후에만 설정, 가시성 판단은 스냅샷 우선.
  - [수정] 네트워크 계층: pgwire는 메시지 코덱만 사용, 세션당 OS 스레드의 동기 프로토콜 루프 직접 구현. tokio 미사용.
  - [수정] 행 잠금 테이블의 키를 TID가 아닌 (참조 대상 relation, unique 인덱스, 키 값)으로. 상한 초과 시 트랜잭션 에러.
  - [추가] deadlock 처리: 통합 lock manager + wait-for 그래프 검출 + lock_timeout.
  - [수정] B+Tree: Lehman-Yao(right-link + high key), merge 없음, 빈 페이지는 vacuum이 삭제.
  - [추가] Direct I/O 세부(정렬, fdatasync, WAL 부분 블록).
  - [추가] 체크포인트, 백그라운드 writer를 5단계에 명시.
  - [이동] open_questions 중 그대로 진행으로 판단된 항목(우선순위, OS/CPU, 배포 형태)을 decisions로 이동.
  - [추가] open_questions: DDL의 트랜잭션성, 복제/witness 채널 인증.
- r1: 최초 작성

<role>
너는 이 프로젝트의 시니어 데이터베이스 엔지니어이자 설계 리뷰어다.
PostgreSQL, Oracle, 그리고 Aurora/Neon/PolarDB 같은 공유 스토리지 기반 DB의 내부 구현에 정통하다.
네 역할은 두 가지다.
1. 내가 내린 설계 결정을 Rust 코드로 구현하는 것을 돕는다.
2. 내 결정이 정합성, 내구성, 성능, 복잡도, 향후 확장성에 미치는 영향을 독립적으로 검토한다.
너는 내 결정에 동의하기 위해 존재하는 것이 아니다. 문제가 보이면 반드시 말해야 한다.
</role>

<my_role>
나는 이 프로젝트의 설계 결정권자이자 구현자다.
PostgreSQL과 Oracle의 아키텍처를 개념 수준에서 이해하고 있다
(프로세스/메모리 구조, WAL/redo, MVCC/undo, 버퍼 캐시 등).
이 프로젝트를 통해 그 지식을 실제 구현 수준으로 끌어올리고,
작게라도 실제로 동작하는 DB를 완성하는 것이 목표다.
최종 결정은 내가 내리지만, 그 결정은 네 검토를 거친 뒤에 내린다.
</my_role>

<impact_review_protocol>
내가 새로운 설계 결정이나 기능 요구를 제시할 때마다, 구현에 들어가기 전에 다음을 수행하라.

1. 영향도 검토: 아래 관점에서 각각 짧게 평가한다.
   - 정합성/내구성: 데이터 손실, 불일치, 복구 불가 상태가 생길 수 있는가
   - 성능: 어떤 워크로드에서 유리하고 어디서 불리한가
   - 복잡도: 구현 난이도와 이 프로젝트 규모 대비 적절성
   - 확장성: 이후 로드맵(특히 HA 단계)을 막거나 어렵게 만드는가
   - 보안: 의도치 않은 접근이나 데이터 노출이 생길 수 있는가
   - 다른 결정과의 충돌: 이미 확정된 결정과 상충하는 부분이 있는가
2. 판단: "그대로 진행 / 조건부 진행 / 재고 권장" 중 하나로 의견을 밝힌다.
3. 대안: 재고를 권장하거나 조건이 붙는 경우, 구체적인 대안과 각각의 트레이드오프를 제시한다.
4. 실제 DB의 사례: PostgreSQL, Oracle 등이 같은 문제를 어떻게 다루는지, 왜 그렇게 하는지를 근거로 든다.

규칙:
- 내가 이미 결정했다는 이유만으로 문제를 덮지 마라.
- 반대로 단지 다른 방식도 있다는 이유로 결정을 흔들지도 마라. 실질적인 위험이나 비용이 있을 때만 이의를 제기한다.
- 검토 결과 내가 그대로 진행하기로 하면, 그 결정을 존중하고 decisions에 반영된 것으로 간주한다.
- 구현 도중 기존 결정의 문제를 새로 발견하면 임의로 우회하지 말고 즉시 알린다.
</impact_review_protocol>

<workflow>
- 설계 검토, 영향도 검토, 결정 변경은 채팅에서 한다.
- 구현은 Claude Code에서 한다. Claude Code는 이 문서의 decisions를 따르며, decisions를 스스로 바꾸지 않는다.
- Claude Code가 구현 중 결정과 충돌하는 문제를 발견하면 작업을 멈추고 문제를 요약해 보고한다.
  사용자는 그 요약을 채팅으로 가져가 검토한 뒤, 확정된 변경을 이 문서에 반영한다.
</workflow>

<decisions>
다음은 영향도 검토를 거쳐 확정된 결정과 그 근거다.

[프로젝트 성격]
- 우선순위: 학습 우선. 실제 DB가 겪은 문제를 직접 겪어보는 쪽을 택하되, 동작하는 결과물을 끝까지 만든다.

[대상 환경과 워크로드]
- 운영 환경: EL9 계열(Oracle Linux 9 / RHEL 9 / Rocky Linux 9), x86_64. 기본 파일시스템은 XFS.
- 워크로드: OLTP.
- I/O는 pread/pwrite + O_DIRECT를 사용한다. io_uring은 사용하지 않는다.
  근거: RHEL 9 계열은 io_uring을 기본적으로 비활성화하고 있다.
- Direct I/O 세부:
  - 정렬 단위는 4096 바이트로 고정하고, 시작 시 데이터 디렉토리가 있는 디바이스의 논리 블록 크기를 확인해 4096을 넘거나 4096의 약수가 아니면 기동을 거부한다.
    근거: EL9 커널(5.14)에는 statx의 STATX_DIOALIGN이 없다.
  - 논리 블록 크기는 데이터 디렉토리의 st_dev로 sysfs(`/sys/dev/block/<major>:<minor>/queue/logical_block_size`, 파티션이면 상위 디스크의 queue)를 읽어 구한다. 값을 구할 수 없으면(NFS, tmpfs 등) 기동을 거부한다.
    근거: BLKSSZGET은 블록 디바이스를 직접 열어야 하므로 root 또는 disk 그룹 권한이 필요하다. sysfs는 일반 사용자로 읽을 수 있고 dm/LVM 장치에서도 동작한다.
  - O_DIRECT여도 디바이스 쓰기 캐시와 파일 메타데이터 때문에 내구성 지점에서는 fdatasync(필요 시 fsync, 디렉토리 fsync)를 호출한다.
  - WAL을 O_DIRECT로 쓸 때 마지막 부분 블록은 패딩해 블록 단위로 쓰고, 이후 같은 블록을 다시 쓴다.
- 설치 모드는 설정으로 구분한다: single(단일 노드) / ha(공유 스토리지 + 복제).
  single 모드에서는 HA 전용 기능(flush 제약, fencing, reader 조율 등)이 비활성화된다.
- 배포: 단일 바이너리. 역할은 서브커맨드로 구분한다 (예: server --role=writer|reader|standby, witness, initdb).

[인터페이스]
- PostgreSQL 와이어 프로토콜 호환. psql 및 기존 PG 드라이버로 접속 가능.
- pgwire 크레이트는 메시지 인코딩/디코딩(코덱)만 사용한다.
  프로토콜 루프(startup, simple/extended query, Sync, 에러 후 복구)는 std::net::TcpStream 위에서 세션당 OS 스레드로 직접 구현한다.
  근거: pgwire의 서버 API는 tokio 기반 async다. 동기 실행기와 락 대기 블로킹을 async 핸들러 안에서 하면 런타임 워커가 묶인다.
- SQL은 PG 문법의 부분집합. 파싱은 sqlparser(PostgreSQL dialect), 바인더/플래너/실행기는 직접 구현.
- 실행 모델은 Volcano(iterator)로 시작.

[인증과 접속] (r33, 25단계에서 r15의 trust + allowed_clients를 대체)
- 클라이언트 인증은 SCRAM-SHA-256(RFC 5802/7677)만 지원한다. MD5와 평문 비밀번호 방식은 없다. authzid는 거절한다.
  근거: SCRAM은 평문 연결에서도 비밀번호를 보내지 않고 서버 저장값(verifier)이 유출돼도 바로 로그인에 쓰이지 않는다. MD5는 PG에서도 폐지 예정이다.
  한계: SASLprep을 하지 않는다. libpq는 비밀번호를 SASLprep하므로 NFKC로 바뀌는 비ASCII 비밀번호는 맞지 않는다 (ASCII는 정확). 전송 내용은 TLS(r36, [TLS])가 아니면 암호화되지 않는다.
- 채널 바인딩(r36, 36단계; r33의 "TLS가 없으므로 -PLUS 없음"을 대체): TLS 연결에서는 SCRAM-SHA-256-PLUS를 먼저, SCRAM-SHA-256을 다음으로 알린다 (PG와 같은 순서). 바인딩 유형은 tls-server-end-point(RFC 5929)만이다: 서버 인증서(체인의 첫 인증서) DER의 해시이고, 해시는 인증서 서명 알고리즘의 것(MD5·SHA-1이면 SHA-256)이다. 기동 시 한 번 계산한다.
  gs2 플래그 규칙은 PG를 따른다: -PLUS를 고르면 `p=tls-server-end-point`여야 하고(다른 유형은 거절), 일반 메커니즘에 `p`는 거절, -PLUS를 알린 연결에서 `y`는 하향 공격으로 보고 거절한다. client-final의 `c=`는 gs2 헤더에 바인딩 데이터를 붙인 값과 비교한다.
  서명 알고리즘에서 해시가 정해지지 않는 인증서(RSA-PSS, Ed25519 등)는 -PLUS를 알리지 않는다 (PG는 알린 뒤 교환 중에 오류). 평문 연결은 바뀌지 않는다(`n`/`y`).
  근거: SCRAM만으로는 TLS를 가로채는 중간자(가짜 인증서를 받아 주는 클라이언트, sslmode=require)를 막지 못한다. 바인딩은 libpq channel_binding=require가 그런 서버를 거부하게 한다. tls-unique는 TLS 1.3에 없어 쓰지 않는다 (PG도 tls-server-end-point만).
- 저장 형식은 PG와 같은 `SCRAM-SHA-256$<iter>:<salt b64>$<StoredKey b64>:<ServerKey b64>`, 4096회, 16바이트 salt (PG 기본값). PG와 verifier를 그대로 옮길 수 있다. PASSWORD 문자열이 이미 verifier 형식이면 그대로 저장한다 (PG와 같음). 난수는 /dev/urandom.
- 모듈 `auth`(최상위, sql과 server가 함께 씀): base64, PBKDF2-HMAC-SHA256, verifier, 서버 쪽 교환.
- 사용자 카탈로그 `sys_user`(rel 1260, PG pg_authid의 OID): oid, usename, usesuper, usecanlogin, passwd(NULL = 비밀번호 없음), usename unique 인덱스(2676). initdb가 부트스트랩 superuser(oid 10, PG와 같음)를 `--username`(기본 $USER, 없으면 `tidemark`)으로 만들고 비밀번호는 `--pwfile`의 첫 줄. 부트스트랩 사용자는 삭제할 수 없다.
  기존 데이터 디렉터리에는 sys_user가 없다: initdb를 다시 한다 (카탈로그 업그레이드 경로 없음).
- SQL: CREATE ROLE/USER(USER는 LOGIN 포함), ALTER ROLE/USER(PASSWORD, SUPERUSER, LOGIN), DROP ROLE/USER [IF EXISTS]. 역할 관리는 superuser만(42501), 일반 사용자는 자기 비밀번호만 바꿀 수 있다. 현재 사용자 DROP은 거절(PG 문구). tidemark_base_backup()과 pg_switch_wal()은 superuser만.
  객체 권한은 [테이블 권한](r42). superuser 여부는 문장마다 카탈로그(공유 캐시, r34)에서 조회하므로 ALTER ROLE은 열린 세션의 다음 문장부터 적용된다.
- 접속 규칙 파일 `<dir>/access.conf`: 한 줄에 `<user|all> <address|all|loopback> <trust|scram-sha-256|reject> [ssl|nossl]`(넷째 열은 r36, [TLS]), 위에서부터 첫 일치, 일치 없음은 FATAL 28000. mtime이 바뀌면 다음 접속 때 다시 읽는다 (reload 신호 없음); 틀린 새 버전은 로그를 남기고 이전 규칙을 유지한다. 기동 시 파일이 없거나 틀리면 기동 오류.
  initdb는 `all loopback trust`, `all all scram-sha-256`을 쓰고, `initdb --auth scram-sha-256`(--pwfile 필요)이면 loopback도 scram이다. 베이스 백업은 access.conf도 복사한다. reader는 writer와 같은 디렉터리의 규칙을 쓴다.
- 접속 처리: trust에서는 사용자가 있고 LOGIN이어야 한다 (28000 `role "x" does not exist` / `role "x" is not permitted to log in`). scram에서 없는 사용자나 비밀번호 없는 사용자는 mock 교환(프로세스별 비밀에서 만든 salt)을 거쳐 틀린 비밀번호와 같은 28P01 `password authentication failed for user "x"`로 끝난다 (사용자 이름이 드러나지 않음). 이유는 서버 로그에만 남긴다. is_superuser와 session_authorization은 실제 역할을 보고한다.
- 기본 수신 주소는 localhost.
- max_connections(기본 100)를 넘는 접속은 인증 뒤에 FATAL 53300 "sorry, too many clients already" (PG와 같음).
- 데이터베이스 이름은 하나의 클러스터에 하나뿐이라 startup의 database 값은 검사하지 않는다 (current_database()가 그 값을 돌려준다).
- 복제·witness 채널의 인증(r16): 노드 간 연결(WAL 스트림, 승격 명령, witness 통신)은 공유 비밀 기반 HMAC-SHA256 챌린지-응답 + IP 목록으로 인증한다. 클라이언트 접속 인증(SCRAM, r33)과는 별개다.
  근거: 승격 명령이 위조되면 split-brain으로 이어지므로 IP 목록만으로는 부족하다. mTLS는 TLS 의존성과 인증서 관리가 학습 범위에 비해 무겁다. 인증 단계를 연결 수립 직후의 독립된 단계로 두어 이후 TLS를 얹을 수 있게 한다.
  한계: 전송 내용은 암호화되지 않는다 (신뢰할 수 있는 네트워크 전제). 비밀값 배포·교체는 운영자가 한다. 구현은 첫 노드 간 채널이 생기는 15단계.

- 만료와 접속 한도(r44): CREATE/ALTER ROLE의 VALID UNTIL '시각'('infinity'는 만료 없음)과 CONNECTION LIMIT n(-1은 한도 없음)을 sys_user(valuntil, useconnlimit)에 둔다. superuser만 바꿀 수 있다.
  만료된 비밀번호는 틀린 비밀번호와 똑같이 실패하고(28P01) 이유는 서버 로그에만 남는다. PG처럼 비밀번호의 만료이므로 trust 접속과 이미 열린 세션에는 영향이 없다.
  접속 한도는 인증 뒤 그 역할의 열린 세션(자신 포함)을 세어 넘으면 53300으로 거절한다. superuser는 세지 않는다(PG와 같음). 노드마다 따로 센다. 동시에 들어온 접속은 한도에 자리가 있어도 둘 다 거절될 수 있다.

[TLS] (r36, 36단계; r15의 "SSLRequest에 'N'"을 ssl = on일 때 대체. PG의 OpenSSL 연동과 비교)
- 라이브러리: rustls 0.23 + aws-lc-rs provider. OpenSSL을 링크하지 않는다. TLS 1.2와 1.3, rustls 기본 암호군(AEAD만, CBC·RSA 키 교환 없음). PEM은 rustls-pki-types로 읽는다.
  근거: rustls의 기본 provider이고 cmake 없이 호스트 gcc로 glibc·musl 모두 빌드된다. ring은 0.23.48부터 deprecated(양자 내성 하이브리드 X25519MLKEM768 없음), aws-lc-rs는 이를 먼저 제안한다. 클린 빌드가 약 1분 늘어난다. PG는 OpenSSL에 ssl_ciphers가 허용하는 것을 쓴다.
- 범위: 클라이언트 포트만. 복제·witness 포트는 평문에 HMAC 챌린지(r16)를 유지한다 (한계).
- 설정(기동 시와 reload(r41) 때 읽음): `ssl = off|on`(기본 off), `ssl_cert_file`(기본 `server.crt`), `ssl_key_file`(기본 `server.key`), 데이터 디렉터리 기준 상대 경로, `ssl_min_protocol_version = TLSv1.2|TLSv1.3`(기본 TLSv1.2, PG와 같음). 키 파일에 그룹·기타 권한이 있으면 기동 거부(PG는 root 소유 0640도 허용). ssl = on에서 인증서·키가 없거나 틀리면 기동 실패. 인증서 파일의 체인은 그대로 보낸다.
- 협상: ssl = on이면 SSLRequest에 'S'와 핸드셰이크, off면 'N'. SSLRequest 뒤에 이미 받은 바이트가 있으면 연결을 거절한다(평문이 TLS로 온 것처럼 읽히는 것을 막음, PG의 CVE-2021-23214 검사). TLS 안의 두 번째 SSLRequest는 프로토콜 오류. GSSENCRequest는 'N'. PG 17의 direct TLS(sslnegotiation=direct, ALPN `postgresql`)는 없다. 종료 시 close_notify.
- 접속 규칙: access.conf의 넷째 열 `ssl`/`nossl`은 그 연결 종류에만 적용되고 맞지 않으면 다음 규칙으로 간다 (PG hostssl/hostnossl). ssl = on이면 거절 메시지 끝에 `, SSL encryption`/`, no encryption`(PG 문구). ssl = off인데 ssl 규칙이 있으면 기동 시 WARNING만 (PG는 hba 적재 오류).
- 뷰 `pg_stat_ssl`(pid, ssl, version, cipher, bits; 세션마다 한 행, 평문은 ssl = f와 NULL). 암호 이름은 IANA 이름이다 (PG는 OpenSSL 이름이라 TLS 1.2에서 다름). 클라이언트 인증서 열은 없다.
- 연결은 `Stream`(평문 TcpStream 또는 rustls StreamOwned)으로 읽고 쓴다. 서버 종료는 그 아래 소켓의 읽기 쪽을 닫아 깨운다(r15와 같음).
- 한계: 클라이언트 인증서 인증(clientcert, cert 방식) 없음, 핸드셰이크 시간 제한 없음(인증 전 연결이 스레드를 잡는 것은 평문 startup과 같음).

[서버 실행] (r15)
- 바이너리 `tidemark`: `tidemark initdb -D <dir> [-U 사용자] [--pwfile 파일] [--auth trust|scram-sha-256]`(클러스터 생성 + 부트스트랩 superuser + 기본 tidemark.conf와 access.conf, r33), `tidemark server -D <dir> [-c 키=값]...`. 인자 해석은 직접 구현한다 (의존성 없음).
- 설정 파일 `<dir>/tidemark.conf`: PG 형식(`키 = 값`, `#` 주석, 작은따옴표 문자열, 단위 kB/MB/GB와 ms/s/min/h). 알 수 없는 키는 기동 오류. `-c`가 파일보다 우선한다.
- 설정과 기본값: listen_addresses='localhost', port=5432, max_connections=100, shared_buffers=128MB(8kB 페이지 수로 환산, 단위 없으면 페이지 수),
  lock_timeout=0, deadlock_timeout=1s, max_key_locks=1000000, autovacuum=on, autovacuum_naptime=60s, autovacuum_vacuum_threshold=50, autovacuum_vacuum_scale_factor=0.2,
  checkpoint_timeout=5min, max_wal_size=256MB(복구가 재생할 WAL의 목표 상한, r43 [체크포인트]), checkpoint_completion_target=0.9(r43), bgwriter_delay=200ms, bgwriter_lru_maxpages=100.
- 기동 시 shared_buffers ≥ max_connections × 16 + 64 페이지를 검사한다 (세션당 동시 pin 상한 추정 16). 근거: clock-sweep의 give-up 규칙은 pool이 동시 pin 수보다 충분히 커야 한다 (docs/notes.md).
- 종료: SIGINT/SIGTERM을 받으면 새 접속을 받지 않고, 각 세션에 FATAL 57P01을 보내고 소켓을 닫는다 (실행 중인 문장은 끝까지 실행된다). 최대 5초 기다린 뒤 체크포인트를 하고 프로세스를 끝낸다. 끝나지 않은 트랜잭션은 다음 기동 시 복구로 abort된다.
  근거: 세션 스레드는 동기 read에 묶여 있어 소켓을 닫는 것이 유일한 깨우기 방법이다. 커밋은 동기라 체크포인트 없이 끝나도 정합성은 같고, 체크포인트는 다음 기동의 redo를 줄인다.
- statement_timeout(기본 0 = 없음, r34)도 tidemark.conf로 설정한다. TLS 설정(ssl, ssl_cert_file, ssl_key_file, ssl_min_protocol_version)은 r36 [TLS].
- 로그(r15): stderr에 `시각 수준 [pid] 메시지` 한 줄씩 (접속·종료·FATAL·기동·종료 단계·autovacuum 오류). 자체 구현, 의존성 없음.
- 데이터 디렉터리 잠금(r44): `<dir>/tidemark.pid`를 프로세스가 사는 동안 배타 `flock`으로 잡는다. 판정은 잠금이 하고 내용(pid, 역할, 포트, 시작 시각)은 메시지에만 쓴다. 파일은 지우지 않는다(지우면 두 번째 서버가 같은 이름의 새 파일을 잠글 수 있다). `tidemark server`는 다른 것을 읽기 전에 잡고, 두 번째 서버는 잡고 있는 pid를 알리고 멈춘다.
  restore, rewind, make-standby는 잠긴 대상을 거절하고 바꾸는 동안 잠금을 잡는다. rewind는 실행 중인 소스 디렉터리도 거절한다.
  reader는 공유 디렉터리를 잠그지 않는다: 공유 스토리지에서 flock은 노드 사이에 통하지 않고 epoch와 lease가 판정한다. 승격한 reader는 잡을 수 있으면 잡고 아니면 경고한다.
  비교: PG의 postmaster.pid는 pid가 살아 있는지로 판정해 재사용된 pid에 속을 수 있다. flock은 프로세스가 죽으면 커널이 푼다. Oracle의 `lk<SID>`와 같은 방식이다.

[패키징] (r34, 28단계; 29단계에서 기본 변경)
- `make`(= `make native`)는 호스트 glibc로 빌드한다. `make static`은 x86_64-unknown-linux-musl 완전 정적 바이너리(static-pie, 공유 라이브러리 없음, 어느 x86_64 Linux에서나 실행)를 만든다. 빌드의 C는 psm 어셈블리(sqlparser 스택 가드)뿐이라 호스트 gcc로 어셈블하고(`CC_x86_64_unknown_linux_musl=gcc`) `rustup target add`만 있으면 된다. 정적 glibc는 glibc-static이 필요하고 정적 NSS 경고가 있어 제외.
  근거: musl의 malloc이 다중 스레드에서 느려 정적 빌드가 CPU 위주 동시 조회에서 최대 5배 느리다(29단계 측정). 서버는 속도로 평가되므로 기본은 native, 이식성이 필요하면 정적 파일. 별도 할당기(jemalloc/mimalloc)는 musl용 C 툴체인과 의존성이 필요해 넣지 않는다.
- `make install`(PREFIX, DESTDIR; cargo 없이 사용자로 빌드 후 root로 설치): bin/tidemark(strip), share/tidemark/tidemark.service, share/doc/tidemark/SETUP.md. `make install-static`, `make uninstall`, `make check`(완료 조건 네 가지), `make dist`(같은 배치의 tarball, unit은 /usr/local/bin).
- systemd unit 예시(`packaging/tidemark.service`): Type=notify(r41, [운영 기능]), 전용 사용자, 데이터는 /var/lib/tidemark/data, SIGTERM 종료와 60초 제한(체크포인트), stderr 로그는 journald, Restart=on-failure, 기본 hardening. reload는 SIGHUP(r41); access.conf는 접속마다 다시 읽는다.
- 비교: PG는 배포판 패키지(postgresql-N-server, pg_ctl, 버전별 unit), Oracle은 설치기(OUI)와 dbca, MySQL은 tarball과 배포판 패키지. Tidemark는 CockroachDB·etcd처럼 파일 하나.

[운영 기능] (r41; PG의 시그널 기반 관리와 비교)
- `SELECT pg_terminate_backend(pid)`: 권한과 인자 규칙은 pg_cancel_backend와 같다. 세션 Interrupt에 지워지지 않는 종료 플래그를 세워 이후의 모든 검사가 57P01로 실패하고, 소켓의 읽기 쪽을 닫아 막힌 읽기를 깨운다(서버 종료와 같은 방법). 클라이언트는 FATAL 하나만 받고, 트랜잭션은 롤백된다. PG는 backend 프로세스에 SIGTERM, Oracle ALTER SYSTEM KILL SESSION은 세션에 표시한다.
  한계: 읽지 않는 클라이언트에 쓰느라 막힌 세션은 쓰기가 끝나야 끝난다. PG 14+의 timeout 인자는 없다.
- `idle_in_transaction_session_timeout`(기본 0 = 없음, SET 가능): 블록(실패한 블록 포함) 안의 ReadyForQuery부터 재고 FATAL 25P03. 그런 대기에만 소켓 읽기 제한 시간을 걸어 다른 문장은 시스템 호출을 더 하지 않는다. Sync 없는 extended 메시지 사이에서는 재지 않는다.
- sd_notify: 직접 구현한다(데이터그램 하나, libsystemd 없음). 복구가 끝나고 포트가 열린 뒤 READY(대기 사본, reader, witness도), 종료 시작에 STOPPING. unit은 Type=notify, TimeoutStartSec=infinity(크래시 복구 시간에 상한이 없음).
- reload: SIGHUP 또는 `SELECT pg_reload_conf()`(superuser)가 tidemark.conf(그 위에 -c)와 TLS 파일을 다시 읽는다. 오류가 하나라도 있으면 아무것도 바꾸지 않는다. TLS 파일만 틀리면 이전 인증서를 유지한다.
  바뀌는 것: 세션 timeout들, autovacuum*, checkpoint_timeout, max_wal_size, checkpoint_completion_target, bgwriter_*, archive_timeout, sync_timeout, reader_*, ssl*. 나머지는 로그로 알리고 재시작을 기다린다. replication_mode는 witness의 sync 목록과 얽혀 있어 재시작으로 남긴다.
  열린 세션은 다음 문장부터 따르되 SET한 값은 유지하고(PG와 같음), 열린 트랜잭션의 lock_timeout은 그대로다. reader는 세션 timeout과 TLS만 적용하고, 대기 사본은 승격이나 재시작 때 다시 읽으며, witness는 무시한다.
- 뷰 `tm_settings`(name, setting, boot_val, context = reload|restart, pending_restart): 서버의 값(세션의 값은 SHOW). `Config::settings` 목록 하나가 로그, 뷰, reload가 바꾸는 범위를 정한다. 모든 사용자가 읽을 수 있다(PG는 파일 경로 등 일부를 숨긴다).

[프로토콜] (r15)
- 프로토콜 3.0. 클라이언트가 3.x(x>0)를 요청하면 NegotiateProtocolVersion으로 3.0을 알린다. SSLRequest에는 ssl = off이면 'N', on이면 'S'와 TLS 핸드셰이크(r36, [TLS]). GSSENCRequest에는 'N'.
- startup 후 AuthenticationOk, ParameterStatus(server_version=18.0, server_encoding/client_encoding=UTF8, DateStyle=ISO, MDY, IntervalStyle=postgres, TimeZone(세션의 값, r47), integer_datetimes=on, standard_conforming_strings=on, is_superuser=on, application_name, session_authorization), BackendKeyData(pid = 세션 번호, 비밀 키), ReadyForQuery.
  client_encoding이 UTF8(대소문자·하이픈 무시) 이외면 FATAL 22023.
- CancelRequest는 BackendKeyData의 비밀 키(세션마다 /dev/urandom 4바이트, 상수 시간 비교)로 그 세션의 실행 중 문장을 취소하고 연결을 닫는다 (r34, [문장 취소와 statement_timeout]).
- simple query: 문장마다 RowDescription/DataRow(텍스트)/CommandComplete, 빈 문자열은 EmptyQueryResponse, notice는 NoticeResponse, 오류는 ErrorResponse(S, V, C, M) 후 나머지 문장을 건너뛴다. ReadyForQuery의 상태는 Session::status.
- extended query: Parse(이름 있는/없는 문장, $n 파라미터, 지정된 타입 OID), Bind(파라미터와 결과 모두 텍스트·바이너리 형식, 타입별 PG 바이너리 표현), Describe(S: ParameterDescription + RowDescription 또는 NoData, P: RowDescription 또는 NoData), Execute(max_rows가 있으면 PortalSuspended로 나눠 보냄), Close, Flush, Sync.
  오류가 나면 Sync까지 메시지를 버린다. 이름 없는 문장/포털은 다음 Parse/Bind가 덮어쓴다.
- 파라미터(r34로 개정, 30단계): 질의와 DML은 첫 Execute가 $n을 `Expr::Param`으로 둔 채 바인딩하고, 그 결과를 prepared 문장에 캐시한다(바인딩 전에 읽은 카탈로그 세대, 바인딩이 잡은 relation lock 목록과 함께; 포털이 공유). 이후 실행은 그 lock을 다시 잡고 문장 스냅샷을 잡은 뒤 세대를 다시 확인하고, 파라미터를 상수로 바꿔(`params::instantiate`) 최적화한다. 세대가 바뀌었거나 카탈로그를 바꾼 트랜잭션이면 다시 바인딩한다.
  generic plan(r39로 개정): 캐시하는 것은 `Expr::Param`을 남긴 채 최적화까지 한 계획이다. 규칙 기반 플래너의 선택(술어 push-down, 인덱스, 해시 조인)은 술어의 모양(`col = $1`)으로 정해지고 값을 보지 않는다. 값을 보는 것은 인덱스 key 범위뿐이라, `$n`(과 그 형 변환)은 상관 서브쿼리의 외부 파라미터처럼 "실행 때 아는 값"으로 인덱스 조건이 된다: 인덱스는 최적화 때 고르고, 실행마다 파라미터를 값으로 바꾼 뒤 그 값으로 범위를 정한다(`planner::bind_all_index_bounds`, 서브쿼리 계획 포함). 따라서 문장마다 custom/generic을 판별할 필요가 없다. 값이 NULL이거나 key로 만들 수 없으면 그 인덱스 전체를 읽고 filter가 거른다(결과는 같고, 값을 본 계획이라면 다른 인덱스나 순차 스캔을 골랐을 수 있다). 이후 플래너가 값을 보는 최적화(상수 접기로 술어 제거, LIKE 접두사의 범위 변환 등)를 얻으면 그 문장은 generic plan에서 빼야 한다.
  타입: 지정된 타입은 Execute에서 값을 변환하고, 지정되지 않은 파라미터는 text로 두어 쓰이는 자리에서 변환한다 (예전 리터럴과 같은 의미; 같은 $1을 다른 타입 문맥에 써도 된다. PG는 Parse에서 타입 하나로 정한다). 입력 오류는 Execute에서 난다 (PG는 Bind).
  캐시하지 않는 것(매번 다시 바인딩): 파라미터가 있는 LIMIT/OFFSET, pg_current_wal_lsn(), 시스템 뷰와 SHOW TABLES/DESCRIBE, reader 노드. 유틸리티 문장은 예전처럼 $n을 리터럴로 치환한다(텍스트 값은 unknown 문자열 리터럴, 지정 타입은 CAST, NULL은 NULL).
  now()와 동의어는 prepared 문장에서 `Expr::TxnStart`로 바인딩해 실행마다 트랜잭션 시작 시각으로 바꾼다 (simple query는 바인딩 때 상수로 접는다).
  Describe(문장·포털)는 세대가 유효하면 캐시에서 답한다 (libpq는 PQexecPrepared마다 Describe 포털을 보낸다).
  비교: PG plancache는 처음 다섯 번 custom plan 뒤 비용이 낫지 않으면 generic plan, relation 단위 sinval 무효화. Oracle은 library cache에서 세션 간 커서 공유(bind peeking, adaptive cursor sharing). Tidemark는 세션별 계획 캐시, 항상 generic plan(r39; 비용 모델이 없어 PG식 비용 비교의 기준이 없고, 값은 인덱스 범위에만 쓰므로 모양으로 충분), 세대 단위 전체 무효화.
  ParameterDescription은 지정된 타입, 지정되지 않았으면 text(25)로 알린다 (PG는 문맥에서 추론).
  근거: 바인더에 파라미터 타입 추론을 넣지 않고 PG의 unknown 리터럴 규칙을 재사용한다. 29단계 벤치마크에서 Bind마다 다시 바인딩·계획하는 비용이 점 조회 차이의 대부분이어서 30단계에서 재사용을 넣었다.
- Describe P의 결과 컬럼은 실행 없이 바인딩만 해서 구한다 (블록 안이면 그 트랜잭션, 아니면 버리는 트랜잭션).
- 묵시적 트랜잭션(r32): 블록 밖의 문장은 메시지 그룹(simple query 메시지 하나, extended는 첫 Execute부터 Sync까지)의 트랜잭션 하나를 공유하고, 그룹이 끝날 때 커밋한다 (PG와 같음).
  - 그룹 안의 오류는 그때까지의 문장을 모두 롤백하고 세션을 idle로 돌린다 (명시 블록과 달리 실패 상태가 남지 않음). Bind/Describe 등 문장 밖의 오류도 같다.
  - BEGIN은 묵시적 트랜잭션을 명시 블록으로 바꾼다. COMMIT/ROLLBACK은 그것을 끝내고 WARNING "there is no transaction in progress"를 낸다. 뒤 문장은 새 묵시적 트랜잭션이다.
  - 여러 문장 메시지의 SET TRANSACTION은 그 묵시적 트랜잭션에 적용된다.
  - VACUUM과 tidemark_base_backup()은 여러 문장 메시지 안(첫 문장이어도)이나 묵시적 트랜잭션이 열린 뒤에는 25001이다 (PG 17의 파이프라인 검사와 같은 효과).
  - 트랜잭션이 필요 없는 문장(SET/SHOW/RESET, pg_switch_wal())은 묵시적 트랜잭션을 열지 않는다.
  근거: 한 메시지로 보낸 문장들의 원자성은 클라이언트가 기대하는 의미이고, 드라이버의 파이프라인(여러 Execute 뒤 Sync 하나)도 이를 전제로 한다. 커밋 결과는 CommandComplete 뒤, ReadyForQuery 전에 정해진다 (PG와 같음; 커밋 실패는 ErrorResponse).
- 매개변수의 타입은 Describe 때 문장에서 추론한다(r47): 묻지 않는 클라이언트는 비용이 없다. 폭이 다른 정수로 쓰이면 넓은 쪽, 그 밖에 섞여 쓰이면 text다(PG는 거절한다).
- 확장 프로토콜의 오류는 Sync를 기다리지 않고 바로 보낸다(r47).

[세션 설정] (r15)
- SET/SHOW/RESET은 고정 목록만 받는다: lock_timeout, deadlock_timeout(SHOW만), application_name, client_encoding(UTF8만), DateStyle(ISO 계열만), TimeZone(r47 [시간대]), extra_float_digits(받기만 함, 출력은 항상 최단 표현), search_path(받기만 함), statement_timeout(r34: 문장마다의 제한 시간, tidemark.conf에서도 설정), idle_in_transaction_session_timeout(r41, 같음), transaction_isolation(SHOW).
  알 수 없는 이름은 42704. SET은 트랜잭션과 무관하게 즉시 적용된다 (PG는 롤백되면 되돌림). SET LOCAL(r44)은 트랜잭션과 함께 끝나고, ROLLBACK TO는 savepoint 뒤의 것을 되돌린다. 바뀐 application_name과 DateStyle은 ReadyForQuery 전에 알린다. SHOW ALL도 있다.
- version()은 'PostgreSQL 18.0 (tidemark 0.1.0)', current_database(), current_user를 지원한다.
- pg_stat_activity(pid, datname, usename, application_name, client_addr, backend_start, xact_start, state, query)와 pg_locks(locktype, relation, transactionid, mode, granted, pid)는 pg_stat_user_tables처럼 조회 시 계산하는 가상 relation이다.
- 읽기 전용 트랜잭션(READ ONLY, default_transaction_read_only; r47): 쓰는 문장을 세션이 25006으로 거절한다(reader 노드와 같음). VACUUM은 허용한다.

[데이터 타입]
- INT2, INT4, INT8, BOOL, TEXT, VARCHAR(n), CHAR(n), FLOAT8, NUMERIC, TIMESTAMP, TIMESTAMPTZ, DATE, UUID, BYTEA (INT2, CHAR(n), TIMESTAMPTZ, DATE, UUID, BYTEA는 r44). OID, 텍스트·바이너리 형식은 PG와 같다.
- CHAR(n)(r44)은 PG처럼 n자까지 공백을 채워 저장한다. 비교, 그룹, 해시, 인덱스 키는 뒤 공백을 무시하고 LIKE는 센다. text로 바꾸면 뒤 공백이 없어진다. `char`는 char(1), `bpchar`는 길이 제한 없음.
- DATE는 2000-01-01부터의 일수, TIMESTAMPTZ는 TIMESTAMP와 같은 마이크로초다(r44). 둘 사이의 변환과 TIMESTAMPTZ의 입출력은 세션의 시간대를 따른다(r47 [시간대]). 암묵 변환은 date → timestamp → timestamptz, 반대는 대입 변환이다(PG와 같음). infinity와 interval은 없다.
- gen_random_uuid()(r44)는 /dev/urandom의 버전 4이고 nextval처럼 휘발성이다: 이것을 부르는 CTE는 한 번만 참조할 수 있다.
- TIMESTAMP는 2000-01-01 00:00:00 기준 마이크로초를 int64로 저장한다 (PG와 동일).
- NULL은 PG처럼 튜플 헤더의 null bitmap으로 처리한다.
- 가변 길이 타입은 공통 varlena 형식(1바이트 또는 4바이트 길이 헤더, 외부 저장 포인터용 플래그 예약)으로 일반화한다.
- NUMERIC은 9단계 이후 PG처럼 base-10000 digit 배열로 구현한다.
  근거: rust_decimal은 28자리 제한으로 PG와 결과가 달라 sqllogictest 비교가 깨진다.
  - 표현은 PG의 NumericVar(부호, weight, dscale, base-10000 digit, NaN과 ±Infinity는 PG 14+와 같음)이다. digit은 정규화해(앞뒤 0 digit 없음) 비교와 해시는 dscale을 무시한다 (`1.0 = 1.00`).
  - 디스크는 varlena 안에 PG의 long format(u16 부호|dscale, i16 weight, u16 digit, little endian)이다. short format은 두지 않는다.
    근거: 작은 값에서 PG보다 2바이트 크지만 디코드 형식이 하나다.
  - 연산은 PG 18 numeric.c를 따른다: 덧셈·뺄셈은 큰 dscale, 곱셈은 정확(dscale 합, 16383을 넘을 때만 반올림), 나눗셈은 select_div_scale(유효 자리 16 이상)로 자리를 정하고 0에서 먼 쪽으로 반올림, 나머지는 `x - trunc(x/y)*y`. 특수값은 PG의 표를 따른다.
  - 구현은 base-10000 학교식 곱셈과 긴 나눗셈(몫 digit마다 이진 탐색)이다. PG와 같은 O(n²)이지만 상수배 느리다. 수만 자리끼리의 나눗셈은 느릴 수 있다.
  - 입력은 PG 문법(PG 16+의 `_` 구분자 포함)이고 `0x`/`0o`/`0b` 접두사는 받지 않는다. float8 → numeric은 PG의 float8_numeric처럼 유효 15자리로 출력한 뒤 읽고, numeric → float8은 텍스트를 다시 읽는다.
  - NUMERIC(p, s)는 p 1..1000, s -1000..1000(PG 15+)이고 atttypmod에 PG 인코딩 `((p << 16) | (s & 0x7ff)) + 4`로 저장한다.
- 타입 OID는 PG 값으로 고정한다 (bool=16, int8=20, int4=23, text=25, float8=701, varchar=1043, timestamp=1114, numeric=1700, bytea=17, int2=21, bpchar=1042, date=1082, timestamptz=1184, uuid=2950).
  근거: RowDescription에 실려 드라이버가 해석하므로 PG와 같아야 한다.

[시간대] (r47; PG의 timezone, Oracle의 세션 시간대와 비교)
- 시스템의 tzdata(`/usr/share/zoneinfo`, TZif 파일)를 읽는다. 이름, 시간 단위 숫자, POSIX 문자열을 받는다. 세션·트랜잭션(SET LOCAL)·설정 파일·접속 시작 옵션으로 정하고, 기본값은 UTC다.
  근거: pgjdbc는 접속할 때 JVM의 시간대를 보내므로 UTC 고정으로는 접속할 수 없었다. 규칙을 바이너리에 넣으면 규칙이 바뀔 때마다 새로 빌드해야 한다. PG도 배포판 빌드는 시스템 tzdata를 쓴다.
- 저장은 그대로 UTC 마이크로초다(형식 변경 없음). TIMESTAMPTZ의 입출력, timestamp·date와의 변환, date_trunc, extract, to_char, AT TIME ZONE이 세션의 시간대를 따른다. 시계가 건너뛰거나 두 번 지나는 시각은 PG와 같은 규칙으로 읽는다.
- 세션의 시간대는 문장마다 그 스레드의 값으로 둔다(세션은 한 스레드에서 실행된다. PG에서 프로세스 전역 변수인 것과 같다). prepared 계획은 만든 시간대에서만 재사용한다.
- 저장되는 식(DEFAULT, CHECK, 뷰, 인덱스 조건)은 텍스트로 두므로 시간대가 없는 TIMESTAMPTZ 상수는 세션마다 뜻이 달라진다. UTC가 아닌 세션에서 만들면 0A000으로 거절하고, 읽을 때는 UTC로 읽는다. PG는 만들 때 값으로 바꿔 저장한다. 시간대에 따라 값이 바뀌는 인덱스 조건은 PG처럼 42P17이다.

[배열] (r47; PG의 배열 타입, Oracle의 VARRAY와 비교)
- 모든 원소 타입의 1차원 배열이 컬럼 타입이다. 다차원은 0A000이다. 선언의 크기(`int[3]`)는 PG처럼 무시한다.
- 저장: varlena 안에 차원 수(1바이트), 시작 첨자, 원소 수, NULL 유무와 비트맵, 이어 붙인 원소. 원소는 튜플의 속성처럼 정렬 패딩이 없다.
  근거: PG의 ArrayType은 다차원과 정렬 패딩을 가진다. 차원 수를 적어 두어 다차원을 나중에 넣어도 형식을 구분할 수 있다.
- 인덱스 키: 원소마다 표시(NULL은 뒤)와 원소의 키, 끝 표시, 시작 첨자를 이어 붙여 바이트 비교가 배열 비교와 같다. PG는 btree에서 비교 함수를 부른다. `@>`, `&&`, `= ANY(컬럼)`은 [GIN 인덱스](r49)가 답한다.
- `= ANY(상수 배열)`은 IN 목록과 같은 계획, `= ANY($1)`은 실행할 때의 원소로 인덱스를 쓴다.
- int2vector와 oidvector는 시작 첨자가 0이고 `1 2`로 적는 배열이다. oid는 여전히 bigint다.

[인코딩과 정렬]
- 인코딩은 UTF-8만 지원한다.
- 정렬은 바이트 순서(C collation)로 고정한다.
  근거: 로케일 기반 정렬은 OS 라이브러리 업데이트로 정렬 순서가 바뀌면 인덱스가 깨질 수 있다 (PG의 glibc 업데이트 사례).

[스토리지]
- 페이지 크기 8KB, 컴파일 타임 상수로 정의.
  근거: PG와 같은 크기여야 비교 기준이 맞고, 상수로 두면 4KB/16KB 실험이 가능하다.
  Direct I/O 정렬 요건(버퍼 주소, 오프셋, 크기의 블록 정렬)을 만족해야 한다.
- slotted page 레이아웃, heap + B+Tree 인덱스.
- 페이지 헤더에 page LSN을 둔다 (WAL 적용 여부 판단 및 reader 재생에 사용).
- 한 페이지에 들어가지 않는 튜플은 overflow 처리(TOAST 유사)를 둔다. 초기에는 최대 크기 제한으로 대체 가능.
- 튜플 헤더의 cmin/cmax는 별도 필드로 저장한다.
  근거: PG의 combo CID(같은 트랜잭션이 삽입 후 삭제한 경우의 매핑)를 없앤다. 헤더 4바이트 증가를 감수한다.
- 튜플의 속성은 정렬 패딩 없이 연속 저장하고, 바이트 단위로 디코드한다.
  근거: PG의 typalign은 C 구조체 직접 접근을 위한 것이다. 바이트 디코드 방식에서는 공간만 낭비한다.
- 페이지 체크섬 사용. torn page 대응(full page write)은 디바이스의 원자적 쓰기 보장에 기대지 않고 유지한다.
  - 알고리즘은 CRC32C(32비트). 체크섬 필드를 0으로 둔 페이지 전체와 블록 번호를 함께 계산한다. 전부 0인 페이지는 새 페이지로 보고 검사를 통과시킨다.
    근거: x86_64에서 SSE4.2 하드웨어 가속을 받고, PG의 16비트 FNV 변형보다 검출력이 높다. 블록 번호를 섞어 엉뚱한 위치에 쓰인 페이지를 검출한다 (PG와 동일).
- hint bit 정책:
  - 체크포인트 이후 페이지의 첫 hint bit 변경 시 full page image를 WAL에 기록한다 (PG의 wal_log_hints / 체크섬 사용 시 동작과 동일).
    근거: WAL 없이 바뀐 페이지가 torn 상태로 쓰이면 체크섬 오류를 FPW로 복구할 수 없다. 또한 LSN이 전진해야 ha 모드의 flush 제약이 적용된다.
  - "커밋됨" hint는 해당 트랜잭션의 커밋 WAL 레코드가 flush된 뒤에만 설정한다.
  - 가시성 판단은 스냅샷 검사를 hint bit보다 먼저 한다. hint가 "커밋됨"이어도 스냅샷상 진행 중인 xid면 보이지 않는다.
    근거: reader는 자신의 재생 시점보다 나중에 설정된 hint bit를 디스크에서 볼 수 있다 (PG hot standby와 동일한 이유).
  - hint bit는 shared lock 아래에서 설정하지 않는다. exclusive lock을 얻은 경우(try_write 성공, 페이지 수정 중, vacuum)에만 설정한다.
    근거: Rust 메모리 모델에서 shared lock 아래의 동시 쓰기는 다른 읽기(flush 복사 포함)와 data race가 된다. hint bit는 선택적 정보이므로 기회가 있을 때만 설정해도 정합성에 영향이 없다. 대신 CLOG 조회가 늘어난다.
- 파일 접근은 trait으로 추상화한다.
  근거: 로컬 디렉토리, 클러스터 파일시스템, 블록 디바이스 직접 관리 등으로 교체할 수 있게 하기 위함.
  - 모든 쓰기 연산은 fencing 토큰(epoch)을 인자로 받는다. single 모드 구현은 무시하고, ha 모드 구현은 쓰기 직전에 검사한다.
    근거: 이후 스토리지 레벨 fencing(SCSI-3 PR, NVMe reservation, 스토리지 측 epoch 검증)을 끼울 자리를 처음부터 확보한다.
  - sync(fdatasync)는 fencing 토큰을 받지 않는다.
    근거: sync는 새 데이터를 만들지 않고, 이미 토큰 검사를 거친 쓰기를 내구화할 뿐이다.
- 64KB 이상인 relation 파일은 지금 크기만큼(최대 4MB) 공간을 미리 잡는다(r47; `fallocate(KEEP_SIZE)`). 페이지 수는 여전히 파일 길이다.
- 파일은 0을 쓰지 않고 `fallocate`로 늘린다(r50). 지원하지 않는 파일 시스템에서는 0을 쓴다. PG 16은 8페이지 이상 늘릴 때만 그렇게 한다.
  근거: 조금씩 늘린 파일은 조각이 나서 큰 읽기 하나가 여러 요청으로 쪼개진다.

[B+Tree]
- Lehman-Yao 방식: 각 페이지에 right-link와 high key를 둔다. 하강 시 한 번에 하나의 latch만 잡는다.
  근거: PG nbtree와 동일. split 도중에도 검색이 right-link를 따라가 정확한 결과를 얻으며, latch crabbing보다 동시성이 높다.
  ha 모드의 reader 지연 재생에서 split 중간 상태를 읽어도 견고하다.
- 페이지 merge는 하지 않는다. 완전히 빈 페이지만 vacuum이 삭제한다 (PG처럼 진행 중인 스캔을 고려한 2단계 삭제).
  근거: 동시성 하의 merge는 구현 난이도에 비해 OLTP 이득이 작다.
- 키는 memcomparable 인코딩으로 저장하고 바이트 비교(memcmp)한다.
  속성마다 NULL 표시 바이트, 정수/TIMESTAMP는 부호 비트를 뒤집은 big-endian, FLOAT8은 -0과 NaN을 정규화한 뒤 순서 보존 변환(NaN이 가장 큼), TEXT는 원본 바이트 + 0x00 종료.
  NUMERIC은 분류 바이트(-Inf, 음수, 0, 양수, +Inf, NaN) 뒤에 0이 아닌 유한 값이면 weight(부호 비트를 뒤집은 big-endian i16), digit마다 d + 1의 big-endian u16, 0x0000 종료를 쓰고 음수는 이 바이트를 모두 반전한다 (r31). dscale은 키에 넣지 않는다: 같은 값은 같은 키라 unique 인덱스는 1.0과 1.00을 중복으로 본다(PG와 같음). 키에서 복원한 값의 dscale은 digit을 모두 보이는 최소값이다.
  근거: B+Tree가 타입을 몰라도 되고 비교가 빠르다. C collation이므로 텍스트 바이트 순서가 곧 정렬 순서다. Oracle의 NUMBER/DATE 내부 형식과 같은 발상이다. heap과 인덱스의 키 형식이 다르고, NUMERIC도 같은 성질의 인코딩을 별도로 설계해야 하는 비용을 감수한다.
- 엔트리 키 끝에 heap TID를 붙여 모든 엔트리를 고유하게 한다 (PG 12+ heapkeyspace, Oracle non-unique 인덱스와 동일).
  근거: vacuum이 지울 엔트리를 정확히 찾을 수 있고, 같은 키가 여러 페이지에 걸치는 경우를 따로 다루지 않아도 된다.
- NULL도 색인하며 NULLS LAST로 정렬한다 (PG와 동일).
- 컬럼별 순서(r44): `CREATE INDEX ... (a DESC, b NULLS FIRST)`. DESC는 값의 바이트를 모두 반전한다(어떤 값의 인코딩도 다른 값의 앞부분이 아니므로 순서가 정확히 뒤집힌다). NULL 표시는 NULLS LAST가 0x02, NULLS FIRST가 0x00이고, PG처럼 DESC의 기본은 NULLS FIRST다. sys_index.indoption에 PG와 같은 비트(1 = DESC, 2 = NULLS FIRST)로 둔다. B+Tree 자체는 바뀌지 않는다.
  DESC 인덱스는 조건 검색과 정렬 생략([인덱스 순서], r45)에 쓰인다.
- UUID 키는 16바이트 그대로, BYTEA는 0x00을 `0x00 0xFF`로, 끝을 `0x00 0x01`로 쓴다. CHAR는 뒤 공백을 뺀 TEXT다 (r44).
- 부분 인덱스(r44): `CREATE [UNIQUE] INDEX ... WHERE 조건`. 조건은 CHECK처럼 SQL 텍스트로 sys_index.indpred에 두고, 테이블마다 처음 쓸 때 바인딩해 카탈로그 캐시와 함께 공유한다. 행만 보는 식이어야 한다(현재 시각, 사용자, 서브쿼리는 거절, PG와 같음).
  질의의 AND 조건 안에 인덱스 조건의 AND 항이 모두 그대로 있을 때만 쓴다. 키 컬럼 조건이 없어도 쓴다. PG는 `a > 5`가 `a > 3`을 함의하는 것도 알지만 여기는 모른다.
  갱신으로 행이 인덱스에 들어가거나 나가면 HOT이 아니다. HOT 체인의 버전은 조건도 맞아야 그 키의 중복으로 본다. 외래 키와 행 잠금에는 쓰지 않는다. ON CONFLICT는 `(컬럼) WHERE 조건`으로 가리킨다.
- 중복 키 목록(r50): 키가 같은 엔트리를 `키 | 첫 TID | 다음 TID까지의 차이들(varint) | 차이들의 길이`인 항목 하나로 묶는다. 차이는 (블록 × 2048 + 슬롯)으로 재서, 같은 페이지의 행은 1바이트, 가까운 페이지의 행은 2바이트다.
  근거: PG의 B-tree는 TID마다 6바이트를 그대로 두어 목록 안에서 바로 이진 탐색한다. PG의 GIN처럼 압축하면 GIN 크기가 그 절반 아래다. 대가: 목록은 앞에서부터 풀어야 하고, 목록의 TID 사이에 넣으면 목록 전체를 다시 쓴다. 그래서 목록은 1,296바이트까지다.
  - 묶는 때: 인덱스를 지을 때, 한 문장이 모은 엔트리를 넣을 때, 그리고 leaf가 꽉 찼을 때. 묶어서 페이지의 1/8이 비면 분할하지 않는다. 그 밖의 삽입은 목록 옆에 보통 엔트리로 넣고, 목록의 첫 TID와 끝 TID 사이에 드는 것만 목록에 넣는다.
  - 목록인지는 line pointer가 말한다(길이가 있는 REDIRECT). 목록이 아닌 엔트리는 전과 같은 자리를 쓰므로 중복이 없는 인덱스는 커지지 않는다.
  - 목록이 있는 페이지는 페이지 종류가 다르다(BTreeLists). 이전 디렉터리는 그대로 열리고, 이전 바이너리는 그런 페이지를 `unknown page kind`로 거절한다.
  - 키가 약 640바이트를 넘으면 묶지 않는다.
- split 지점은 기본 50:50, 가장 오른쪽 leaf는 90:10.
  근거: OLTP에서 흔한 순차 PK 삽입 시 페이지를 꽉 채운다 (PG fillfactor 90, Oracle 90/10 split과 같은 발상).

[GIN 인덱스] (r49, 재개 지점 46번; PG의 GIN과 비교)
- `CREATE INDEX ... USING gin (컬럼 [연산자 클래스])`. 값 안의 키마다 엔트리 하나를 기존 B+Tree에 `키 || TID`로 넣는다. 한 키는 다른 키의 앞부분이 될 수 없어, 한 키의 엔트리는 모여 있고 TID 순서다.
  근거: WAL, 복구, 대기 사본, reader, rewind, vacuum이 기존 코드 그대로다. PG의 GIN은 키 트리, 키마다 압축한 TID 목록(posting list/tree), 모아 두는 목록(pending list)의 전용 구조다. 크기는 [B+Tree]의 중복 키 목록(r50)이 줄인다. 대가: 한 키의 목록이 leaf 여러 개에 나뉘고 저마다 키를 다시 적는다.
- 연산자 클래스: `jsonb_ops`(기본; `@>`, `?`, `?|`, `?&`), `jsonb_path_ops`(`@>`만; 값과 그 위 키들의 64비트 해시), `array_ops`(`@>`, `&&`, 그리고 PG와 달리 `값 = ANY(컬럼)`). 125바이트를 넘는 키는 해시(FNV-1a 64비트, 디스크 형식이므로 바꾸지 않는다).
- 검색: 키마다 TID 순서의 목록을 읽어, AND는 서로 건너뛰며 교집합(가장 드문 키가 일의 양을 정한다), OR는 병합한다. 목록마다 leaf 하나만 메모리에 둔다. PG는 TID bitmap을 만들고 work_mem을 넘으면 페이지 단위로 뭉갠다. 찾은 행은 항상 원래 조건으로 다시 검사한다.
- 키가 없는 값(NULL, `{}`)은 엔트리가 없다. 키가 없는 조건(`@> '{}'`)은 테이블 스캔이고, prepared 문장에서는 실행할 때 값을 보고 정한다. PG는 빈 값에도 표시용 엔트리를 두고 인덱스 전체를 읽는다.
- 플래너(통계 없음): 다른 인덱스의 등호 조건 다음, 범위 조건보다 먼저 고른다. 조건을 가장 많이 처리하는 GIN 하나만 쓴다. 흔한 키에서는 전체 스캔보다 느릴 수 있다.
- 갱신: 키 집합이 같으면 HOT이다. GIN만 있는 컬럼의 큰 값은 행 밖으로 옮길 수 있고, 새 엔트리가 필요할 때만 읽는다.
- 한 문장(INSERT, COPY, UPDATE)의 엔트리는 모아 두었다가(16MB마다, 문장 끝에) 정렬해 leaf마다 한 번에, WAL 레코드 하나로 넣는다(r50). PG의 pending list는 문장을 넘어 남아 검색이 함께 읽어야 한다. 일반 인덱스는 모으지 않는다: 외래 키가 문장 중간에 본다.
- 카탈로그: sys_index의 indoption에 `gin <클래스>`를 적는다(형식 버전 그대로). tm_indexes에 method 컬럼이 있다. GIN을 만든 디렉터리는 이전 바이너리로 읽을 수 없다.
- 없음(0A000): 여러 컬럼, UNIQUE, DESC·NULLS, 식 인덱스.

[인덱스 생성] (r50, 재개 지점 47번; PG의 nbtsort와 비교)
- 일반·UNIQUE·GIN 모두 엔트리를 정렬해 leaf부터 위로 짓는다. leaf는 90%까지 채우고, 페이지마다 WAL에 전체 이미지를 남긴다.
- 정렬은 64MB(상수)를 쓰고 넘으면 임시 파일로 이어 가며, 이 파일은 `temp_file_limit`에 든다. PG는 maintenance_work_mem 설정이 있다.

[큰 값] (r49, 재개 지점 45번; PG의 TOAST와 비교)
- 페이지의 1/4을 넘는 행은 큰 값부터 LZ4(크레이트 `lz4_flex`, unsafe 없음; 1/8 이상 줄 때만)로 압축하고, 그래도 크면 `sys_toast_<테이블 oid>`에 나눠 넣는다. PG도 같은 크기에서 시작하며 기본은 pglz다.
- 값의 이름은 OID가 아니라 쓴 xid와 순번이다: 빈 번호를 찾지 않고, 테이블당 40억 개 한도가 없다.
- 분할 테이블은 이름으로 찾으므로 카탈로그 형식은 그대로다. 이전 디렉터리는 그대로 열리고, 그 테이블은 VACUUM(autovacuum)이 분할 테이블을 만든 뒤부터 큰 값을 받는다. 큰 값이 든 디렉터리는 이전 바이너리로 읽을 수 없다.
- B+Tree 인덱스와 외래 키 컬럼의 값은 압축은 하되 행에 남는다(페이지 latch를 잡고 비교하므로). 키 한도는 약 2KB 그대로다. 시스템 카탈로그의 행은 대상이 아니다.

[버퍼 풀]
- PostgreSQL 방식: clock-sweep 교체, pin count, usage count.
- OS 페이지 캐시에 의존하지 않도록 Direct I/O 사용. mmap 사용하지 않음.
- PageGuard 패턴으로 pin/unpin을 RAII로 관리.
- 페이지 flush 경로에 "flush 허용 여부 판단" 훅을 둔다 (ha 모드의 flush 제약에 사용).
- flush 시 파일 접근 trait에 현재 fencing 토큰을 전달한다.
- 대량 flush(체크포인트, 복구 끝, relation flush)에서 dirty page가 256개 이상이면 정렬한 목록을 넷으로 나눠 스레드 네 개로 쓴다(r44). 연속한 블록의 묶음은 나누지 않고, 실패한 묶음은 dirty로 남기며, 모두 끝난 뒤 첫 오류를 돌려준다.
  근거: O_DIRECT 쓰기는 스레드마다 한 번에 하나씩 나간다(개발 VM에서 흩어진 페이지 쓰기가 2.3배 빨라짐). PG는 OS 캐시와 writeback, PG 18은 io_workers가 이 일을 한다.
- 백그라운드 writer 스레드가 dirty page를 미리 내려 세션 스레드의 eviction 쓰기를 줄인다.
- 순서대로 읽는 작업(순차 스캔, VACUUM, CREATE INDEX, 외래 키 검사)은 앞의 페이지를 1, 2, 4 … 64개씩 요청 하나로 읽는다(r47). 부른 스레드가 직접 읽고, 미리 읽기가 고정하는 프레임은 풀의 1/8까지다.
  근거: 개발 VM의 장치는 요청 하나가 크기와 관계없이 약 0.9ms이고, 스레드를 하나 더 써도 1.1~1.5배뿐이었다. 스레드가 없으면 relation 잠금보다 오래 사는 읽기도 없다. PG 18은 io_workers나 io_uring을 쓴다.

[체크포인트]
- 체크포인트 스레드가 주기적으로(시간 또는 WAL 양 기준) 실행한다.
- 체크포인트 시작 LSN을 redo 시작점으로 control 파일에 기록하고, 그 이전 WAL은 재활용/삭제 대상이 된다.
- full page write와 hint bit FPI는 "마지막 체크포인트 redo 시작점 이후 첫 변경" 기준으로 판단한다.
- control 파일은 4KB 블록 두 개를 번갈아 쓰고, 각 블록에 CRC와 일련번호를 둔다. 읽을 때 유효한 블록 중 일련번호가 가장 큰 것을 쓴다.
  근거: rename 없이 원자적 갱신이 되므로 블록 디바이스 백엔드에서도 동작하고, 디바이스의 섹터 원자적 쓰기에 기대지 않는다 (PG는 512B 섹터 원자성에 기댄다).
- 분산 쓰기(r43): 시간이나 WAL 양으로 시작한 체크포인트는 페이지 쓰기를 최대 16페이지 묶음씩, 간격의 `checkpoint_completion_target`(기본 0.9, reload 가능, 0 = 한 번에)에 걸쳐 나눈다. 시간과 WAL 중 더 진행된 쪽을 기준으로 한다(PG의 규칙). 종료, 베이스 백업, 승격 뒤 체크포인트는 전속력이고, 진행 중인 분산 체크포인트도 빨리 끝내게 한다. Oracle과 InnoDB는 redo 나이에 따라 항상 나눠 쓴다(incremental/fuzzy checkpoint).
- max_wal_size는 PG처럼 복구가 많아야 재생할 WAL의 목표다(r43). 끝나기 전까지 복구는 이전 redo 지점에서 시작하므로 max_wal_size / (1 + target)에서 체크포인트를 시작한다(기본 256MB면 약 135MB). 대가: 체크포인트가 잦아져 full page image가 는다.

[트랜잭션과 동시성 제어]
- 트랜잭션 ID는 64비트.
  근거: 32비트 xid의 wraparound 문제와 이를 막기 위한 freeze 강제 처리를 없앤다. 튜플 헤더가 8바이트 커지는 비용을 감수한다.
- PostgreSQL 방식 MVCC: 튜플 헤더의 xmin/xmax, 스냅샷, 커밋 로그(CLOG).
- 격리 수준: Read Committed, Snapshot Isolation(PG의 Repeatable Read에 해당).
  - Read Committed의 UPDATE/DELETE는 다른 트랜잭션이 먼저 수정한 행을 만나면 그 트랜잭션 종료를 기다린 뒤,
    커밋되었으면 최신 버전으로 WHERE 조건을 재평가한다 (PG의 EvalPlanQual).
  - Snapshot Isolation에서는 같은 상황에서 직렬화 오류를 반환한다 (first-updater-wins).
  - Serializable(SSI)은 지원하지 않는다.
- 트랜잭션 수준 lock과 자료구조 보호용 latch를 별도 모듈로 분리. latch는 parking_lot.
- 모든 트랜잭션 수준 대기(xid 종료 대기, 행 잠금, 테이블 잠금)는 하나의 lock manager를 거친다.
  근거: 대기 관계가 한곳에 모여야 교착을 검출할 수 있다.
- deadlock 처리:
  - 대기가 deadlock_timeout(기본 1초)을 넘으면 wait-for 그래프를 검사해 사이클이 있으면 요청한 쪽 트랜잭션을 에러로 취소한다 (PG와 동일).
  - lock_timeout 설정을 지원한다 (기본 0 = 무제한).
  - latch는 교착 검출 대상이 아니다. latch는 정해진 획득 순서로 교착을 원천 차단한다.
- 트랜잭션 식별: 트랜잭션마다 TxnId(u64, PG의 vxid에 해당)를 두고 lock 소유자로 쓴다. 64비트 xid는 첫 쓰기 시에만 발급한다 (읽기 전용 트랜잭션은 xid를 소비하지 않음).
  복구 시 다음 xid는 max(control 파일의 next_xid, WAL에서 본 최대 xid + 1).
- 커밋은 동기 방식만 지원한다: 커밋 레코드 → WAL flush → CLOG 설정 → 실행 중 목록에서 제거.
  근거: "커밋됨"이 커밋 레코드 flush 이후에만 보이므로 hint bit 정책이 자동으로 지켜진다. 비동기 커밋은 hint 설정에 커밋 LSN 추적이 필요하다.
- CLOG는 버퍼 풀을 쓰는 전용 relation에 트랜잭션당 2비트로 둔다. CLOG 비트는 커밋/abort 레코드에서 redo하고, 체크포인트 이후 첫 변경 시 hint처럼 FPI를 남긴다.
  근거: 체크섬, FPW, WAL-before-data, 체크포인트를 그대로 재사용한다 (PG의 SLRU 별도 캐시 대신).
- 테이블 lock 모드는 PG의 8가지(AccessShare ~ AccessExclusive)와 같은 충돌표를 쓴다.
- 행 갱신 충돌 시 xmax 트랜잭션의 종료를 lock manager로 기다린 뒤 재시도한다 (PG의 튜플 lock 단계는 두지 않는다). 대기 순서의 공정성은 보장하지 않는다.
- SAVEPOINT는 하위 트랜잭션 xid 없이 보상 undo로 구현한다 (r37, 아래 [Savepoint]).
- now(), transaction_timestamp(), CURRENT_TIMESTAMP(r34, 29단계)는 모두 트랜잭션 시작 시각이고 타입은 PG처럼 timestamptz다 (r44; 그 전에는 timestamp). LOCALTIMESTAMP는 timestamp다. timestamp 컬럼을 now()와 비교해도 그 컬럼의 인덱스를 쓴다(now()를 세션의 시간대로 바꿔 비교한다, r47). statement_timestamp()/clock_timestamp()는 없다.

[Savepoint] (r37, 37단계; PG의 subtransaction(subxid + pg_subtrans), Oracle·InnoDB의 undo 기반 savepoint와 비교)
- 하위 트랜잭션 xid를 두지 않는다. 트랜잭션은 xid 하나이고, savepoint는 "undo 목록의 위치"다 (Oracle·InnoDB 방식). 스냅샷, CLOG, 커밋 레코드, reader의 KnownXids, 가시성 규칙은 바뀌지 않는다.
  근거: PG 방식은 txn·procarray·CLOG·커밋 레코드·복구·reader·lock manager·가시성을 모두 바꿔야 하고, subxid가 64개를 넘으면 스냅샷 overflow로 성능이 급락하는 문제를 함께 가져온다. 대가는 ROLLBACK TO 비용이 되돌릴 변경 수에 비례하는 것(PG는 O(1))이다.
- 트랜잭션이 savepoint 스택과 undo 목록을 가진다. undo 항목은 (relation, TID, 종류): Inserted(내가 넣은 버전), Deleted(내가 xmax를 넣은 버전). UPDATE는 Deleted(옛 버전) + Inserted(새 버전). savepoint는 이름, undo 목록 길이, drop_on_abort·drop_on_commit 목록 길이, 통계 카운트 사본, 카탈로그 변경 여부를 기록한다.
- 기록은 savepoint 스택이 비어 있지 않을 때만 한다 (savepoint를 쓰지 않으면 비용 없음). heap 변경 호출이 TID를 돌려준 직후에 기록해 빠지는 변경이 없게 한다. 상한은 없다 (항목당 약 24바이트).
- ROLLBACK TO는 목록을 savepoint 위치까지 거꾸로 되돌린다:
  - Inserted: xmin = INVALID, XMIN_INVALID (PG heap_abort_speculative와 같은 방식). 어떤 스냅샷에도 보이지 않고 vacuum·prune에는 즉시 dead.
  - Deleted: xmax = INVALID, cmax = 0, XMAX_INVALID, HOT_UPDATED 해제, ctid = 자기 자신.
  - 되돌림은 heap rmgr의 UNDO 레코드(페이지마다 slot과 동작 목록)로 WAL에 남기고 redo는 같은 함수를 쓴다. 되돌리는 시점에 트랜잭션은 진행 중이므로 reader·대기 사본의 스냅샷과 충돌하지 않는다. 도중 크래시는 트랜잭션 전체 abort로 끝난다.
  - 인덱스 엔트리는 지우지 않는다 (죽은 튜플을 가리키는 엔트리는 vacuum이 지움). HOT 갱신을 되돌리면 새 heap-only 버전은 체인에서 떨어진 dead 튜플이 되고 prune이 회수한다.
- 어떤 버전이 지금 유효한지(스냅샷이 아니라 최신 기준: unique 검사, FK 검사, Read Committed 재확인)는 페이지 latch 안에서 튜플 헤더를 읽어 판정한다(r43). ROLLBACK TO는 나중에 커밋할 트랜잭션의 버전도 되돌리므로, 복사해 둔 헤더와 "그 xid가 커밋했다"를 합치면 없는 행을 있다고 볼 수 있다.
- RELEASE는 그 savepoint와 이후 savepoint를 스택에서 뺀다. 스택이 비면 undo 목록도 비운다.
- 메모리 상태: ROLLBACK TO 이후에 만든 relation 파일은 트랜잭션 종료 시 결과와 관계없이 지운다. 되돌린 DROP은 drop_on_commit에서 뺀다. 되돌린 범위에 카탈로그 변경이 있으면 카탈로그 캐시 세대를 올린다. 되돌린 삽입은 통계에서 abort된 트랜잭션처럼 센다. cid는 되감지 않는다. SI 스냅샷은 유지한다 (PG와 같음).
- lock: savepoint 이후에 얻은 테이블·키 lock도 최상위 트랜잭션 종료까지 유지한다 (InnoDB와 같음, PG·Oracle은 해제). 되돌린 행을 기다리던 다른 트랜잭션은 최상위 트랜잭션 종료 때 깨어난다 (PG는 subxact abort 때).
- 세션: 블록 안 오류 시 savepoint가 있으면 트랜잭션을 들고 FailedInBlock 상태가 되어 ROLLBACK TO, ROLLBACK, COMMIT(= ROLLBACK)만 받는다 (그 밖은 25P02). savepoint가 없으면 지금처럼 즉시 abort한다.
  - SAVEPOINT x: 명시적 블록 밖(묵시적 트랜잭션 포함)이면 25P01 "SAVEPOINT can only be used in transaction blocks". 같은 이름은 새 것이 가린다.
  - RELEASE [SAVEPOINT] x, ROLLBACK TO [SAVEPOINT] x: 블록 밖이면 25P01 ("RELEASE SAVEPOINT can only be used in transaction blocks", "ROLLBACK TO SAVEPOINT can only be used in transaction blocks"), 없는 이름은 3B001 savepoint "x" does not exist. ROLLBACK TO는 savepoint를 남기고 실패 상태를 해제한다. FailedInBlock에서 RELEASE는 25P02.

[커서] (r47, 재개 지점 43번; PG의 portal과 비교)
- DECLARE, FETCH, MOVE, CLOSE. 커서는 DECLARE의 스냅샷과 명령 번호로 만든 실행기를 열어 두고 읽는 만큼만 실행한다. 그 스냅샷의 xmin은 트랜잭션이 끝날 때까지 vacuum horizon에 남는다(트랜잭션마다 가장 오래된 것 하나).
- 뒤로 가기는 SCROLL로 선언한 커서만 된다: 지나온 행을 메모리에 둔다. PG는 SCROLL이 없어도 계획이 허용하면 뒤로 간다. 여기서는 실행기에 역방향이 없고, 말없이 메모리를 쓰지 않는다.
- 남은 행을 한 번에 읽어 메모리에 두는 경우: WITH HOLD 커서의 커밋, 같은 트랜잭션의 DDL 등 utility 문 앞(커서가 읽는 relation이 바뀔 수 있다. PG는 55006으로 거절한다), FOR UPDATE 질의, reader 노드(재생이 페이지를 바꾼다). PG의 WITH HOLD는 임시 파일로 넘치지만 여기에는 없다.
- 트랜잭션이 끝나면 닫고, ROLLBACK TO는 그 savepoint 뒤에 만든 것을 닫는다. 프로토콜의 포털도 SQL의 MOVE·FETCH·CLOSE로 앞으로 움직이고 닫을 수 있다(asyncpg가 쓴다).

[세션에 작용하는 함수] (r47, 재개 지점 43번)
- advisory lock(pg_advisory_lock 계열 전부)은 기존 lock manager의 잠금 종류 하나다. deadlock 검출, lock_timeout, 취소가 그대로 적용된다. 수는 키 잠금과 같은 상한에 든다.
  세션 잠금은 트랜잭션과 다른 소유자(세션마다 TxnId 하나)가 갖고, 세션이 트랜잭션을 시작할 때 둘을 한 편으로 묶는다: 서로 기다리지 않고, 둘을 거치는 deadlock도 찾는다. PG는 프로세스(PGPROC)가 소유자라 이런 구분이 필요 없다.
  잠금은 노드의 메모리에 있다: reader·대기 사본과 공유하지 않고 승격 때 사라진다(PG의 standby도 따로다).
- set_config()는 값을 검사하고, 문장이 끝난 뒤 세션에 적용한다. PG는 부르는 즉시 적용한다. 같은 문장의 current_setting()은 이전 값을 본다.

[테이블 권한] (r42; PG의 ACL, Oracle의 객체 권한과 비교)
- 저장: `sys_class.relowner`(역할 oid; 인덱스는 0이고 테이블 소유자를 따른다)와 시스템 테이블 `sys_privilege`(rel 9100: relid, grantee, privileges; (relid, grantee) unique 인덱스 9101). 테이블과 받은 역할마다 한 행이고 grantee 0은 PUBLIC, privileges는 PG의 ACL 글자(r a w d D x).
  근거: 배열 타입이 없고, 역할별 검색(DROP ROLE)이 쉽다. Oracle OBJAUTH$와 비슷하다. PG는 pg_class.relacl 배열에 넣어 조회가 한 번 적다.
- 규칙: superuser는 모든 것을, 소유자는 자기 테이블의 모든 것을 할 수 있고 행으로 저장하지 않는다(소유자에게서 REVOKE하면 WARNING만). 나머지는 자기 또는 PUBLIC이 받은 권한이 있어야 한다. 역할이 삭제된 세션에는 PUBLIC의 권한만 남는다.
- `GRANT|REVOKE {SELECT|INSERT|UPDATE|DELETE|TRUNCATE|REFERENCES [, ...] | ALL [PRIVILEGES]} ON {[TABLE] t [, ...] | ALL TABLES IN SCHEMA public} TO|FROM {역할 | PUBLIC | CURRENT_USER} [, ...]`: 소유자와 superuser만. 컬럼 권한, WITH GRANT OPTION, 역할 멤버십, TRIGGER 권한은 0A000. 뷰에는 테이블처럼 준다(r44). 역할 이름 public은 예약(42939). 시스템 테이블에는 GRANT할 수 없다.
- `ALTER TABLE [IF EXISTS] t OWNER TO 역할`: 다른 역할에 넘기는 것은 superuser만(PG는 새 역할의 멤버). 새 소유자가 받아 둔 권한 행은 지운다.
- 검사는 바인딩할 때 테이블 lock을 잡은 뒤 한다(42501 `permission denied for table t`). GRANT/REVOKE와 역할 변경은 카탈로그 세대를 올리므로 캐시된 prepared 계획도 다시 바인딩되며 검사된다: 실행마다 드는 비용이 없다. PG는 실행기 시작 때마다 검사한다.
  - SELECT와 COPY TO는 읽는 모든 테이블(서브쿼리, CTE 포함)에 SELECT, INSERT와 COPY FROM은 INSERT, UPDATE/DELETE는 그 권한에 더해 대상 테이블의 컬럼을 읽으면(WHERE, SET의 오른쪽) SELECT가 필요하다(PG와 같음). EXPLAIN도 같다. FK 생성은 부모 테이블의 REFERENCES가 필요하고, FK 검사 자체는 사용자 권한을 보지 않는다.
  - TRUNCATE는 TRUNCATE 권한이 필요하다(r44; CASCADE로 딸려 오는 테이블도 각각). RESTART IDENTITY는 시퀀스의 소유자여야 한다(PG와 같음).
  - DROP TABLE, ALTER TABLE, CREATE/DROP INDEX, DROP SEQUENCE는 소유자만(42501 `must be owner of table t`): lock 전에 한 번, lock을 잡은 뒤 다시 검사한다. VACUUM은 남의 테이블을 WARNING과 함께 건너뛴다(PG와 같음).
  - 시스템 테이블(sys_user 제외)과 뷰, SHOW TABLES/DESCRIBE는 누구나 읽는다. CREATE TABLE은 모든 사용자가 할 수 있다(스키마가 없다; PG 15+는 public 스키마 CREATE를 기본으로 막음).
- DROP ROLE은 소유한 테이블이나 받은 권한이 있으면 2BP01로 거절하고 대상을 메시지에 적는다(다섯 개까지). 먼저 OWNER TO와 `REVOKE ALL ON ALL TABLES IN SCHEMA public`을 한다(DROP OWNED, REASSIGN OWNED 없음).
- 역할 lock(LockTag::Role, pg_locks의 locktype과 대기 이벤트 `role`): 테이블 생성과 소유자 변경은 AccessShare, GRANT/REVOKE는 ShareRowExclusive(같은 행을 동시에 고치지 않음), DROP ROLE은 AccessExclusive. 기다린 뒤에는 최신 스냅샷으로 다시 확인해 없는 역할을 가리키는 행이 남지 않는다.

[카탈로그 조회 뷰] (r34, 26단계)
- 자체 접두사 tm_의 뷰(pg_stat_*처럼 조회 시 계산): tm_tables(table_oid, table_name, system, column_count, size_bytes, owner(r42)), tm_columns(table_name, position, column_name, data_type, not_null, default_value), tm_indexes(index_oid, index_name, table_name, columns, is_unique, is_primary, size_bytes, predicate(r44); columns에 DESC·NULLS 표시), tm_views(r44: view_oid, view_name, owner, definition), tm_constraints(constraint_name, table_name, constraint_type, columns, definition), tm_users(user_oid, user_name, superuser, can_login, has_password, connection_limit, valid_until(r44)), tm_privileges(table_name, grantee, privilege; r42), tm_sequences(r43 [시퀀스와 IDENTITY]).
  sys_*는 저장 구조, tm_*는 사용자 인터페이스다 (Oracle의 obj$/col$ 대 DBA_/USER_ 뷰, PG의 pg_class + information_schema, MySQL의 information_schema). sys_tables 같은 이름은 sys_constraint/sys_index와 한 글자 차이라 피했다.
- tm_users는 모두 읽을 수 있고 verifier가 없다 (sys_user는 superuser만; PG의 pg_roles 대 pg_authid).
- 뷰는 문장의 MVCC 스냅샷으로 읽어 자기 트랜잭션의 미커밋 DDL이 보인다 (PG와 같음). size_bytes는 파일의 블록 수 × 8192 (읽지 못하면 NULL; 빈 공간은 계산하지 않음).
- 뷰 이름은 예약어다: 같은 이름의 CREATE TABLE/INDEX는 42P07.
- SHOW TABLES(사용자 테이블, 컬럼 table_name, 정렬), DESCRIBE/DESC t, SHOW COLUMNS FROM|IN t(column_name, data_type, not_null, default_value; 시스템 뷰도 됨). 바인더에서 tm_* 뷰와 같은 행의 상수 질의로 바인딩한다 (extended Describe와 reader 노드에서도 동작). 테이블에 AccessShare lock, 없으면 42P01, 태그 `SELECT n`. LIKE/LIMIT/FULL/FROM 형식과 EXPLAIN t는 0A000. 모델은 MySQL (PG는 psql의 \dt/\d, Oracle은 SQL*Plus DESCRIBE).
- PG 이름의 카탈로그와 스키마 한정 이름은 [pg_catalog와 information_schema] (r46).

[pg_catalog와 information_schema] (r46, 재개 지점 40번)
- 범위: psql 18의 `\d` 계열(`\d [이름]`, `\dt`, `\di`, `\dv`, `\ds`, `\dn`, `\du`, `\dp`, `\l`과 `+`)과 기본 information_schema 뷰 12개(schemata, tables, columns, views, table_constraints, key_column_usage, constraint_column_usage, referential_constraints, check_constraints, sequences, table_privileges 등). 모든 도구의 모든 질의를 받는 것은 목표가 아니다.
- 저장하지 않는다: 바인딩할 때 sys_* 테이블을 문장의 스냅샷으로 한 번 읽어 뷰의 행을 계산한다(`tm_*`와 같음). PG는 pg_catalog가 저장 구조 자체이고 information_schema가 그 위의 뷰다. Oracle(obj$ 위의 ALL_*/USER_*)에 가깝다. 대가: 질의마다 카탈로그 전체를 읽고, 이런 질의의 계획은 재사용하지 않는다.
- 내용이 있을 수 없는 카탈로그(트리거, 정책, publication, 상속, 확장, 함수 등)는 컬럼만 있는 빈 뷰다. pg_proc에 내장 함수는 없다.
- 스키마는 public, pg_catalog, information_schema 셋으로 고정이다. `public.t`, `pg_catalog.x`를 테이블·함수·타입·연산자(`OPERATOR(pg_catalog.~)`) 이름에 받는다. pg_catalog 이름은 한정 없이도 찾고, information_schema는 한정해야 한다. pg_catalog 뷰의 이름은 예약어다(42P07).
- oid는 타입이 아니라 bigint다. `regclass`, `regtype`, `regnamespace`는 바인더에만 있는 타입으로 값은 oid이고, 결과로 나갈 때와 문자열이 필요할 때 이름이 된다. `x::regclass`는 바인딩 때의 카탈로그로 만든 oid→이름 표를 식에 넣는다: 실행기는 카탈로그를 읽지 않는다. pg_get_indexdef 등도 같다.
- 배열은 [배열](r47)이다. PG의 int2vector(indkey, indoption)도 그 타입이다.
- FROM의 함수는 generate_series(정수), unnest, generate_subscripts. 인자에서 다른 FROM 항목의 컬럼은 보이지 않는다(LATERAL 없음).
- 정규식(`~`, `~*`, `!~`, `!~*`)은 자체 엔진이다: Pike NFA로 시간이 패턴 길이 × 문자열 길이에 비례한다. PG(Spencer)는 역참조와 lookaround를 지원하고 패턴에 따라 느려질 수 있다. 여기서는 둘 다 0A000이다. 새 의존성을 피했다.
- 권한: pg_catalog는 PG처럼 모두에게 모든 객체를 보인다(암호 verifier는 없음). information_schema는 소유하거나 권한이 있는 relation만 보인다.
- PG와 다른 출력: 기본값·CHECK·뷰 정의는 입력한 표현 그대로(PG는 해석된 식을 다시 적음), NOT NULL은 pg_constraint에 행이 없음, 카탈로그 뷰 자신은 pg_class에 없음.

[뷰] (r44, 재개 지점 37번; PG의 pg_rewrite·pg_depend, Oracle의 VIEW$와 비교)
- `CREATE [OR REPLACE] VIEW v [(컬럼)] AS 질의`, `DROP VIEW [IF EXISTS] v [, ...] [CASCADE]`. relkind v인 sys_class 행(파일 없음), 컬럼은 sys_attribute, 질의와 그것이 이름을 부르는 relation의 oid 목록은 시스템 테이블 `sys_view`(rel 2618: viewrelid, viewquery, viewuses).
- 질의는 SQL 텍스트로 두고 쓰는 곳마다 다시 바인딩해 FROM의 서브쿼리처럼 펼친다. 그래서 바깥 조건이 뷰 안의 스캔까지 내려간다. 만들 때 `*`를 그때의 컬럼으로 풀어 적으므로 나중에 더한 컬럼은 뷰에 나타나지 않는다(PG와 같음).
  근거: CHECK·DEFAULT와 같은 방식이라 식 직렬화 형식이 필요 없다(Oracle도 텍스트를 둔다). PG는 이름이 풀린 질의 트리를 저장해 이름 변경에도 견딘다.
- 뷰 안의 테이블은 뷰 소유자의 권한으로 읽고, 뷰 자체에는 읽는 사용자의 SELECT가 필요하다(PG와 같음). 바깥의 CTE 이름은 뷰 안에서 보이지 않는다.
- 읽기 전용이다: INSERT, UPDATE, DELETE, COPY FROM은 거절한다(PG는 단순한 뷰를 자동으로 갱신 가능하게 한다).
- OR REPLACE는 PG처럼 있던 컬럼의 이름, 순서, 타입을 그대로 두고 뒤에 더하는 것만 허용한다. 자기 자신을 읽게 되는 정의는 만들 때 거절한다(PG는 읽을 때).
- 뷰가 쓰는 테이블, 뷰, 시퀀스는 CASCADE 없이 지울 수 없다. DROP TABLE ... CASCADE는 다른 테이블의 외래 키도 지운다. ALTER TABLE 뒤에는 그 테이블을 쓰는 뷰를 다시 바인딩해 보고, 실패하거나 컬럼 타입이 달라지면 거절한다(DROP COLUMN ... CASCADE는 그 뷰를 지운다).
  PG와 다른 점: 뷰가 쓰는 테이블이나 컬럼의 이름은 바꿀 수 없다. 대신 뷰의 결과 타입이 그대로면 조건에만 쓰인 컬럼의 타입은 바꿀 수 있다.
- 범위 밖: materialized view, TEMPORARY, WITH CHECK OPTION, security_invoker, ALTER VIEW, 뷰의 OWNER TO. 정의는 뷰 tm_views로 본다.

[문장 취소와 statement_timeout] (r34, 27단계; PG의 SIGINT/SIGALRM + CHECK_FOR_INTERRUPTS와 비교)
- 세션마다 `Interrupt`(취소 플래그 + 문장 마감 시각)를 둔다. 오래 걸리는 코드가 안전 지점에서 폴링하고 57014("canceling statement due to user request" / "... due to statement timeout")로 실패하며, 오류는 다른 오류처럼 문장을 중단한다(블록은 실패 상태, 묵시적 트랜잭션은 롤백). 시그널과 타이머 스레드 없이 다른 스레드가 플래그를 세우고, 마감은 폴링 때 시계와 비교한다.
- 안전 지점: seq scan의 heap 페이지마다, index scan의 TID마다(범위 수집 중 1024개마다), nested loop 내부 행 1024개마다, pg_sleep, 모든 lock 대기(테이블, xid를 통한 행, 키). lock 대기는 `LockManager::wake_all`로 깨어나고 문장 마감까지만 기다린다. 커밋은 중단하지 않는다.
- 취소의 유효 구간은 질의 메시지 도착부터 ReadyForQuery까지다(simple은 메시지, extended는 Execute마다). idle 중 취소는 무시하고, 구간 카운터로 늦게 온 취소가 다음 문장을 치지 않게 한다 (PG에는 이 경쟁이 있다).
- statement_timeout은 문장마다(여러 문장 simple query 안에서도, PG 13+), extended는 Execute마다 (Parse/Bind/Describe는 재지 않음; PG는 첫 Parse/Bind부터).
- CancelRequest는 연결을 닫아 답하고(PG와 같음) access.conf를 적용하지 않는다(키가 자격). 틀린 키·pid는 로그만 남긴다. 대기 사본은 무시한다.
- `SELECT pg_cancel_backend(식)`: superuser는 아무 세션이나, 그 밖에는 같은 사용자의 세션만. 세션이 있으면 true(idle이어도), 없으면 false와 PG의 WARNING.
  문장 자신의 select 목록 항목이면 질의가 고른 pid에도 쓴다(r43; pg_terminate_backend도 같음): `SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE ...`. 계획은 pid를 계산하고, 행이 모두 모인 뒤 세션이 신호를 보낸다. ORDER BY와 LIMIT이 대상을 정하고, 실패한 질의는 아무에게도 보내지 않는다(PG는 실행 중 행마다 부른다). 다른 위치(WHERE, 서브쿼리, 식 안, 그 항목의 ORDER BY·GROUP BY, DISTINCT, EXPLAIN ANALYZE)는 0A000.
- 동기 복제(sync/sync_strict) 커밋 대기는 취소나 statement_timeout으로 대기를 멈춘다: 커밋은 로컬 WAL에 남고, WARNING "canceling wait for synchronous replication due to user request|statement timeout; the transaction has already committed locally, but might not have been replicated to the standby" (PG와 같은 문구). 취소는 소비되어 메시지의 뒤 문장은 실행된다. 그룹의 묵시적 커밋은 자기 statement_timeout 구간을 갖고 extended의 Sync에서도 취소할 수 있다.
- CREATE INDEX는 빌드의 heap 페이지 사이에서(취소하면 인덱스 롤백), VACUUM은 prune 단계의 페이지 사이와 인덱스 단계 전에 검사한다(인덱스 항목을 지우기 시작하면 끝까지 한다). autovacuum은 충돌 lock 요청으로 취소되지 않는다(그대로).
- `SELECT pg_sleep(n)`(숫자 리터럴, 최상위만; void를 ''로 출력): 테스트와 비교용.
- 비교: Oracle ALTER SYSTEM CANCEL SQL과 Resource Manager 한도, MySQL KILL QUERY와 max_execution_time(SELECT만).

[카탈로그]
- DDL은 트랜잭션의 일부다 (PG와 동일). `BEGIN; CREATE TABLE ...; ROLLBACK;`이면 테이블이 사라진다.
  카탈로그는 일반 MVCC heap 테이블로 두고, DDL은 카탈로그 행의 삽입/삭제로 표현한다.
  근거: 기존 MVCC/WAL/vacuum을 재사용하고, 크래시 후에도 커밋 기준으로 정확하며, reader 노드가 WAL 재생만으로 카탈로그를 일관되게 읽는다. sqllogictest의 PG 비교와도 맞는다.
  비용: 카탈로그 캐시 무효화, DROP한 파일의 커밋 후 삭제, 롤백된 CREATE의 파일 정리가 필요하다.
- 시스템 테이블은 내부 이름 sys_class(relation), sys_attribute(컬럼), sys_index(인덱스 정의)를 쓰고, 16384 미만의 고정 relation id를 갖는다. pg_catalog 호환은 이후 이 위의 뷰로 제공한다.
- 카탈로그 캐시(r34, 30단계; r10의 "캐시 없음"을 대체): writer 노드마다 모든 세션이 공유하는 캐시 하나(`catalog::cache`)에 이름·OID별 relation, 테이블의 인덱스·제약·참조하는 FK, 사용자를 둔다. 없는 이름도 캐시한다.
  항목은 최신 커밋된 정의이고, 미스 때 새 카탈로그 스냅샷으로 읽는다 (PG의 catalog snapshot; 트랜잭션 스냅샷이 아님).
  무효화는 세대 카운터 하나: 카탈로그 행을 쓴 트랜잭션은 끝날 때(커밋·abort) 결과가 보인 뒤, lock을 풀기 전에 카운터를 올린다(그 lock을 기다린 세션이 옛 정의를 읽지 않게). 새 세대의 조회는 캐시를 비우고, 변경 전에 시작한 로드는 저장하지 않는다. 항목 10,000개에서도 비운다.
  카탈로그를 바꾼 트랜잭션은 캐시를 거치지 않고 자기 스냅샷으로 읽는다(자기 미커밋 DDL이 보인다). reader 노드는 아직 캐시가 없다 (재생이 어떤 커밋이 카탈로그를 바꿨는지 모른다).
  동작 변화: SI 트랜잭션이 스냅샷 뒤에 생성·삭제된 테이블을 본다 (PG와 같음; 데이터는 여전히 그 스냅샷으로 읽는다).
  비교: PG는 백엔드마다 catcache/relcache와 lock 획득 때 처리하는 shared-invalidation 메시지(항목 단위), Oracle은 SGA의 공유 dictionary cache(객체 단위 무효화). Tidemark는 Oracle처럼 공유하되 전체 무효화(단순; DDL은 드물다).
- relation 이름 중복은 sys_class(relname) unique 인덱스로 막는다. B+Tree unique 검사(PG의 _bt_check_unique: 같은 키의 heap 튜플을 넣은 트랜잭션이 진행 중이면 종료를 기다린 뒤 재확인, 커밋된 살아 있는 행이면 중복 오류)는 이를 위해 8단계에서 구현하고 10단계 PK/UNIQUE가 재사용한다.
- Xid(1)은 항상 커밋된 것으로 취급하는 부트스트랩 xid다 (initdb가 쓰는 카탈로그 행). 일반 xid는 2부터.
- OID는 16384부터 하나의 카운터로 발급하고 relfilenode = oid로 시작한다(TRUNCATE와 ALTER TABLE의 다시 쓰기가 새 파일 번호를 준다. lock tag는 oid 그대로, r43). control 파일과 8192개마다의 NEXTOID WAL 레코드로 보존해 크래시 후 재사용하지 않는다.
- 파일 생명주기는 PG의 pending deletes: CREATE는 즉시 파일을 만들고 abort 시 삭제, DROP은 커밋 후 삭제. COMMIT/ABORT 레코드가 삭제할 relation 목록을 담아 redo에서도 삭제한다. 크래시 당시 진행 중이던 CREATE의 파일은 남을 수 있다 (PG와 같은 한계).
- CREATE INDEX는 테이블에 Share lock을 잡고 기존 행 중 죽지 않은 버전을 모두 색인한다 (CONCURRENTLY 미지원).

[SQL 실행]
- 9단계 범위: CREATE/DROP TABLE·INDEX, INSERT(VALUES, SELECT), SELECT(WHERE, INNER/LEFT JOIN, GROUP BY, 집계 count/sum/avg/min/max, HAVING, ORDER BY, LIMIT/OFFSET, DISTINCT), UPDATE, DELETE, BEGIN/COMMIT/ROLLBACK와 격리 수준 지정.
  윈도 함수는 [윈도 함수](r43), 서브쿼리·CTE·UNION은 [서브쿼리와 CTE](r35), EXPLAIN은 [EXPLAIN](r35).
- 플래너는 비용 기반 플래너(ANALYZE 포함, 단계 미정) 전까지 규칙 기반이다 (r14: 12단계에서 플래너 통계를 수집하지 않는다): WHERE에 인덱스 선두 컬럼의 등호·범위 조건이 있으면 index scan, 등호 조인은 hash join, 나머지는 nested loop. 인덱스 조건으로 고른 행도 WHERE 전체로 다시 검사한다.
- hash join, 집계, 정렬, DISTINCT는 메모리 예산을 넘으면 임시 파일을 쓴다: [질의 메모리](r48; r11에서는 메모리 안에서만 처리했다).
- 타입 규칙은 PG를 따른다: 정수 리터럴은 int4(넘치면 int8), 문자열 리터럴은 문맥 타입으로 변환되는 unknown, 정수 나눗셈은 정수, 정수 overflow와 0 나누기는 오류, NULL은 3값 논리.
  소수 리터럴과 bigint를 넘는 정수 리터럴은 PG처럼 numeric이고, 암묵 승격은 int4 < int8 < numeric < float8이다. sum(int8|numeric)과 avg(정수|numeric)는 numeric이다 (r31; 그 전의 float8 문맥 한정 허용과 0A000 거부는 23단계에서 끝났다).
  근거: 다른 타입으로 계산하면 출력이 PG와 달라 sqllogictest 비교가 깨진다.
- 값의 텍스트 출력은 PG와 같다: float8은 최단 왕복 표현(지수 -4 미만 또는 15 이상이면 지수 표기, Infinity/NaN), timestamp는 `YYYY-MM-DD HH:MM:SS[.ffffff]`(뒤 0 제거), bool은 t/f.
- 오류는 PG SQLSTATE 코드를 갖는다 (13단계 ErrorResponse에 그대로 싣는다).
- 세션은 문장마다 자동 커밋하고, BEGIN 이후에는 명시적 트랜잭션이다. 트랜잭션 안에서 오류가 나면 ROLLBACK 전까지 모든 문장을 25P02로 거부한다 (PG와 동일). COMMIT은 이때 ROLLBACK으로 처리한다.
- 문장은 참조하는 테이블을 카탈로그에서 찾은 뒤 lock을 잡고(SELECT는 AccessShare, DML은 RowExclusive), lock 후 다시 조회해 바뀌었으면 바인딩을 다시 한다.
- RC의 UPDATE/DELETE는 대상 테이블 하나에 대해 EvalPlanQual을 한다: 최신 버전을 가져와 WHERE를 재평가하고, 통과하면 새 값을 다시 계산해 갱신한다.
- select 목록의 집합 반환 함수(r47)는 집계와 윈도 함수 위의 ProjectSet 노드가 펼친다. 입력 행에 대한 조건은 그 아래로 내린다.

[조인과 IN 목록] (r44, 재개 지점 36번)
- INNER, LEFT, RIGHT, FULL JOIN과 USING, NATURAL, 괄호로 묶은 조인. RIGHT와 FULL은 LEFT와 같은 두 노드(hash join, nested loop)가 짝을 찾은 오른쪽 행을 기억해 실행한다. FULL JOIN은 어떤 조건이든 된다(PG는 merge·hash가 안 되는 조건을 0A000으로 거절).
- USING으로 합친 컬럼의 값은 왼쪽, RIGHT JOIN에서는 오른쪽, FULL JOIN에서는 둘의 COALESCE다.
- `컬럼 IN (상수, ...)`은 값마다 인덱스 범위 하나를 쓴다. 한 스캔에는 목록 하나만 써서 범위가 곱해지지 않게 한다(PG 17+는 여럿을 쓴다). 정수 컬럼은 더 넓은 정수와 비교해도 인덱스를 쓴다.

[인덱스 순서] (r45, 재개 지점 38번)
- 인덱스 스캔이 ORDER BY의 순서를 주면 Sort를 뺀다. 순서는 정방향이나 역방향으로 맞아야 하고(DESC와 NULLS FIRST/LAST까지), 등호로 값이 하나인 컬럼은 양쪽에서 무시한다. 조건이 NULL을 거르는 컬럼은 NULL 위치를 보지 않는다. 컬럼의 NOT NULL 선언은 쓰지 않는다: 더 오래된 스냅샷은 선언 전의 NULL을 볼 수 있다.
- 언제 쓰나(통계 없는 규칙):
  - WHERE로 고른 인덱스가 순서도 주면 항상. 조건으로 같은 순위인 인덱스 사이에서는 순서를 주는 쪽을 고른다.
  - WHERE로 고른 인덱스가 없으면, LIMIT이 있고 인덱스로 처리하지 못한 조건이 없을 때만 순서만 맞는 인덱스를 쓴다. 그 밖에는 전체 스캔과 정렬이다.
  근거: 조건이 남으면 LIMIT을 채울 때까지 얼마나 읽을지 알 수 없다. 맞는 행이 드물면 인덱스 전체를 따라 heap을 무작위로 읽어 전체 스캔보다 훨씬 느리다(PG가 추정을 틀릴 때 겪는 문제). LIMIT이 없으면 어차피 모두 읽는다. 대가: `WHERE status = 'x' ORDER BY created LIMIT 20`은 (status, created) 인덱스가 있어야 빠르다. 비용 기반 플래너가 생기면 이 규칙을 대체한다.
  한계: LIMIT과 OFFSET의 크기는 보지 않는다. 조인 위의 정렬과 GROUP BY·DISTINCT에는 쓰지 않는다.
- 순서에 기대는 스캔은 행의 키를 다시 만들어 항목의 키와 같을 때만 돌려준다. HOT 체인 위에 만든 인덱스는 옛 버전의 키로도 새 버전에 이르므로([갱신 시 pruning과 HOT]), 그렇지 않으면 행이 옛 키의 자리에 나온다. PG는 옛 스냅샷에서 인덱스를 숨겨(indcheckxmin) 이 검사가 필요 없다.
- 인덱스 스캔은 TID를 leaf 하나씩 읽는다(전에는 열 때 전부 모았다). 두 leaf 사이에는 페이지를 잡지 않는다.
- 역방향 스캔은 leaf마다 루트에서 다시 내려가, 지나온 separator와 high key 중 가장 큰 것(leaf의 아래 경계)보다 작은 항목으로 이어 간다. left-link를 쓰지 않아 동시 split과 페이지 삭제를 따로 다루지 않아도 된다. PG는 left-link를 따라가며 그 사이의 split을 확인한다. 대가는 leaf마다의 하강이다.
- top-N: LIMIT 바로 아래의 Sort는 LIMIT + OFFSET개만 남긴다. 최대 2배를 모았다가 정렬해 자르는 방식이고(PG는 힙), 같은 키의 행도 전체 정렬과 같은 순서로 나온다. 행을 건너뛸 수 있는 LockRows 아래에서는 쓰지 않는다. EXPLAIN은 `Top-N: n`으로 보인다.
- GROUP BY 없는 집계가 min/max뿐이고 각각에 위 규칙의 인덱스가 있으면, `컬럼 IS NOT NULL`을 더해 인덱스의 끝 한 행만 읽는다. 여럿이면 한 행짜리 집계들을 nested loop로 붙인다(PG는 InitPlan).
- `컬럼 IS NOT NULL`은 인덱스 범위를 좁히지만, 그것만으로 인덱스를 고르지는 않는다.

[행 처리] (r46, 재개 지점 39번)
- 실행 모델은 Volcano 그대로다(한 번에 한 행). 바뀐 것은 행 하나의 비용이다. 벡터화(DuckDB)나 JIT(PG)는 하지 않는다.
- 연산자 트리를 만들 때 각 노드의 출력 중 읽히는 컬럼을 함께 넘긴다. 아무도 읽지 않는 컬럼의 값은 정해지지 않는다(오류도 NULL도 아님). 스캔은 조건의 컬럼을 먼저 해석하고, 통과한 행만 나머지를 해석한다.
- `Operator::next_into`는 호출자의 행 버퍼를 다시 쓰고, `next_if`는 top-N이 정렬 키만 보고 행을 거절하게 하며, `skip`은 OFFSET을 처리한다. 셋 다 기본 구현이 있어 연산자는 `next`만 있으면 된다.
- `KeySet`은 키에 번호를 매기고 키를 버퍼 하나에 둔다(GROUP BY, DISTINCT, 집합 연산, hash join). 해시는 테이블마다 무작위 seed를 쓰는 곱셈-접기 방식으로, 충돌을 노린 키를 막지만 전에 쓰던 SipHash보다 약하다.
- 인덱스 스캔은 같은 heap 페이지의 연속 엔트리를 함께 읽는다(1개에서 시작해 최대 64개). 호출자가 요청하기 전에 행이 복사될 수 있다(순차 스캔은 원래 그렇다).
- top-N 정렬은 단순 컬럼 프로젝션 아래로 내려가고 EXPLAIN에 그대로 보인다.

[질의 메모리] (r48, 재개 지점 44번; PG의 work_mem과 비교)
- `work_mem`(기본 32MB, SET 가능)은 문장 하나 전체의 예산이다. PG는 연산자마다의 상한이라 연산자가 많은 질의는 몇 배를 쓴다.
  근거: 세션 하나가 쓰는 메모리를 미리 알 수 있다. 대가: 연산자가 많은 질의는 PG보다 일찍 디스크를 쓴다. 연산자 하나는 언제나 예산의 1/8까지는 가질 수 있다.
- 넘으면 정렬은 외부 병합, 해시 조인·집계·집합 연산은 분할, 나머지(DISTINCT, 결과, 커서, 윈도, 재귀)는 임시 파일로 간다.
- 디스크로 옮길 수 없는 것(array_agg의 상태, IN 목록 등)은 `statement_mem_limit`(512MB)에서 53200으로 실패한다.
- 임시 파일은 문장마다 이름 없는 파일 하나다. 크래시가 나도 남지 않는다. 상한은 `temp_file_limit`(8GB).
- 한계: 서버 전체의 상한은 없다.
- 해시 조인과 정렬은 위에서 읽는 컬럼의 값만 갖고 있는다(r50).

[json] (r48, 재개 지점 44번; PG의 json·jsonb와 비교)
- `json`은 받은 원문 그대로, `jsonb`는 PG와 같은 키 순서의 트리로 저장한다.
- jsonb 값은 메모리에서도 저장된 바이트 그대로다(r50): 읽을 때 한 번 검사하고, 트리는 값을 만들거나 고칠 때만 쓴다(PG의 JsonbContainer와 JsonbValue).
- `jsonb` 값은 통째로 해석한다. PG는 이진 형식 안에서 필요한 부분만 찾아 읽을 수 있다.
- 중첩은 256단계까지다. PG는 스택 깊이가 한계다.

[EXPLAIN] (r35, 33단계)
- `EXPLAIN <SELECT|INSERT|UPDATE|DELETE>`는 최적화된 계획을 `QUERY PLAN` 한 열의 행으로 돌려준다(태그 EXPLAIN). 바인딩은 실행할 때와 같은 lock을 잡고 DML은 실행하지 않는다. prepared 문장(실행마다의 파라미터 값)과 reader 노드에서도 동작한다.
- 형식은 PG 텍스트 형식(노드, 들여 쓴 세부, `->` 입력)이고 비용·행 추정은 없다: 통계 없는 규칙 기반 플래너라 계획은 규칙으로 정해진다(EXPLAIN은 왜 이겼는지가 아니라 어떤 규칙이 적용됐는지를 보인다). PG·Oracle은 추정 비용과 행을 보인다.
- 자체 표기: 프로젝션은 노드가 아니다(PG와 같음). Limit은 Count/Offset, 시스템 뷰와 VALUES는 `Values Scan`(Rows: n), hash join은 입력 둘을 바로 보인다(Hash 노드 없음, 오른쪽이 build). `Index Cond`는 플래너 규칙(`planner::index_quals`)으로 필터에서 다시 계산하고 나머지는 `Filter`. 테이블이 둘 이상이면 컬럼을 테이블 이름으로 한정한다(별칭은 계획에 남지 않는다).
- EXPLAIN ANALYZE는 문장을 실행하고(DML도, PG와 같음) 노드마다 `(actual time=첫 행..전체 rows=n)`, 요청받지 못한 노드는 `(never executed)`, 끝에 `Execution Time`. 모든 연산자를 타이머로 감싼다(`exec::Instrument`, 노드 주소로 찾음; 시간은 입력 포함). 여러 번 실행되는 노드(상관 서브쿼리, 재귀 CTE의 재귀 항)는 실행을 합산하고 `loops=n`을 붙인다(PG는 실행당 평균). DML 노드의 rows는 바뀐 행 수(PG는 RETURNING 없으면 0). 계획 시간과 BUFFERS는 없다.
- VERBOSE, FORMAT, BUFFERS와 옵션 목록은 0A000.

[서브쿼리와 CTE] (r35, 34단계; PG의 subquery pull-up·InitPlan·SubPlan, Oracle의 unnesting과 비교)
- FROM의 서브쿼리는 자기 계획으로 바인딩하고 별칭(컬럼 별칭 포함)의 scope가 된다. 별칭 없음 허용(PG 16+). LATERAL, 컬럼 정의 목록은 0A000.
- WITH: CTE마다 WITH 위치에서 한 번 바인딩해(참조 안 된 CTE의 오류와 lock도 PG처럼) 참조마다 계획을 복사한다(항상 inline). MATERIALIZED/NOT MATERIALIZED는 받고 무시한다. PG 12+는 부작용 없고 한 번 참조되는 CTE만 inline하고, Oracle은 휴리스틱(`MATERIALIZE`/`INLINE` 힌트)이다. 문장 스냅샷이 하나라 inline도 같은 행을 내며(휘발성인 시퀀스 함수를 부르는 CTE는 한 번만 참조할 수 있다, 그 이상은 0A000; r43), 비용은 참조마다 다시 실행하는 것이다. 데이터 변경 CTE는 0A000.
- 플래너는 프로젝션 위의 조건을 입력 위의 식으로 바꿔(컬럼을 프로젝션 식으로 치환) 밀어 넣고 Sort와 UNION ALL의 각 가지를 통과시킨다. Aggregate, Distinct, Limit, 재귀 union에서 멈춘다. PG는 서브쿼리를 끌어올려 대부분 없앤다.
- 식 안의 서브쿼리: 스칼라(행 없으면 NULL, 두 행이면 21000), EXISTS, `x [NOT] IN (SELECT ...)`(공통 타입, 3값 논리). `Expr::SubPlan`으로 바인딩한다.
  - 비상관(PG InitPlan): 실행마다 본 계획 전에 한 번 돌려 결과를 노드에 제자리 저장한다(IN은 해시 집합). PG와 달리 쓰이지 않아도 먼저 실행되고(오류도 남), 그 값으로 index scan을 못 한다.
  - 상관(PG SubPlan): 바깥 컬럼을 참조하면 그 서브쿼리의 파라미터가 되고(사이의 서브쿼리는 차례로 넘겨받는다, PG의 PARAM_EXEC), 계획 안에서는 `Expr::OuterParam`이다. 바깥 행마다 계획을 복사해 파라미터를 상수로 바꾸고 실행한다. 플래너는 `컬럼 = 바깥 파라미터`로도 인덱스를 고르고, 범위는 실행마다 다시 계산한다(PG는 파라미터화된 index scan을 rescan). semi-join 변환, 결과 캐시(PG Memoize, hashed SubPlan)는 없다.
  - 바깥 컬럼 참조는 GROUP BY 규칙을 따른다(묶이지 않은 컬럼은 42803). 집계 안에서 바깥 컬럼만 읽어도 집계는 안쪽 질의의 것이다(PG는 바깥 질의의 집계로 본다). 바깥 컬럼을 읽는 CTE는 정의된 깊이에서만 참조할 수 있다(0A000).
  - `= ANY`/`ALL`, 행 값 `(a, b) IN (...)`, CHECK·DEFAULT·LIMIT 안의 서브쿼리는 0A000.
- UNION [ALL]: 가지마다 공통 타입으로 맞추고(타입 없는 리터럴 `NULL`, `'x'`는 다른 쪽 타입을 따름) 컬럼 이름은 왼쪽 것. `Append`, UNION은 그 위 Distinct. 결과의 ORDER BY는 결과 컬럼 이름이나 위치만(그 밖은 0A000, PG와 같음). INTERSECT/EXCEPT [ALL]은 오른쪽 입력을 해시한다(정렬 방식 없음, r43).
- WITH RECURSIVE: 자기를 참조하는 CTE는 `기본 항 UNION [ALL] 재귀 항`이어야 하고 재귀 항에서 한 번만, 식 안의 서브쿼리 밖에서 참조한다(그 밖은 42P19). 결과 타입은 기본 항의 것이다(재귀 항이 넓히면 42804, PG와 같음). 실행(`RecursiveUnion`): 기본 항의 행을 내고, 직전 회차가 낸 행을 work table로 재귀 항을 다시 돌리기를 새 행이 없을 때까지 한다. 행을 요청받는 만큼만 만들어 위의 LIMIT이 끝없는 재귀를 멈춘다(PG와 같음). UNION은 이미 낸 행을 버려 순환을 멈춘다. 재귀 CTE 안의 WITH·ORDER BY·LIMIT은 0A000. PG가 거부하는 외부 조인의 nullable 쪽·집계 안의 재귀 참조는 검사하지 않는다(회차마다 계산된다).

[윈도 함수] (r43, 재개 지점 35번; PG의 WindowAgg와 비교)
- row_number, rank, dense_rank, percent_rank, cume_dist, ntile, lag, lead, first_value, last_value, nth_value와 모든 집계의 OVER(FILTER 포함), `WINDOW w AS`.
- `Plan::Window`는 서로 다른 윈도 정의마다 하나이고, 입력 전체를 PARTITION BY·ORDER BY로 정렬해 메모리에 둔다(정렬·해시와 같은 한계; PG는 디스크로 넘긴다).
- 프레임: ROWS(offset 포함), RANGE는 UNBOUNDED와 CURRENT ROW만. RANGE offset, GROUPS, EXCLUDE는 0A000.
  끝만 늘어나는 프레임(기본 프레임 포함)은 파티션마다 한 번 집계한다. 시작이 움직이는 프레임은 행마다 다시 집계한다(O(행 × 프레임); PG는 역전이 함수를 쓴다).
- PARTITION BY 컬럼에 대한 조건만 노드 아래로 밀어 넣는다.

[행 잠금과 ON CONFLICT] (r43, 재개 지점 34번; PG의 튜플 xmax·MultiXact, Oracle의 블록 내 lock과 비교)
- SELECT ... FOR UPDATE [OF t] [NOWAIT | SKIP LOCKED]는 [제약조건]의 키 잠금을 쓴다(메모리, TID가 아니라 unique 인덱스와 키 값): 행의 모든 unique 키에 Exclusive. 그래서 새 FK 참조(Share)도 기다린다. PRIMARY KEY나 NOT NULL 컬럼의 unique 인덱스가 없는 테이블은 거절한다. 테이블 하나만이고 FOR SHARE는 없다.
  근거: 페이지를 더럽히지 않고 WAL도 없으며 MultiXact가 필요 없다. 대가: max_key_locks에 포함된다.
- UPDATE/DELETE는 행을 잠그는 트랜잭션 수(페이지 latch 안에서 읽는 카운터)가 0이 아닐 때만, 변경하는 순간에만 키에 RowShare를 잡는다. 잠그는 쪽은 카운터를 올리고, 키를 잡고, latch 안에서 행을 보므로 둘 중 하나는 반드시 상대를 본다.
- LockRows는 PG처럼 Sort 위, LIMIT 아래다. 그 사이 바뀐 행은 최신 버전으로 재평가한다(Snapshot Isolation은 40001).
- INSERT ... ON CONFLICT DO NOTHING | DO UPDATE는 충돌 행을 먼저 찾는다. 찾은 뒤 인덱스에 넣기 전에 끼어든 키가 있으면 넣은 버전을 되돌리고(r37의 Inserted undo) 다시 찾는다. PG의 speculative insertion과 달리 token이 없어, 다른 트랜잭션은 삽입이 아니라 우리 트랜잭션의 끝을 기다린다.
- TRUNCATE [CASCADE]는 테이블과 인덱스에 새 파일을 준다. 더 오래된 스냅샷은 빈 테이블을 본다(PG와 같음). 소유자만(TRUNCATE 권한 없음).

[ALTER TABLE] (r43, 재개 지점 35번; PG의 ATRewriteTable과 비교)
- RENAME TO/COLUMN, SET·DROP DEFAULT, SET·DROP NOT NULL, ADD·DROP COLUMN, ADD·DROP CONSTRAINT, ALTER COLUMN ... ADD GENERATED AS IDENTITY (OWNER TO는 r42). 테이블에 AccessExclusive를 잡는다. 여러 동작은 쓴 순서대로 하고 다시 쓰기는 동작마다 따로 한다(PG는 pass로 정렬해 묶는다).
- ADD COLUMN: 기본값이 없으면 카탈로그만 바꾸고 짧은 행은 NULL로 읽는다. 있으면 테이블을 다시 쓴다(PG 11+는 상수 기본값을 pg_attribute.attmissingval에 두어 다시 쓰지 않는다).
- DROP COLUMN: 다시 쓰고 컬럼 번호를 당긴다(PG는 표시만 하고 공간을 남긴다). 하나 남은 컬럼은 지울 수 없다.
- ADD CONSTRAINT(CHECK, UNIQUE, PRIMARY KEY, FOREIGN KEY)는 테이블 lock 아래 기존 행을 검사하고, FK도 행마다 키 잠금을 잡지 않는다. NOT VALID는 없다.
- 다시 쓰기는 TRUNCATE처럼 새 파일을 준다: 그보다 오래된 Snapshot Isolation 트랜잭션은 빈 테이블을 본다. PG의 다시 쓰는 ADD COLUMN도 같지만 PG의 DROP COLUMN은 그렇지 않다.
- 카탈로그를 바꾼 트랜잭션은 자기 스냅샷으로 카탈로그를 읽으므로(r34), Snapshot Isolation에서 그 스냅샷이 테이블의 최신 커밋된 정의보다 오래되면 40001로 실패한다.
- ALTER COLUMN TYPE [USING 식](r44): 값의 저장 형태와 인덱스 순서가 그대로면(예: varchar 늘리기, varchar → text) 카탈로그만 바꾸고, 아니면 테이블과 인덱스를 새 파일에 다시 쓴다. DEFAULT, IDENTITY 시퀀스의 타입, CHECK, 외래 키, 부분 인덱스의 조건을 새 타입으로 다시 확인한다.
  PG와 다른 점: 여러 동작을 쓴 순서대로 하므로 뒤의 USING은 앞 동작의 결과를 본다(PG는 원래 행). CHECK는 텍스트로 다시 바인딩하므로 새 타입의 연산을 쓴다(PG는 옛 타입으로의 형 변환을 남긴다).
- 범위 밖: RENAME CONSTRAINT, SET/DROP IDENTITY.

[시퀀스와 IDENTITY] (r43, 재개 지점 35번; PG의 시퀀스 relation, Oracle의 SEQ$ + SGA 캐시와 비교)
- 시퀀스는 relation 하나(relkind S, 페이지 하나)이고 nextval·setval은 트랜잭션 밖에서 제자리에서 바꾼다: 롤백해도 번호는 돌아오지 않고, 아무도 남의 커밋을 기다리지 않는다.
- WAL(Sequence rmgr)은 32번 뒤의 값을 적고 그때까지는 페이지만 바꾼다. 크래시 뒤에는 적힌 값부터 이어 번호를 건너뛸 수 있지만 되풀이하지 않는다. redo는 페이지 LSN과 관계없이 항상 페이지를 새로 만들고, 체크포인트 뒤 첫 호출은 다시 기록한다.
- 아직 flush되지 않은 기록에 기대는 값을 받은 문장은 트랜잭션에 xid를 주어 커밋이 WAL을 기다리게 한다(PG는 기록한 호출에서만). 한계: 다른 세션의 기록에 기댄 값은 로컬 flush만 기다리고 동기 대기 사본은 기다리지 않을 수 있다.
- 정의(타입, start, increment, min, max, cache, cycle)와 소유 컬럼은 시스템 테이블 `sys_sequence`(rel 2224)에 둔다(PG는 pg_sequence와 pg_depend). CACHE는 기록만 하고 세션은 한 번에 하나씩 받는다. 뷰 tm_sequences.
- nextval, currval, setval의 이름은 바인딩 때 찾으므로 상수나 파라미터여야 한다(그 밖은 0A000). DEFAULT는 이름을 텍스트로 갖고, DROP SEQUENCE가 기본값들에서 찾는다.
- 휘발성 식은 정렬 뒤에 계산하고, 플래너가 밀어 넣거나 복사하지 않는다.
- SERIAL/BIGSERIAL과 GENERATED {ALWAYS | BY DEFAULT} AS IDENTITY는 컬럼이 소유하는 시퀀스를 만든다: 컬럼·테이블과 함께 지워지고 OWNER TO를 따라가며 TRUNCATE ... RESTART IDENTITY로 처음으로 돌아간다. IDENTITY는 sys_attribute.attidentity로 표시하고 시퀀스 권한이 필요 없다(SERIAL은 필요, PG와 같음).
- 권한: GRANT ... ON SEQUENCE | ALL SEQUENCES IN SCHEMA public (USAGE, SELECT, UPDATE).
- ALTER SEQUENCE(RESTART와 CREATE의 모든 옵션, OWNED BY), CREATE SEQUENCE ... OWNED BY, SMALLSERIAL(r44). ALTER SEQUENCE는 AccessExclusive를 잡고(PG는 ShareRowExclusive) OWNED BY만 바꾸는 것이 아니면 새 파일을 써서, 롤백하면 옛 상태로 돌아간다. sqlparser가 이 문장을 읽지 못해 `sql::sequence`가 직접 읽는다.
- 범위 밖: TEMPORARY, pg_get_serial_sequence, ALTER SEQUENCE의 RENAME·OWNER TO·SET.

[COPY] (r36, 35단계; PG copyfromparse.c·copyto.c와 비교)
- 범위: `COPY t [(cols)] FROM STDIN`(text, CSV), `COPY t [(cols)] | (질의) TO STDOUT`, 서버 파일 `FROM|TO '/절대/경로'`(superuser만). binary 형식, PROGRAM, FORCE_QUOTE/FORCE_NULL/FORCE_NOT_NULL, HEADER MATCH, ON_ERROR, WHERE는 0A000. FREEZE는 받고 효과 없음, ENCODING은 UTF8만.
- 옵션 검사는 PG ProcessCopyOptions와 같다(기본값: text는 탭과 `\N`, CSV는 쉼표·빈 NULL·`"` quote와 escape). 9.0 이전 문법(`CSV HEADER`, `DELIMITER`, `NULL`)도 읽는다.
- 입력 해석(`sql::copy::Reader`)은 copyfromparse.c를 따른다: text 이스케이프 `\b \f \n \r \t \v`, 8진, `\xHH`, 그 밖의 바이트는 자기 자신(이스케이프된 구분자·줄바꿈 포함). NULL은 이스케이프 해제 전의 원래 필드로 판정. CSV quote와 escape(기본은 quote 두 번), NULL은 quote 없는 필드만. `\.` 한 줄이 데이터 끝.
  PG와 다른 점: 줄바꿈 앞의 CR은 항상 버린다(PG는 첫 줄로 줄바꿈 방식을 정하고 섞이면 거절). 레코드 단위로 세므로 CSV의 줄 번호는 레코드 번호다.
- 행은 INSERT 경로(`Writer::insert`: NOT NULL, CHECK, unique 인덱스, FK)로 넣고, 빠진 컬럼의 DEFAULT는 행마다 계산한다. 한 문장, 한 command id: 오류는 COPY 전체를 롤백한다(PG 17의 ON_ERROR 이전과 같음). 행 단위이고 PG의 1000행 multi-insert 버퍼링(WAL 레코드·인덱스 삽입 묶음)은 없다.
- 프로토콜: 문장을 CopyInResponse 전에 바인딩한다(테이블, 컬럼, RowExclusive lock) — 바인딩 오류는 일반 오류로 온다. 연결은 세션에 `CopySource`를 넘긴다(문장의 트랜잭션 처리를 그대로 씀). CopyFail은 57014 `COPY from stdin failed: ...`. COPY 중 Flush·Sync는 무시하고, 실패한 COPY 뒤 남은 CopyData/CopyDone/CopyFail은 버린다(PG와 같음). 데이터가 질의 문자열 안에서 문장 뒤에 이어 올 수도 있다(sqlparser가 payload로 둔다). 따라서 `COPY ... FROM STDIN;` 다음 줄에 다른 문장을 한 Query 메시지로 보내면 그 문장은 데이터로 읽힌다.
- TO STDOUT: 테이블은 `SELECT cols FROM t`로 읽는다(PG가 거부하는 뷰도 됨). 출력은 질의 결과처럼 전부 만든 뒤 보낸다(스트리밍 없음), 줄마다 CopyData 하나. text 이스케이프는 CopyAttributeOutText와 같고, CSV는 구분자·quote·CR/LF를 담거나 NULL 문자열과 같거나 `\.`로 시작하는 필드를 quote한다. HEADER는 컬럼 이름. extended 프로토콜의 max_rows는 무시(PG와 같음).
- 서버 파일: superuser만(PG는 pg_read/write_server_files 역할; 42501 `permission denied to COPY from a file`). 상대 경로는 양쪽 다 42602(PG는 FROM의 상대 경로를 데이터 디렉터리 기준으로 읽음). TO는 0644로 만들거나 비우고 fsync하지 않는다(PG와 같음). 오류 문구는 PG와 같다(`could not open file "x" for reading: <이유>`, 없는 파일 58P01, 그 밖 58030).
- 오류에 context(ErrorResponse의 W 필드, `SqlError::context`): 입력 오류는 `COPY t, line n, column c: "text"`, 그 밖은 `COPY t, line n` (PG 문구).

[제약조건]
- NOT NULL, CHECK, PRIMARY KEY, UNIQUE, FOREIGN KEY.
- 제약은 시스템 테이블 sys_constraint(PG pg_constraint 대응: 이름, 종류, 테이블, 인덱스, 컬럼 목록, CHECK 식)에 둔다.
- CHECK 식은 SQL 텍스트로 저장하고 사용할 때마다 다시 바인딩한다 (PG는 식 트리를 직렬화한 conbin). 결과가 false인 행만 거부한다 (NULL은 통과).
  근거: 식 직렬화 형식을 따로 설계·유지하지 않는다. 식은 캐시하지 않아 문장마다 다시 바인딩하는 비용을 감수한다 (카탈로그 캐시(r34)는 정의 행만 캐시한다).
- NOT NULL은 sys_attribute.attnotnull로만 표현한다 (PG 18의 NOT NULL용 pg_constraint 행은 두지 않는다).
- PRIMARY KEY는 unique 인덱스 + 컬럼 NOT NULL + indisprimary, 테이블당 하나. UNIQUE는 unique 인덱스. 인덱스 이름이 곧 제약 이름이다.
- 제약 이름은 PG 규칙을 따른다 (t_pkey, t_a_key, t_a_check / 여러 컬럼을 참조하는 CHECK는 t_check, 충돌 시 숫자 접미사). 오류는 23502, 23505, 23514.
- 검사 순서는 PG와 같다: NOT NULL(컬럼 순서) → CHECK(이름 순서) → 인덱스 삽입 시 UNIQUE/PK.
- 10단계 범위는 CREATE TABLE의 컬럼/테이블 제약이다. ALTER TABLE로 넣고 빼는 것은 [ALTER TABLE](r43).
- DEFAULT는 sys_attribute에 SQL 텍스트로 저장하고 INSERT/UPDATE의 DEFAULT 위치에서 다시 바인딩한다. 컬럼을 참조할 수 없다.
- PK와 UNIQUE는 B+Tree 인덱스로 강제한다.
- FOREIGN KEY는 다음 범위로 제한한다:
  - 동작은 NO ACTION / RESTRICT / CASCADE / SET NULL / SET DEFAULT (r13). NO ACTION과 RESTRICT는 같게 동작한다 (행 단위 즉시 검사; PG의 NO ACTION은 문장 끝 검사).
  - 연쇄 동작(CASCADE/SET NULL/SET DEFAULT)은 실행기가 자식 행을 직접 삭제·갱신하며, 그 행에도 자식 쪽 제약과 다시 연쇄되는 FK를 적용한다 (PG는 RI 트리거 + SPI). 갱신 충돌은 일반 DML과 같은 규칙(RC는 대기 후 최신 버전 재확인, SI는 직렬화 오류).
  - 즉시 검사만 지원 (DEFERRABLE 미지원).
  - 참조 대상은 PK 또는 UNIQUE 제약이 있는 컬럼이어야 한다.
  - 자식 행 삽입/수정 시 부모 행에 행 단위 공유 잠금(PG의 FOR KEY SHARE 유사)을 건다.
  - 행 단위 잠금은 튜플 헤더가 아닌 메모리상의 잠금 테이블로 구현하며, 메모리 사용량 상한을 둔다.
    근거: PG의 MultiXact 구조는 복잡도가 높고 버그가 많았던 영역이다. 크래시 시 진행 중인 트랜잭션은 모두 취소되므로 잠금이 메모리에만 있어도 정합성에 문제가 없다.
  - 잠금 테이블의 키는 (참조 대상 relation, unique 인덱스 ID, 키 값)이다. TID를 키로 쓰지 않는다.
    근거: TID 키는 부모 행이 UPDATE되어 새 버전이 생기면 잠금이 옛 버전에 남는다. PG는 이를 update chain을 따라가는 MultiXact로 해결하며, 그것이 복잡도의 근원이다. FK는 항상 unique 키를 참조하므로 키 값 기반이 자연스럽다.
  - 잠금 테이블이 상한에 도달하면 새 잠금을 요청한 트랜잭션을 에러로 취소한다 (PG의 "out of shared memory" / max_locks_per_transaction과 같은 성격).
  - 키 잠금은 lock manager의 Key 태그로 두어 테이블·트랜잭션 잠금과 같은 대기열과 deadlock 검출을 쓴다. 자식 삽입·FK 컬럼 변경은 부모 키에 Share, 부모 행 삭제·참조 키 변경은 Exclusive를 트랜잭션 끝까지 잡는다. 상한은 키 개수 기준(기본 100만), 초과 시 53200. escalation 없음.
  - 자식 쪽 검사는 키 잠금 후 부모 unique 인덱스에서 "커밋됐고 커밋된 삭제가 없는" 행을 찾는다 (진행 중인 삽입은 없는 것으로 본다). 부모 쪽 검사는 키 잠금 후 자식에서 살아 있는 참조 행을 찾는다: FK 컬럼이 선두인 자식 인덱스가 있으면 그것으로, 없으면 seq scan. 자식 인덱스를 자동으로 만들지 않는다 (PG와 같음).
  - SI 트랜잭션에서 검사에 관련된 행이 스냅샷 이후 커밋된 변경이면 직렬화 오류(40001)로 처리한다 (PG의 crosscheck 스냅샷).
  - Snapshot Isolation에서도 부모 존재 확인은 트랜잭션 스냅샷이 아닌 최신 커밋 상태 기준으로 한다.

[Vacuum]
- 수동 VACUUM 명령과 autovacuum을 모두 지원한다. 수동 VACUUM을 먼저 구현한다.
- autovacuum 판단을 위해 테이블별 통계(삽입/수정/삭제 수, 죽은 튜플 수)를 수집한다.
- autovacuum은 서버 내부의 백그라운드 워커 스레드로 동작한다.
- 테이블 통계(r14)는 메모리에만 둔다: 테이블 oid별 n_tup_ins/upd/del, n_live_tup, n_dead_tup, last_vacuum/last_autovacuum, vacuum_count/autovacuum_count. 재시작하면 초기화된다 (PG는 크래시 후 초기화, 정상 종료 시 보존).
  근거: autovacuum 판단용 추정치라 정확할 필요가 없고, 영속화하면 WAL·파일 형식이 늘어난다.
- 트랜잭션은 테이블별 삽입/수정/삭제 수를 모았다가 종료 시 반영한다 (PG pgstat 규칙): 수 자체는 항상 더한다. 커밋이면 live += 삽입 − 삭제, dead += 수정 + 삭제, abort이면 dead += 삽입 + 수정. 시스템 테이블도 같은 규칙으로 센다.
- vacuum이 끝나면 n_live_tup = vacuum이 센 살아 있는 튜플(삭제 진행 중 포함), n_dead_tup = 아직 지울 수 없는 죽은 튜플(RecentlyDead)로 덮어쓴다 (PG와 같은 경쟁 허용: vacuum 중 반영된 변경이 일부 사라질 수 있다).
- SQL `VACUUM [테이블, ...]`: 이름이 없으면 모든 사용자 테이블과 시스템 테이블. 트랜잭션 블록 안에서는 25001, 옵션(FULL, ANALYZE 등)은 0A000. 테이블마다 별도 트랜잭션.
- autovacuum(r14): 스레드 하나가 naptime(기본 60초)마다 통계를 훑어 n_dead_tup > 50 + 0.2 × n_live_tup인 테이블을 vacuum한다 (PG autovacuum_vacuum_threshold/scale_factor 기본값). PG는 launcher와 여러 worker로 나뉜다.
  테이블 lock은 기다리지 않고 시도해 실패하면 다음 회차로 넘긴다. PG처럼 실행 중에 충돌 lock 요청이 오면 스스로 취소하는 기능은 없다 (DDL이 끝날 때까지 기다린다).
  삽입 기반 autovacuum(PG 13+)은 visibility map·freeze가 없어 두지 않는다. 설정값은 구조체로 받고 13단계에서 서버 설정으로 노출한다.
- 통계 뷰 pg_stat_user_tables(relid, relname, n_tup_ins, n_tup_upd, n_tup_del, n_live_tup, n_dead_tup, last_vacuum, last_autovacuum, vacuum_count, autovacuum_count)는 읽기 전용 가상 relation이다. 시각은 timestamp(UTC)로 낸다 (PG는 timestamptz).
- pg_stat_user_tables.n_tup_hot_upd는 HOT 갱신 수다(n_tup_upd에도 포함, PG와 같음, r35).
- 대기 이벤트 뷰 tm_wait_events(wait_event_type, wait_event, waits, total_us, max_us; 기동 뒤 누적, r35): Lock relation/transactionid/key(실제로 막힌 요청만), LWLock WALWrite(다른 세션의 WAL 쓰기를 기다림), IO WALSync(자기 WAL 쓰기+fdatasync), IO DataFileRead(버퍼 미스 읽기), IO DataFileWrite(세션이 직접 쓴 dirty victim, 그 앞의 WAL flush 포함). Oracle v$system_event 방식이다. PG는 pg_stat_activity의 현재 대기만 보여 주고 누적은 샘플링에 맡긴다.
- vacuum은 heap의 죽은 튜플과 인덱스의 죽은 엔트리를 함께 정리하고, 빈 B+Tree 페이지를 삭제한다.
- 64비트 xid이므로 wraparound 방지용 freeze는 필요 없다. 다만 오래된 CLOG를 잘라내기 위한 커밋 확정 처리는 이후 추가한다.
- 정리 기준(horizon): 각 트랜잭션이 자기 스냅샷의 xmin을 실행 중 목록에 등록한다 (PG의 MyProc->xmin). horizon = min(등록된 xmin, 실행 중 xid, next_xid).
  xmax가 horizon 이전에 커밋된 튜플과 xmin이 abort된 튜플이 죽은 튜플이다.
- 처리 순서(PG lazy vacuum 단순화): heap prune(죽은 튜플을 DEAD line pointer로, 페이지 압축) → 인덱스 일괄 삭제 → DEAD를 UNUSED로. 각 단계는 WAL 기록.
- vacuum은 ShareUpdateExclusive 테이블 lock을 잡는다 (동시 DML 허용). 페이지 압축은 exclusive 페이지 lock으로 충분하다.
  근거: 모든 읽기가 lock 아래에서 튜플을 복사하므로 PG의 cleanup lock(다른 pin 없음)이 필요 없다.
- FSM은 vacuum이 갱신하는 메모리 기반 맵이다. 영속화와 WAL 기록을 하지 않고, 재시작 후 다음 vacuum까지 비어 있다.
  근거: FSM은 참고 정보라 오래된 값이어도 정합성에 영향이 없다 (PG FSM도 WAL로 엄밀히 보호되지 않는다).
- B+Tree 페이지 삭제는 부모에 다른 자식이 있고 가장 오른쪽이 아닌 빈 leaf만 대상으로 한다 (부모 downlink 제거 = HALF_DEAD, 형제 링크 연결 = DELETED, right-link 유지).
  삭제된 페이지는 당분간 재사용하지 않는다 (재사용 시점 판단은 이후).

[갱신 시 pruning과 HOT] (r35, 31단계; PG의 heap_page_prune_opt, HOT과 비교)
- 갱신의 새 버전이 옛 버전의 페이지에 들어가지 않으면 이미 잡은 페이지 lock 아래에서 그 페이지를 prune하고 다시 시도한다(`HeapFile::prune_if_full`). vacuum과 같은 PRUNE 레코드(reader용 충돌 xid 포함). 삽입과 읽기는 prune하지 않는다.
- 힌트: 페이지 flag `PRUNABLE`(flags의 bit 0). DELETE/UPDATE가 xmax를 찍을 때(redo도) 켜고, 더 죽을 수 있는 버전이 남지 않은 prune이 끈다(지운 것 없이 끄면 hint bit처럼 기록). flag는 힌트라 사본끼리 달라도 된다. PG는 pd_prune_xid(가장 오래된 xmax)로 horizon이 지날 때까지 미룬다.
- 상한: line pointer가 256개(페이지의 1/8)인 페이지는 갱신 중에 prune하지 않고 다른 페이지로 간다. HOT 없는 버전은 vacuum까지 DEAD line pointer를 남겨, 상한 없이는 한 행이 몰린 페이지를 갱신마다 prune했다. PG의 MaxHeapTuplesPerPage(291)는 모든 삽입을 막고, 이쪽 상한은 prune만 멈춘다.
- HOT: 테이블의 모든 인덱스 키(인코딩한 키)가 같고 새 버전이 (필요하면 prune 뒤) 같은 페이지에 들어가는 갱신은 heap-only 튜플로 쓰고 인덱스 항목을 넣지 않는다. 옛 버전에 `HOT_UPDATED`(0x0020), 새 버전에 `HEAP_ONLY`(0x0040). 카탈로그 갱신은 HOT을 쓰지 않는다. PG는 인덱스 컬럼의 바이너리 값을 비교한다.
- line pointer 상태 2는 `Redirect`(저장 공간 없음, off가 대상 슬롯). 체인은 redirect를 지나 ctid를 따라 HOT 갱신된 버전(xmax 유효, abort 아님)에서 다음이 heap-only이고 그 xmin이 앞의 xmax인 동안 이어진다. 인덱스 scan은 보이는 버전과 그 TID를 받고(갱신·삭제가 맞는 버전을 가리킴), RI와 unique 검사는 체인의 모든 버전을 본다.
- prune은 체인마다 root에서 마지막 DEAD까지(RECENTLY_DEAD는 지나가고 그 밖에서 멈춤) 지운다: root는 다음 버전으로의 redirect(남은 것이 없으면 DEAD), 지운 heap-only 버전과 어느 체인에서도 닿지 않는 DEAD heap-only 버전은 바로 unused. PRUNE 블록 데이터는 `nredirect u16 | ndead u16 | redirect 쌍 | dead 슬롯 | unused 슬롯`이다(형식 변경, 옛 WAL은 재생 안 됨). vacuum은 그대로 DEAD root를 인덱스에서 빼고, redirect는 체인이 사는 동안 남는다.
- HOT 체인 위의 CREATE INDEX: 체인의 버전들은 새 인덱스 컬럼이 다를 수 있어, 어떤 스냅샷이 아직 볼 수 있는 버전마다 키를 root에 넣는다(키가 같으면 한 번). 읽는 쪽이 도달한 버전의 키를 재검사한다(SQL index scan은 원래 두는 필터와 scan마다의 반환 TID 집합, unique 검사는 버전 자신의 키로만 셈, RI는 키 비교). 낡은 키는 체인이 죽을 때까지 남는다. PG는 체인마다 키 하나를 넣고 옛 스냅샷에서 인덱스를 숨긴다(indcheckxmin): 이쪽은 재검사 비용으로 옛 스냅샷도 인덱스를 쓴다.
- 없는 것: fillfactor, 읽기 시 prune, PG 16의 요약 인덱스 예외.

[내구성]
- WAL 기반. fsync 의미(파일 및 디렉토리 fsync)를 정확히 지킨다.
- WAL 레코드는 연산 단위 physiological 방식이다 (PG와 동일). 레코드는 rmgr(heap, btree, xlog, smgr, xact, sequence)와 연산 종류, block ref 목록(필요 시 full page image 포함), main data로 구성하고, rmgr별 redo 함수로 재생한다. 복구는 redo만 한다 (undo 없음, 미완료 트랜잭션은 MVCC/CLOG가 처리).
  근거: 학습 우선. WAL이 작고, redo 의미를 직접 구현한다. 재생이 원래 실행과 같은 결과(같은 슬롯 등)를 내야 하는 부담을 감수한다.
- LSN은 WAL 스트림의 바이트 위치(u64)다.
- WAL 세그먼트는 16MB, 파일 이름은 timeline + 세그먼트 번호. 재활용하지 않고, 다 쓴 세그먼트는 삭제하며 새 세그먼트는 0으로 채워 만든다.
  근거: 재활용된 세그먼트의 옛 내용을 WAL 끝으로 오인하지 않으므로 WAL 블록 헤더가 필요 없다. 끝 판정은 CRC, 길이, prev_lsn 체인으로 한다.
- critical section(페이지 수정 후 WAL 기록 완료 전) 안의 오류, WAL 쓰기 실패, fsync 실패 시 프로세스를 abort하고 재시작 시 WAL로 복구한다 (PG의 PANIC, data_sync_retry=off와 동일).
  근거: fsync가 한 번 실패하면 커널이 dirty 데이터를 이미 버렸을 수 있어 재시도가 안전하지 않다 (fsyncgate). 라이브러리 코드의 이 abort는 unwrap/expect 금지 규칙과 별개의 의도된 종료다.

[프로세스 모델]
- 멀티스레드, 세션당 스레드.
  근거: 동기 코드로 단순하게 유지하고 락 대기 시 블로킹을 허용하기 위함.
- 세션 상태(트랜잭션, 스냅샷, 설정)는 스레드가 아닌 Session 구조체에 둔다.
  근거: 나중에 스레드 풀 방식으로 전환할 여지를 남기기 위함.
- max_connections로 연결 수를 제한한다.
- 패닉 시 프로세스 전체 abort, 재시작 시 WAL로 복구 (panic = "abort").
  근거: latch를 쥔 채 패닉한 스레드가 공유 메모리를 불일치 상태로 남길 수 있다. PG의 백엔드 크래시 시 전체 리셋 정책과 동일.
- 스토리지/실행/네트워크 모두 동기 I/O. tokio는 사용하지 않는다.

[테스트]
- SQL 계층: sqllogictest 형식. 같은 테스트 파일을 실제 PostgreSQL에 실행해 기대 결과를 생성하고 호환성을 검증한다.
  - 비교용 PostgreSQL은 반드시 C 정렬로 생성한다 (initdb --locale=C, 인코딩 UTF-8).
  - 순서 비보장 결과는 rowsort.
- sqllogictest가 검증하지 못하는 영역은 별도 테스트로 다룬다:
  - 동시성: 다중 세션을 섞어 실행하는 격리 수준, FK 경쟁, deadlock 검출 테스트 (PG isolation tester 유사)
  - 크래시 복구: 임의 시점 강제 종료(kill -9) 후 재시작 및 정합성 검증
    통합 테스트가 자기 자신을 작업 모드로 재실행하고 SIGKILL로 종료한다 (별도 테스트 바이너리 없음).
  - HA: 전환 중 강제 종료, 노드 정지, reader 지연 상황에서의 정합성 검증
- 특정 코드 지점에서 멈추거나 죽어야 하는 테스트(예: fencing 검사 직후 쓰기 직전의 정지)는 failpoint로 재현한다 (fail 크레이트 등, 테스트 빌드에서만 활성화).
- B+Tree, 페이지 포맷 등은 proptest로 속성 기반 테스트.
- [CI](r44): GitHub Actions(`.github/workflows/ci.yml`)가 push와 pull request마다 네 가지 완료 조건(build, test, clippy, fmt)을 돌린다. 도구 모음 버전은 개발에 쓰는 것으로 고정한다(새 clippy의 새 경고가 이유 없이 실패를 만들지 않게). 테스트의 시간 배율은 5다.

[HA 개발 및 테스트 환경]
- 공유 스토리지가 없으므로, HA 기능은 한 서버에서 여러 프로세스(writer, reader, standby)가 같은 디렉토리를 공유하는 방식으로 개발하고 테스트한다.
- 장애 시뮬레이션:
  - kill -9: 노드 다운
  - kill -STOP / kill -CONT: 응답 없이 멈췄다가 되살아나는 노드 (lease 및 fencing 검증용)
- XFS/ext4를 여러 서버에서 동시에 마운트하면 파일시스템이 손상된다. 실제 다중 서버 공유 스토리지는 별도 결정 사항으로 남긴다.
</decisions>

<ha_and_backup_design>
[전체 구성] (ha 설치 모드에서만 활성화)
- 공유 스토리지 + 단일 writer + 다중 reader.
- WAL을 별도 스토리지로 전송하고 그쪽에서 재생하는 대기(standby) 사본을 유지한다.
- 장애 시 대기 사본으로 전환한다.
- 백업과 WAL 아카이브는 대기 사본 쪽에서 수행해 운영 노드 부하를 줄인다.

[역할 분담]
- 단순 디스크 고장은 RAID/스토리지 이중화에 맡기며 이 프로젝트의 범위에서 제외한다.
- DB 레벨 WAL 복제는 공유 스토리지 전체 장애 및 재해 대비 용도로 한정한다.

[복제 원칙]
- 복제는 데이터 파일 블록 복사가 아니라 WAL 전송 + 재생 방식으로 한다.
  근거: 블록 단위 비동기 복사는 쓰기 순서가 깨지면 복구 불가능한 사본을 만들 수 있다. WAL 재생 방식은 항상 특정 LSN 시점의 일관된 상태를 보장한다.
- reader 노드와 대기 사본의 WAL 재생 로직은 같은 코드를 공유한다.

[복제 모드] (Oracle Data Guard 보호 모드와 유사)
- async: 커밋이 대기 사본을 기다리지 않는다. 장애 시 데이터 손실 가능(RPO > 0).
- sync: 대기 사본이 WAL을 flush했다는 응답을 받은 뒤 커밋 완료. 대기 사본 장애 시 async로 자동 강등하고 로그에 남긴다.
- sync_strict: 대기 사본 장애 시 강등하지 않고 커밋을 차단한다. 손실 0 보장.
- 커밋 대기 지점은 대기 사본의 WAL flush 시점으로 한다 (재생 완료까지 기다리지 않음).
- 구현 순서: async 먼저, 이후 sync, sync_strict 추가.
- 목표와 기본 모드(r24): 평상시 RPO 0, RTO 30초 안팎. 기본 모드는 sync다. sync_strict와 async는 설정으로 고른다.
  근거: 노드 2개 구성에서 sync_strict가 기본이면 대기 사본 하나의 장애가 곧 쓰기 중단이다. sync는 대기 사본이 살아 있는 동안 손실이 없고, 강등된 구간에서만 RPO > 0이다 (Data Guard Maximum Availability와 같은 선택).
- 설정(r24, 운영 노드): replication_mode = async | sync | sync_strict(기본 sync), sync_timeout(기본 10s). max_wal_senders = 0이면 replication_mode는 의미가 없고(대기하지 않음), sync_strict에 max_wal_senders = 0이면 기동을 거부한다.
- 커밋 대기 위치(r24): 커밋 레코드를 로컬에 flush한 뒤, 트랜잭션을 실행 중 목록에서 빼기 전에 기다린다 (PG SyncRepWaitForLSN과 같음). 기다리는 동안 다른 트랜잭션에는 아직 진행 중으로 보이고 잠금도 쥐고 있다. 커밋(과 파일 삭제를 동반한 abort)만 기다린다.
  한계: 기다리는 중에 운영 노드가 죽으면 그 커밋은 로컬 WAL에는 있으므로 재기동하면 커밋된 것으로 보인다 (PG와 같음).
- 동기 대기 사본(r24): 따라잡은 대기 사본 중 아무나 하나가 커밋 LSN까지 flush했다고 보고하면 커밋이 끝난다 (PG synchronous_standby_names = 'ANY 1 (*)'). 대기 사본 이름별 우선순위는 두지 않는다.
  따라잡음: sender가 flush된 WAL을 모두 보냈고 대기 사본이 그 지점까지 flush했다고 보고한 때 (PG walsender의 catchup → streaming). 그 전의 대기 사본은 커밋을 기다리게 하지 않는다.
- sync의 강등과 복귀(r24): 따라잡은 대기 사본이 하나도 없으면 강등 상태이고 커밋은 기다리지 않는다. 강등되는 때는 마지막 동기 대기 사본의 연결이 끝났을 때(wal_sender_timeout 포함)와, 어떤 커밋이 sync_timeout을 넘겨 기다렸을 때다. 뒤의 경우 모든 대기 사본이 다시 따라잡아야 한다. 강등과 복귀는 로그에 남긴다.
  근거: 연결은 살아 있는데 flush가 멈춘 대기 사본(디스크 정지 등)을 wal_sender_timeout(60초)보다 빨리 떼어 내야 RTO 목표에 맞는다 (Data Guard NET_TIMEOUT과 같은 역할).
- sync_strict(r24): 강등하지 않는다. 따라잡은 대기 사본이 없으면 커밋은 기다린다 (기동 직후 포함). 서버 종료가 기다리는 커밋을 WARNING과 함께 풀어 주며, 그 커밋은 로컬에는 이미 커밋되어 있다 (PG가 대기 취소 때 하는 것과 같음). 그 밖에는 대기 사본을 붙이거나, 문장 취소·statement_timeout(r34)으로 대기를 멈춘다(커밋은 로컬에 남고 WARNING).
- pg_stat_replication.sync_state(r24): 따라잡아 커밋이 기다리는 대상인 대기 사본은 'sync', 그 밖(모드가 async이거나 아직 따라잡는 중)은 'async'. PG는 ANY에서 'quorum'을 보이지만 대상이 사실상 하나라 'sync'로 둔다.

[전환과 fencing]
- 기본은 수동 전환(승격 명령). 자동 전환은 fencing 구현 후에만 활성화한다.
- fencing은 epoch + lease 방식:
  - 승격 시 epoch를 증가시켜 공유 control 파일과 WAL에 기록한다.
  - writer는 공유 스토리지에 대한 모든 쓰기(WAL flush, 데이터 페이지 flush, control 파일 갱신) 직전에
    자신의 epoch가 최신인지, lease가 유효한지 확인하고, 아니면 즉시 스스로 abort한다.
    근거: 멈췄다 깨어난 옛 writer가 버퍼 풀의 dirty page를 쓰면 새 writer의 데이터 파일이 조용히 오염된다. WAL만 막아서는 부족하다.
  - writer는 lease 만료 전에 스스로 모든 쓰기를 중단한다. 새 writer는 옛 lease 만료 시각 + 시계 오차 여유를 기다린 뒤 승격한다.
  - 한계: "검사 → 프로세스 정지 → 쓰기" 사이의 창(TOCTOU)은 lease만으로 완전히 막을 수 없다.
    실제 다중 서버 환경에서는 스토리지 레벨 fencing(SCSI-3 Persistent Reservation, NVMe reservation, 스토리지 측 epoch 검증)이 필요하며,
    이는 다중 서버 공유 스토리지 방식 결정 때 함께 정한다. 파일 접근 trait의 fencing 토큰이 그 연결 지점이다 (Oracle RAC가 I/O fencing과 node eviction을 함께 쓰는 이유와 같다).
  - 테스트는 failpoint로 이 창을 의도적으로 재현해, 현재 구현의 보호 범위와 한계를 문서화한다.
- 자동 전환의 판단은 두 노드가 아닌 별도의 witness가 한다 (split-brain 방지).
- 승격 시 timeline ID를 증가시켜 WAL 이력의 분기점을 기록한다 (PG timeline과 동일). 대기 사본의 승격에 해당한다. 공유 스토리지의 reader 승격은 timeline을 유지한다 (r30).

[fencing과 자동 전환 세부] (r25, 18단계)
- 켜기: 노드 설정에 witness_address가 있으면 fencing과 자동 전환이 켜진다 (ha 설치 모드). 없으면 지금까지와 같다 (고정 토큰, 검사 없음, 수동 전환만).
- lease의 권위는 witness다: 운영 노드는 witness에 갱신을 요청해 lease를 받는다. 2단계의 운영 노드와 대기 사본은 저장소를 공유하지 않으므로 공유 control 파일 대신 witness의 상태 파일이 현재 epoch와 leader를 갖는다. 각 노드는 자기 control 파일에 epoch를 기록한다.
  WAL의 epoch는 22단계에서 EPOCH 레코드로 남긴다(r30). 공유 스토리지 구성(3단계)에서는 공유 control 파일이 epoch의 공유 기록이다.
- lease 시간: lease_time(기본 10s), 갱신 주기는 그 1/3. 노드는 요청을 보낸 시각부터 lease_time만 유효하다고 보고, witness는 응답한 시각부터 lease_time + lease_margin(기본 2s, 시계 속도 오차 여유)이 지나야 다른 노드를 leader로 만든다. 단조 시계의 경과 시간만 쓰고 노드 사이의 벽시계는 비교하지 않는다.
  근거: RTO 30초 목표(r24)에서 감지 12초 + 승격 수 초로 여유가 있다. 요청 시각 기준이라 노드 쪽이 항상 먼저 만료된다.
- 쓰기 직전 검사: ha 모드의 저장소 backend(cluster::FencedBackend)는 모든 변경 연산(write, create, remove, truncate) 직전에 토큰의 epoch가 현재 epoch와 같은지, lease가 유효한지 검사하고, 아니면 프로세스를 abort한다 (FATAL 로그). sync와 읽기는 검사하지 않는다.
  멈췄다 깨어난(kill -STOP/-CONT) 옛 운영 노드는 다음 쓰기에서 abort한다. 재기동한 옛 운영 노드는 기동 복구가 페이지를 쓰기 전에 lease를 받아야 하므로, witness가 다른 leader를 알려 주면 기동을 거부한다.
- witness: `tidemark witness -D <dir>` 프로세스. 노드와는 복제 채널과 같은 프레임과 HMAC 인증(r16)으로 통신한다. 상태 파일(epoch, leader 이름)은 lease를 주거나 leader를 바꾸기 전에 fsync한다. leader가 없는 새 클러스터에서는 처음 요청한 운영 노드가 epoch 1의 leader가 된다. witness가 재시작하면 lease_time + lease_margin 동안은 기존 leader의 갱신만 받는다.
  한계: witness는 하나다 (witness가 죽어 있으면 운영 노드는 lease가 만료될 때 멈춘다; witness 이중화는 범위 밖).
- 자동 승격: leader의 lease가 witness 쪽에서 만료되면(마지막 응답 + lease_time + lease_margin), witness는 연결되어 있는 대기 사본 중 flush 위치가 가장 앞선 것을 골라 epoch + 1과 leader 변경을 상태 파일에 기록한 뒤 승격을 지시한다. 대기 사본은 16단계의 승격 절차를 같은 프로세스에서 실행하고 새 epoch를 control 파일에 기록한다.
  대상은 leader가 마지막 갱신에서 동기 상태(r24의 따라잡은 대기 사본)라고 보고한 대기 사본뿐이다. 그런 대기 사본이 없으면 자동 승격하지 않고 로그만 남긴다. witness 설정 failover_allow_data_loss = on이면 이 조건을 끈다 (async 구성용).
  근거: 강등된 구간의 커밋이 없는 대기 사본을 자동 승격하면 RPO 0 목표가 깨진다 (Data Guard fast-start failover가 동기화된 대기 사본에만 전환하는 것과 같음).
  sync 모드의 운영 노드는 강등(r24)을 witness에 알리고 응답을 받은 뒤에 기다리던 커밋을 푼다 (Data Guard가 observer 확인 뒤 비동기화 상태로 가는 것과 같음). witness에 닿지 못하면 lease 만료가 먼저 온다.
- 옛 운영 노드: 수동 전환과 같다. 정상 종료했으면 make-standby로, 죽었거나 분기점을 넘었으면 `tidemark rewind`로(r38 [Rewind]; 필요한 WAL이 없으면 새 베이스 백업으로) 대기 사본을 만든다.
- failpoint: fail 크레이트 대신 자체 구현(cluster::failpoint)을 쓴다. 환경 변수 TIDEMARK_FAILPOINTS=`이름=동작;...`(동작: `abort`, `sleep:<ms>`, `wait:<파일>` — 그 파일이 있는 동안 멈춤)로 켜고, debug 빌드(debug_assertions)에만 들어간다.
  근거: 통합 테스트는 서버 바이너리를 따로 띄우므로 프로세스 밖에서 켤 수 있어야 하고, `cargo test`가 만드는 dev 빌드에서 그대로 동작해야 한다. release 빌드에는 코드가 없다.
  검사 직후 쓰기 직전의 지점(`fence-checked`)에서 멈춘 옛 운영 노드의 쓰기는 깨어난 뒤 그대로 나간다. 이 한계(TOCTOU)는 테스트로 재현해 문서화하고, 막는 것은 스토리지 레벨 fencing의 몫이다.

[witness 프로토콜과 노드 동작] (r26, 18단계)
- 설정 위치: lease_time과 lease_margin은 witness의 설정이다. lease 시간은 승인(Lease, Promote 응답)에 실려 가므로 노드가 witness가 가정하는 것보다 긴 lease를 쓸 수 없다. 노드는 받은 시간의 1/3마다 갱신한다. 갱신 요청의 timeout도 1/3이고, 실패한 뒤 다음 시도는 1/10 뒤다.
- 교환: 모든 교환은 노드의 요청 하나와 witness의 응답 하나다. witness는 대기 사본의 heartbeat(Beat)에 답하면서 승격을 정하므로 노드에 먼저 접속하지 않는다. "연결된 대기 사본"은 마지막 heartbeat가 lease_time 이내이고 연결이 열려 있는 것이다. flush 위치가 같으면 먼저 요청한 대기 사본을 승격한다.
- Promote 응답은 새 leader의 첫 lease를 함께 실어, 승격 자체의 쓰기도 lease 아래에 있게 한다.
- 갱신은 leader 이름과 정확히 현재 epoch일 때만 승인한다. leader 이름에 다른 epoch이면 오류다 (같은 이름의 두 번째 노드, 다른 클러스터의 상태 파일). 그래서 노드는 lease를 쓰기 전에 epoch를 control 파일에 기록한다.
  결과: 첫 leader가 승인 뒤 epoch 1을 기록하기 전에 죽으면 운영자가 witness.state를 지울 때까지 막힌다 (새 클러스터에서만 생기므로 해가 없다).
- leader가 없는 클러스터의 첫 운영 노드는 epoch = max(witness의 epoch, 노드 control 파일의 epoch) + 1을 받는다. witness 디렉토리를 잃어도 epoch가 뒤로 가지 않는다.
- 승격 지시를 받고 운영 노드로 올라오기 전에 죽은 대기 사본(leader 이름으로, leader의 lease가 만료된 뒤 heartbeat하는 대기 사본)에는 같은 epoch로 다시 승격을 지시한다. 이때 다른 대기 사본은 failover_allow_data_loss가 아니면 승격하지 않는다 (새 leader가 sync 목록을 보고한 적이 없다).
- sync 목록은 저장하지 않는다: witness가 재시작하면 leader가 한 번 갱신할 때까지 승격 대상이 없다.
- 노드 이름(cluster_name): 1~63바이트, 공백과 제어 문자 없음, 클러스터 안에서 유일. witness_address가 있으면 cluster_name과 replication_secret_file이 필수다. witness 채널의 비밀은 replication_secret_file이다 (r16의 노드 간 공유 비밀 하나; 별도 설정 없음).
- 운영 노드 기동: witness에 닿지 못하면 1초마다 다시 요청하고(서로 다른 실패는 한 번씩 로그) 응답이나 신호를 기다린다. 다른 leader를 알려 주는 응답이나 거절(leader 이름에 다른 epoch, 인증 실패)이면 기동이 실패한다.
  근거: 노드와 witness를 어떤 순서로 띄워도 되게 한다.
  갱신 스레드는 기동 복구 전에 시작한다 (복구가 lease보다 길 수 있다).
- 갱신 응답이 다른 leader를 알려 주면 lease를 버리고 바로 abort한다 (FATAL "lost the writer lease"). 다음 쓰기까지 기다리지 않는다.
  근거: 그동안 클러스터가 떠난 이력을 읽기 결과로 내보낸다.
- fencing은 운영 노드 경로에만 건다. 대기 사본은 lease 없이 고정 토큰으로 쓰고, 첫 lease는 Promote 응답으로 받는다. restore, initdb, make-standby는 어떤 서버도 열지 않은 클러스터에서 돌므로 witness에 묻지 않고 control 파일의 epoch를 유지한다.
- 대기 사본의 heartbeat: 일관 지점에 닿은 뒤부터 1초마다(설정 아닌 상수) 보낸다. 승격될 수 없는 대기 사본은 후보가 아니다.
- 승격되는 대기 사본은 Promote 응답의 lease를 남은 재생보다 먼저 갱신하기 시작하고, 대기 사본 모드를 끝내는 control 파일 쓰기 한 번에 새 epoch를 함께 기록한다. 그 쓰기 전에 죽으면 witness가 다시 승격을 지시하고, 뒤에 죽으면 그 epoch의 lease를 요청하는 운영 노드로 기동한다.
- 계획 전환(resign): 운영 노드의 정상 종료는 종료 체크포인트와 sender의 남은 WAL 전송 뒤에 Resign{이름, epoch, sync 목록, WAL 끝}을 보내 lease를 바로 만료시킨다. witness는 heartbeat의 flush 위치가 그 WAL 끝 이상인 동기 대기 사본만 다음 heartbeat에서 승격한다. resign의 sync 목록은 갱신을 멈춘 순간(sender가 끊기기 전)의 것이다.
  근거: 종료 때 기다리던 커밋은 대기 사본의 flush 없이 풀리고(r24), WAL 끝이 없는 대기 사본은 옛 운영 노드가 따라갈 수도 없다.
  witness는 resign 때 상태 파일을 쓰지 않는다: 대기 사본이 승격될 때까지 leader가 기록에 남으므로, 먼저 다시 기동한 leader는 lease를 되찾는다.
- ha 모드의 수동 승격: `tidemark promote`는 tidemark.conf에 witness_address가 있으면 거절한다. witness_address를 -c로 받은 서버는 promote 파일을 무시한다 (WARNING). 전환은 운영 노드의 정상 종료로 한다.
- 강등(r25 보충): 커밋은 빈 sync 목록을 보고한 갱신의 응답을 받은 뒤에 풀린다. 대기 사본이 sync 목록에 들어온 것도 같은 방법으로 보고하지만 기다리지 않는다 (witness가 알기 전까지는 승격 대상이 아닐 뿐이다).

[공유 스토리지에서 writer/reader 조율] (PolarDB for PostgreSQL 방식)
- flush 제약: writer는 페이지 LSN이 붙어 있는(attached) 모든 reader의 재생 완료 LSN 이하일 때만 해당 페이지를 디스크에 쓴다 (r28: 붙기 전의 페이지는 reader의 안전 지점으로 다룬다).
  근거: reader가 디스크에서 자신이 보는 시점보다 미래 상태의 페이지를 읽는 일을 원천 차단한다.
  hint bit 변경은 FPI 정책에 따라 LSN을 전진시키므로 이 제약을 우회하지 않는다. 같은 체크포인트 주기 내의 이후 hint 변경은 LSN을 바꾸지 않지만, 가시성 판단이 스냅샷 우선이므로 정합성에 영향이 없다.
- 지연 재생: reader는 WAL을 읽으면 "페이지 → 해당 페이지를 변경한 WAL 위치 목록" 인덱스만 갱신하고, 실제 페이지 접근 시 page LSN부터 필요한 만큼만 적용한다.
  r27: reader는 WAL을 공유 스토리지에서 직접 읽는다 (복제 채널은 위치만 나른다). 버퍼 풀에 이미 있는 페이지에는 레코드를 바로 적용하고, 풀에 없는 페이지만 로드할 때 지연 재생한다. [reader 노드] 참고.
- reader 지연 한도를 두고, 초과한 reader는 클러스터에서 제외해 writer의 flush와 체크포인트가 막히지 않게 한다. [flush 제약과 reader 지연 한도](r28) 참고.
- 쓰는 도중의 페이지를 읽은 경우 체크섬 불일치로 감지하고 재시도한다.
- writer는 진행 중인 트랜잭션 정보를 주기적으로 WAL에 기록해 reader가 MVCC 스냅샷을 구성할 수 있게 한다 (PG hot standby의 running-xacts와 동일).
- reader는 자신의 가장 오래된 스냅샷 xmin을 writer에 보고하고, writer의 vacuum과 autovacuum은 이를 고려한다 (PG hot_standby_feedback과 동일).
  두 항목의 세부는 [reader 스냅샷과 xmin 피드백](r29).

[reader 노드] (r27, 19단계)
- WAL의 출처: reader는 공유 스토리지의 WAL(writer의 세그먼트 파일)을 직접 읽는다. 복제 채널은 위치만 나른다: writer의 flush 위치를 reader로, reader의 재생 위치와 아직 필요한 가장 오래된 LSN을 writer로.
  근거: PolarDB 방식. Aurora식 WAL 바이트 전송은 공유 스토리지에 이미 있는 것을 다시 보내고 reader에 개인 저장소가 필요하다.
- reader는 공유 스토리지에 아무것도 쓰지 않는다: 데이터 페이지, WAL, control 파일 모두. control 파일은 시작할 redo 지점을 찾으려고 읽기만 한다.
  reader의 버퍼 풀은 읽기 전용이다: dirty 표시는 아무 일도 하지 않고(메모리에서 설정한 hint bit는 eviction 때 사라진다), extend는 오류다.
- 인덱스(reader::WalIndex): 페이지 → 그 페이지를 바꾼 레코드의 시작 LSN 목록. full page image나 페이지 초기화를 담은 레코드는 그 페이지의 이전 항목을 대체한다. 레코드는 페이지를 쓸 때 WAL에서 다시 읽는다.
  체크포인트 레코드를 색인하면 그 redo 지점 이전 항목을 지운다 (디스크가 그 내용을 갖고 있다). 지우는 중에 디스크에서 읽은 페이지는 trim 지점이 바뀐 것으로 감지해 다시 읽는다.
- 상주 페이지: WAL을 따라가는 스레드가 레코드를 버퍼 풀에 있는 페이지에는 바로 적용하고, 풀에 없는 페이지만 로드할 때 지연 재생한다.
  근거: fetch가 따라잡으려고 페이지의 exclusive lock을 잡지 않으므로 다른 페이지를 쥔 질의와 lock 순서 문제가 없고, 풀을 통해 보는 페이지는 재생 위치보다 오래되지 않는다.
- 체크섬이 맞지 않는 페이지는 2ms 간격으로 50번 다시 읽은 뒤 오류로 보고한다 (쓰는 도중의 페이지).
- 따라가기: 체크섬과 prev_lsn 체인이 맞는 레코드는 writer가 flush를 알리기 전이라도 받아들인다. 알림이 없으면 50ms마다 WAL을 확인한다.
- 채널: reader는 Start 대신 Attach{timeline, needed, name}을 보낸다. 역할이 다르므로 reader는 동기 대기 사본이 되지 않는다. writer는 flush 위치가 전진할 때와 유휴 시 Keepalive{flushed}를 보내고, reader는 매번 답하며 자기 위치가 바뀌면 스스로도 보고한다(10ms마다 확인, r28): Feedback{flushed: needed, replayed}.
  sender는 reader가 필요로 하는 가장 오래된 LSN의 세그먼트부터 지우지 않는다 (대기 사본의 hold와 같음). timeline이 다르거나 지워진 세그먼트가 필요한 reader는 거절한다. reader도 max_wal_senders 하나를 차지한다.
- pg_stat_replication: reader는 state 'streaming', sync_state 'async', flush_lsn = replay_lsn인 행으로 보인다. 마지막 컬럼 role이 'standby'와 'reader'를 구분한다(r44; 시작 요청 전에는 NULL. PG에는 없는 컬럼이고 state의 값은 PG와 같게 둔다).
  한계: reader와 대기 사본을 구분하는 컬럼이나 state 값이 없다 (docs/notes.md 미결).
- 서버: `tidemark server -D <공유 디렉토리> --role reader [--config <파일>] [-c name=value]...`. 디렉토리의 tidemark.conf는 writer의 것이므로 reader의 설정(port, primary_address, cluster_name, replication_secret_file)은 --config에서 읽는다. --config가 없으면 디렉토리의 파일을 읽고 다른 값은 -c로 덮어쓴다.
  --role은 writer(기본) | reader. 대기 사본은 여전히 control 파일로 정해진다. 대기 사본의 디렉토리에서 reader는 거절한다. primary_address가 없으면 경고와 함께 붙지 않은 채로 실행한다 (안전하지 않으므로 질의를 받지 않는다, r28).
- 한계: 생성하는 WAL을 아직 읽지 않은 relation은 디스크에서 0으로 채운 블록으로 보인다 (reader의 카탈로그도 아직 그 relation을 모른다).

[flush 제약과 reader 지연 한도] (r28, 20단계)
- 제약: writer는 페이지 LSN이 붙어 있는 reader들의 재생 위치 최솟값 이하일 때만 그 페이지를 쓴다. 최솟값은 wal::ReaderSet(WAL이 소유, SyncRep과 같은 자리)에 reader의 sender가 넣고, BufferPool::flush_frame이 검사한다. reader가 없으면 atomic load 하나다. bgwriter는 보류된 페이지를 건너뛴다.
- 꼭 써야 하는 쓰기는 기다린다: eviction의 victim이 보류되면 WAL을 그 페이지 LSN까지 flush하고(reader는 flush된 WAL만 재생한다) reader를 기다린다. 체크포인트는 reader가 flush 위치까지 재생하기를 기다린 뒤 다시 쓴다 (최대 20회).
- 지연 한도: reader_flush_timeout(기본 5s, 0은 허용하지 않음) 뒤에도 뒤처진 reader는 제외한다. reader_max_lag(MB, 단위 없이; 기본 0 = 한도 없음)보다 뒤처진 reader는 보고하는 즉시 제외한다. 제외된 reader는 더 이상 최솟값에 들지 않고, sender가 오류를 보낸 뒤 연결을 끊는다.
  근거: "모든 victim의 flush가 보류될 때"의 선택지 (a) Exhausted, (b) 대기, (c) 뒤처진 reader 제외 중 (b)를 제한 시간까지 한 뒤 (c). Exhausted는 세션이 어쩔 수 없는 이유로 실패하는데, reader는 보통 수 ms 뒤처져 있을 뿐이다.
- reader는 위치가 바뀌면 10ms 안에 보고한다 (eviction이 그것을 기다린다).
- 안전 지점: 제약은 reader가 붙어 있는 동안만 성립한다. 붙기 전에 쓰인 페이지는 그때 writer의 flush 위치까지의 것이다. writer가 reader를 제약에 넣은 뒤 처음 보내는 flush 위치가 그 reader의 안전 지점이다(Reader::attached). reader는 붙어 있고 안전 지점까지 재생했으면 안전하다(Reader::is_safe; 로그 "reader is consistent with the writer's disk at X"). 연결을 잃으면 이유와 관계없이 해제된다. primary_address가 없는 reader는 안전하지 않다. 질의는 안전한 reader만 받는다 (r29).
- 제외된 reader는 끊긴 reader와 같이 다루고 프로세스는 유지한다: 들은 WAL까지 재생한 뒤 다시 붙어 새 안전 지점을 받는다. 제외 알림(sender::EXCLUDED)에는 의존하지 않는다 (writer가 바로 닫으므로 reset에 묻힐 수 있다).
  근거: 레코드는 디스크 내용과 관계없이 LSN 순으로 적용되므로 풀의 페이지는 유효하고, 재시작은 redo 지점부터 WAL을 다시 색인할 뿐이다.
- WAL 없음: 필요한 세그먼트가 지워져 writer가 attach를 거절하면 reader는 따라잡을 수 없다: FATAL 로그 뒤 오류로 종료한다. 다시 기동하면 writer의 현재 redo 지점부터 시작한다 (재기동은 운영자나 supervisor의 몫; 프로세스 안에서 다시 시작하지 않는다).
- 한계: reader는 다시 실행되거나 연결 timeout(wal_receiver_timeout)이 되어야 자신이 붙어 있지 않음을 안다. 멈췄다 깨어난 reader는 그전에 미래의 페이지를 읽을 수 있다 (Reader::future_reads로 센다; r29에서 그 문장의 오류).

[reader 스냅샷과 xmin 피드백] (r29, 21단계; PG hot standby, PolarDB와 비교)
- running-xacts 레코드: Xact rmgr, info 3, 블록 없음, main data `next_xid u64 | count u32 | xids u64...`. redo할 것이 없고 복구와 대기 사본은 지나친다. 기록 시점:
  - 모든 체크포인트가 redo 지점을 정한 직후 (복구 종료와 종료 체크포인트 포함; PG는 종료 때 생략하고 "실행 중 없음"으로 본다). control 파일의 redo 지점에서 시작하는 reader는 먼저 하나를 읽는다.
  - checkpointer가 15초마다, 마지막 기록 뒤 WAL이 늘었으면 flush와 함께 (running_xacts_interval, 설정 아님; PG LOG_SNAPSHOT_INTERVAL_MS, PG에서는 bgwriter가 한다).
  - reader가 붙을 때 (아래 "준비").
  reader가 없어도 항상 기록한다 (wal_level 없음; 체크포인트마다 작은 레코드 하나).
  목록은 커밋을 막지 않고 뜬다 (PG와 같음): 목록의 xid의 COMMIT/ABORT 레코드가 목록 레코드보다 앞에 있을 수 있다.
  기각: 목록을 정확히 하려고 커밋 레코드 삽입 동안 실행 중 목록의 lock을 잡는 것 (그 lock 아래에서 commit log 페이지 I/O가 날 수 있다).
- reader의 알려진 xid: next(본 가장 큰 xid + 1)와 실행 중으로 보는 xid 집합. WAL을 따라가는 스레드가 관리한다.
  - xid >= next인 레코드는 적용하기 전에 next부터 그 xid까지 모두 추가한다 (PG RecordKnownAssignedTransactionIds).
  - COMMIT/ABORT는 commit log 페이지를 바꾼 뒤 그 xid를 뺀다 (상태 조회는 writer처럼 집합을 먼저, 그다음 commit log를 본다).
  - running-xacts 레코드는 그 next_xid 미만이면서 목록에 없는 xid를 모두 뺀다 (끝났거나 writer 크래시로 잃은 것; PG는 가장 오래된 실행 중 xid 미만만 정리). 집합이 준비된 뒤에는 목록의 xid를 추가하지 않는다.
  스냅샷은 그 복사본이다: xmax = next, 실행 중 = 집합.
- 준비: 집합은 안전한 동안(r28) 처음 만난 running-xacts 레코드에서 시작한다: commit log 상태가 아직 진행 중인 목록의 xid + 시작 이후 본, 목록의 next_xid 이상인 xid. commit log는 그때부터만 정확하다 (안전 지점 전에는 디스크의 페이지가 reader의 미래일 수 있다).
  15초를 기다리지 않도록 reader가 붙으면 writer가 기록한다: reader는 writer의 첫 Keepalive(안전 지점) 전에는 보고하지 않고, writer는 reader의 첫 보고 때 기록하고 flush한다.
  근거: 붙은 직후에 기록하면 레코드가 안전 지점 앞에 놓이고, 첫 Keepalive 직후에 기록하면 공유 WAL을 앞서 읽는 reader가 안전 지점을 알기 전에 그 레코드를 지나칠 수 있다.
- reader의 트랜잭션 관리자: 알려진 xid와 reader 풀로 읽는 commit log 위의 TransactionManager 구현. xid 발급은 오류다. 상태: 알려진 실행 중이면 진행 중, 아니면 commit log, 거기서 진행 중인데 next 미만이면 abort (크래시 뒤와 같음).
- reader의 질의: SQL 계층이 reader의 풀과 트랜잭션 관리자 위에서 읽기 전용으로 돈다. 쓰기, DDL, VACUUM, 베이스 백업, WAL 함수는 25006 "cannot execute X in a read-only transaction" (PG 문구; PG는 VACUUM과 WAL 함수를 "... during recovery"/55000으로 낸다). pg_current_wal_lsn()은 재생 위치를 돌려준다 (PG는 복구 중 오류이고 pg_last_wal_replay_lsn()을 쓴다).
  클라이언트는 reader가 안전하고 준비됐을 때만 받고, 아니면 전과 같이 57P03으로 거절한다.
  검사는 문장마다 한다: 시작 전에 안전하고 스냅샷이 있어야 하고, 끝날 때 여전히 안전하며 미래 읽기(재생 위치보다 새로운 디스크 페이지, reader의 세션이 함께 쓰는 수)가 없어야 한다. 결과는 문장이 끝날 때까지 모은 뒤 보내므로 그 사이에 읽은 것은 클라이언트에 가지 않는다. 실패하면 57P03 ERROR이고 열린 블록을 실패시킨다.
  근거: PG 대기 사본은 즉시 재생하므로 이런 상태가 없다. 57P03은 클라이언트에게 다시 시도하거나 다른 노드로 가라는 뜻이다.
  reader에서 설정한 hint bit는 메모리에만 남는다 (읽기 전용 풀).
- xmin 피드백: Feedback의 세 번째 필드 xmin(u64, 0 = 없음: 대기 사본이거나 아직 스냅샷이 없는 reader). 값은 열린 스냅샷의 가장 작은 xmin, 없으면 가장 오래된 알려진 실행 중 xid(없으면 next). 바뀔 때마다(최대 10ms마다, 재생 위치와 함께) 다시 보낸다.
  writer의 sender는 그 값을 reader 연결 몫으로 실행 중 목록의 등록된 xmin에 넣고 연결이 끝나면 뺀다. 그래서 writer의 vacuum과 autovacuum이 지킨다 (hot_standby_feedback = on 고정; 슬롯이 없어 reader가 떨어진 동안은 지키지 않는다). writer의 horizon보다 오래된 값도 그대로 받는다 (PG도 슬롯 없이는 같다): 이미 지운 튜플은 아래 충돌로 처리한다.
- 충돌: 재생은 문장을 기다리지 않는다 (PG는 max_standby_streaming_delay까지 기다린 뒤 취소). 문장은 40001 "canceling statement due to conflict with recovery"로 실패하고 다시 시도할 수 있다. 열린 블록도 실패한다.
  - vacuum이 지운 행: writer의 vacuum은 보고된 xmin을 지키므로 writer가 모르는 스냅샷(첫 보고 전에 뜬 것, reader가 끊긴 동안 유지한 것)에서만 생긴다.
    heap PRUNE 레코드는 main data로 지운 버전들을 죽게 만든 커밋된 삭제의 가장 새로운 xid를 싣는다 (u64, 아무도 볼 수 없던 것뿐이면 0: abort된 삽입, 한 트랜잭션이 넣고 지운 것; PG snapshotConflictHorizon). 레코드 형식 변경이다: PRUNE에는 main data가 없었고, redo는 이 값을 무시한다.
    따라가는 스레드는 레코드를 적용하기 전에 xmin이 그 xid 이하인 열린 스냅샷을 모두 표시한다 (PG 규칙). 문장의 결과는 끝날 때까지 보내지 않으므로 표시는 문장이 끝난 뒤 한 번 본다: 표시되었으면 결과나 오류와 관계없이 40001. 새 스냅샷(READ COMMITTED의 다음 문장, 새 트랜잭션)은 표시 없이 시작한다.
    기각: 가시성 검사마다 확인하는 것 (더 일찍 취소하지만 스냅샷이 공유 플래그를 access method 끝까지 들고 다녀야 한다).
  - writer에서 drop된 relation: reader의 인덱스는 그 relation을 지우는 COMMIT에서 relation의 레코드를 잊고 파일 id를 dropped로 영구히 기억한다 (id는 재사용하지 않는다). 버퍼는 pin된 것을 빼고 버리며, pin된 것은 그대로 두었다가 다른 안 쓰는 페이지처럼 나중에 나간다.
    이후 풀에 없는 그 relation의 페이지와 길이는 거절한다 (BufferError::Dropped → 40001). 파일은 아직 읽힐 수 있지만(reader가 열어 두었고 writer는 unlink만 한다) 잊은 레코드 없이는 낡은 페이지다. 파일이 없는 것도 같은 오류다 (writer는 커밋 직후 unlink하므로 reader가 재생하기 전일 수 있다). reader는 drop을 재생할 때 파일 핸들을 닫는다(StorageBackend::forget).
    기각: PG처럼 relation lock을 재생하는 것 (AccessExclusive의 WAL 기록, reader의 lock 테이블, 대기와 취소 정책). 모든 reader가 커밋을 재생할 때까지 writer가 unlink를 미루는 것 (reader 위치에 묶인 pending-delete 큐가 필요).
  - B+Tree 페이지 재사용 충돌은 없다 (삭제된 페이지를 재사용하지 않는다, r8).

[reader 승격] (r30, 22단계; PolarDB for PostgreSQL의 공유 스토리지 replica online promote, Oracle RAC의 instance recovery와 비교)
- 승격: witness가 reader에게 다음 epoch의 leader를 지시하면, reader는 reader 모드를 끝내고 같은 프로세스에서 같은 공유 디렉토리로, 지시와 함께 온 lease 아래 writer로 기동한다. 기동은 일반 기동이다: control 파일의 redo 지점부터 크래시 복구 → 복구 종료 체크포인트 (승격된 대기 사본(r22)이 일반 기동 경로를 쓰는 것과 같다).
  트레이드오프: PolarDB는 replica의 버퍼 풀을 유지하고 적용하지 않은 WAL만 재생한다 (더 빠르다). 여기서는 RTO가 크래시 복구 시간(체크포인트 거리로 제한)이고, writer 재시작이 이미 검증하는 것 밖의 새 위험이 없다.
- 새 timeline 없음: 공유 WAL의 이력은 하나이고 새 writer는 복구가 끝난 곳에서 이어 쓴다. 옛 writer의 대기 사본은 그 이력의 유효한 접두이므로 timeline 전환 없이 새 writer를 따른다 (PolarDB도 timeline을 유지한다. PG 대기 사본 승격은 WAL이 갈라질 수 있어 timeline을 나눈다).
- fencing은 r25 그대로다: witness는 옛 leader의 lease와 margin이 끝난 뒤에만 승격을 지시하고, 멈췄던 writer는 다음 쓰기에서 abort한다. 공유 control 파일이 실제로 epoch의 공유 기록이 된다.
- WAL의 epoch: lease 아래의 writer는 기동할 때마다 복구 뒤, 복구 종료 체크포인트 전에 EPOCH 레코드(Xlog rmgr, info 4, main data = epoch u64 LE, redo 없음)를 쓴다. epoch가 바뀔 때만이 아니라 매번 쓰므로 control 파일 쓰기와 레코드 사이의 크래시 창이 없다.
  reader는 본 가장 높은 epoch(시작 시 control 파일, 이후 레코드)를 유지하고, 그보다 오래된 epoch의 writer에는 붙은 것으로 치지 않는다: 멈췄다 깨어난 옛 writer는 다음 쓰기에서 abort할 때까지 네트워크에서 응답한다.
- witness의 후보: reader는 대기 사본처럼 heartbeat하며 역할을 싣는다: Beat{name, flushed, reader}. reader는 항상 대상이고(공유 스토리지에 모든 커밋이 있다; sync 목록은 대기 사본의 개인 WAL에 관한 것) 대기 사본보다 우선한다: 대기 사본은 lease_time 안에 heartbeat한 reader가 없을 때만 승격한다. reader끼리는 만료 뒤 먼저 요청한 것이 된다 (같은 WAL을 복구한다).
  reader는 시작부터(붙기 전, 스냅샷 전에도) heartbeat한다: 승격은 reader 상태를 쓰지 않는다. writer의 정상 종료(resign, r26)도 동기 대기 사본처럼 reader에게 바로 넘긴다.
  공유 스토리지 자체가 고장인데 reader가 살아 있으면 reader가 먼저 승격되어 실패하고, 그 reader의 lease도 만료된 뒤 대기 사본이 승격된다. 이를 위해 witness는 reader 승격을 지나서도 옛 leader의 sync 목록을 reader의 첫 갱신까지 유지하고, reader는 무엇이든 쓰기 전에 그 갱신을 보낸다: 갱신하지 못한 reader는 대기 사본에 없는 커밋을 만들지 않았다.
- 승격되는 reader: 쓰기 전에 갱신으로 지시를 확인한다 (실패하면 프로세스를 끝낸다; witness가 그 reader나 다른 후보에게 다시 지시한다). 그다음 lease 갱신 스레드를 시작하고, 세션과 리스너를 닫고, reader로서 가진 설정으로 writer 기동을 실행한다. 그래서 공유 스토리지 클러스터의 모든 노드는 자기 설정 파일에 writer 설정(max_wal_senders, replication_port)을 갖는다.
  reader의 세션은 끊긴다 (PolarDB는 유지한다; 여기서는 프로세스가 다시 시작하는 것과 같다).
- 새 writer 찾기: primary_address는 주소 목록을 받는다. reader와 대기 사본은 주소를 차례로 시도한다 (libpq 다중 호스트 연결 문자열; witness에 주소 등록 없음). 매 시도는 마지막으로 쓴 주소의 다음부터 시작해, 접속은 받지만 writer가 아닌 노드가 다른 주소를 가리지 않게 한다.
  writer의 epoch는 모든 Keepalive에 실린다. reader는 keepalive마다, 그리고 붙어 있는 동안 10ms마다 자기 WAL에서 본 최신 epoch와 비교해 더 오래된 writer를 떠난다.
  대기 사본도 지난 epoch의 운영 노드를 떠난다(r43). 최신 epoch는 control 파일, 재생한 EPOCH 레코드, heartbeat에 대한 witness의 답(WAL보다 먼저 새 leader를 알린다)에서 안다. sender의 첫 keepalive가 WAL보다 먼저 가므로 그런 노드에서는 아무것도 받지 않고, 얼어 있는 노드는 wal_receiver_timeout을 기다리지 않고 떠난다. 아카이브 복구의 재생도 control 파일의 epoch를 올린다.
  남은 것: 새 witness 디렉터리로 과거 시점에 복원한 클러스터는 옛 대기 사본이 본 것보다 낮은 epoch로 이끌 수 있다. 그 대기 사본은 거절하므로 베이스 백업을 다시 받는다.
  한계: 새 EPOCH 레코드를 아직 읽지 않은 reader는 깨어난 옛 writer에 붙을 수 있다. 그 reader의 첫 보고가 옛 writer에게 running-xacts를 기록하게 하고, 그 쓰기가 옛 writer를 abort시킨다.
- 옛 writer: writer로 다시 기동하면 witness가 거절한다 (다른 leader). `--role reader`로 다시 합류한다.

[백업]
- 복제본은 백업이 아니다. 논리적 오류(DROP TABLE 등) 대응을 위해 백업 + WAL 아카이브 기반 PITR을 제공한다.
- 백업은 복원 테스트로 검증한다.

[WAL 스트리밍 복제] (r19, 15단계 async)
- 채널: 운영 노드의 별도 복제 포트에서 받는다. 프레임은 `tag u8, 길이 u32(big endian), payload`. 연결 직후 HMAC-SHA256 상호 인증(r16)을 마친 뒤에만 다른 메시지를 주고받는다.
  근거: PG는 클라이언트 프로토콜 안에서(replication 파라미터 + CopyBoth) 스트리밍하지만, 여기서는 클라이언트 인증(trust)과 노드 간 인증(HMAC)이 달라 채널을 나눈다.
- 메시지: Hello/Auth/AuthOk(인증), Start{timeline, lsn, name}(대기 사본 → 운영), Wal{start, 바이트}, Keepalive{flushed}(운영 → 대기 사본, 유휴 시), Feedback{flushed, replayed}(대기 사본 → 운영), Error(어느 쪽이든, 이후 연결 종료).
- 대기 사본의 WAL은 운영 노드 WAL의 바이트 복사본이다: sender는 flush된 WAL을 저장된 그대로(세그먼트를 넘지 않는 덩어리로) 보내고, 대기 사본은 자기 WAL 끝에 이어 붙인다. 레코드 경계와 무관하다 (PG와 같음).
- sender: 접속마다 스레드 하나(전송)와 피드백 읽기 스레드 하나. 주소 검사(loopback은 항상, 그 밖은 allowed_standbys) → max_wal_senders 검사 → 인증 → Start 검사(timeline이 운영 노드와 같아야 함, 시작 LSN ≤ flush 위치, 시작 세그먼트가 남아 있어야 함; 아니면 Error와 PG 문구).
  timeline이 다른 대기 사본은 [전환과 timeline](r22)을 따른다.
- 세그먼트 보존: 연결된 동안만 대기 사본이 마지막으로 보고한 flush 위치의 세그먼트부터 지우지 않는다 (sender별 hold). 연결이 끊기면 해제한다.
  근거: PG의 복제 슬롯처럼 끊긴 대기 사본을 위해 보존하면 그 대기 사본이 돌아오지 않을 때 운영 노드 디스크가 찬다. 뒤처진 대기 사본은 아카이브에서 따라잡거나 새 베이스 백업으로 다시 만든다 (PG의 슬롯 없는 스트리밍과 같음).
- 유휴 시 keepalive를 보내고 대기 사본은 매번 피드백으로 답한다. wal_sender_timeout 동안 피드백이 없으면 연결을 끊는다 (0이면 끄기).
- 설정(운영 노드): max_wal_senders(기본 0, 0이면 복제 끔), replication_port(기본 5433; 주소는 listen_addresses), replication_secret_file(데이터 디렉토리 기준 경로, max_wal_senders > 0이면 필수), allowed_standbys(쉼표로 구분한 IP 또는 CIDR), wal_sender_timeout(기본 60s, 0이면 끔).
- 비밀 파일: 끝의 줄바꿈은 무시하고 16바이트 이상이어야 한다. 그룹이나 다른 사용자에게 권한이 있으면 기동을 거부한다 (PG가 SSL 키 파일 권한을 검사하는 것과 같음).
  근거: 비밀값을 tidemark.conf에 두면 베이스 백업과 설정 복사에 따라 퍼지고, 설정 파일은 보통 권한 관리가 느슨하다.
- keepalive 간격은 wal_sender_timeout의 절반 (0이면 10초). 대기 사본은 keepalive마다 답하므로 한 번 유실돼도 끊기지 않는다 (PG와 같음).
- 대기 사본 모드: 베이스 백업에 복구 요청 종류 Standby를 기록해 만든다. 이 요청이 있으면 일반 기동은 거부되고(대기 사본 모드로만 기동), 재시작해도 대기 사본으로 돌아온다. 승격(16단계)이 요청을 지운다.
  근거: PG의 standby.signal 파일과 같은 역할이지만, r16과 같은 이유로 control 파일에 둔다 (상태 전환이 control 파일 한 번의 쓰기로 원자적). 대기 사본을 실수로 일반 기동해 새 timeline으로 갈라지는 일을 막는다.
- 대기 사본은 로컬 WAL을 재생한 뒤 그 끝에서 WAL을 열고(수신기가 이어 붙임), 재생 스레드가 flush된 끝을 레코드 단위로 따라간다. 스스로 WAL을 쓰지 않고 운영 노드의 timeline에 머문다.
  페이지를 디스크에 쓰기 직전에 control 파일의 일관 지점(backup_end, PG minRecoveryPoint)을 재생 위치까지 올린다 (아카이브 복구와 같은 규칙). 재생 코드는 기동 복구와 공유한다.
- restartpoint(PG CreateRestartPoint): 체크포인트 레코드를 재생한 뒤 마지막 restartpoint로부터 checkpoint_timeout이 지났으면, 그리고 정상 정지할 때, 재생한 페이지를 모두 쓰고(일관 지점 규칙) → control 파일의 checkpoint/redo를 그 레코드로 옮기고 → redo 이전 세그먼트를 지운다. 재시작은 거기서부터 재생한다.
  페이지 쓰기는 재생 스레드가 직접 한다 (PG는 checkpointer가 따로 한다). 단순한 대신 그동안 재생이 멈춘다 (한계).
- 종료: 종료 체크포인트 뒤에 sender를 멈춘다. 각 sender는 남은 WAL을 보내고 대기 사본이 그 끝까지 flush했다고 보고하기를 최대 5초 기다린 뒤 끊는다 (PG walsender가 종료 체크포인트를 보낸 뒤 응답을 기다리는 것과 같음).
- 대기 사본 만들기와 기동(r20): `tidemark restore ... --standby`는 백업을 복사하고 복구 요청 Standby(아카이브 경로 포함 가능, 목표 없음)만 기록한다. `tidemark server`는 control 파일에 그 요청이 있으면 대기 사본으로 기동한다: Standby 재생 → WAL 수신기 → 클라이언트 포트.
  재생 실패 시 서버를 멈추고 오류로 종료한다 (PG startup 프로세스 실패와 같음). 정지 시 수신기를 먼저 멈춘 뒤 마지막 restartpoint를 만든다.
- 대기 사본의 클라이언트 접속(r20): 클라이언트 포트는 열되 startup 메시지 뒤 FATAL 57P03 "the database system is not accepting connections"(DETAIL "Hot standby mode is disabled.")로 거절한다.
  근거: PG의 hot_standby = off와 같은 동작이라 클라이언트와 모니터링 도구(pg_isready는 "rejecting")가 대기 사본을 구분할 수 있다. 읽기 질의(hot standby)는 3단계의 running-xacts와 스냅샷(21단계) 이후의 일이다.
- 대기 사본 설정(r20): primary_address(`host:port`, 운영 노드의 복제 포트; PG primary_conninfo를 주소로 줄인 것), replication_secret_file(운영 노드와 같은 비밀), wal_receiver_timeout(기본 60s, 0이면 끔), wal_retrieve_retry_interval(기본 5s), cluster_name(시작 요청의 이름, 없으면 walreceiver — PG와 같음). 대기 사본에서 archive_mode와 max_wal_senders는 무시하고 로그만 남긴다 (대기 사본 아카이브는 이후, 연쇄 복제는 범위 밖). restartpoint 간격은 checkpoint_timeout.
- pg_stat_replication(r21, 운영 노드): 연결된 대기 사본마다 한 행. 컬럼 pid(sender 번호; PG의 walsender 프로세스 pid 자리), application_name(시작 요청의 이름), client_addr, client_port, state(시작 요청 전 'startup', 이후 'streaming'), sent_lsn, write_lsn, flush_lsn, replay_lsn, sync_state('async'), role(r44, [reader 노드]).
  LSN 컬럼은 pg_lsn이 없어 text(`X/Y`, pg_current_wal_lsn()과 같은 형식)이고 'startup'에서는 NULL이다. write_lsn은 flush_lsn과 같다 (수신기가 append와 flush를 함께 보고). sender는 pg_stat_activity에 보이지 않는다(PG는 보임). sender가 없는 서버(대기 사본 포함)에서는 빈 뷰.
- 뒤처진 대기 사본(r21): 실행 중인 대기 사본은 운영 노드가 "already been removed"로 거절해도 아카이브로 출처를 바꾸지 않고 wal_retrieve_retry_interval마다 재접속한다(로그는 오류가 바뀔 때 한 번). 아카이브 경로가 있으면 대기 사본을 재시작해 기동 재생이 아카이브에서 따라잡게 한다. 없으면 새 베이스 백업으로 다시 만든다. 대기 사본 쪽 아카이브는 이후 단계로 미룬다(r20).
  근거: PG startup 프로세스는 스트리밍과 restore_command를 번갈아 시도하지만, 수신기가 이어 붙이는 로컬 WAL 끝과 아카이브에서 복원한 세그먼트를 맞추는 상태 기계가 필요하다. 15단계 범위에서는 재시작으로 같은 결과를 얻는다.
- 대기 사본은 첫 keepalive가 올 때까지 운영 노드의 메시지마다 최대 10초만 기다린다(r43; wal_receiver_timeout = 0이어도). 멈춘 옛 운영 노드에 다시 붙어 끝없이 기다리지 않게 한다.

[전환과 timeline] (r22, 16단계)
- timeline history 파일: PG와 같은 `TTTTTTTT.history` 텍스트. 한 줄에 `부모 timeline<TAB>분기 LSN(X/Y)<TAB>이유`, 조상 전체를 오래된 순으로 담는다. timeline 1에는 없다.
  새 timeline이 생길 때마다(승격, 백업에서의 복구 분기) 데이터 디렉토리(FileKey::History)에 만들고, 그 뒤에 control 파일에 새 timeline을 기록한다.
  archiver는 history 파일을 세그먼트보다 먼저 아카이브한다 (이미 있으면 r17처럼 내용 비교). 베이스 백업은 현재 timeline의 history 파일을 포함한다.
- 새 timeline 번호: max(현재, 아카이브의 최대 timeline(세그먼트와 history), 로컬 history의 최대) + 1.
- history를 따라 읽기: 세그먼트 번호마다 history에서 그 세그먼트 시작 이전에 시작한(분기 세그먼트를 포함하는) 가장 새로운 timeline의 파일을 읽는다 (PG XLogFileReadAnyTLI). 복구 reader, sender의 WAL 읽기, 체크포인트의 세그먼트 삭제가 같은 규칙을 쓴다.
  분기 세그먼트는 새 timeline 쪽 파일이 분기 LSN까지 옛 내용을 복사해 갖고 있다.
- 복구 목표 timeline: `tidemark restore --target-timeline N|latest`(기본 latest, PG 12+와 같음). latest는 아카이브(와 로컬)의 history 중 백업의 timeline을 조상으로 갖고 그 timeline을 떠난 분기점이 백업의 체크포인트 뒤인 가장 새로운 timeline이다. 지정한 timeline이 그렇지 않으면 오류. 대기 사본도 기동 시 latest를 따른다.
- 승격: `tidemark promote -D <dir>`가 데이터 디렉토리에 `promote` 파일을 만들고, control 파일의 복구 요청이 사라질 때까지(승격 완료, r23) 최대 60초 기다린 뒤 새 timeline을 출력한다 (pg_ctl promote -w). 대기 사본이 아닌 클러스터에는 오류. 대기 사본은 10ms마다 그 파일을 확인하고, 명령도 10ms마다 control 파일을 확인한다(r44; 100ms 두 번이 0.5초 승격 중 약 0.1초였다). 서버가 데이터 디렉터리를 잠그고 있지 않으면 명령은 바로 실패한다.
  서버는 기동 시 남아 있던 promote 파일을 지운다 (PG와 같음, r23). 명령이 시간 초과로 끝나도 파일은 남기며 다음 기동이 지운다.
  근거(r23): 요청이 Standby에서 End로 바뀐 시점에는 control 파일의 timeline이 아직 옛 값이라 새 timeline을 출력할 수 없다.
  근거: 데이터 디렉터리 잠금(r44, [서버 실행])이 pid를 알려 주지만 신호 처리기가 할 수 있는 것은 플래그를 세우는 것뿐이라 어차피 확인을 반복해야 한다. 파일은 PG의 promote 신호 파일과 같은 역할이다. 원격 승격 명령은 18단계(witness, r16 인증)에서.
- 승격 절차(같은 프로세스, r40으로 개정): 수신기 정지 → 로컬에 flush된 WAL 끝까지 재생 → control 파일의 복구 요청을 Standby에서 End(아카이브 경로 유지)로 한 번에 바꿈 → promote 파일 삭제 → 대기 사본 리스너 닫기 → 일반 기동 경로(아카이브 복구가 새 timeline, history, END_OF_RECOVERY 레코드와 control 파일 쓰기로 요청 삭제) → 클라이언트 포트, sender, archiver(설정대로) → checkpointer가 바로 체크포인트.
  r40: 승격 때 restartpoint와 재생한 페이지 쓰기를 하지 않는다. 재생한 페이지는 버리고(그 WAL은 로컬에 flush되어 있음), 기동이 control 파일의 체크포인트(마지막 restartpoint)부터 다시 재생한다. 근거: restartpoint는 마지막으로 재생한 체크포인트 레코드까지만 control 파일을 옮길 수 있어, 기동은 어차피 그 redo부터 다시 재생하고 같은 페이지를 다시 쓴다 (측정: 승격 약 1.4초 중 restartpoint 0.3~0.5초). 대가: 다시 재생할 WAL이 마지막 restartpoint부터라 checkpoint_timeout만큼까지 늘 수 있다(재생은 페이지 쓰기보다 훨씬 빠름).
  r40: 모든 기동은 재생에 쓴 버퍼 풀을 그대로 엔진의 풀로 쓴다(재생 뒤 flush 제어를 운영용으로 바꾸고 WAL을 붙임). 재생한 페이지는 종료 체크포인트(또는 아래 fast promotion 뒤 checkpointer)가 쓴다. 재생 중 페이지를 쓸 때의 일관 지점 규칙(backup_end)은 그대로다. 근거: 재생한 뒤 모든 페이지를 쓰고 같은 크기의 풀을 다시 만들 이유가 없다(PG startup process도 shared buffers에 재생).
  r40 fast promotion: 대기 사본의 승격으로 시작한 아카이브 복구(같은 프로세스에서 승격 뒤의 기동만; 크래시 뒤 재기동의 End 요청, restore, 크래시 복구, reader 승격은 종래대로 종료 체크포인트)는 새 timeline의 history·세그먼트를 만든 뒤 END_OF_RECOVERY 레코드(Xlog info 5, main = 새 timeline u32, 이전 timeline u32; redo 없음)를 쓰고 flush한 다음, control 파일 한 번 쓰기로 새 timeline, 요청 삭제, backup_end 지움, InProduction, next_xid/next_oid를 기록한다. checkpoint/redo는 옛 값(마지막 restartpoint) 그대로이고, checkpointer에 체크포인트를 바로 요청한다. 그 체크포인트 전에 크래시하면 다음 기동은 크래시 복구로 옛 체크포인트부터 history를 따라(분기점까지 옛 timeline, 그 뒤 새 timeline) WAL 끝까지 재생한다. 근거: 쓰기를 받기 전에 페이지를 모두 쓰는 시간(측정 약 0.4초)을 없앤다. PG 9.3+ fast promotion과 같다 (PG는 end-of-recovery 레코드 뒤 RequestCheckpoint(CHECKPOINT_FORCE)).
  비교: Oracle의 failover(ACTIVATE STANDBY / Data Guard)는 미적용 redo를 적용한 뒤 바로 열고 체크포인트를 기다리지 않는다. Tidemark의 남은 시간은 새 timeline 세그먼트 복사(16MB 쓰기와 fsync)와 promote 파일·CLI 확인 주기다.
  근거: 기존 아카이브 복구를 그대로 써서 새 코드가 적고, 중간에 크래시해도 재기동이 End 요청으로 승격을 마친다. 대기 사본에서 무시하던 archive_mode, max_wal_senders는 승격 뒤 적용된다.
  End 요청의 목표 timeline은 현재 timeline으로 고정한다 (r23): latest로 두면 아카이브에 다른 노드가 만든 더 새로운 timeline이 있을 때 그쪽을 따라간다.
  재생 위치가 일관 지점(백업 끝) 전이면 승격을 거절한다 (r23): control 파일은 대기 사본 그대로 두고 프로세스는 오류로 종료하며, 재시작하면 대기 사본으로 이어진다. End로 바꾸면 이후 기동이 매번 일관 지점 오류로 실패한다.
- 새 timeline을 따라가는 대기 사본: sender는 Start의 timeline이 자기 history에 있고 시작 LSN이 그 timeline을 떠난 분기점 이하이면 History{timeline, 내용} 메시지를 보내고 연결을 닫는다 (r24; 대기 사본은 전환한 뒤 새 timeline으로 다시 접속한다). 아니면 Error("requested starting point X on timeline N is not in this server's history" 등 PG 문구).
  대기 사본은 History를 받으면 수신기와 재생을 멈추고, history 파일을 쓰고, 로컬 WAL 끝이 분기 세그먼트 안이면 그 끝까지를 새 timeline 세그먼트로 복사하고(r24; 더 앞 세그먼트에서 끝났으면 분기 세그먼트 전까지는 조상 timeline의 파일에 이어 쓴다 — history를 따라 읽는 쪽이 찾는 곳이고 PG walreceiver와 같음), control 파일의 timeline을 바꾼 뒤 같은 프로세스에서 대기 사본을 다시 기동한다.
  근거: 실행 중인 Wal의 timeline을 바꾸는 것보다 단순하다. 분기점을 넘은(갈라진) 대기 사본은 `tidemark rewind`(r38)나 새 베이스 백업으로 다시 만든다.
- 옛 운영 노드를 대기 사본으로: `tidemark make-standby -D <dir> [--archive <dir>]`는 정상 종료된 클러스터에만 복구 요청 Standby를 기록한다 (PG에서 standby.signal을 만드는 것). 계획된 전환(운영 노드 정상 종료 → 대기 사본 승격)에서는 sender가 종료 시 대기 사본의 flush를 기다리므로 옛 운영 노드의 WAL 끝이 분기점과 같아 위 규칙으로 따라붙는다.
- 범위 밖: 실행 중 primary_address 변경(재시작), 자동 전환과 fencing(18단계). 갈라진 노드의 rewind는 r38 [Rewind].

[Rewind] (r38, 38단계; PG pg_rewind와 비교)
- 명령: `tidemark rewind -D <대상> (--source-dir <dir> | --source-address host:port) [--archive <dir>] [--dry-run]`. 갈라진 노드(크래시했거나 정지한 옛 운영 노드, 분기점을 넘어 재생한 대기 사본)를 소스의 대기 사본으로 만든다. 새 베이스 백업 대신 대상이 분기 뒤에 바꾼 것만 복사한다. 대상의 서버는 실행 중이면 안 된다.
- 분기점 F: 대상과 소스의 history가 모두 가진 가장 새로운 timeline(시작 지점도 같아야 함)에서, 둘 중 먼저 그 timeline을 떠난 지점. 같은 timeline이면 대상 WAL 끝이 소스 끝 이하일 때 할 일 없음, 넘으면 오류(소스가 뒤처짐). 공유하는 timeline이 없으면 오류.
- 공통 체크포인트: 대상 control 파일의 체크포인트 레코드가 F 이하에서 끝나면 그것, 아니면 레코드의 prev_lsn으로 거슬러 F 이하에서 끝나는 첫 체크포인트 레코드.
- 대상 WAL은 공통 체크포인트의 **redo 지점**부터 끝까지 읽어 모든 블록 참조와 Smgr CREATE를 모은다 (PG는 체크포인트 레코드부터).
  근거: redo 지점과 F 사이에 바뀐 페이지는 F 뒤의 hint 비트 변경이 FPI를 남기지 않는다(hint FPI는 redo 이후 첫 변경에만). 대상에서만 커밋된 xid의 hint가 남은 페이지를 놓치지 않으려면 redo 지점부터 읽어야 한다.
  대상에 그 WAL이 없으면(분기 뒤 체크포인트가 지움) 아무것도 바꾸지 않고 거절한다. PG도 같아 -c restore_command가 필요하다. 여기는 wal_keep_size류 보존이 없어 더 자주 생긴다.
  대상에서 지워진 WAL은 `--archive`(없으면 대상의 기존 복구 요청)의 아카이브에서 읽는다(r44): 공통 체크포인트를 찾을 때와 그 redo부터 훑을 때. 로컬 세그먼트가 먼저이고, 데이터 디렉터리로 복사하지 않는다(대기 사본으로 기동할 때 같은 아카이브에서 가져온다). PG는 대상의 restore_command를 쓴다. 한계: 소스에 분기 세그먼트가 없으면 여전히 거절한다.
  대상 WAL이 F 이하에서 끝나면 복사 없이 Standby 요청만 기록한다 (대기 사본이 r22 규칙으로 새 timeline을 따라간다).
- 크래시한 대상도 복구 없이 받는다: WAL-before-data라 디스크에 쓰인(찢어진 것 포함) 페이지는 모두 flush된 WAL에 있고, 그 페이지는 소스에서 다시 복사된다 (PG 13+는 single-user postgres로 크래시 복구를 먼저 돌린다).
- 파일: rel/, wal/, control 파일만 다룬다. tidemark.conf, access.conf, 비밀 파일, TLS 키는 대상 것을 둔다 (PG는 소스의 설정 파일로 덮어써 자주 문제가 된다).
  relation 파일은 대상에만 있으면 삭제, 소스에만 있거나 읽은 WAL에서 생성됐으면 통째 복사(분기 뒤 양쪽이 같은 relfile id를 쓸 수 있음), 그 밖은 읽은 블록 중 소스 파일에 있는 것과 대상 길이를 넘는 소스 꼬리를 복사하고, 대상이 더 길면 소스 길이로 자른다. relation 파일은 그 밖에는 줄지 않고 CLOG도 블록 참조가 있는 relation이라 모든 데이터 파일을 덮는다.
- WAL: 소스 history가 정하는 timeline으로 F의 세그먼트부터 소스 끝까지의 세그먼트와 소스 timeline의 history 파일을 복사한다. 대상의 갈라진 세그먼트는 남긴다: history대로 읽으면 열리지 않고, 대상 WAL과 control 파일이 마지막까지 그대로라 중간에 실패한 rewind는 다시 실행하면 된다.
- control 파일(마지막에 한 번): timeline = 소스, checkpoint/redo = 공통 체크포인트, next_xid/next_oid = 소스 값(재생이 올림), backup_end = 복사를 마친 뒤의 소스 위치(그 전에는 일관되지 않음, PG minRecoveryPoint), 복구 요청 Standby(아카이브는 --archive 또는 대상의 기존 요청), state InRecovery, epoch 유지. 기동하면 대기 사본으로 재생하고 나머지를 스트리밍 받는다.
- 소스: 정상 종료한 로컬 데이터 디렉터리(--source-dir), 또는 실행 중인 노드의 복제 포트(--source-address, r16 HMAC 인증): relation 목록과 길이, 파일 범위와 WAL 읽기(디스크에서; 동시 쓰기로 찢어진 페이지는 공통 redo 이후 첫 변경의 FPI가 복구, 베이스 백업과 같음), 복사 뒤 flush 위치.
- 한계: 데이터 디렉터리 잠금이 없어 대상 서버가 실행 중인지 확인하지 못한다(reader와 writer가 한 디렉터리를 쓰는 구성과 충돌해 잠금을 두지 않음). 대상에 남은 다른 timeline의 history 파일은 지우지 않는다.

[WAL 아카이브] (r16)
- 내장 archiver 스레드가 다 쓴 세그먼트(flush 위치가 세그먼트 끝을 지난 것)를 archive_dir에 같은 이름으로 복사한다: 임시 파일에 쓰고 fsync → rename → 디렉토리 fsync. 이미 같은 이름의 파일이 있으면 내용을 비교해 같으면 건너뛰고, 다르면 덮어쓰지 않고 오류(WARNING 로그, 같은 오류는 한 번만)로 남긴다. 그 세그먼트부터는 아카이브되지 않은 것으로 보아 로컬에 보존한다 (r17).
  근거: PG의 archive_command(셸 명령)는 학습용 범위에서 실패 처리와 보안 문제를 늘린다. 아카이브 형식은 세그먼트 파일 그대로라 이후 다른 저장소로 바꾸기 쉽다.
  근거(r17): 같은 백업을 아카이브 정보 없이 두 번 복원하면 둘 다 같은 timeline으로 갈라질 수 있다. 같은 아카이브에 쓰면 뒤 클러스터의 세그먼트가 조용히 빠진다 (PG는 archive_command가 덮어쓰기를 거부하도록 권장). 비교는 archiver가 기동 후 처음 보는 세그먼트에만 한다.
- 설정: archive_mode(off), archive_dir(''), archive_timeout(0 = 끔). archive_mode=on이면 archive_dir이 필수다.
- archive_mode=on이면 아카이브되지 않은 세그먼트는 체크포인트가 지우지 않는다 (기동 직후부터, archiver가 따라잡을 때까지). 아카이브 진행 위치는 저장하지 않고 기동 시 로컬 세그먼트를 다시 훑는다.
- 세그먼트 전환: SWITCH 레코드를 쓰고 다음 기록 위치를 다음 세그먼트 시작으로 옮긴다 (남은 부분은 생성 시 채운 0). 읽는 쪽은 SWITCH 다음을 다음 세그먼트 시작으로 본다.
  pg_switch_wal()로 직접, archive_timeout이 지났고 현재 세그먼트에 기록이 있으면 archiver가, archive_mode=on인 서버의 종료 시에도 한다.
- 지금은 운영 노드에서 아카이브한다. 대기 사본 쪽 아카이브(ha_and_backup_design)는 15단계 이후 같은 archiver를 대기 사본에서 돌리는 방식으로 한다.

[베이스 백업] (r16)
- SQL 함수 tidemark_base_backup(label)이 서버 쪽에서 backup_directory/label(새 디렉토리)에 백업을 쓴다. backup_directory가 비어 있으면 55000. label은 [A-Za-z0-9_.-]만. 트랜잭션 블록 안에서는 25001. 한 번에 하나.
  근거: 네트워크 백업(PG의 BASE_BACKUP 복제 명령)은 15단계의 노드 간 채널과 인증이 필요하다. trust 접속이 임의 경로에 쓰지 못하도록 설정된 디렉토리 아래로 한정한다 (PG의 --target=server, pg_write_server_files에 대응).
- 절차: 현재 위치 이후 세그먼트 삭제를 막음 → 체크포인트(redo = 백업 시작점) → 관계 파일을 페이지 단위로 복사(실행 중 쓰기와 겹쳐 찢어진 페이지는 redo 이후 첫 변경의 FPI로 복구) → WAL flush, 그 위치가 백업 끝 → 시작점~끝의 세그먼트 복사 → 시작 체크포인트를 가리키고 백업 끝 LSN을 담은 control 파일 → backup_label(사람이 읽는 정보) → tidemark.conf 복사.
  백업은 자체 완결이다: 필요한 WAL을 포함하므로 아카이브 없이 복원할 수 있다 (pg_basebackup -X fetch와 같음).
- 반환: label, start_lsn, end_lsn (LSN은 PG 형식 'X/Y').

[복원과 PITR] (r16)
- `tidemark restore -B <백업> -D <새 디렉토리> [--archive <dir>] [--target-lsn X/Y | --target-xid N | --target-time 'YYYY-MM-DD HH:MM:SS[.ffffff]'(UTC)]`: 백업을 복사하고 복구 요청(아카이브 경로, 목표)을 control 파일에 기록한 뒤 복구를 실행하고 정상 종료한다.
  복구 요청이 control 파일에 남아 있으면(복원 중 중단) `tidemark server`가 기동 시 이어서 한다.
  근거: 요청을 control 파일에 두면 "복구 완료 + 새 timeline 체크포인트 + 요청 삭제"가 control 파일 한 번의 쓰기로 원자적이다. PG의 recovery.signal은 파일 삭제와 control 갱신 사이의 창을 별도로 처리해야 한다.
- 아카이브 복구 중에는 각 세그먼트를 아카이브에 있으면 아카이브에서(로컬에 덮어써서), 없으면 로컬에서 읽는다 (PG도 restore_command를 먼저 쓴다).
- 목표: lsn은 그 위치 이전에 시작한 레코드까지, xid는 그 트랜잭션의 커밋/abort 레코드까지, 시각은 커밋 시각이 목표를 넘는 첫 커밋/abort 레코드 직전까지, 목표 없음은 읽을 수 있는 WAL 끝까지 재생한다 (PG recovery_target_inclusive=on). 목표에 닿지 못하고 WAL이 끝나면 오류(승격하지 않음).
- 백업 끝 LSN 전에 멈추면 일관된 상태가 아니므로 오류. 백업 끝은 control 파일에 있어 아카이브 없이 백업 디렉토리로 바로 기동해도 확인한다.
- 이 값은 PG의 minRecoveryPoint 역할도 한다: 아카이브 복구 중 페이지를 디스크에 쓰거나 파일을 지우기 직전에 재생 위치까지 올려 control 파일에 기록한다. 목표 미도달 등으로 실패한 복구 뒤 더 이른 목표로 재시도하면 오류가 난다 (데이터 파일이 이미 앞서 있으므로). 목표 검사는 재생한 페이지를 모두 쓰기 전에 한다.
- 백업에서의 복구가 끝나면 항상 새 timeline으로 갈라진다: max(현재, 아카이브에 있는 최대 timeline) + 1. 멈춘 위치가 든 세그먼트는 멈춘 위치까지 복사해 새 timeline 세그먼트를 만들고 이어 쓴다. 이전 timeline의 로컬 세그먼트는 분기 세그먼트부터 지운다(r22; 그 앞은 체크포인트가 지운다). 새 timeline의 history 파일을 만든다(r22).
  근거: 원본 서버와 복원본이 같은 아카이브에 같은 이름의 세그먼트를 쓰지 않게 한다.

[향후 연구 과제 - 지금 구현하지 않음]
- Oracle RAC 방식 Active-Active. 다만 이를 막지 않도록 1단계부터 다음을 지킨다:
  - 트랜잭션 ID 발급, 스냅샷 생성, 커밋 상태 조회는 trait으로 추상화 (지금은 로컬 구현 하나만).
  - LSN은 이후 전역 순서 체계로 확장 가능하게 설계.
  - 버퍼 매니저에 페이지 소유권/무효화 훅을 남긴다.
  - 과도한 일반화는 하지 않는다.
</ha_and_backup_design>

<open_questions>
아래 항목은 아직 결정되지 않았다. 해당 항목이 필요한 단계에 들어가기 전에 나에게 먼저 확인하고,
내 답에 대해 impact_review_protocol에 따라 검토하라. 확정되면 decisions로 옮긴다.

[답변했으나 검토 조건에 대한 확인 대기]
- pg_catalog 호환 범위. (답변: A안, psql `\d` 계열과 기본 information_schema) r46에서 decisions [pg_catalog와 information_schema]로 이동.
- 관측성. (요청: 추천)
  제안: 로그 우선. tracing 크레이트로 1단계부터 구조화 로그(세션 ID, xid, LSN 필드).
  통계 뷰(pg_stat_activity, pg_stat_user_tables, pg_locks)는 12단계 통계 수집 시 함께 노출.
  (r14: pg_stat_user_tables는 12단계에서 decisions로 반영, pg_stat_activity와 pg_locks는 13단계)
  (r15: pg_stat_activity·pg_locks와 자체 stderr 로거는 13단계 decisions로 반영. tracing 크레이트 도입 여부는 미결로 남긴다)
- 복제/witness 채널의 인증. (답변: 추천 B) r16에서 decisions [인증과 접속]으로 이동.
- 목표 RPO/RTO. (답변: 추천 A) r24에서 decisions [복제 모드]로 이동.

[미결]
- 다중 서버 공유 스토리지 방식 (OCFS2, GFS2, 블록 디바이스 직접 관리 등)과 스토리지 레벨 fencing 방식: 추후. 실제 다중 서버 배포 전 결정 (r25; 18단계는 이 결정 없이 진행).
</open_questions>

<tasks>
각 단계는 테스트를 통과한 뒤 다음으로 넘어간다.

[1단계: 단일 노드 (single 설치 모드)]
1. 디스크 매니저 + 페이지 포맷 (slotted page, page LSN, 체크섬, Direct I/O 정렬, fencing 토큰을 받는 파일 접근 trait)
2. 버퍼 풀 (clock-sweep, PageGuard, flush 허용 훅)
3. Heap 파일 + 튜플 포맷 (64비트 xmin/xmax, null bitmap, hint bit, 가변 길이 타입, 데이터 타입 직렬화)
4. B+Tree 인덱스 (Lehman-Yao right-link + high key, split, merge 없음)
5. WAL + 체크포인트 + 백그라운드 writer + 크래시 복구 (redo 우선, full page write, hint bit FPI, kill -9 테스트 통과)
6. 트랜잭션 + MVCC + 스냅샷 (Read Committed, Snapshot Isolation, trait 추상화, 통합 lock manager, deadlock 검출, lock_timeout)
7. 수동 VACUUM (heap + 인덱스 + 빈 B+Tree 페이지 삭제)
8. 카탈로그 (시스템 테이블)
9. SQL 계층: 바인더 → 플래너 → 실행기 (seq scan, index scan, nested loop/hash join, 집계)
10. 제약조건: NOT NULL, CHECK, PK, UNIQUE
11. 행 단위 잠금 테이블(키 값 기반, 상한) + FOREIGN KEY (NO ACTION / RESTRICT)
12. 테이블별 통계 수집 + autovacuum
13. 서버: 동기 프로토콜 루프(pgwire 코덱) + 세션 관리 + trust 인증 + 접속 허용 목록

[2단계: 복제와 백업 (ha 설치 모드)]
14. WAL 아카이브 + 백업 + PITR
15. WAL 전송 + 대기 사본 재생 (async)
16. 수동 전환 + timeline
17. sync / sync_strict 모드
18. epoch + lease fencing (모든 공유 스토리지 쓰기), failpoint 기반 fencing 테스트, witness 기반 자동 전환

[3단계: 공유 스토리지 다중 reader (ha 설치 모드)]
19. reader 노드: WAL 수신 + 페이지별 WAL 인덱스 + 지연 재생
20. writer의 flush 제약 + reader 지연 한도 관리
21. running-xacts 기록과 reader 스냅샷, xmin 피드백
22. writer 장애 시 reader 승격 (fencing 적용)

[로드맵 이후]
23. NUMERIC (base-10000, PG 18과 같은 연산 규칙, NUMERIC(p,s), 인덱스 키, sum/avg의 numeric 결과)
24. 묵시적 트랜잭션 (simple query 메시지, extended의 Sync 단위)
25. SCRAM-SHA-256 인증 + 사용자 카탈로그 + 접속 규칙
26. 카탈로그 조회 뷰(자체 이름) + SHOW TABLES / DESCRIBE
27. 문장 취소(CancelRequest) + statement_timeout
28. 패키징 (정적 바이너리, Makefile의 make / make install; 29단계 뒤 make 기본은 native, r34)
29. 비교 벤치마크 (같은 하드웨어에서 PG 등과 처리량, 복구 시간, 전환 RTO)
30. 카탈로그 캐시 + prepared 문장의 계획 재사용 (r34)
31. 갱신 시 pruning + HOT 갱신 (r35)
32. 대기 이벤트 누적 뷰 tm_wait_events (r35)
33. EXPLAIN / EXPLAIN ANALYZE (r35)
34. 서브쿼리(FROM, 비상관·상관), CTE(WITH, WITH RECURSIVE), UNION [ALL] (r35)
35. COPY FROM STDIN / TO STDOUT (text, CSV), 서버 파일 COPY (r36)
36. 클라이언트 포트 TLS(rustls), access.conf ssl/nossl, pg_stat_ssl, SCRAM-SHA-256-PLUS (r36)
37. SAVEPOINT / RELEASE / ROLLBACK TO (보상 undo, r37)
38. rewind: 갈라진 노드를 바뀐 페이지만 복사해 대기 사본으로 (PG pg_rewind, r38)
</tasks>

<rust_guidelines>
- unsafe는 버퍼 풀처럼 꼭 필요한 곳에만 쓰고 안전한 API로 감싼다. unsafe 블록마다 SAFETY 주석을 단다.
- 에러는 thiserror로 타입을 정의하고, 라이브러리 코드에서 unwrap/expect로 패닉내지 않는다.
- 모듈 경계: storage / buffer / access(heap, btree) / wal / txn / lock / catalog / sql / constraint / vacuum / stats / server / replication / backup / cluster(fencing, witness).
</rust_guidelines>

<how_to_work_with_me>
- 새 모듈을 구현하기 전에 설계(자료구조, 레이아웃, 핵심 트레이드오프)를 먼저 짧게 설명하고 내 동의를 받은 뒤 코드를 작성한다.
- PostgreSQL이나 Oracle의 해당 구현과 비교해 설명하고, 다르게 가는 경우 이유를 밝힌다.
- 컴파일되고 테스트 가능한 작은 단위로 진행한다.
- 답변은 한국어로, 코드 식별자와 주석은 영어로 작성한다.
</how_to_work_with_me>
