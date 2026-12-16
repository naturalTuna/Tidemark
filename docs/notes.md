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

### SSL/TLS (step 36, not yet in DESIGN.md)

Chosen by recommendation (2026-12-16); to move into DESIGN.md as the next
rN once reviewed. Changes DESIGN r15 "SSLRequest gets 'N'" when `ssl = on`.

- Library: rustls 0.23 with the aws-lc-rs provider (no OpenSSL link;
  rustls' default provider, builds with the host gcc for glibc and musl
  without cmake; ring is deprecated in rustls 0.23.48 for lacking the
  post-quantum X25519MLKEM768 key exchange, which aws-lc-rs offers first).
  Costs about a minute of clean build time. PEM files are read with
  rustls-pki-types. TLS 1.2 and 1.3, rustls' default cipher suites (AEAD
  only, no CBC, no RSA key exchange); PG with OpenSSL allows whatever its
  ssl_ciphers lets through.
- Scope: the client port only. The replication and witness ports keep
  their HMAC challenge (DESIGN r19) and stay plaintext: a limit to record.
- Settings (read at startup, no reload like the rest of tidemark.conf):
  `ssl = off|on` (default off), `ssl_cert_file` (default `server.crt`),
  `ssl_key_file` (default `server.key`), relative to the data directory,
  `ssl_min_protocol_version = TLSv1.2|TLSv1.3` (default TLSv1.2, as PG).
  The key file must have no group/other access (as the replication secret
  and PG's key check, except PG also allows 0640 owned by root). A missing
  or bad certificate or key with ssl = on refuses to start. A certificate
  chain in the cert file is sent whole.
- Negotiation: SSLRequest gets 'S' and the handshake follows, with `ssl =
  off` 'N' as before. Bytes already buffered after the SSLRequest refuse
  the connection (PG's check against buffer stuffing, CVE-2021-23214):
  they would be plaintext read as if they came through TLS. A second
  SSLRequest inside TLS is a protocol error. GSSENCRequest still gets
  'N'. PG 17's direct TLS (`sslnegotiation=direct`, ALPN `postgresql`) is
  left out for now.
- Access rules (unit 2): an optional fourth field `ssl` or `nossl`; a rule
  whose connection type does not match is skipped (PG's hostssl and
  hostnossl lines). With ssl = on the refusal ends `, SSL encryption` or
  `, no encryption` as PG words it. ssl rules with ssl = off only log a
  WARNING at startup (PG refuses to load such a pg_hba.conf line).
- `pg_stat_ssl` (unit 2): pid, ssl, version, cipher, bits, one row per
  session; no client certificate columns. Cipher names are IANA's (PG
  shows OpenSSL's names, which differ for TLS 1.2 suites).
- The connection reads and writes through `Stream` (plain `TcpStream` or
  `rustls::StreamOwned`); shutdown still wakes it by shutting down the
  read side of the socket underneath.
- Planned units: 1 TLS on the client port (settings, handshake, tests with
  a rustls client and with psql sslmode=require/verify-full); 2 access
  rules by connection type (an optional `ssl`/`nossl` column, PG's
  hostssl/hostnossl) and the TLS version and cipher per session in
  tm_stat_activity (PG: pg_stat_ssl); 3 SCRAM-SHA-256-PLUS with
  tls-server-end-point channel binding (done; the DESIGN change is r36).
- Channel binding (unit 3, DESIGN r36): the `tls-server-end-point` hash
  is computed at load from the first certificate's DER, reading the
  signatureAlgorithm OID with a small DER walk (no X.509 crate): RSA
  PKCS#1 and ECDSA with SHA-224/256/384/512, MD5 and SHA-1 mapped to
  SHA-256, DSA with SHA-224/256. RSA-PSS (hash in the parameters) and
  EdDSA get no -PLUS offer; PG offers it and fails during the exchange.
  rcgen's default key is ECDSA P-384, so the test CA signs with
  ecdsa-with-SHA384 and the binding hash is SHA-384. Errors are 08P01 as
  PG's (`SCRAM channel binding check failed`, `... negotiation error`,
  `malformed SCRAM message`, `unsupported SCRAM channel-binding type`),
  without PG's DETAIL lines (folded into the message). Not checked against
  libpq: ~/pg18 is built without OpenSSL.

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
