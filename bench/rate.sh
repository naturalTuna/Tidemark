#!/usr/bin/env bash
# Point SELECT at fixed rates (pgbench -R) on both systems: latency and CPU
# per query at the same load, without filling the CPUs. A run is stopped if
# the machine is over $LIMIT percent busy in two samples in a row (one a
# second), and a system gets no higher rate after a run over $NEXT percent.
# Writes $RESULTS/rate.csv. About a minute.
#   RATES="1000 3000 6000" CLIENTS=8 SECS=4 ROUNDS=2 bench/rate.sh
source "$(dirname "$0")/lib.sh"

export LIMIT=${LIMIT:-90} NEXT=${NEXT:-75}
RATES=${RATES:-"1000 3000 6000"}
CLIENTS=${CLIENTS:-8}
SECS=${SECS:-4}
ROUNDS=${ROUNDS:-2}
CSV=$RESULTS/rate${TAG:+-$TAG}.csv
DIR=$WORK/rate
rm -rf "$DIR"; mkdir -p "$DIR/tidemark" "$DIR/pg"
start_tm "$DIR/tidemark"; start_pg "$DIR/pg"
for sys in tidemark pg; do
    psql_to $sys -c "$SCHEMA"; load_sql 1 | psql_to $sys >/dev/null
    psql_to $sys -c "SELECT count(*) FROM pgbench_accounts" >/dev/null
done

# Exit status 3: no higher rate for this system.
measure() {
    python3 - "$@" <<'PY'
import os, re, subprocess, sys, time
sys_name, rate, prefix, csv, cmd = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4], sys.argv[5:]
limit, more = float(os.environ['LIMIT']), float(os.environ['NEXT'])
def cpu():
    f = [int(x) for x in open('/proc/stat').readline().split()[1:9]]
    return sum(f), f[3] + f[4]
def busy(a, b):
    return 100 * (1 - (b[1] - a[1]) / max(1, b[0] - a[0]))
first = last = cpu()
p = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
over, peak = 0, 0
while p.poll() is None:
    try:
        p.wait(1)
    except subprocess.TimeoutExpired:
        now = cpu(); b = busy(last, now); last = now
        peak = max(peak, b); over = over + 1 if b > limit else 0
        if over == 2:
            p.kill(); p.wait()
            print(f"{sys_name:9} rate={rate:>6} stopped: {b:.0f}% busy")
            sys.exit(3)
out = p.stdout.read()
total = busy(first, cpu())
if p.returncode:
    sys.exit(out)
tps = float(re.search(r'^tps = ([\d.]+)', out, re.M).group(1))
lag = float(re.search(r'rate limit schedule lag: avg ([\d.]+)', out).group(1))
import glob
lat = sorted(int(l.split()[2]) / 1000 for f in glob.glob(prefix + '*') for l in open(f))
for f in glob.glob(prefix + '*'):
    os.remove(f)
at = lambda q: lat[min(len(lat) - 1, int(len(lat) * q))]
us = total / 100 * os.cpu_count() * 1e6 / tps
print(f"{sys_name:9} rate={rate:>6} tps={tps:7.0f} p50={at(.5):.3f} p95={at(.95):.3f} p99={at(.99):.3f} ms lag={lag:.3f} cpu={total:.0f}% peak={peak:.0f}% {us:.0f} us/query")
open(csv, 'a').write(f"{sys_name},{rate},{tps:.0f},{at(.5):.3f},{at(.95):.3f},{at(.99):.3f},{lag:.3f},{total:.0f},{peak:.0f},{us:.0f}\n")
sys.exit(3 if total > more else 0)
PY
}
echo "system,rate,tps,p50_ms,p95_ms,p99_ms,lag_ms,cpu_pct,peak_pct,us_per_query" >"$CSV"
for _ in $(seq 1 "$ROUNDS"); do
    declare -A full=()
    for rate in $RATES; do
        for sys in tidemark pg; do
            [ -z "${full[$sys]:-}" ] || continue
            r=0
            measure $sys "$rate" "$DIR/log" "$CSV" "$PGBIN/pgbench" -n -h 127.0.0.1 \
                -p "$(port_of $sys)" -U "$USER_NAME" -s 1 -M prepared -f "$ROOT/bench/select.sql" \
                -c "$CLIENTS" -j 2 -R "$rate" -l --log-prefix="$DIR/log" -T "$SECS" "$(db_of $sys)" || r=$?
            case $r in 0) ;; 3) full[$sys]=1 ;; *) exit "$r" ;; esac
        done
    done
done
for sys in tidemark pg; do stop $sys "$DIR/$sys"; done
STARTED=()
rm -rf "$DIR"
