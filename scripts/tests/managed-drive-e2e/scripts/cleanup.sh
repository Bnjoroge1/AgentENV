#!/usr/bin/env bash
# Idempotent cleanup for one E2E run. Only resources named in this run's
# ownership inventory, its private dm-thin pool/loops, and its own server /
# registry processes are removed. Shared `aenv-thinpool`, live aenv/preloop
# services, and other runs are never touched.
set -Euo pipefail
E2E_ROOT="${E2E_ROOT:-$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)}"
RUN_ID="${RUN_ID:-$(date -u +%Y%m%dT%H%M%SZ)-$$}"
export E2E_ROOT RUN_ID
OVERALL=0

cleanup_profile() {
  local profile=$1 port=$2
  (
    export DRIVE_E2E_PROFILE="$profile"
    export DRIVE_E2E_API_PORT="$port"
    # shellcheck source=lib.sh
    . "$E2E_ROOT/scripts/lib.sh"
    if [[ ! -d "$STATE" ]]; then exit 0; fi
    log "cleanup profile=$profile state=$STATE"
    if server_up; then
      # Templates/snapshots first (screenshots no longer needed).
      while IFS= read -r id; do
        [[ -n "$id" ]] || continue
        curl -sS --max-time 30 -o /dev/null -X DELETE \
          -H "X-API-Key: $API_KEY" "$API_BASE/templates/$id" || true
      done < <(jq -r 'select(.kind=="template") | .id' "$STATE/ownership.jsonl" 2>/dev/null | sort -u)
      cleanup_scope "$STATE/ownership.jsonl" || true
      # Drives after sandboxes; cleanup_scope is safe to repeat.
      cleanup_scope "$STATE/ownership.jsonl" || true
    fi
    stop_server KILL || true
    if [[ "$profile" == "main" ]]; then registry_stop || true; fi
    cp "$SERVER_LOG" "$EVIDENCE_DIR/logs/server-${profile}.log" 2>/dev/null || true
    kill_our_processes || true
    local pool_rc=0
    pool_cleanup || pool_rc=$?
    # Remove only this run's state after pool/process cleanup succeeded.
    if (( pool_rc == 0 )) && [[ "${DRIVE_E2E_KEEP_STATE:-0}" != "1" ]]; then
      rm -rf "$STATE"
    elif (( pool_rc != 0 )); then
      log "cleanup left state at $STATE because private pool cleanup failed"
    fi
    exit "$pool_rc"
  )
}

cleanup_profile main 18080 || OVERALL=1
cleanup_profile s10a "${DRIVE_E2E_S10A_API_PORT:-18082}" || OVERALL=1
cleanup_profile s10b "${DRIVE_E2E_S10B_API_PORT:-18083}" || OVERALL=1

if (( OVERALL != 0 )); then
  printf 'cleanup completed with errors; evidence: %s/evidence/%s\n' "$E2E_ROOT" "$RUN_ID" >&2
  exit 1
fi
printf 'cleanup complete for run %s\n' "$RUN_ID"
