# Shared helpers for the comparison benchmarks (DESIGN tasks 29).
# Sourced by the bench/*.sh scripts; see bench/README.md.

set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
PGBIN=${PGBIN:-$HOME/pg18/bin}
TIDEMARK=${TIDEMARK:-$ROOT/target/release/tidemark}
# Data directories: an O_DIRECT-capable file system (not tmpfs).
WORK=${WORK:-$ROOT/target/bench}
RESULTS=${RESULTS:-$ROOT/bench/results}
TM_PORT=${TM_PORT:-55601}
PG_PORT=${PG_PORT:-55602}
USER_NAME=${USER_NAME:-$(id -un)}

mkdir -p "$WORK" "$RESULTS"

# Servers this script started ("tidemark <dir>" or "pg <dir>"): stopped
# on exit, also after a failure.
STARTED=()
cleanup() {
    local e sys dir
    for e in "${STARTED[@]}"; do
        sys=${e%% *}; dir=${e#* }
        case $sys in
            tidemark) [ -f "$dir/pid" ] && kill -9 "$(cat "$dir/pid")" 2>/dev/null ;;
            pg) [ -f "$dir/data/postmaster.pid" ] && "$PGBIN/pg_ctl" -D "$dir/data" -m immediate stop >/dev/null 2>&1 ;;
        esac
    done
    return 0
}
trap cleanup EXIT
trap 'echo "failed at ${BASH_SOURCE[0]}:$LINENO: $BASH_COMMAND" >&2' ERR

log() { echo "[$(date +%H:%M:%S)] $*" >&2; }

# The settings both servers share (Tidemark's defaults; PostgreSQL is set
# to match): 128MB buffers, synchronous commit with fsync, full-page
# writes, checkpoints every 5min or 256MB of WAL, autovacuum on.
pg_conf() {
    cat <<CONF
port = $PG_PORT
listen_addresses = '127.0.0.1'
shared_buffers = 128MB
max_connections = 100
fsync = on
synchronous_commit = on
full_page_writes = on
wal_level = replica
max_wal_size = 256MB
checkpoint_timeout = 5min
autovacuum = on
CONF
}

# start_tm <dir> [extra -c options...]: initdb if needed and start.
start_tm() {
    local dir=$1; shift
    [ -d "$dir/data" ] || "$TIDEMARK" initdb -D "$dir/data" >/dev/null
    "$TIDEMARK" server -D "$dir/data" -c port=$TM_PORT -c listen_addresses=127.0.0.1 "$@" \
        >>"$dir/server.log" 2>&1 &
    echo $! >"$dir/pid"
    STARTED+=("tidemark $dir")
    wait_ready "$TM_PORT"
}

start_pg() {
    local dir=$1
    if [ ! -d "$dir/data" ]; then
        "$PGBIN/initdb" -D "$dir/data" -U "$USER_NAME" -A trust --locale=C -E UTF8 >/dev/null
        pg_conf >>"$dir/data/postgresql.conf"
    fi
    "$PGBIN/pg_ctl" -D "$dir/data" -l "$dir/server.log" -W start >/dev/null
    STARTED+=("pg $dir")
    wait_ready "$PG_PORT"
}

# stop <system> <dir>: a clean stop (checkpoint).
stop() {
    local sys=$1 dir=$2
    case $sys in
        tidemark)
            kill -TERM "$(cat "$dir/pid")" 2>/dev/null || true
            while kill -0 "$(cat "$dir/pid")" 2>/dev/null; do sleep 0.1; done ;;
        pg) "$PGBIN/pg_ctl" -D "$dir/data" -m fast -w stop >/dev/null ;;
    esac
}

wait_ready() {
    local port=$1 i
    # Polled every 20ms for both systems (pg_ctl -w would poll every
    # 100ms for PostgreSQL only).
    for i in $(seq 1 3000); do
        "$PGBIN/pg_isready" -q -h 127.0.0.1 -p "$port" && return 0
        sleep 0.02
    done
    log "server on port $port did not start"; return 1
}

port_of() { case $1 in tidemark) echo "$TM_PORT" ;; pg) echo "$PG_PORT" ;; esac; }
db_of() { case $1 in tidemark) echo tidemark ;; pg) echo postgres ;; esac; }

psql_to() {
    local sys=$1; shift
    "$PGBIN/psql" -X -q -v ON_ERROR_STOP=1 -h 127.0.0.1 -p "$(port_of "$sys")" \
        -U "$USER_NAME" -d "$(db_of "$sys")" "$@"
}

