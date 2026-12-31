#!/usr/bin/env bash
# Values too large for a row: latency of single statements, 1 client, on
# PostgreSQL and Tidemark. Writes $RESULTS/large.csv. About a minute.
#   SECS=2 CPUS=0,1 bench/large.sh
# Kinds: "noise" does not compress, "json" does (about 8 times).
source "$(dirname "$0")/lib.sh"

SYSTEMS=${SYSTEMS:-"pg tidemark"}
SECS=${SECS:-2}
CSV=$RESULTS/large${TAG:+-$TAG}.csv
[ -z "${CPUS:-}" ] || taskset -cp "$CPUS" $$ >/dev/null

Q=$WORK/large-queries
rm -rf "$Q"; mkdir -p "$Q"
# 200 rows of each size and kind; statements pick one at random.
python3 - "$Q" <<'PY'
import base64, json, random, sys
q = sys.argv[1]
random.seed(1)
noise = lambda n: base64.b64encode(random.randbytes(n * 3 // 4)).decode()
def doc(n):
    items = []
    while len(json.dumps(items)) < n:
        items += [{"id": random.randrange(10**6), "status": random.choice(["new", "paid", "sent"]),
                   "customer": "customer", "note": "a note of a usual length for an item"} for _ in range(20)]
    return json.dumps(items)
sizes = {"noise4k": lambda: noise(4000), "noise100k": lambda: noise(100000), "json100k": lambda: doc(100000)}
with open(q + "/load", "w") as f:
    for name, make in sizes.items():
        f.write(f"CREATE TABLE {name} (id int PRIMARY KEY, n int, doc text);\n")
        for i in range(1, 201):
            f.write(f"INSERT INTO {name} VALUES ({i}, 0, '{make()}');\n")
for name, make in sizes.items():
    pick = "\\set id random(1, 200)\n"
    open(f"{q}/{name}-1-read", "w").write(pick + f"SELECT doc FROM {name} WHERE id = :id;\n")
    open(f"{q}/{name}-2-other-column", "w").write(pick + f"SELECT n FROM {name} WHERE id = :id;\n")
    open(f"{q}/{name}-3-scan-other", "w").write(f"SELECT sum(n) FROM {name};\n")
    open(f"{q}/{name}-4-update-other", "w").write(pick + f"UPDATE {name} SET n = n + 1 WHERE id = :id;\n")
    open(f"{q}/{name}-5-replace", "w").write(pick + f"UPDATE {name} SET doc = '{make()}' WHERE id = :id;\n")
PY

echo "system,query,latency_ms" >"$CSV"
for sys in $SYSTEMS; do
    dir=$WORK/large-$sys
    rm -rf "$dir"; mkdir -p "$dir"
    case $sys in tidemark) start_tm "$dir" ;; pg) start_pg "$dir"; psql_to pg -c "ALTER SYSTEM SET default_toast_compression = 'lz4'" -c "SELECT pg_reload_conf()" >/dev/null 2>&1 || log "PostgreSQL without LZ4: pglz" ;; esac
    t=$(date +%s%N)
    psql_to "$sys" -f "$Q/load" >/dev/null
    echo "$sys,load-600,$((($(date +%s%N) - t) / 1000000))" | tee -a "$CSV"
    for f in "$Q"/*-*; do
        out=$("$PGBIN/pgbench" -n -h 127.0.0.1 -p "$(port_of "$sys")" -U "$USER_NAME" -f "$f" -c 1 -T "$SECS" "$(db_of "$sys")" 2>&1) || { echo "$out" >&2; exit 1; }
        echo "$sys,$(basename "$f"),$(sed -n 's/^latency average = \([0-9.]*\) ms/\1/p' <<<"$out")" >>"$CSV"
    done
    for t in noise4k noise100k json100k; do
        echo "$sys,$t-kB,$(psql_to "$sys" -At -c "SELECT pg_total_relation_size('$t'::regclass) / 1024")" >>"$CSV"
    done
    stop "$sys" "$dir"
    rm -rf "$dir"
done
rm -rf "$Q"
awk -F, 'NR > 1 { v[$2 "," $1] = $3; if (!s[$2]++) o[++n] = $2 } END { printf "%-26s %10s %10s\n", "", "pg", "tidemark"; for (i = 1; i <= n; i++) printf "%-26s %10s %10s\n", o[i], v[o[i] ",pg"], v[o[i] ",tidemark"] }' "$CSV"
