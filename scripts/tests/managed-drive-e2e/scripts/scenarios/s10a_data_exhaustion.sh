#!/usr/bin/env bash
# S10a: real thin-pool DATA exhaustion and recovery. A small private pool is
# filled through a real guest with two attached 240 MiB drives until the
# configured admission limit is crossed; a new drive is refused with 409, then
# deleting the writers frees blocks and a create succeeds again.
export DRIVE_E2E_PROFILE=s10a
export DRIVE_E2E_POOL_DATA_MB="${DRIVE_E2E_S10A_POOL_DATA_MB:-512}"
export DRIVE_E2E_POOL_META_MB="${DRIVE_E2E_S10A_POOL_META_MB:-64}"
export DRIVE_E2E_MAX_DRIVES="${DRIVE_E2E_S10A_MAX_DRIVES:-8}"
export DRIVE_E2E_MAX_TOTAL_SIZE_MB="${DRIVE_E2E_S10A_MAX_TOTAL_SIZE_MB:-8192}"
export DRIVE_E2E_MAX_SIZE_MB="${DRIVE_E2E_S10A_MAX_SIZE_MB:-2048}"
# Each 240 MiB drive has a ~224 MiB LUKS payload, so two drives cannot hold the
# 450 MiB that 88% of a 512 MiB pool would need. Fill 200 MiB each and admit at
# 75% instead; admission also projects the drive being created.
export DRIVE_E2E_DATA_LIMIT_PERCENT="${DRIVE_E2E_S10A_DATA_LIMIT_PERCENT:-75}"
export DRIVE_E2E_META_LIMIT_PERCENT="${DRIVE_E2E_S10A_META_LIMIT_PERCENT:-80}"

set -Eeuo pipefail
E2E_ROOT="${E2E_ROOT:-$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)}"
# shellcheck source=../lib.sh
. "$E2E_ROOT/scripts/lib.sh"
s10a_exit() {
  local rc=$?
  set +e
  stop_server KILL
  kill_our_processes --keep-registry
  pool_cleanup
  set -e
  if (( rc != 0 )); then scenario_finish failed failed; fi
  return $rc
}
trap s10a_exit EXIT
scenario_begin s10a_data_exhaustion

pool_prepare
# The profile has its own state root, so the main pass's registry is gone by the
# time this runs; the cold sandbox needs a seeded image in this state's registry.
registry_start
registry_seed_image
start_server
drive_a=$(create_drive 240 true ext4 false)
drive_b=$(create_drive 240 true ext4 false)
attaches=$(jq -cn --arg a "$drive_a" --arg b "$drive_b" \
  '[{driveID:$a,readOnly:false,mountPath:"/mnt/a",source:{driveID:$a}},
    {driveID:$b,readOnly:false,mountPath:"/mnt/b",source:{driveID:$b}}]')
sandbox=$(create_cold_sandbox_with_drives "$attaches" 1200)
wait_sandbox_ready "$sandbox" 600 || die "cold fill sandbox did not become ready"
# ENOSPC is the expected end state of a fill, so the writes must not abort it.
guest_must "$sandbox" '
  set -eu
  for mnt in /mnt/a /mnt/b; do
    dd if=/dev/zero of=$mnt/fill.bin bs=1M count=200 conv=fsync status=none || true
  done
  sync
' fill-drives
log "guest wrote up to 400 MiB across two thin-backed drives"
pool_usage || die "pool usage unavailable after fill"
log "pool after fill: data=${POOL_DATA_USED}/${POOL_DATA_TOTAL} (${POOL_DATA_PERCENT}%) meta=${POOL_META_PERCENT}%"
if (( POOL_DATA_PERCENT >= DATA_LIMIT_PERCENT )); then
  _ok "thin data usage reached ${POOL_DATA_PERCENT}% (limit ${DATA_LIMIT_PERCENT}%)"
else
  fail_assert "fill reached only ${POOL_DATA_PERCENT}% of the data limit"
fi

http_post /drives '{"sizeMB":64,"encrypted":true,"filesystem":"ext4","ephemeral":false}'
expect_code 409 "drive create refused after data exhaustion"
assert_contains "$LAST_HTTP_BODY" "data" "data-exhaustion error names the data limit"
if [[ -n "$(json_get '.driveID // empty')" ]]; then fail_assert "refused create still returned a drive id"; fi

delete_sandbox_ok "$sandbox"
wait_drive_state "$drive_a" ready 120 || fail_assert "fill drive A ready after sandbox delete"
wait_drive_state "$drive_b" ready 120 || fail_assert "fill drive B ready after sandbox delete"
delete_drive_ok "$drive_a"
delete_drive_ok "$drive_b"
deadline=$((SECONDS + 90))
while (( SECONDS < deadline )); do
  pool_usage || true
  if [[ "${POOL_DATA_PERCENT:-100}" -lt "$DATA_LIMIT_PERCENT" ]]; then break; fi
  sleep 1
done
pool_usage || die "pool usage unavailable after recovery"
if (( POOL_DATA_PERCENT < DATA_LIMIT_PERCENT )); then
  _ok "deleting the fill drives recovered data usage to ${POOL_DATA_PERCENT}%"
else
  fail_assert "data usage did not recover after deleting the fill drives (${POOL_DATA_PERCENT}%)"
fi
recovered=$(create_drive 64 true ext4 false)
delete_drive_ok "$recovered"

stop_server KILL
kill_our_processes --keep-registry
pool_cleanup || fail_assert "private data-exhaustion pool cleanup"
scenario_finish passed passed
trap - EXIT
