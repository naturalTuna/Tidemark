#!/usr/bin/env bash
# Unattended 4-vCPU run (after hours; see docs/notes.md "Overnight 4-vCPU
# run"). The dev VM froze once under full load, so every step has a time
# cap, results are appended and synced after each run, and a heartbeat
# file shows afterwards whether (and when) the machine stalled.
#
# Phases, most important first:
#   A  point SELECT, Tidemark and PostgreSQL alternating cell by cell,
#      ROUNDS rounds; tps plus CPU per query (server and whole machine)
#   P  perf profile of Tidemark under 4-client prepared point SELECT
#   B1 replication::attach future-read test in a loop, INSTANCES at once
#   B2 the full `cargo test` FULL_RUNS times (the condition of the
#      original 4-vCPU failures)
# CPU per query is read from /proc around each pgbench run (plus 0.5s for
# PostgreSQL to reap its backends), so it is for comparing the two
# systems, not an absolute cost. perf symbols stay in Rust v0 mangling.
#
#   OUT=bench/results/overnight-20261222 bench/overnight.sh
#   echo "timeout 150m $PWD/bench/overnight.sh" | at 17:00
export PATH=$HOME/.cargo/bin:/usr/local/bin:/usr/bin:/bin
source "$(dirname "$0")/lib.sh"
set +e # a failed run is recorded, not fatal

SCALES=${SCALES:-"1 10"}
CLIENTS=${CLIENTS:-"1 4 8"}
MODES=${MODES:-"simple prepared"}
ROUNDS=${ROUNDS:-3}
SECS=${SECS:-20}
COOL=${COOL:-3}
PERF_SECS=${PERF_SECS:-20}
B1_MINUTES=${B1_MINUTES:-20}
INSTANCES=${INSTANCES:-3}
FULL_RUNS=${FULL_RUNS:-2}
FULL_CAP=${FULL_CAP:-20m}
PHASES=${PHASES:-"A P B1 B2"}
OUT=${OUT:-$RESULTS/overnight-$(date +%Y%m%d)}
mkdir -p "$OUT/logs"

HB_PID=
B1_PIDS=()
overnight_cleanup() {
    local p
    for p in "${B1_PIDS[@]}" $HB_PID; do kill "$p" 2>/dev/null; done
    pkill -P $$ 2>/dev/null
    cleanup
    dmesg 2>&1 | tail -n 300 >"$OUT/dmesg-end.txt"
    echo "end $(date '+%F %T')" >>"$OUT/status.txt"
    sync
}
trap overnight_cleanup EXIT
trap 'exit 1' INT TERM

note() { log "$*"; echo "[$(date '+%F %T')] $*" >>"$OUT/status.txt"; sync; }

# Heartbeat: a line every 5s. A gap means the machine (or its timer)
# stalled; dmesg tells which.
( while :; do echo "$(date +%s) $(cut -d' ' -f1-3 /proc/loadavg)" >>"$OUT/heartbeat.txt"; sleep 5; done ) &
HB_PID=$!
dmesg 2>&1 | tail -n 300 >"$OUT/dmesg-start.txt"
note "start: phases=$PHASES commit=$(git -C "$ROOT" rev-parse --short HEAD) nproc=$(nproc)"

# Builds (two jobs: the build itself must not be the load).
cargo build --release --locked -j 2 --manifest-path "$ROOT/Cargo.toml" >"$OUT/logs/build.log" 2>&1 \
    || { note "release build failed"; exit 1; }

# busy_jiffies: non-idle CPU time of the whole machine (1/100 s).
busy_jiffies() { awk '/^cpu /{print $2+$3+$4+$7+$8}' /proc/stat; }
# server_jiffies <system>: the server's CPU, its threads and reaped
# children (PostgreSQL backends end with their connections and are
# reaped by the postmaster before this is read).
server_jiffies() {
    local pid
    case $1 in
        tidemark) pid=$(cat "$WORK/on-tidemark/pid") ;;
        pg) pid=$(head -n 1 "$WORK/on-pg/data/postmaster.pid") ;;
    esac
    awk '{print $14+$15+$16+$17}' "/proc/$pid/stat"
}

