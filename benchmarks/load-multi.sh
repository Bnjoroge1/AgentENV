#!/usr/bin/env bash
# Runs load.ts as N parallel shards and merges their summaries. The driver is
# single-threaded JavaScript, so past a few thousand ops/s it is the bottleneck
# regardless of server headroom — sharding is how a single host generates real
# load. Each shard splits `--concurrency` and writes its own JSON.
#
#   benchmarks/load-multi.sh --shards 8 --concurrency 80000 --duration 30 \
#       --port 8001 --template bench-mock [--pipeline 8] [--chaos ...]
#
# Prints one merged SUMMARY line plus per-shard rows.
set -euo pipefail

SHARDS=4
ARGS=()
while [[ $# -gt 0 ]]; do
  case "$1" in
    --shards) SHARDS="$2"; shift 2 ;;
    *) ARGS+=("$1"); shift ;;
  esac
done

OUTDIR=$(mktemp -d)
trap 'rm -rf "$OUTDIR"' EXIT
export E2B_API_KEY="${E2B_API_KEY:?E2B_API_KEY must be set}"
ulimit -n 500000 2>/dev/null || true

BUN=$(command -v bun || echo "$HOME/.bun/bin/bun")
HERE=$(cd "$(dirname "$0")" && pwd)

PIDS=()
for k in $(seq 0 $((SHARDS - 1))); do
  "$BUN" "$HERE/load.ts" "${ARGS[@]}" --shard "$k/$SHARDS" --out "$OUTDIR/shard-$k.json" \
    > /dev/null 2> "$OUTDIR/shard-$k.err" &
  PIDS+=("$!")
done
SHARD_FAILURES=0
for pid in "${PIDS[@]}"; do
  if ! wait "$pid"; then
    SHARD_FAILURES=$((SHARD_FAILURES + 1))
  fi
done

python3 - "$OUTDIR" "$SHARDS" "$SHARD_FAILURES" <<'PY'
import json, sys, glob
outdir, shards, shard_failures = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
rows = []
for f in sorted(glob.glob(f"{outdir}/shard-*.json")):
    try:
        rows.append(json.load(open(f)))
    except Exception as exc:
        print(f"  shard {f}: unreadable ({exc})")
if len(rows) != shards:
    for path in sorted(glob.glob(f"{outdir}/shard-*.err")):
        text = open(path).read().strip()
        if text:
            print(f"  {path}: {text[-500:]}")
    sys.exit(f"expected {shards} shard results, found {len(rows)}")

total = sum(r["total"] for r in rows)
ok = sum(r["ok"] for r in rows)
err = sum(r["err"] for r in rows)
connect_errors = sum(r.get("connect_errors", 0) for r in rows)
driver_errors = sum(r.get("driver_errors", 0) for r in rows)
served = total - connect_errors
http_errors = err - connect_errors
live = sum(r["live_at_end"] for r in rows)
drain_complete = all(r.get("drain_complete", False) for r in rows)
dur = rows[0]["duration_s"]
by_op = {}
for r in rows:
    for k, v in r["by_op"].items():
        agg = by_op.setdefault(k, {"n": 0, "ok": 0, "err": 0, "p95": 0})
        agg["n"] += v["n"]; agg["ok"] += v["ok"]; agg["err"] += v["err"]
        agg["p95"] = max(agg["p95"], v["p95"])
merged = {
    "shards": shards,
    "concurrency": sum(r["concurrency"] for r in rows),
    "pipeline": rows[0].get("pipeline", 1),
    "duration_s": dur,
    "total": total, "ok": ok, "err": err,
    "connect_errors": connect_errors,
    "driver_errors": driver_errors,
    "served": served,
    "rps": round(sum(r["rps"] for r in rows), 1),
    "error_rate": round(http_errors / max(1, served), 4),
    "live_at_end": live,
    "drain_complete": drain_complete,
    "p50_max": max(r["p50"] for r in rows),
    "p95_max": max(r["p95"] for r in rows),
    "p99_max": max(r["p99"] for r in rows),
    "by_op": by_op,
}
for r in rows:
    print(
        f"  shard: conc={r['concurrency']:6} rps={r['rps']:9.1f} "
        f"err={r['error_rate']:.3f} live={r['live_at_end']} "
        f"drain={'ok' if r.get('drain_complete') else 'incomplete'} "
        f"driver_errors={r.get('driver_errors', 0)}"
    )
print("MERGED", json.dumps(merged))
sys.exit(1 if (not drain_complete or driver_errors or shard_failures) else 0)
PY
