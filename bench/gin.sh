#!/usr/bin/env bash
# Inverted indexes on jsonb and arrays, 1 client, on PostgreSQL and
# Tidemark: the time to build them, their size, the latency of searches with
# and without them, and of writes that maintain them. Writes
# $RESULTS/gin.csv. About a minute.
#   SECS=1 ROWS=50000 CPUS=0,1 bench/gin.sh
source "$(dirname "$0")/lib.sh"

SYSTEMS=${SYSTEMS:-"pg tidemark"}
SECS=${SECS:-1}
ROWS=${ROWS:-50000}
CSV=$RESULTS/gin${TAG:+-$TAG}.csv
[ -z "${CPUS:-}" ] || taskset -cp "$CPUS" $$ >/dev/null

Q=$WORK/gin-queries
rm -rf "$Q"; mkdir -p "$Q"
# A document of about 200 bytes: a unique id, a customer (1 of 5000), a
# status (1 of 4) and three tags of 200.
doc="jsonb_build_object('id', n, 'customer', n % 5000 * 7919 % 5000, 'status', (ARRAY['new','paid','sent','done'])[1 + n % 4], 'tags', jsonb_build_array('t' || n % 200, 't' || n * 31 % 200, 't' || n * 17 % 200), 'note', 'a note of a usual length for a document')"
row="n, 0, $doc, ARRAY[n % 200, n * 31 % 200, n * 17 % 200]"
q() { printf '%s\n' "$2" >"$Q/$1"; }
r() { echo "\\set $1 random(0, $2)"; }
where() { q "$1" "$2
SELECT count(*) FROM docs WHERE $3;"; }
where 1-unique "$(r x $((ROWS - 1)))" "d @> '{\"id\": :x}'"
where 2-customer-10-rows "$(r x 4999)" "d @> '{\"customer\": :x}'"
where 3-tag-1.5pct "$(r x 199)" "d @> '{\"tags\": [\"t:x\"]}'"
where 4-status-and-customer "$(r x 4999)" "d @> '{\"status\": \"paid\", \"customer\": :x}'"
where 5-two-tags "$(r x 199)" "d @> '{\"tags\": [\"t:x\", \"t7\"]}'"
where 6-status-25pct "" "d @> '{\"status\": \"paid\"}'"
where 7-key-everywhere "" "d ? 'status'"
where 8-array-overlap "$(r x 199)" "a && ARRAY[:x, 7]"
q 9-update-other-column "$(r x $((ROWS - 1)))
UPDATE docs SET n = n + 1 WHERE id = :x;"
q 10-update-document "$(r x $((ROWS - 1)))
UPDATE docs SET d = d || '{\"status\": \"back\"}' WHERE id = :x;"

ms() { echo $((($(date +%s%N) - $1) / 1000000)); }
out() { echo "$sys,$1,$2" >>"$CSV"; }
bench() {
    local o
    o=$("$PGBIN/pgbench" -n -h 127.0.0.1 -p "$(port_of "$sys")" -U "$USER_NAME" -f "$Q/$1" -c 1 -T "$SECS" "$(db_of "$sys")" 2>&1) || { echo "$o" >&2; exit 1; }
    out "$2" "$(sed -n 's/^latency average = \([0-9.]*\) ms/\1/p' <<<"$o")"
}
sql() { psql_to "$sys" -qAt -v ON_ERROR_STOP=1 -c "$1"; }
timed() { local t; t=$(date +%s%N); sql "$2" >/dev/null; out "$1" "$(ms "$t")"; }

echo "system,what,value" >"$CSV"
for sys in $SYSTEMS; do
    dir=$WORK/gin-$sys
    rm -rf "$dir"; mkdir -p "$dir"
    case $sys in tidemark) start_tm "$dir" ;; pg) start_pg "$dir" ;; esac
    sql "CREATE TABLE docs (id int PRIMARY KEY, n int, d jsonb, a int[])"
    timed load-ms "INSERT INTO docs SELECT $row FROM generate_series(0, $((ROWS - 1))) n"
    sql "VACUUM ANALYZE docs" >/dev/null 2>&1 || sql "VACUUM docs"
    for f in 1-unique 6-status-25pct 8-array-overlap; do bench "$f" "none: $f"; done
    for class in jsonb_ops jsonb_path_ops; do
        timed "$class: build-ms" "CREATE INDEX g ON docs USING gin (d $class)"
        out "$class: size-kB" "$(sql "SELECT pg_relation_size('g'::regclass) / 1024")"
        for f in $(cd "$Q"; ls | sort -n); do
            case $class/$f in */8-*) continue ;; jsonb_path_ops/7-*) continue ;; esac
            bench "$f" "$class: $f"
        done
        timed "$class: insert-5000-ms" "INSERT INTO docs SELECT $row FROM generate_series(1000000, 1004999) n"
        sql "DELETE FROM docs WHERE id >= 1000000; "
        timed "$class: vacuum-ms" "VACUUM docs"
        sql "DROP INDEX g"
    done
    timed "array: build-ms" "CREATE INDEX g ON docs USING gin (a)"
    out "array: size-kB" "$(sql "SELECT pg_relation_size('g'::regclass) / 1024")"
    bench 8-array-overlap "array: 8-array-overlap"
    stop "$sys" "$dir"
    rm -rf "$dir"
done
rm -rf "$Q"
awk -F, 'NR > 1 { v[$2 "," $1] = $3; if (!s[$2]++) o[++n] = $2 } END { printf "%-42s %10s %10s\n", "", "pg", "tidemark"; for (i = 1; i <= n; i++) printf "%-42s %10s %10s\n", o[i], v[o[i] ",pg"], v[o[i] ",tidemark"] }' "$CSV"
