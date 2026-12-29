#!/usr/bin/env bash
# ORDER BY ... LIMIT, min() and max(): latency of single queries on
# PostgreSQL and on one or more Tidemark binaries. Writes
# $RESULTS/order.csv.
#   TIDEMARKS="old=/path/a new=/path/b" ROWS=200000 SECS=3 CPUS=0,1 bench/order.sh
source "$(dirname "$0")/lib.sh"

TIDEMARKS=${TIDEMARKS:-"tidemark=$TIDEMARK"}
ROWS=${ROWS:-200000}
SECS=${SECS:-3}
CSV=$RESULTS/order${TAG:+-$TAG}.csv
[ -z "${CPUS:-}" ] || taskset -cp "$CPUS" $$ >/dev/null

Q=$WORK/order-queries
rm -rf "$Q"; mkdir -p "$Q"
echo 'SELECT * FROM item ORDER BY id DESC LIMIT 20;' >"$Q/1-newest-20"
printf '%s\n%s\n' '\set c random(1, 100)' \
    'SELECT * FROM item WHERE cat = :c ORDER BY at DESC LIMIT 20;' >"$Q/2-newest-20-of-a-category"
echo 'SELECT * FROM item ORDER BY id LIMIT 20 OFFSET 10000;' >"$Q/3-page-at-10000"
echo 'SELECT * FROM item ORDER BY price LIMIT 20;' >"$Q/4-no-index-top-20"
echo 'SELECT min(id), max(id) FROM item;' >"$Q/5-min-max"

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
    echo "CREATE INDEX item_cat_at ON item (cat, at DESC);"
}

echo "system,query,transactions,latency_ms" >"$CSV"
measure() { # <system> <label>
    local f out
    for f in "$Q"/*; do
        out=$("$PGBIN/pgbench" -n -h 127.0.0.1 -p "$(port_of "$1")" -U "$USER_NAME" -f "$f" -c 1 \
            -T "$SECS" "$(db_of "$1")" 2>&1) || { echo "$out" >&2; return 1; }
        echo "$2,$(basename "$f"),$(sed -n 's/^number of transactions actually processed: \([0-9]*\).*/\1/p' <<<"$out"),$(sed -n 's/^latency average = \([0-9.]*\) ms/\1/p' <<<"$out")" | tee -a "$CSV"
    done
}

for t in pg $TIDEMARKS; do
    sys=tidemark
    [ "$t" != pg ] || sys=pg
    dir=$WORK/order-${t%%=*}
    rm -rf "$dir"; mkdir -p "$dir"
    if [ $sys = pg ]; then start_pg "$dir"; else TIDEMARK=${t#*=}; start_tm "$dir"; fi
    load | psql_to $sys >/dev/null
    measure $sys "${t%%=*}"
    stop $sys "$dir"
    rm -rf "$dir"
done
rm -rf "$Q"
