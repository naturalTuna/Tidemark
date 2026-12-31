#!/usr/bin/env bash
# Ordinary indexes whose keys have many rows: size when built and when
# filled by inserts, and the time of builds, inserts, searches and VACUUM.
#
#   TIDEMARKS="old=... new=..." PG=0 CPUS=0,1 bench/dups.sh
source "$(dirname "$0")/lib.sh"

TIDEMARKS=${TIDEMARKS-"tidemark=$TIDEMARK"}
PG=${PG:-1}
ROWS=${ROWS:-200000}
CSV=$RESULTS/dups${TAG:+-$TAG}.csv
[ -z "${CPUS:-}" ] || taskset -cp "$CPUS" $$ >/dev/null

sql() { psql_to "$sys" -qAt -c "$1"; }
out() { echo "$label,$1,$2" >>"$CSV"; }
# The median of five runs, or of one for what changes the table.
ms() { # <name> <runs> <sql>
    out "$1" "$({ echo 'SELECT 1;'; echo '\timing on'; for _ in $(seq "$2"); do echo "$3;"; done; } |
        psql_to "$sys" -At | sed -n 's/^Time: \([0-9.]*\) ms.*/\1/p' | sort -n | sed -n "$((($2 + 1) / 2))p")"
}
size() { out "$1" "$(sql "SELECT pg_relation_size('$2'::regclass) / 1024")"; }

# kind: 10 values. cust: about 20 rows each, scattered. id: distinct.
row="n, n * 7919 % 10, (n * 104729::bigint % 1000003 % $((ROWS / 20)))::int"
singles=$(python3 -c "
print('BEGIN;')
for n in range(2000): print(f'INSERT INTO t VALUES ({n}, {n * 7919 % 10}, {n * 104729 % 1000003 % 10000});')
print('COMMIT;')")
measure() { # <system> <label>
    sys=$1 label=$2
    sql "CREATE TABLE t (id int, kind int, cust int)"
    sql "CREATE INDEX t_kind ON t (kind)"
    sql "CREATE INDEX t_cust ON t (cust)"
    ms "insert $ROWS rows, two indexes: ms" 1 "INSERT INTO t SELECT $row FROM generate_series(1, $ROWS) n"
    size "kind, filled: kB" t_kind
    size "cust, filled: kB" t_cust
    sql "DROP INDEX t_kind"
    sql "DROP INDEX t_cust"
    ms "build kind: ms" 1 "CREATE INDEX t_kind ON t (kind)"
    ms "build cust: ms" 1 "CREATE INDEX t_cust ON t (cust)"
    ms "build id: ms" 1 "CREATE INDEX t_id ON t (id)"
    for i in kind cust id; do size "$i, built: kB" "t_$i"; done
    sql "VACUUM t"
    ms "count of a kind (10%): ms" 5 "SELECT count(id) FROM t WHERE kind = 3"
    ms "rows of 100 customers: ms" 5 "SELECT count(id) FROM t WHERE cust IN ($(seq -s, 100 7 793))"
    # Rows into the middle of the lists.
    sql "DELETE FROM t WHERE id % 10 = 0"
    ms "vacuum after 10% deleted: ms" 1 "VACUUM t"
    ms "insert 10% into the gaps: ms" 1 "INSERT INTO t SELECT $row FROM generate_series(1, $((ROWS / 10))) n"
    # In one transaction, so that it is not the disk that is measured.
    local t; t=$(date +%s%N)
    psql_to "$sys" >/dev/null <<<"$singles"
    out "2000 inserts of one row: ms" $((($(date +%s%N) - t) / 1000000))
}

echo "system,what,value" >"$CSV"
for t in $TIDEMARKS; do
    TIDEMARK=${t#*=} dir=$WORK/dups-${t%%=*}
    rm -rf "$dir"; mkdir -p "$dir"
    start_tm "$dir"
    measure tidemark "${t%%=*}"
    stop tidemark "$dir"; rm -rf "$dir"
done
if [ "$PG" = 1 ]; then
    dir=$WORK/dups-pg
    rm -rf "$dir"; mkdir -p "$dir"
    start_pg "$dir"
    measure pg pg
    stop pg "$dir"; rm -rf "$dir"
fi
awk -F, 'NR > 1 { w = $2; for (i = 3; i < NF; i++) w = w "," $i; if (!($1 in c)) { c[$1]; s[++k] = $1 } if (!(w in d)) { d[w]; o[++n] = w } v[w "|" $1] = $NF }
    END { printf "%-44s", ""; for (j = 1; j <= k; j++) printf "%12s", s[j]; print ""
          for (i = 1; i <= n; i++) { printf "%-44s", o[i]; for (j = 1; j <= k; j++) printf "%12s", v[o[i] "|" s[j]]; print "" } }' "$CSV"
