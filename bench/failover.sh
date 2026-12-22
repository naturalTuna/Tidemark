#!/usr/bin/env bash
# Failover RTO: a primary under TPC-B load is killed (kill -9); the time
# from the kill until the standby commits a write. Replication is
# synchronous on both systems (Tidemark's default replication_mode = sync;
# PostgreSQL synchronous_standby_names = '*').
#   tm-manual   tidemark promote on the standby right after the kill
#   pg-manual   pg_ctl promote on the standby right after the kill
#   tm-auto     the witness promotes the standby (lease_time, lease_margin)
# Detection is not part of the manual cases (an operator or a tool such
# as Patroni adds it). Writes $RESULTS/failover.csv.
#   SCENARIOS="tm-manual pg-manual tm-auto" ROUNDS=3 LEASE=2s MARGIN=200ms bench/failover.sh
# KEEP=1 keeps the last round's data directories and logs ($WORK/fo-tm, $WORK/fo-pg).
source "$(dirname "$0")/lib.sh"

SCENARIOS=${SCENARIOS:-"tm-manual pg-manual tm-auto"}
ROUNDS=${ROUNDS:-3}
SCALE=${SCALE:-1}
LOAD_SECS=${LOAD_SECS:-5}
LEASE=${LEASE:-2s}
MARGIN=${MARGIN:-200ms}
CSV=$RESULTS/failover${TAG:+-$TAG}.csv
A_PORT=55611 A_REPL=55612 B_PORT=55613 B_REPL=55614 W_PORT=55615

now() { date +%s.%N; }

# write_ok <port> <db>: one committed write.
write_ok() {
    "$PGBIN/psql" -X -q -h 127.0.0.1 -p "$1" -U "$USER_NAME" -d "$2" \
        -c "INSERT INTO pgbench_history (tid, bid, aid, delta) VALUES (0, 0, 0, 0)" >/dev/null 2>&1
}

# until_write <port> <db>: polls every 20ms; prints nothing, returns when a write commits.
until_write() {
    local i
    for i in $(seq 1 3000); do write_ok "$1" "$2" && return 0; sleep 0.02; done
    log "no write on port $1"; return 1
}

load_on() { # load_on <port> <db>: TPC-B in the background
    "$PGBIN/pgbench" -n -h 127.0.0.1 -p "$1" -U "$USER_NAME" -s "$SCALE" \
        -f "$ROOT/bench/tpcb.sql" -c 4 -j 4 -T 600 "$2" >/dev/null 2>&1 &
    echo $!
}

tm_opts() { # tm_opts <name> <repl port> <peer repl port> <secret> <backup dir> [witness]
    echo "-c cluster_name=$1 -c replication_secret_file=$4 -c max_wal_senders=2"
    echo "-c replication_port=$2 -c primary_address=127.0.0.1:$3 -c wal_retrieve_retry_interval=100ms"
    echo "-c backup_directory=$5"
    [ -n "${6:-}" ] && echo "-c witness_address=127.0.0.1:$6"
    true
}

tm_server() { # tm_server <dir> <port> <opts...>: start in the background, pid in <dir>.pid
    local dir=$1 port=$2; shift 2
    "$TIDEMARK" server -D "$dir" -c port="$port" -c listen_addresses=127.0.0.1 "$@" \
        >>"$dir.log" 2>&1 &
    echo $! >"$dir.pid"
}

wait_log() { # wait_log <file> <text>
    local i
    for i in $(seq 1 1500); do grep -q "$2" "$1" 2>/dev/null && return 0; sleep 0.02; done
    log "no '$2' in $1"; return 1
}