phase_a() {
    local csv=$OUT/select.csv scale round mode c sys r b0 b1 s0 s1 tps txns
    [ -f "$csv" ] || echo "round,system,scale,mode,clients,tps,latency_ms,failed,server_us_per_q,machine_us_per_q" >"$csv"
    for scale in $SCALES; do
        for sys in tidemark pg; do
            local dir=$WORK/on-$sys
            rm -rf "$dir"; mkdir -p "$dir"
            if [ $sys = tidemark ]; then start_tm "$dir"; else start_pg "$dir"; fi
            psql_to $sys -c "$SCHEMA" && load_sql "$scale" | psql_to $sys >/dev/null
            note "A: $sys scale $scale loaded"
        done
        for round in $(seq 1 "$ROUNDS"); do
            for mode in $MODES; do
                for c in $CLIENTS; do
                    # Alternate which system goes first.
                    local order="tidemark pg"
                    [ $((round % 2)) = 0 ] && order="pg tidemark"
                    for sys in $order; do
                        sleep "$COOL"
                        b0=$(busy_jiffies); s0=$(server_jiffies $sys)
                        r=$(timeout $((SECS + 60)) bash -c "source '$ROOT/bench/lib.sh'; trap - EXIT; pgbench_run $sys select $scale $mode $c $SECS")
                        [ -n "$r" ] || r="0,0,timeout"
                        sleep 0.5
                        b1=$(busy_jiffies); s1=$(server_jiffies $sys)
                        tps=${r%%,*}
                        txns=$(echo "$tps * $SECS" | bc)
                        local su=0 mu=0
                        if [ "$(echo "$txns > 0" | bc)" = 1 ]; then
                            su=$(echo "scale=1; ($s1 - $s0) * 10000 / $txns" | bc)
                            mu=$(echo "scale=1; ($b1 - $b0) * 10000 / $txns" | bc)
                        fi
                        echo "$round,$sys,$scale,$mode,$c,$r,$su,$mu" >>"$csv"
                        note "A: r$round $sys s$scale $mode c$c -> $r server=${su}us machine=${mu}us"
                    done
                done
            done
        done
        # Phase P runs on the last scale's servers.
        [ "$scale" = "${SCALES##* }" ] && [[ " $PHASES " == *" P "* ]] && phase_p "$scale"
        for sys in tidemark pg; do stop $sys "$WORK/on-$sys"; done
        STARTED=()
        rm -rf "$WORK/on-tidemark" "$WORK/on-pg"
    done
}

phase_p() {
    local scale=$1 pid
    pid=$(cat "$WORK/on-tidemark/pid")
    note "P: perf record of tidemark (pid $pid), prepared c4 scale $scale"
    perf record -F 199 --call-graph dwarf,16384 -p "$pid" -o "$WORK/perf.data" \
        -- sleep $((PERF_SECS + 2)) >"$OUT/logs/perf-record.log" 2>&1 &
    local perf_pid=$!
    sleep 1
    local r; r=$(timeout $((PERF_SECS + 60)) bash -c "source '$ROOT/bench/lib.sh'; trap - EXIT; pgbench_run tidemark select $scale prepared 4 $PERF_SECS")
    wait $perf_pid
    note "P: pgbench under perf -> $r"
    timeout 15m nice perf report -i "$WORK/perf.data" --no-children --stdio --percent-limit 0.5 \
        -g none --sort symbol 2>"$OUT/logs/perf-report.log" | sed 's/[ -]*$//' >"$OUT/perf-flat.txt"
    timeout 15m nice perf report -i "$WORK/perf.data" --children --stdio --percent-limit 2 \
        -g caller,0.5,callee --sort symbol 2>>"$OUT/logs/perf-report.log" | sed 's/[ -]*$//' >"$OUT/perf-children.txt"
    note "P: reports written ($(wc -l <"$OUT/perf-flat.txt") flat lines)"
    sync
}

test_binary() {
    cargo test --lib --no-run -j 2 --manifest-path "$ROOT/Cargo.toml" 2>&1 \
        | sed -n 's/.*Executable unittests src\/lib.rs (\(.*\))/\1/p' | head -n 1
}

phase_b1() {
    local bin; bin=$(cd "$ROOT" && test_binary)
    [ -x "$ROOT/$bin" ] && bin=$ROOT/$bin
    [ -x "$bin" ] || { note "B1: no test binary"; return; }
    local name=replication::attach::tests::an_attached_reader_never_reads_a_page_from_its_future
    local until=$(( $(date +%s) + B1_MINUTES * 60 )) i
    note "B1: $INSTANCES instances of $name for ${B1_MINUTES}min"
    for i in $(seq 1 "$INSTANCES"); do
        (
            local n=0 fail=0 log
            while [ "$(date +%s)" -lt "$until" ]; do
                n=$((n + 1)); log=$OUT/logs/b1-$i-$n.log
                if timeout 300 "$bin" --exact "$name" --test-threads=1 >"$log" 2>&1; then
                    rm -f "$log"
                else
                    fail=$((fail + 1)); echo "B1 instance $i run $n failed: $log" >>"$OUT/status.txt"; sync
                fi
            done
            echo "$i,$n,$fail" >>"$OUT/b1.csv"; sync
        ) &
        B1_PIDS+=($!)
    done
    wait "${B1_PIDS[@]}"
    B1_PIDS=()
    note "B1: done (instance,runs,failures): $(tr '\n' ' ' <"$OUT/b1.csv")"
}

phase_b2() {
    local i rc
    for i in $(seq 1 "$FULL_RUNS"); do
        note "B2: full cargo test run $i (cap $FULL_CAP)"
        (cd "$ROOT" && timeout "$FULL_CAP" cargo test -j 2 >"$OUT/logs/b2-$i.log" 2>&1)
        rc=$?
        note "B2: run $i exit $rc: $(grep -E '^test result:' "$OUT/logs/b2-$i.log" | awk '{p+=$4; f+=$6} END {print p" passed, "f" failed"}')"
        [ $rc = 0 ] && gzip -f "$OUT/logs/b2-$i.log"
    done
}

for ph in $PHASES; do
    case $ph in
        A) phase_a ;;
        B1) phase_b1 ;;
        B2) phase_b2 ;;
    esac
done
note "all phases done"
