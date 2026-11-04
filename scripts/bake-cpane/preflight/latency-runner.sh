#!/bin/sh
# latency-runner.sh - resume latency and time-to-ready sampler (item 23).
#
#   latency-runner.sh <alias-or-snapshot> <tag> <count> <outdir>
#
# Sequential resume -> exec-ready -> docker info -> runner --version -> delete.
# One CSV row per resume:
#   i,start_ms,ready_ms,docker_ms,runner_ms,total_ms,docker_ok,status
# start_ms = `aenv start -d` wall time; ready_ms = first successful `exec
# /bin/true` measured from t0; docker_ms/runner_ms are guest command
# durations; total_ms is t0..delete-complete. Keep it sequential: the point is
# per-golden latency, not throughput.
set -eu
alias="$1"; tag="$2"; count="$3"; out="$4"
AENV_CLI="${AENV_CLI:-aenv}"
mkdir -p "$out"
csv="$out/$tag.latency.csv"
rm -f "$csv"
echo "i,start_ms,ready_ms,docker_ms,runner_ms,total_ms,docker_ok,status" > "$csv"
current=""
cleanup() {
    [ -n "$current" ] && "$AENV_CLI" delete "$current" >/dev/null 2>&1 || true
}
trap cleanup EXIT INT TERM

i=1
while [ "$i" -le "$count" ]; do
    t0=$(date +%s%N)
    if ! id=$("$AENV_CLI" start -d --timeout 300 "$alias" | awk 'NF {v=$NF} END {print v}'); then
        echo "$i,,,0,0,$(( ($(date +%s%N) - t0) / 1000000 )),0,start-failed" >> "$csv"
        i=$((i + 1))
        continue
    fi
    current="$id"
    t1=$(date +%s%N)
    ready=""
    n=0
    while [ "$n" -lt 150 ]; do
        if "$AENV_CLI" exec "$id" /bin/true >/dev/null 2>&1; then
            ready=$(date +%s%N)
            break
        fi
        n=$((n + 1))
        sleep 0.1
    done
    if [ -z "$ready" ]; then
        echo "$i,$(( (t1 - t0) / 1000000 )),,0,0,$(( ($(date +%s%N) - t0) / 1000000 )),0,not-ready" >> "$csv"
        "$AENV_CLI" delete "$id" >/dev/null 2>&1 || true
        current=""
        i=$((i + 1))
        continue
    fi
    d0=$(date +%s%N)
    docker_ok=0
    # The CLI can exit 0 and print nothing when it cannot reach the daemon
    # (docker info -f hides the connection failure), so test the output.
    docker_id=$("$AENV_CLI" exec "$id" sh -c 'docker info -f "{{.ID}}" 2>/dev/null' 2>/dev/null || true)
    case "$docker_id" in
        '' | *Cannot* | *ERROR* | *error*) docker_ok=0 ;;
        *) docker_ok=1 ;;
    esac
    d1=$(date +%s%N)
    r0=$(date +%s%N)
    "$AENV_CLI" exec "$id" sh -c '/home/runner/actions-runner/bin/Runner.Listener --version >/dev/null 2>&1' >/dev/null 2>&1 || true
    r1=$(date +%s%N)
    "$AENV_CLI" delete "$id" >/dev/null 2>&1 || true
    current=""
    t2=$(date +%s%N)
    echo "$i,$(( (t1 - t0) / 1000000 )),$(( (ready - t0) / 1000000 )),$(( (d1 - d0) / 1000000 )),$(( (r1 - r0) / 1000000 )),$(( (t2 - t0) / 1000000 )),$docker_ok,ok" >> "$csv"
    i=$((i + 1))
done
