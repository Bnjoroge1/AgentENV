#!/usr/bin/env bash
# R2 golden real-guest E2E entrypoint. This script prepares private metadata and
# an isolated R2-backed server, then runs only s12; it never seeds a local OCI
# image, cold-boots Ubuntu, captures a replacement snapshot, or publishes to R2.
#
# Usage (inside the isolated privileged harness container):
#   RUN_ID=<owned-run-id> DRIVE_E2E_PROFILE=r2-golden \
#     DRIVE_E2E_NODE_CONFIG=<read-only-node-config> \
#     DRIVE_E2E_PRELOOP_ENGINE_ENV=<read-only-engine-env> \
#     DRIVE_E2E_DEPS=/var/lib/aenv/deps \
#     ./scripts/golden-e2e.sh
#
# The runner resolves the configured alias to the API snapshot ID using the
# read-only R2 metadata path, restores from that existing diskless golden, and
# binds each newly created encrypted drive at launch before restore resume.
set -Eeuo pipefail
E2E_ROOT="${E2E_ROOT:-$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)}"
RUN_ID="${RUN_ID:-$(date -u +%Y%m%dT%H%M%SZ)-$$}"
export E2E_ROOT RUN_ID
export DRIVE_E2E_PROFILE="${DRIVE_E2E_PROFILE:-r2-golden}"
export DRIVE_E2E_API_PORT="${DRIVE_E2E_API_PORT:-18084}"
if [[ ! "$RUN_ID" =~ ^[A-Za-z0-9_.-]+$ ]]; then
  printf 'RUN_ID must contain only letters, digits, dot, underscore, or dash\n' >&2
  exit 64
fi
SAFE_PROFILE="${DRIVE_E2E_PROFILE//[^[:alnum:]]/}"
STATE_ROOT="${DRIVE_E2E_STATE_ROOT:-$E2E_ROOT/state}"
EVIDENCE_ROOT="${DRIVE_E2E_EVIDENCE_ROOT:-$E2E_ROOT/evidence}"
if [[ -e "$STATE_ROOT/$RUN_ID-$SAFE_PROFILE" || -e "$EVIDENCE_ROOT/$RUN_ID" ]]; then
  printf 'run ID %s already has state or evidence; choose a fresh isolated RUN_ID\\n' "$RUN_ID" >&2
  exit 73
fi
export DRIVE_E2E_STATE_ROOT="$STATE_ROOT" DRIVE_E2E_EVIDENCE_ROOT="$EVIDENCE_ROOT"
# shellcheck source=lib.sh
. "$E2E_ROOT/scripts/lib.sh"

CLEANUP_DONE=0
on_golden_exit() {
  local rc=$? cleanup_rc=0
  trap - EXIT
  (( CLEANUP_DONE == 0 )) || exit "$rc"
  CLEANUP_DONE=1

  # Cleanup uses only this run's API ownership inventory, process command lines
  # containing its private state path, and the pool/loop names derived from it.
  if server_up; then
    cleanup_scope "$STATE/ownership.jsonl" || cleanup_rc=1
  fi
  stop_server KILL || cleanup_rc=1
  kill_our_processes || cleanup_rc=1
  pool_cleanup || cleanup_rc=1
  if (( cleanup_rc == 0 )) && [[ "$KEEP_STATE" != "1" ]]; then
    rm -rf -- "$STATE"
  fi
  if (( cleanup_rc != 0 )); then
    log "R2 golden cleanup failed; owned state retained at $STATE"
    rc=1
  fi
  exit "$rc"
}
trap on_golden_exit EXIT

[[ -n "${DRIVE_E2E_DEPS:-}" && -d "$DEPS_PATH" ]] || \
  prereq_missing "mount the existing runtime dependencies read-only and set DRIVE_E2E_DEPS"
deps_mount_options=$(findmnt -no OPTIONS -T "$DEPS_PATH" 2>/dev/null || true)
case ",$deps_mount_options," in
  *,ro,*) ;;
  *) prereq_missing "DRIVE_E2E_DEPS must be mounted read-only (host source: /var/lib/aenv/deps)" ;;
esac

# The preparer performs only read-only R2 metadata/head requests and writes its
# sanitized snapshot ID plus private OSS config fragment under this run's state.
"$E2E_ROOT/scripts/r2-golden-prepare.sh"
prep_env="$STATE/r2-golden.env"
[[ -f "$prep_env" ]] || die "R2 preparation did not write $prep_env"
# shellcheck disable=SC1090
. "$prep_env"
if [[ -z "${DRIVE_E2E_GOLDEN_SNAPSHOT_ID:-}" ]] && declare -F golden_snapshot_id >/dev/null; then
  DRIVE_E2E_GOLDEN_SNAPSHOT_ID=$(golden_snapshot_id)
fi
[[ -n "${DRIVE_E2E_GOLDEN_SNAPSHOT_ID:-}" ]] || die "R2 preparation did not resolve an API snapshot ID"
export DRIVE_E2E_GOLDEN_ALIAS DRIVE_E2E_GOLDEN_SNAPSHOT_ID DRIVE_E2E_R2_GOLDEN

"$E2E_ROOT/scripts/preflight.sh"
cp "$EVIDENCE_DIR/preflight.txt" "$EVIDENCE_DIR/setup-preflight.txt"
pool_prepare
start_server r2-golden
cp "$SERVER_LOG" "$EVIDENCE_DIR/logs/server-r2-golden-setup.log"

"$E2E_ROOT/scripts/scenarios/s12_r2_golden_disk.sh"
printf '%s\n' "R2 golden real-guest scenario passed: $EVIDENCE_DIR/scenarios/s12_r2_golden_disk/result.json"
