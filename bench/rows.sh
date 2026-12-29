#!/usr/bin/env bash
# Queries that go through many rows: latency of single queries on
# PostgreSQL (as configured, and without parallel query: "pg-serial") and on
# one or more Tidemark binaries, 1 client. Writes $RESULTS/rows.csv.
#   TIDEMARKS="old=/path/a new=/path/b" ROWS=200000 SECS=3 CPUS=0,1 bench/rows.sh
# KEEP=1 leaves the last server running (for perf) until Enter is pressed.
source "$(dirname "$0")/lib.sh"

TIDEMARKS=${TIDEMARKS-"tidemark=$TIDEMARK"}
PGS=${PGS-"pg pg-serial"}
ROWS=${ROWS:-200000}
SECS=${SECS:-3}
ONLY=${ONLY:-}
CSV=$RESULTS/rows${TAG:+-$TAG}.csv
[ -z "${CPUS:-}" ] || taskset -cp "$CPUS" $$ >/dev/null

Q=$WORK/rows-queries
rm -rf "$Q"; mkdir -p "$Q"
echo 'SELECT count(*) FROM item;' >"$Q/01-count"
echo 'SELECT sum(price) FROM item;' >"$Q/02-sum"
echo 'SELECT id, note FROM item WHERE price = 5;' >"$Q/03-filter-few"
echo "SELECT count(*) FROM item WHERE price < 500000 AND at >= '2026-01-02';" >"$Q/04-filter-half"
echo 'SELECT cat, count(*), sum(price) FROM item GROUP BY cat;' >"$Q/05-group"
echo 'SELECT * FROM item ORDER BY price LIMIT 20;' >"$Q/06-top-20"
echo 'SELECT count(*) FROM item a JOIN item b ON a.id = b.price;' >"$Q/07-hash-join"
echo 'SELECT * FROM item ORDER BY id LIMIT 20 OFFSET 10000;' >"$Q/08-index-10000"
echo 'SELECT sum(price) FROM item WHERE id BETWEEN 5001 AND 15000;' >"$Q/09-index-range-sum"
echo 'SELECT * FROM item WHERE id <= 10000;' >"$Q/10-send-10000"
echo "SELECT count(*) FROM item WHERE note LIKE '%xyz%';" >"$Q/11-like"
echo 'SELECT avg(price), max(note) FROM item;' >"$Q/12-avg-max-text"
echo 'SELECT count(*) FROM (SELECT DISTINCT price FROM item) d;' >"$Q/13-distinct"
echo 'SELECT price FROM item ORDER BY price OFFSET 199990;' >"$Q/14-sort-all"

load() {
    echo "CREATE TABLE item (id int PRIMARY KEY, cat int, at timestamp, price int, note varchar(60));"
    awk -v n="$ROWS" 'BEGIN {
        for (a = 1; a <= n; a += 1000) {
            s = "INSERT INTO item VALUES "
            for (i = a; i < a + 1000 && i <= n; i++)
                s = s (i > a ? "," : "") "(" i "," (i * 7919) % 100 + 1 ",'"'"'" sprintf("2026-%02d-%02d %02d:%02d:%02d", int(i / 2419200) + 1, int(i / 86400) % 28 + 1, int(i / 3600) % 24, int(i / 60) % 60, i % 60) "'"'"'," (i * 104729) % 1000003 ",'"'"'a note of a usual length for item'"'"')"
            print s ";"
        }
    }'
}

echo "system,query,transactions,latency_ms" >"$CSV"
measure() { # <system> <label>
    local f out
    for f in "$Q"/${ONLY}*; do
        out=$("$PGBIN/pgbench" -n -h 127.0.0.1 -p "$(port_of "$1")" -U "$USER_NAME" -f "$f" -c 1 \
            -T "$SECS" "$(db_of "$1")" 2>&1) || { echo "$out" >&2; return 1; }
        echo "$2,$(basename "$f"),$(sed -n 's/^number of transactions actually processed: \([0-9]*\).*/\1/p' <<<"$out"),$(sed -n 's/^latency average = \([0-9.]*\) ms/\1/p' <<<"$out")" | tee -a "$CSV"
    done
}

if [ -n "$PGS" ]; then
    dir=$WORK/rows-pg
    rm -rf "$dir"; mkdir -p "$dir"
    start_pg "$dir"
    load | psql_to pg >/dev/null
    psql_to pg -c 'VACUUM ANALYZE item'
    for p in $PGS; do
        if [ "$p" = pg-serial ]; then export PGOPTIONS="-c max_parallel_workers_per_gather=0"; fi
        measure pg "$p"
        unset PGOPTIONS
    done
    stop pg "$dir"; rm -rf "$dir"
fi
for t in $TIDEMARKS; do
    dir=$WORK/rows-${t%%=*}
    rm -rf "$dir"; mkdir -p "$dir"
    TIDEMARK=${t#*=}; start_tm "$dir"
    load | psql_to tidemark >/dev/null
    psql_to tidemark -c 'VACUUM item'
    measure tidemark "${t%%=*}"
    if [ -n "${KEEP:-}" ]; then log "server pid $(cat "$dir/pid")"; read -r _; fi
    stop tidemark "$dir"; rm -rf "$dir"
done
rm -rf "$Q"
