#!/usr/bin/env bash
# Default entrypoint runs only against the configured existing R2 golden.
# The legacy cold-image matrix is available only as an explicit non-R2 case.
set -Eeuo pipefail
E2E_ROOT="${E2E_ROOT:-$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)}"
RUN_ID="${RUN_ID:-$(date -u +%Y%m%dT%H%M%SZ)-$$}"
export E2E_ROOT RUN_ID
case "${DRIVE_E2E_BOOT_MODE:-r2-golden}" in
  r2-golden)
    exec "$E2E_ROOT/scripts/golden-e2e.sh"
    ;;
  cold)
    if [[ "${DRIVE_E2E_NON_R2_CASE:-0}" != "1" ]]; then
      printf '%s\n' "cold-image mode requires DRIVE_E2E_NON_R2_CASE=1" >&2
      exit 78
    fi
    ;;
  *)
    printf '%s\n' "unsupported DRIVE_E2E_BOOT_MODE=${DRIVE_E2E_BOOT_MODE}" >&2
    exit 78
    ;;
esac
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

# Optional prefix filter for focused local runs: DRIVE_E2E_ONLY=s03,s04 runs
# only the scenarios whose name starts with one of the comma- or space-separated
# prefixes. Setup, teardown and the profile cleanup still run.
only_filter="${DRIVE_E2E_ONLY:-}"
scenario_selected() {
  local name=$1 prefix
  [[ -z "$only_filter" ]] && return 0
  # lib.sh sets IFS=$'\n\t', so split explicitly instead of relying on it.
  # `read` drops a final line that has no terminator, so add one.
  while IFS= read -r prefix; do
    [[ -n "$prefix" ]] || continue
    [[ "$name" == "$prefix"* ]] && return 0
  done < <(printf '%s\n' "$only_filter" | tr ', ' '\n')
  return 1
}

# A filter that matches nothing would otherwise report a green, empty run.
if [[ -n "$only_filter" ]]; then
  selected=0
  for name in s01 s02 s03 s04 s05 s06 s07 s08 s09 s10a s10b s11; do
    scenario_selected "$name" && selected=$((selected + 1))
  done
  (( selected > 0 )) || {
    printf 'DRIVE_E2E_ONLY=%s selects no scenario\n' "$only_filter" >&2
    exit 78
  }
fi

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
  if ! scenario_selected "$name"; then
    log "=== skipping scenario $name (DRIVE_E2E_ONLY=$only_filter)"
    return 0
  fi
  log "=== running scenario $name ==="
  set +e
  # DRIVE_E2E_TRACE=<prefix> runs the matching scenario under `bash -x` so its
  # own stdout log carries the failing command.
  if [[ -n "${DRIVE_E2E_TRACE:-}" ]] && [[ "$name" == "$DRIVE_E2E_TRACE"* ]]; then
    bash -x "$script" > "$EVIDENCE_DIR/logs/${name}.stdout.log" 2>&1
  else
    "$script" > "$EVIDENCE_DIR/logs/${name}.stdout.log" 2>&1
  fi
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
kill_our_processes || true
pool_cleanup || true

run_profile_scenario() {
  local name=$1 script=$2 rc status result
  if ! scenario_selected "$name"; then
    log "=== skipping scenario $name (DRIVE_E2E_ONLY=$only_filter)"
    return 0
  fi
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