tm_round() { # tm_round <manual|auto>: prints the RTO in seconds
    local kind=$1 w="" t=$WORK/fo-tm
    rm -rf "$t"; mkdir -p "$t/bk"
    head -c 32 /dev/urandom | base64 >"$t/secret"; chmod 600 "$t/secret"
    if [ "$kind" = auto ]; then
        mkdir -p "$t/witness"; cp "$t/secret" "$t/witness/secret"
        "$TIDEMARK" witness -D "$t/witness" -c port=$W_PORT -c listen_addresses=127.0.0.1 \
            -c secret_file=secret -c lease_time="$LEASE" -c lease_margin="$MARGIN" >>"$t/witness.log" 2>&1 &
        echo $! >"$t/witness.pid"
        w=$W_PORT
    fi
    "$TIDEMARK" initdb -D "$t/a" >/dev/null
    # shellcheck disable=SC2046
    tm_server "$t/a" $A_PORT $(tm_opts a $A_REPL $B_REPL "$t/secret" "$t/bk" $w)
    wait_ready $A_PORT
    "$PGBIN/psql" -X -q -h 127.0.0.1 -p $A_PORT -U "$USER_NAME" -d tidemark -c "$SCHEMA"
    load_sql "$SCALE" | "$PGBIN/psql" -X -q -h 127.0.0.1 -p $A_PORT -U "$USER_NAME" -d tidemark >/dev/null
    "$PGBIN/psql" -X -q -h 127.0.0.1 -p $A_PORT -U "$USER_NAME" -d tidemark \
        -c "SELECT label FROM tidemark_base_backup('sb')" >/dev/null
    "$TIDEMARK" restore -B "$t/bk/sb" -D "$t/b" --standby >/dev/null
    # shellcheck disable=SC2046
    tm_server "$t/b" $B_PORT $(tm_opts b $B_REPL $A_REPL "$t/secret" "$t/bk" $w)
    wait_log "$t/a.log" 'standby "b" has caught up'
    local lp; lp=$(load_on $A_PORT tidemark)
    sleep "$LOAD_SECS"
    local k; k=$(now)
    kill -9 "$(cat "$t/a.pid")"
    [ "$kind" = manual ] && "$TIDEMARK" promote -D "$t/b" >/dev/null
    until_write $B_PORT tidemark
    local rto; rto=$(echo "$(now) - $k" | bc)
    kill "$lp" 2>/dev/null || true; wait "$lp" 2>/dev/null || true
    kill -TERM "$(cat "$t/b.pid")"; [ -f "$t/witness.pid" ] && kill -TERM "$(cat "$t/witness.pid")"
    wait 2>/dev/null || true
    echo "$rto"
}

pg_round() { # prints the RTO in seconds
    local t=$WORK/fo-pg
    rm -rf "$t"; mkdir -p "$t"
    "$PGBIN/initdb" -D "$t/a" -U "$USER_NAME" -A trust --locale=C -E UTF8 >/dev/null
    PG_PORT=$A_PORT pg_conf >>"$t/a/postgresql.conf"
    "$PGBIN/pg_ctl" -D "$t/a" -l "$t/a.log" -W start >/dev/null; wait_ready $A_PORT
    "$PGBIN/psql" -X -q -h 127.0.0.1 -p $A_PORT -U "$USER_NAME" -d postgres -c "$SCHEMA"
    load_sql "$SCALE" | "$PGBIN/psql" -X -q -h 127.0.0.1 -p $A_PORT -U "$USER_NAME" -d postgres >/dev/null
    "$PGBIN/pg_basebackup" -h 127.0.0.1 -p $A_PORT -U "$USER_NAME" -D "$t/b" -R -X stream -c fast
    printf "port = %s\nsynchronous_standby_names = ''\n" $B_PORT >>"$t/b/postgresql.conf"
    "$PGBIN/pg_ctl" -D "$t/b" -l "$t/b.log" -W start >/dev/null; wait_ready $B_PORT
    # Synchronous only once the standby is there (else every commit waits).
    echo "synchronous_standby_names = '*'" >>"$t/a/postgresql.conf"
    "$PGBIN/pg_ctl" -D "$t/a" reload >/dev/null
    local i
    for i in $(seq 1 500); do
        [ "$("$PGBIN/psql" -X -At -h 127.0.0.1 -p $A_PORT -U "$USER_NAME" -d postgres \
            -c "SELECT count(*) FROM pg_stat_replication WHERE sync_state = 'sync'")" = 1 ] && break
        sleep 0.02
    done
    local lp; lp=$(load_on $A_PORT postgres)
    sleep "$LOAD_SECS"
    local k pm; pm=$(head -n 1 "$t/a/postmaster.pid"); k=$(now)
    kill -9 "$pm" $(pgrep -P "$pm") 2>/dev/null || true
    "$PGBIN/pg_ctl" -D "$t/b" promote >/dev/null
    until_write $B_PORT postgres
    local rto; rto=$(echo "$(now) - $k" | bc)
    kill "$lp" 2>/dev/null || true; wait "$lp" 2>/dev/null || true
    "$PGBIN/pg_ctl" -D "$t/b" -m fast -w stop >/dev/null
    echo "$rto"
}

echo "scenario,round,rto_s,lease,margin" >"$CSV"
for sc in $SCENARIOS; do
    for round in $(seq 1 "$ROUNDS"); do
        case $sc in
            tm-manual) r=$(tm_round manual) ;;
            tm-auto) r=$(tm_round auto) ;;
            pg-manual) r=$(pg_round) ;;
        esac
        log "$sc round $round: RTO ${r}s"
        echo "$sc,$round,$r,$LEASE,$MARGIN" >>"$CSV"
    done
done
[ -n "${KEEP:-}" ] || rm -rf "$WORK/fo-tm" "$WORK/fo-pg"
log "results in $CSV"
