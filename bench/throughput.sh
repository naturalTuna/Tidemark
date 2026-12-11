#!/usr/bin/env bash
# Throughput: pgbench TPC-B-like and point SELECT on Tidemark and
# PostgreSQL with matching settings. Writes $RESULTS/throughput.csv.
#   SCALES="1 10" CLIENTS="1 4 8" MODES="simple prepared" SECS=20 bench/throughput.sh
source "$(dirname "$0")/lib.sh"

SCALES=${SCALES:-"1 10"}
CLIENTS=${CLIENTS:-"1 4 8"}
MODES=${MODES:-"simple prepared"}
SCRIPTS=${SCRIPTS:-"tpcb select"}
SECS=${SECS:-20}
SYSTEMS=${SYSTEMS:-"tidemark pg"}
CSV=$RESULTS/throughput${TAG:+-$TAG}.csv

echo "system,scale,script,mode,clients,tps,latency_ms,failed,load_s" >"$CSV"
for scale in $SCALES; do
    for sys in $SYSTEMS; do
        dir=$WORK/tp-$sys-$scale
        rm -rf "$dir"; mkdir -p "$dir"
        if [ "$sys" = tidemark ]; then start_tm "$dir"; else start_pg "$dir"; fi
        psql_to "$sys" -c "$SCHEMA"
        start=$(date +%s.%N)
        load_sql "$scale" | psql_to "$sys" >/dev/null
        load=$(echo "$(date +%s.%N) - $start" | bc)
        log "$sys scale $scale loaded in ${load}s"
        for script in $SCRIPTS; do
            for mode in $MODES; do
                for c in $CLIENTS; do
                    r=$(pgbench_run "$sys" "$script" "$scale" "$mode" "$c" "$SECS")
                    log "$sys scale=$scale $script $mode c=$c -> $r"
                    echo "$sys,$scale,$script,$mode,$c,$r,$load" >>"$CSV"
                done
            done
        done
        stop "$sys" "$dir"
        rm -rf "$dir"
    done
done
log "results in $CSV"
