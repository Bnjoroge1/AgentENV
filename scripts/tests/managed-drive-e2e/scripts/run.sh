#!/usr/bin/env bash
# Parent entrypoint for the managed-drive real-E2E matrix. Runs inside the
# isolated privileged container (see scripts/host-prepare.sh) and owns the
# private loopback server, registry, thin pool, and evidence.
set -Eeuo pipefail
E2E_ROOT="${E2E_ROOT:-$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)}"
RUN_ID="${RUN_ID:-$(date -u +%Y%m%dT%H%M%SZ)-$$}"
export E2E_ROOT RUN_ID
# shellcheck source=lib.sh
. "$E2E_ROOT/scripts/lib.sh"
SCENARIO=setup
SCENARIO_EVIDENCE="$EVIDENCE_DIR/setup"
mkdir -p "$SCENARIO_EVIDENCE"/{api,guest,host}

CLEANUP_DONE=0
RUN_FAILURES=0
SCENARIO_RESULTS=()

write_summary_once() {
  [[ -f "$EVIDENCE_DIR/summary.json" ]] && return 0
  write_summary >/dev/null 2>&1 || true
}

on_run_exit() {
  local rc=$?
  set +e
  if (( CLEANUP_DONE == 0 )); then
    CLEANUP_DONE=1
    "$E2E_ROOT/scripts/cleanup.sh"
    local cleanup_rc=$?
    write_summary_once
    if (( rc == 0 && cleanup_rc != 0 )); then rc=$cleanup_rc; fi
  fi
  set -e
  exit $rc
}
trap on_run_exit EXIT

# Preflight is read-only.
"$E2E_ROOT/scripts/preflight.sh"
cp "$EVIDENCE_DIR/preflight.txt" "$SCENARIO_EVIDENCE/preflight.txt" 2>/dev/null || true

log "starting managed-drive E2E run $RUN_ID"
log "evidence=$EVIDENCE_DIR state=$STATE"

registry_start
registry_seed_image
pool_prepare
start_server initial
bootstrap_template
cp "$SERVER_LOG" "$EVIDENCE_DIR/logs/server-main-setup.log" 2>/dev/null || true

run_main_scenario() {
  local name=$1 script=$2 result status rc
  log "=== running scenario $name ==="
  set +e
  "$script" > "$EVIDENCE_DIR/logs/${name}.stdout.log" 2>&1
  rc=$?
  set -e
  result="$EVIDENCE_DIR/scenarios/$name/result.json"
  if [[ -f "$result" ]]; then
    status=$(jq -r '.status // "failed"' "$result" 2>/dev/null || echo failed)
  else
    status="missing-result"
  fi
  SCENARIO_RESULTS+=("$name:$status:$rc")
  if [[ $rc -ne 0 || "$status" != "passed" ]]; then
    RUN_FAILURES=$((RUN_FAILURES + 1))
    log "scenario $name FAILED rc=$rc status=$status"
  else
    log "scenario $name passed"
  fi
  # Remove anything the scenario failed to clean up before the next one.
  if server_up; then
    cleanup_scope "$EVIDENCE_DIR/scenarios/$name/ownership.jsonl" || true
  else
    log "server is down after $name; attempting recovery before continuing"
    stop_server KILL || true
    if ! start_server recovery; then
      log "WARNING: server recovery failed after $name"
    fi
  fi
}

run_main_scenario s01_basic_persistence "$E2E_ROOT/scripts/scenarios/s01_basic_persistence.sh"
run_main_scenario s02_ephemeral_cleanup "$E2E_ROOT/scripts/scenarios/s02_ephemeral_cleanup.sh"
run_main_scenario s03_read_only "$E2E_ROOT/scripts/scenarios/s03_read_only.sh"
run_main_scenario s04_concurrency "$E2E_ROOT/scripts/scenarios/s04_concurrency.sh"
run_main_scenario s05_pause_restart_reconcile "$E2E_ROOT/scripts/scenarios/s05_pause_restart_reconcile.sh"
run_main_scenario s06_snapshot_fork_isolation "$E2E_ROOT/scripts/scenarios/s06_snapshot_fork_isolation.sh"
run_main_scenario s11_balloon_mmds "$E2E_ROOT/scripts/scenarios/s11_balloon_mmds.sh"
run_main_scenario s07_encryption_at_rest "$E2E_ROOT/scripts/scenarios/s07_encryption_at_rest.sh"
run_main_scenario s08_key_fail_closed "$E2E_ROOT/scripts/scenarios/s08_key_fail_closed.sh"
run_main_scenario s09_validation_negative "$E2E_ROOT/scripts/scenarios/s09_validation_negative.sh"

# Free the main node before the separate exhaustion profiles.
cp "$SERVER_LOG" "$EVIDENCE_DIR/logs/server-main.log" 2>/dev/null || true
cp "$STATE/ownership.jsonl" "$EVIDENCE_DIR/ownership-main.jsonl" 2>/dev/null || true
stop_server KILL
kill_own_runtime_children || true
pool_cleanup || true

run_profile_scenario() {
  local name=$1 script=$2 rc status result
  log "=== running profile scenario $name ==="
  set +e
  "$script" > "$EVIDENCE_DIR/logs/${name}.stdout.log" 2>&1
  rc=$?
  set -e
  result="$EVIDENCE_DIR/scenarios/$name/result.json"
  if [[ -f "$result" ]]; then
    status=$(jq -r '.status // "failed"' "$result" 2>/dev/null || echo failed)
  else
    status="missing-result"
  fi
  SCENARIO_RESULTS+=("$name:$status:$rc")
  if [[ $rc -ne 0 || "$status" != "passed" ]]; then
    RUN_FAILURES=$((RUN_FAILURES + 1))
    log "scenario $name FAILED rc=$rc status=$status"
  else
    log "scenario $name passed"
  fi
}

run_profile_scenario s10a_data_exhaustion "$E2E_ROOT/scripts/scenarios/s10a_data_exhaustion.sh"
run_profile_scenario s10b_metadata_exhaustion "$E2E_ROOT/scripts/scenarios/s10b_metadata_exhaustion.sh"

cp "$STATE_ROOT/$RUN_ID-s10a/ownership.jsonl" "$EVIDENCE_DIR/ownership-s10a.jsonl" 2>/dev/null || true
cp "$STATE_ROOT/$RUN_ID-s10b/ownership.jsonl" "$EVIDENCE_DIR/ownership-s10b.jsonl" 2>/dev/null || true

write_summary
printf '\n%s\n' "scenario results:"
printf '  %s\n' "${SCENARIO_RESULTS[@]}"

# The EXIT trap runs cleanup exactly once (CLEANUP_DONE is still 0).
if (( RUN_FAILURES > 0 )); then
  log "run finished with $RUN_FAILURES failed scenario(s)"
  exit 1
fi
log "run finished successfully"
exit 0
