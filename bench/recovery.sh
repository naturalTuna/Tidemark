#!/usr/bin/env bash
# Crash recovery time: the same number of TPC-B transactions after a
# clean start (so all their WAL is after the last checkpoint: checkpoints
# are held off), then kill -9 and time the restart until the server takes
# connections. Checks the balances afterwards. Writes
# $RESULTS/recovery.csv.
#   SCALE=10 CLIENTS=4 TXNS=5000 ROUNDS=3 bench/recovery.sh
# WALSTATS=1 also writes the run's WAL by record type, read before the
# restart (tidemark walstats, pg_waldump --stats=record), to
# $RESULTS/walstats-<system>-<round>.txt. KEEP=1 keeps the data
# directories and server logs ($WORK/rec-<system>).
source "$(dirname "$0")/lib.sh"

SCALE=${SCALE:-10}
CLIENTS=${CLIENTS:-4}
TXNS=${TXNS:-5000}          # per client
ROUNDS=${ROUNDS:-3}
SYSTEMS=${SYSTEMS:-"tidemark pg"}
CSV=$RESULTS/recovery${TAG:+-$TAG}.csv
HOLD=(-c checkpoint_timeout=1h -c max_wal_size=4GB)

echo "system,round,txns,wal_bytes,recovery_s,mb_per_s,consistent,history_rows" >"$CSV"
for sys in $SYSTEMS; do
    dir=$WORK/rec-$sys
    rm -rf "$dir"; mkdir -p "$dir"
    if [ "$sys" = tidemark ]; then start_tm "$dir" "${HOLD[@]}"; else
        start_pg "$dir"
        printf 'checkpoint_timeout = 1h\nmax_wal_size = 4GB\n' >>"$dir/data/postgresql.conf"
        stop pg "$dir"; start_pg "$dir"
    fi
    psql_to "$sys" -c "$SCHEMA"
    load_sql "$SCALE" | psql_to "$sys" >/dev/null
    for round in $(seq 1 "$ROUNDS"); do
        # A clean restart checkpoints: the run's WAL is all to replay.
        stop "$sys" "$dir"
        if [ "$sys" = tidemark ]; then start_tm "$dir" "${HOLD[@]}"; else start_pg "$dir"; fi
        before=$(psql_to "$sys" -At -c "SELECT pg_current_wal_lsn()")
        "$PGBIN/pgbench" -n -h 127.0.0.1 -p "$(port_of "$sys")" -U "$USER_NAME" -s "$SCALE" \
            -f "$ROOT/bench/tpcb.sql" -c "$CLIENTS" -j "$CLIENTS" -t "$TXNS" "$(db_of "$sys")" >/dev/null 2>&1
        after=$(psql_to "$sys" -At -c "SELECT pg_current_wal_lsn()")
        wal=$(( $(lsn_bytes "$after") - $(lsn_bytes "$before") ))
        kill9 "$sys" "$dir"
        if [ -n "${WALSTATS:-}" ]; then
            out=$RESULTS/walstats${TAG:+-$TAG}-$sys-$round.txt
            if [ "$sys" = tidemark ]; then
                "$TIDEMARK" walstats -D "$dir/data" --start "$before" --end "$after" >"$out"
            else
                "$PGBIN/pg_waldump" --stats=record -p "$dir/data/pg_wal" -s "$before" -e "$after" >"$out"
            fi
        fi
        start=$(date +%s.%N)
        if [ "$sys" = tidemark ]; then start_tm "$dir" "${HOLD[@]}"; else start_pg "$dir"; fi
        secs=$(echo "$(date +%s.%N) - $start" | bc)
        rate=$(echo "scale=1; $wal / 1048576 / $secs" | bc)
        check=$(consistency "$sys")
        log "$sys round $round: ${wal} WAL bytes replayed in ${secs}s ($rate MB/s), consistent,rows=$check"
        echo "$sys,$round,$((CLIENTS * TXNS)),$wal,$secs,$rate,$check" >>"$CSV"
    done
    stop "$sys" "$dir"
    [ -n "${KEEP:-}" ] || rm -rf "$dir"
done
log "results in $CSV"
