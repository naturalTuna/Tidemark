#!/usr/bin/env bash
# Point SELECT with the CPU split per query: pgbench's own (user, sys,
# context switches) and the machine's (user, sys, irq, idle). It tells a
# slow server from a machine that spends its time putting threads to sleep
# and waking them: on the dev VM that irq time dominates, and it depends on
# pgbench's thread count (-j) more than on the server.
#
#   CELLS="4:4 8:8 8:2" SECS=4 ROUNDS=2 taskset -c 0,1 bench/client_cost.sh
source "$(dirname "$0")/lib.sh"

CELLS=${CELLS:-"1:1 4:4 8:8 8:2"} # clients:threads
SECS=${SECS:-4}
ROUNDS=${ROUNDS:-2}
DIR=$WORK/client-cost
rm -rf "$DIR"; mkdir -p "$DIR/tidemark" "$DIR/pg"
start_tm "$DIR/tidemark"; start_pg "$DIR/pg"
for sys in tidemark pg; do
    psql_to $sys -c "$SCHEMA"; load_sql 1 | psql_to $sys >/dev/null
done

measure() {
    python3 - "$@" <<'PY'
import re, resource, subprocess, sys
def busy():
    return [int(x) / 100 for x in open('/proc/stat').readline().split()[1:9]]
before = busy()
out = subprocess.run(sys.argv[2:], capture_output=True, text=True).stdout
after = busy()
r = resource.getrusage(resource.RUSAGE_CHILDREN)
n = int(re.search(r'actually processed: (\d+)', out).group(1))
tps = float(re.search(r'^tps = ([\d.]+)', out, re.M).group(1))
d = [(b - a) * 1e6 / n for a, b in zip(before, after)]
print(f"{sys.argv[1]:16} tps={tps:6.0f} client user={r.ru_utime*1e6/n:.1f} sys={r.ru_stime*1e6/n:.1f}"
      f" vol={r.ru_nvcsw/n:.2f} invol={r.ru_nivcsw/n:.2f}"
      f" | machine user={d[0]:.0f} sys={d[2]:.0f} irq={d[5]+d[6]:.0f} idle={d[3]:.0f} us/query")
PY
}
for _ in $(seq 1 "$ROUNDS"); do
    for cell in $CELLS; do
        for sys in tidemark pg; do
            measure "$sys c${cell%:*} j${cell#*:}" "$PGBIN/pgbench" -n -h 127.0.0.1 \
                -p "$(port_of $sys)" -U "$USER_NAME" -s 1 -M prepared -f "$ROOT/bench/select.sql" \
                -c "${cell%:*}" -j "${cell#*:}" -T "$SECS" "$(db_of $sys)"
        done
    done
done
for sys in tidemark pg; do stop $sys "$DIR/$sys"; done
STARTED=()
rm -rf "$DIR"
