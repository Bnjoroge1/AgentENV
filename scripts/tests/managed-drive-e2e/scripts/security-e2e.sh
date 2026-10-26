#!/usr/bin/env bash
# Run the managed-drive pentest probes against an isolated engine started by
# this script (private pool, private state, loopback API). No guest is needed.
set -Eeuo pipefail
E2E_ROOT="${E2E_ROOT:-$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)}"
RUN_ID="${RUN_ID:-$(date -u +%Y%m%dT%H%M%SZ)-$$}"
export E2E_ROOT RUN_ID
# shellcheck source=lib.sh
. "$E2E_ROOT/scripts/lib.sh"
SCENARIO=security-e2e
SCENARIO_EVIDENCE="$EVIDENCE_DIR/scenarios/$SCENARIO"
mkdir -p "$SCENARIO_EVIDENCE"/{api,guest,host}
scenario_begin "$SCENARIO"

PROBES="${PENTEST_DIR:-$E2E_ROOT/pentest}"
CLEANUP_DONE=0
on_sec_exit() {
  local rc=$?
  set +e
  if (( CLEANUP_DONE == 0 )); then
    CLEANUP_DONE=1
    stop_server KILL || true
    kill_our_processes || true
    pool_cleanup || true
    scenario_finish "$([[ $rc -eq 0 ]] && echo passed || echo failed)" || true
  fi
  set -e
  exit $rc
}
trap on_sec_exit EXIT

[[ -d "$PROBES" ]] || die "probe directory not found: $PROBES"
need_file "$PROBES/http_probe.py"
need_file "$PROBES/host_probe.sh"
need_file "$PROBES/stale_catalog_probe.sh"

pool_prepare
start_server initial
log "security e2e against $API_BASE with pool $POOL"

export ENGINE_URL="$API_BASE"
export PENTEST_API_KEY="$API_KEY"
export PENTEST_STATE_DIR="$STATE/home/drives"
export PENTEST_DRIVE_PREFIX="aenv-drive-"
export PENTEST_THIN_POOL="$POOL"
export PENTEST_ISOLATED=1
# The probes read the key from a file so it never appears in argv.
printf '%s' "$API_KEY" > "$SCENARIO_EVIDENCE/host/api-key"
chmod 600 "$SCENARIO_EVIDENCE/host/api-key"
export PENTEST_API_KEY_FILE="$SCENARIO_EVIDENCE/host/api-key"
export PENTEST_ENGINE_UID="$(id -u)"
export PENTEST_ENGINE_PID="$(cat "$SERVER_PIDFILE")"

# --- 1. HTTP probe (attach cases skip without a template) ----------------
if [[ "${PENTEST_SKIP_HTTP:-0}" != "1" ]]; then
log "running http_probe.py"
if python3 "$PROBES/http_probe.py" \
  --quota-probes 4 --race-iterations 2 \
  --json-out "$SCENARIO_EVIDENCE/host/http-probe.jsonl" \
  > "$SCENARIO_EVIDENCE/host/http-probe.log" 2>&1; then
  _ok "http_probe.py reported no FAIL"
else
  rc=$?
  if [[ "$rc" == "2" ]]; then
    fail_assert "http_probe.py could not run (see host/http-probe.log)"
  else
    fail_assert "http_probe.py reported FAIL findings (see host/http-probe.jsonl)"
  fi
fi
fail_count=$(grep -c '"status": "FAIL"' "$SCENARIO_EVIDENCE/host/http-probe.jsonl" 2>/dev/null || true)
log "http probe FAIL lines: ${fail_count:-0}"
fi

# --- 2. host probe (read-only) ------------------------------------------
if [[ "${PENTEST_SKIP_HOST:-0}" != "1" ]]; then
log "running host_probe.sh"
if "$PROBES/host_probe.sh" \
  --json-out "$SCENARIO_EVIDENCE/host/host-probe.json" \
  > "$SCENARIO_EVIDENCE/host/host-probe.log" 2>&1; then
  _ok "host_probe.sh reported no FAIL"
else
  fail_assert "host_probe.sh reported FAIL findings (see host/host-probe.json)"
fi
fi

# --- 3. stale-catalog probe (destructive, own pool only) ----------------
# The HTTP probe leaves many drives behind; the stale-catalog probe wants a
# pool whose allocator history it controls. Rebuild the private pool first so
# the two probe groups behave like the separate runs they were validated as.
log "rebuilding the private pool before the stale-catalog probe"
stop_server KILL || true
kill_our_processes || true
pool_cleanup || true
pool_prepare
start_server restart

log "running stale_catalog_probe.sh"
export PENTEST_ENGINE_STOP_CMD="$E2E_ROOT/scripts/engine-stop.sh KILL"
export PENTEST_ENGINE_START_CMD="$E2E_ROOT/scripts/engine-start.sh"
export PENTEST_HEALTH_URL="$API_BASE/health"
STALE_RUNNER=("$PROBES/stale_catalog_probe.sh")
if [[ "${PENTEST_DEBUG:-0}" == "1" ]]; then STALE_RUNNER=(bash -x "$PROBES/stale_catalog_probe.sh"); fi
if "${STALE_RUNNER[@]}" \
  --confirm-destroy-test-drive \
  --json-out "$SCENARIO_EVIDENCE/host/stale-catalog.json" \
  > "$SCENARIO_EVIDENCE/host/stale-catalog.log" 2>&1; then
  _ok "stale-catalog backup did not reuse or destroy another drive's volume"
else
  rc=$?
  if [[ "$rc" == "1" ]]; then
    fail_assert "stale-catalog backup reused or destroyed a live volume"
  else
    fail_assert "stale_catalog_probe.sh could not complete (exit $rc)"
  fi
fi

scenario_finish passed
CLEANUP_DONE=1
stop_server KILL || true
kill_our_processes || true
pool_cleanup || true
log "security e2e completed"
