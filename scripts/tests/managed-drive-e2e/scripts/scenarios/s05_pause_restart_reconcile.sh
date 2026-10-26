#!/usr/bin/env bash
# S05: pause/resume retention, crash restart reconciliation, stale-mapping
# repair, and orphan inventory for a persistent managed drive.
set -Eeuo pipefail
E2E_ROOT="${E2E_ROOT:-$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)}"
# shellcheck source=../lib.sh
. "$E2E_ROOT/scripts/lib.sh"
trap on_scenario_exit EXIT
scenario_begin s05_pause_restart_reconcile

marker="DRIVE_E2E_S05_${RUN_ID//[^[:alnum:]]/_}_$(random_urlsafe 8)"
drive=$(create_drive 128 true ext4 false)
sandbox=$(create_sandbox_with_drives "[$(attach_drive_json "$drive" false /mnt/data)]" 600)
wait_sandbox_ready "$sandbox" 300 || die "sandbox with drive did not become ready"
guest_require_one_drive "$sandbox" "$drive" || die "cannot resolve the attached drive in guest"
device=$DRIVE_DEV
assert_eq "$DRIVE_GUEST_SECTORS" "$DRIVE_HOST_SECTORS" "guest capacity matches dm-crypt payload ($DRIVE_HOST_BYTES bytes)"
guest_write_marker "$sandbox" "$device" /mnt/data "$marker" 8
# Capture the thin device id while the drive is mapped: the catalog is a
# RocksDB database, so the live device-mapper table is the only readable
# source. The stale-mapping probe below needs this id after the drive is
# detached.
drive_thin_id=$(catalog_thin_id "$drive")
[[ -n "$drive_thin_id" ]] || die "could not read thinId for $drive from dmsetup"
save_host_snapshot before-pause

http_post "/sandboxes/$sandbox/pause" '{}'
expect_code 204 "pause sandbox"
wait_sandbox_state "$sandbox" paused 90 || fail_assert "sandbox reaches paused state"
http_get "/sandboxes/$sandbox"
assert_eq "$(json_get '.state')" "paused" "GET sandbox reports paused"
http_get "/drives/$drive"
assert_eq "$(json_get '.state')" "attached" "paused sandbox retains the drive reservation"
http_delete "/drives/$drive"
expect_code 409 "delete attached drive returns 409"
wait_drive_state "$drive" attached 30 || fail_assert "drive still attached after refused delete"

http_post "/sandboxes/$sandbox/resume" '{}'
expect_code 201 "resume sandbox (201 + Sandbox body)"
wait_sandbox_ready "$sandbox" 300 || die "sandbox did not resume"
guest_require_one_drive "$sandbox" "$drive" || die "cannot resolve the attached drive in guest"
device=$DRIVE_DEV
assert_eq "$DRIVE_GUEST_SECTORS" "$DRIVE_HOST_SECTORS" "guest capacity matches dm-crypt payload ($DRIVE_HOST_BYTES bytes)"
guest_read_marker "$sandbox" "$device" /mnt/data "$marker" >/dev/null

# --- crash restart while paused -------------------------------------------
http_post "/sandboxes/$sandbox/pause" '{}'
expect_code 204 "pause sandbox before crash restart"
wait_sandbox_state "$sandbox" paused 90 || fail_assert "sandbox paused before crash"
stop_server KILL
kill_our_processes --keep-registry
sleep 1
start_server restart
assert_eq "$(curl -sS -H "X-API-Key: $API_KEY" "$API_BASE/drives/$drive" | jq -r '.state')" "attached" "reconcile retained the paused drive attachment"
http_get "/sandboxes/$sandbox"
assert_eq "$LAST_HTTP_CODE" "200" "paused sandbox record restored after crash restart"
assert_eq "$(json_get '.state')" "paused" "restored sandbox is still paused"
save_host_snapshot after-crash-restart
http_post "/sandboxes/$sandbox/resume" '{}'
expect_code 201 "resume sandbox after crash restart"
wait_sandbox_ready "$sandbox" 300 || die "sandbox did not resume after crash restart"
guest_require_one_drive "$sandbox" "$drive" || die "cannot resolve the attached drive in guest"
device=$DRIVE_DEV
assert_eq "$DRIVE_GUEST_SECTORS" "$DRIVE_HOST_SECTORS" "guest capacity matches dm-crypt payload ($DRIVE_HOST_BYTES bytes)"
guest_read_marker "$sandbox" "$device" /mnt/data "$marker" >/dev/null
delete_sandbox_ok "$sandbox"
wait_drive_state "$drive" ready 120 || fail_assert "drive ready after crash-restart sandbox delete"
dm_assert_absent "$(drive_thin_name "$drive")" "thin mapping closed when drive became ready"

# --- ready-drive reconciliation removes a stale mapping -------------------
stop_server TERM
thin_id="$drive_thin_id"
[[ -n "$thin_id" ]] || die "drive thin id was not captured while attached"
stale_thin=$(drive_thin_name "$drive")
dmsetup create "$stale_thin" --table "0 $((128 * 2048)) thin /dev/mapper/$POOL $thin_id"
dmsetup mknodes "$stale_thin" >/dev/null 2>&1 || true
own dm "$stale_thin" '{"role":"stale-mapping-probe"}'
drive_dm_exists "$stale_thin" || die "could not create stale mapping probe"
start_server restart
deadline=$((SECONDS + 120))
while (( SECONDS < deadline )); do
  if ! drive_dm_exists "$stale_thin"; then break; fi
  sleep 0.5
done
dm_assert_absent "$stale_thin" "startup reconcile removed stale mapping for a ready drive"
http_get "/drives/$drive"
assert_eq "$(json_get '.state')" "ready" "drive remains ready after stale-mapping reconcile"

# Attach again: the thin volume (and its data) survived mapping repairs.
sandbox=$(create_sandbox_with_drives "[$(attach_drive_json "$drive" false /mnt/data)]" 600)
wait_sandbox_ready "$sandbox" 300 || die "post-reconcile sandbox did not become ready"
guest_require_one_drive "$sandbox" "$drive" || die "cannot resolve the attached drive in guest"
device=$DRIVE_DEV
assert_eq "$DRIVE_GUEST_SECTORS" "$DRIVE_HOST_SECTORS" "guest capacity matches dm-crypt payload ($DRIVE_HOST_BYTES bytes)"
guest_read_marker "$sandbox" "$device" /mnt/data "$marker" >/dev/null
delete_sandbox_ok "$sandbox"
wait_drive_state "$drive" ready 90 || fail_assert "drive ready after post-reconcile delete"
save_host_snapshot final
delete_drive_ok "$drive"

scenario_finish passed passed
trap - EXIT
