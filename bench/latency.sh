#!/usr/bin/env bash
# Latency distribution: every transaction of pgbench runs (TPC-B-like and
# point SELECT), the systems taking turns so that a slow minute of the
# machine hits both. Writes $RESULTS/latency.csv: percentiles over the
# transactions of all rounds, and each round's TPS.
#   SCALE=10 CLIENTS=2 SECS=10 ROUNDS=3 CPUS=0,1 bench/latency.sh
source "$(dirname "$0")/lib.sh"

SCALE=${SCALE:-10}
CLIENTS=${CLIENTS:-2}
SECS=${SECS:-10}
ROUNDS=${ROUNDS:-3}
SCRIPTS=${SCRIPTS:-"tpcb select"}
SYSTEMS=${SYSTEMS:-"tidemark pg"}
CSV=$RESULTS/latency${TAG:+-$TAG}.csv
# Servers and pgbench on these CPUs only (default: all).
[ -z "${CPUS:-}" ] || taskset -cp "$CPUS" $$ >/dev/null

dir_of() { echo "$WORK/lat-$1"; }
start() { if [ "$1" = tidemark ]; then start_tm "$(dir_of "$1")"; else start_pg "$(dir_of "$1")"; fi; }

LOGS=$WORK/lat-logs
rm -rf "$LOGS"; mkdir -p "$LOGS"
for sys in $SYSTEMS; do
    rm -rf "$(dir_of "$sys")"; mkdir -p "$(dir_of "$sys")"
    start "$sys"
    psql_to "$sys" -c "$SCHEMA"
    load_sql "$SCALE" | psql_to "$sys" >/dev/null
    stop "$sys" "$(dir_of "$sys")"
done

for round in $(seq "$ROUNDS"); do
    for sys in $SYSTEMS; do
        start "$sys"
        for script in $SCRIPTS; do
            "$PGBIN/pgbench" -n -h 127.0.0.1 -p "$(port_of "$sys")" -U "$USER_NAME" -s "$SCALE" \
                -f "$ROOT/bench/$script.sql" -c "$CLIENTS" -j "$CLIENTS" -T "$SECS" \
                -l --log-prefix="$LOGS/$sys.$script.$round" "$(db_of "$sys")" >"$LOGS/out" 2>&1 \
                || { cat "$LOGS/out" >&2; exit 1; }
            tps=$(sed -n 's/^tps = \([0-9.]*\).*/\1/p' "$LOGS/out")
            log "round $round $sys $script: $tps tps"
            echo "$tps" >>"$LOGS/$sys.$script.tps"
        done
        stop "$sys" "$(dir_of "$sys")"
    done
done

echo "system,scale,script,clients,transactions,p50_ms,p95_ms,p99_ms,p999_ms,max_ms,tps_per_round" >"$CSV"
for script in $SCRIPTS; do
    for sys in $SYSTEMS; do
        # Field 3 of a pgbench log line is the latency in microseconds.
        cat "$LOGS/$sys.$script".[0-9]* | awk '{ print $3 }' | sort -n | awk -v head="$sys,$SCALE,$script,$CLIENTS" \
            -v tps="$(paste -sd' ' "$LOGS/$sys.$script.tps")" '
            { v[NR] = $1 }
            function p(q,  i) { i = int(NR * q); if (i < 1) i = 1; return v[i] / 1000 }
            END { printf "%s,%d,%.3f,%.3f,%.3f,%.3f,%.3f,%s\n", head, NR, p(.5), p(.95), p(.99), p(.999), v[NR] / 1000, tps }' >>"$CSV"
    done
done
for sys in $SYSTEMS; do rm -rf "$(dir_of "$sys")"; done
rm -rf "$LOGS"
cat "$CSV"
