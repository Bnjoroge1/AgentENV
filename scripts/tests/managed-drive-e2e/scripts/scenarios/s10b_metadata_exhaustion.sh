#!/usr/bin/env bash
# S10b: real thin-pool METADATA exhaustion and recovery. A private pool with a
# deliberately small metadata device is filled with 40 MiB encrypted thin
# volumes (the only kind the API now accepts; LUKS2 needs header room) until
# metadata admission refuses creation; deleting volumes frees metadata and a
# create succeeds again.
export DRIVE_E2E_PROFILE=s10b
export DRIVE_E2E_POOL_DATA_MB="${DRIVE_E2E_S10B_POOL_DATA_MB:-16384}"
export DRIVE_E2E_POOL_META_MB="${DRIVE_E2E_S10B_POOL_META_MB:-2}"
export DRIVE_E2E_MAX_DRIVES="${DRIVE_E2E_S10B_MAX_DRIVES:-2048}"
export DRIVE_E2E_MAX_TOTAL_SIZE_MB="${DRIVE_E2E_S10B_MAX_TOTAL_SIZE_MB:-65536}"
export DRIVE_E2E_MAX_SIZE_MB="${DRIVE_E2E_S10B_MAX_SIZE_MB:-4096}"
export DRIVE_E2E_DATA_LIMIT_PERCENT="${DRIVE_E2E_S10B_DATA_LIMIT_PERCENT:-90}"
# A 2 MiB metadata device grows ~6.6 KiB per 40 MiB thin volume, so ~240
# API creates reach the high seventies. Admit at 70% so the fill loop crosses
# the limit inside the job instead of spending its whole budget creating volumes.
# Admission projects `used + reserve`, so a 30% limit is crossed after
# roughly 36 volumes instead of 90; the mechanism under test is unchanged.
export DRIVE_E2E_META_LIMIT_PERCENT="${DRIVE_E2E_S10B_META_LIMIT_PERCENT:-30}"

set -Eeuo pipefail
E2E_ROOT="${E2E_ROOT:-$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)}"
# shellcheck source=../lib.sh
. "$E2E_ROOT/scripts/lib.sh"
s10b_exit() {
  local rc=$?
  set +e
  stop_server KILL
  pool_cleanup
  set -e
  if (( rc != 0 )); then scenario_finish failed failed; fi
  return $rc
}
trap s10b_exit EXIT
scenario_begin s10b_metadata_exhaustion

pool_prepare
start_server
created=()
attempts=0
last_body=""
while (( attempts < 240 )); do
  attempts=$((attempts + 1))
  http_post /drives '{"sizeMB":40,"encrypted":true,"filesystem":"none","ephemeral":false}'
  if [[ "$LAST_HTTP_CODE" == "201" ]]; then
    id=$(json_get '.driveID')
    own drive "$id"
    created+=("$id")
    if (( attempts % 25 == 0 )); then
      pool_usage || true
      log "attempts=$attempts metadata=${POOL_META_USED:-?}/${POOL_META_TOTAL:-?} (${POOL_META_PERCENT:-?}%) data=${POOL_DATA_PERCENT:-?}%"
    fi
    continue
  fi
  last_body="$LAST_HTTP_BODY"
  break
done
printf '%s\n' "$last_body" > "$SCENARIO_EVIDENCE/metadata-refusal.json"
pool_assert_usage_available || true
log "metadata exhaustion stopped after $attempts attempts and ${#created[@]} created drives"
assert_eq "$attempts" "$(( ${#created[@]} + 1 ))" "creation stopped on the first refusal"
if [[ "$LAST_HTTP_CODE" == "409" ]] && grep -aq "metadata" <<<"$last_body"; then
  _ok "metadata exhaustion returned 409 naming the metadata limit"
else
  fail_assert "metadata exhaustion was not reached (code=$LAST_HTTP_CODE body=$(head -c 300 <<<"$last_body"))"
fi
if (( ${#created[@]} > 0 )); then
  assert_eq "$(http_get /drives; json_get 'length')" "${#created[@]}" "catalog contains exactly the created drives"
fi
# `admit_create` refuses when used + metadata_reserve_blocks crosses the
# percentage limit, so raw usage legitimately stops a reserve short of it.
meta_total="${POOL_META_TOTAL:-0}"
if (( meta_total > 0 )); then
  reserve_percent=$(( (META_RESERVE_BLOCKS * 100 + meta_total - 1) / meta_total ))
  if (( ${POOL_META_PERCENT:-0} + reserve_percent >= META_LIMIT_PERCENT )); then
    _ok "metadata usage ${POOL_META_PERCENT}% plus the ${reserve_percent}% reserve reaches the ${META_LIMIT_PERCENT}% limit"
  else
    fail_assert "metadata usage ${POOL_META_PERCENT:-?}% plus the ${reserve_percent}% reserve is below the ${META_LIMIT_PERCENT}% limit"
  fi
else
  fail_assert "pool metadata totals are unavailable"
fi

# Recovery: delete drives until a create succeeds, then prove a fresh create.
recovered=""
deleted_for_recovery=0
while (( deleted_for_recovery < ${#created[@]} )); do
  delete_drive_ok "${created[$deleted_for_recovery]}"
  deleted_for_recovery=$((deleted_for_recovery + 1))
  http_post /drives '{"sizeMB":40,"encrypted":true,"filesystem":"none","ephemeral":false}'
  if [[ "$LAST_HTTP_CODE" == "201" ]]; then
    recovered=$(json_get '.driveID')
    own drive "$recovered"
    break
  fi
done
if [[ -n "$recovered" ]]; then
  _ok "drive create recovered after deleting $deleted_for_recovery volumes"
else
  fail_assert "metadata did not recover after deleting every created drive"
fi
if [[ -n "$recovered" ]]; then delete_drive_ok "$recovered"; fi
# Delete the remaining volumes (skip the ones already deleted for recovery).
for ((i = deleted_for_recovery; i < ${#created[@]}; i++)); do
  delete_drive_ok "${created[$i]}"
done
http_get /drives
assert_eq "$(json_get 'length')" "0" "metadata scenario leaves no drives"

stop_server KILL
pool_cleanup || fail_assert "private metadata-exhaustion pool cleanup"
scenario_finish passed passed
trap - EXIT
