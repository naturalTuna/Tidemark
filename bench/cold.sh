#!/usr/bin/env bash
# Whole-table reads right after a restart: nothing in shared buffers.
# PostgreSQL also reads through the OS page cache, which survives a restart
# of the server: "pg" has it dropped for its data files (posix_fadvise),
# "pg-oscache" keeps it. One client, no parallel query, a restart before
# every query. Writes $RESULTS/cold.csv.
#   TIDEMARKS="old=/path/a new=/path/b" ROWS=300000 RUNS=3 CPUS=0,1 bench/cold.sh
source "$(dirname "$0")/lib.sh"

TIDEMARKS=${TIDEMARKS-"tidemark=$TIDEMARK"}
PGS=${PGS-"pg pg-oscache"}
ROWS=${ROWS:-300000}
RUNS=${RUNS:-3}
CSV=$RESULTS/cold${TAG:+-$TAG}.csv
[ -z "${CPUS:-}" ] || taskset -cp "$CPUS" $$ >/dev/null

QUERIES=(
    "count|SELECT count(*) FROM item"
    "sum|SELECT sum(price) FROM item"
    "limit-10|SELECT * FROM item LIMIT 10"
    "vacuum|VACUUM item"
    "create-index|CREATE INDEX item_price ON item (price)"
)

load() {
    echo "CREATE TABLE item (id int PRIMARY KEY, price int, note varchar(120));"
    awk -v n="$ROWS" 'BEGIN {
        for (a = 1; a <= n; a += 1000) {
            s = "INSERT INTO item VALUES "
            for (i = a; i < a + 1000 && i <= n; i++)
                s = s (i > a ? "," : "") "(" i "," (i * 104729) % 1000003 ",'"'"'a note long enough that a page holds about sixty rows, as in many tables'"'"')"
            print s ";"
        }
    }'
}

drop_os_cache() {
    sync
    python3 - "$1" <<'PY'
import os, sys
for d, _, names in os.walk(sys.argv[1]):
    for n in names:
        fd = os.open(os.path.join(d, n), os.O_RDONLY)
        os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_DONTNEED)
        os.close(fd)
PY
}

echo "system,query,run,ms" >"$CSV"
measure() { # <system> <label> <dir>
    local q r ms
    for r in $(seq "$RUNS"); do
        for q in "${QUERIES[@]}"; do
            stop "$1" "$3"
            [ "$2" != pg ] || drop_os_cache "$3/data"
            "start_$([ "$1" = pg ] && echo pg || echo tm)" "$3"
            # The first statement of the session loads catalogs.
            ms=$(psql_to "$1" -At -c 'SELECT 1' -c '\timing on' -c "${q#*|}" |
                sed -n 's/^Time: \([0-9.]*\) ms.*/\1/p')
            echo "$2,${q%%|*},$r,$ms" | tee -a "$CSV"
        done
        psql_to "$1" -c 'DROP INDEX item_price'
    done
}

if [ -n "$PGS" ]; then
    dir=$WORK/cold-pg
    rm -rf "$dir"; mkdir -p "$dir"
    export PGOPTIONS="-c max_parallel_workers_per_gather=0 -c max_parallel_maintenance_workers=0"
    start_pg "$dir"
    load | psql_to pg >/dev/null
    psql_to pg -c 'VACUUM ANALYZE item'
    for p in $PGS; do measure pg "$p" "$dir"; done
    unset PGOPTIONS
    stop pg "$dir"; rm -rf "$dir"
fi
for t in $TIDEMARKS; do
    dir=$WORK/cold-${t%%=*}
    rm -rf "$dir"; mkdir -p "$dir"
    TIDEMARK=${t#*=}; start_tm "$dir"
    load | psql_to tidemark >/dev/null
    psql_to tidemark -c 'VACUUM item'
    log "table: $(psql_to tidemark -At -c "SELECT pg_relation_size('item')" 2>/dev/null || echo ?) bytes"
    measure tidemark "${t%%=*}" "$dir"
    stop tidemark "$dir"; rm -rf "$dir"
done