# The pgbench schema with the types both support (varchar for char).
SCHEMA="
CREATE TABLE pgbench_branches (bid int PRIMARY KEY, bbalance int, filler varchar(88));
CREATE TABLE pgbench_tellers (tid int PRIMARY KEY, bid int, tbalance int, filler varchar(84));
CREATE TABLE pgbench_accounts (aid int PRIMARY KEY, bid int, abalance int, filler varchar(84));
CREATE TABLE pgbench_history (tid int, bid int, aid int, delta int, mtime timestamp, filler varchar(22));
"

# load_sql <scale>: INSERT statements of 1000 rows each (the same file
# loads both systems; pgbench -i needs COPY, which Tidemark lacks).
load_sql() {
    awk -v scale="$1" 'BEGIN {
        for (b = 1; b <= scale; b++) print "INSERT INTO pgbench_branches VALUES (" b ", 0, '"''"');"
        s = "INSERT INTO pgbench_tellers VALUES "
        for (t = 1; t <= 10 * scale; t++) s = s (t > 1 ? "," : "") "(" t "," int((t - 1) / 10) + 1 ",0,'"''"')"
        print s ";"
        n = 100000 * scale
        for (a = 1; a <= n; a += 1000) {
            s = "INSERT INTO pgbench_accounts VALUES "
            for (i = a; i < a + 1000 && i <= n; i++)
                s = s (i > a ? "," : "") "(" i "," int((i - 1) / 100000) + 1 ",0,'"''"')"
            print s ";"
        }
    }'
}

# pgbench_run <system> <script> <scale> <mode> <clients> <seconds>:
# prints "tps,latency_ms,failed".
pgbench_run() {
    local sys=$1 script=$2 scale=$3 mode=$4 clients=$5 secs=$6 out
    out=$("$PGBIN/pgbench" -n -h 127.0.0.1 -p "$(port_of "$sys")" -U "$USER_NAME" \
        -s "$scale" -M "$mode" -f "$ROOT/bench/$script.sql" -c "$clients" -j "$clients" \
        -T "$secs" "$(db_of "$sys")" 2>&1) || { log "pgbench failed: $out"; echo "0,0,error"; return; }
    local tps lat failed
    tps=$(sed -n 's/^tps = \([0-9.]*\).*/\1/p' <<<"$out")
    lat=$(sed -n 's/^latency average = \([0-9.]*\) ms/\1/p' <<<"$out")
    failed=$(sed -n 's/^number of failed transactions: \([0-9]*\).*/\1/p' <<<"$out")
    echo "${tps:-0},${lat:-0},${failed:-0}"
}

# lsn_bytes <X/Y>: an LSN as a byte position.
lsn_bytes() { local hi=${1%/*} lo=${1#*/}; echo $(( (16#$hi << 32) + 16#$lo )); }

# kill9 <system> <dir>: crash the server (PostgreSQL: the postmaster and
# its children, so that the restart does not wait for orphans).
kill9() {
    local sys=$1 dir=$2 pid
    case $sys in
        tidemark) pid=$(cat "$dir/pid") ;;
        pg) pid=$(head -n 1 "$dir/data/postmaster.pid") ;;
    esac
    local kids; kids=$(pgrep -P "$pid" || true)
    kill -9 "$pid" $kids 2>/dev/null || true
    while kill -0 "$pid" 2>/dev/null; do sleep 0.05; done
    for k in $kids; do while kill -0 "$k" 2>/dev/null; do sleep 0.05; done; done
}

# consistency <system>: "true,<history rows>" if the balances pgbench
# moves agree (every committed transaction changed one row of each table
# and inserted one history row), else "false,...". Separate queries:
# Tidemark has no scalar subqueries.
consistency() {
    local sys=$1 a t b h n
    a=$(psql_to "$sys" -At -c "SELECT coalesce(sum(abalance), 0) FROM pgbench_accounts")
    t=$(psql_to "$sys" -At -c "SELECT coalesce(sum(tbalance), 0) FROM pgbench_tellers")
    b=$(psql_to "$sys" -At -c "SELECT coalesce(sum(bbalance), 0) FROM pgbench_branches")
    h=$(psql_to "$sys" -At -c "SELECT coalesce(sum(delta), 0) FROM pgbench_history")
    n=$(psql_to "$sys" -At -c "SELECT count(*) FROM pgbench_history")
    if [ "$a" = "$h" ] && [ "$t" = "$h" ] && [ "$b" = "$h" ]; then echo "true,$n"; else echo "false,$n"; fi
}
