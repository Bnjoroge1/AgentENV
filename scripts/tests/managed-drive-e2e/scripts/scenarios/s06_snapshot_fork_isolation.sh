#!/usr/bin/env bash
# S06: managed drives are never captured/inherited. Snapshot and fork with a
# managed drive must be explicit 400 refusals with the source still running.
# Diskless forks can bind one new drive through fork.attachedDrives before child
# resume; this is launch-time binding, not post-fork guest hotplug.
set -Eeuo pipefail
E2E_ROOT="${E2E_ROOT:-$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)}"
# shellcheck source=../lib.sh
. "$E2E_ROOT/scripts/lib.sh"
trap on_scenario_exit EXIT
scenario_begin s06_snapshot_fork_isolation

marker_a="DRIVE_E2E_S06A_${RUN_ID//[^[:alnum:]]/_}_$(random_urlsafe 8)"
marker_b="DRIVE_E2E_S06B_${RUN_ID//[^[:alnum:]]/_}_$(random_urlsafe 8)"

require_guest_drive() {
  local sandbox_id=$1 drive_id=$2 label=$3
  if ! guest_require_one_drive "$sandbox_id" "$drive_id" >/dev/null; then
    fail_assert "$label guest drive discovery and host dm-crypt capacity lookup succeed"
    return 1
  fi
  assert_eq "$DRIVE_GUEST_SECTORS" "$DRIVE_HOST_SECTORS" \
    "$label guest sector capacity matches the host dm-crypt mapper"
  DEVICE="$DRIVE_DEV"
}
drive_a=$(create_drive 64 true ext4 false)
drive_b=$(create_drive 64 true ext4 false)

# --- refusal while a managed drive is attached ----------------------------
parent=$(create_sandbox_with_drives "[$(attach_drive_json "$drive_a" false /mnt/a)]" 600)
wait_sandbox_ready "$parent" 300 || die "parent with managed drive did not become ready"
require_guest_drive "$parent" "$drive_a" "managed-drive source"
device="$DEVICE"
guest_write_marker "$parent" "$device" /mnt/a "$marker_a" 4

http_post "/sandboxes/$parent/snapshots" "{\"name\":\"drive-e2e-refused-${RUN_ID//[^[:alnum:]]/_}\"}"
expect_code 400 "snapshot of a sandbox with a managed drive is refused"
http_get "/sandboxes/$parent"
assert_eq "$(json_get '.state')" "running" "snapshot refusal leaves the source running"
http_get "/drives/$drive_a"
assert_eq "$(json_get '.state')" "attached" "snapshot refusal keeps the drive attached"

http_post "/sandboxes/$parent/fork" '{"count":1,"timeout":300}'
expect_code 400 "fork of a sandbox with a managed drive is refused"
http_get "/sandboxes/$parent"
assert_eq "$(json_get '.state')" "running" "fork refusal leaves the source running"
require_guest_drive "$parent" "$drive_a" "refused-fork source"
device="$DEVICE"
guest_read_marker "$parent" "$device" /mnt/a "$marker_a" >/dev/null
http_get "/v2/sandboxes"
if [[ "$LAST_HTTP_CODE" == "200" ]]; then
  children=$(json_get '[.[] | select(.templateID != null)] | length')
  log "sandboxes after refused fork: $children"
fi
delete_sandbox_ok "$parent"
wait_drive_state "$drive_a" ready 90 || fail_assert "drive ready after refused-capture parent delete"

# --- fork without any managed drive --------------------------------------
parent2=$(create_sandbox_with_drives '[]' 600)
wait_sandbox_ready "$parent2" 300 || die "diskless fork parent did not become ready"
body='{"count":2,"timeout":300}'
http_post "/sandboxes/$parent2/fork" "$body"
expect_code 201 "fork a diskless sandbox"
fork_ids=()
while IFS= read -r id; do fork_ids+=("$id"); done < <(json_get '[.[].sandbox.sandboxID] | .[]')
assert_eq "${#fork_ids[@]}" "2" "fork returned two successful children"
for id in "${fork_ids[@]}"; do own sandbox "$id"; done
for id in "${fork_ids[@]}"; do
  wait_sandbox_ready "$id" 300 || die "fork child $id did not become ready"
  guest_assert_no_extra_disk "$id"
done
http_get "/drives/$drive_a"
assert_eq "$(json_get '.state')" "ready" "fork children did not inherit a managed drive"
http_get "/drives/$drive_b"
assert_eq "$(json_get '.state')" "ready" "second drive remains unattached after fork"
for id in "${fork_ids[@]}"; do delete_sandbox_ok "$id"; done
delete_sandbox_ok "$parent2"

# --- fork a diskless parent with a new managed drive before child resume ----
drive_c=$(create_drive 64 true ext4 false)
parent3=$(create_sandbox_with_drives '[]' 600)
wait_sandbox_ready "$parent3" 300 || die "diskless fork-source parent3 did not become ready"
fork_attach=$(attach_drive_json "$drive_c" false /mnt/fork)
fork_body=$(jq -cn --argjson drives "[$fork_attach]" '{count:1,timeout:300,attachedDrives:$drives}')
http_post "/sandboxes/$parent3/fork" "$fork_body"
expect_code 201 "fork a diskless parent and bind a new managed drive before child resume"
fork_child=$(json_get '.[0].sandbox.sandboxID // empty')
[[ -n "$fork_child" ]] || die "fork-with-drive returned no child sandbox"
own sandbox "$fork_child"
wait_sandbox_ready "$fork_child" 300 || die "fork-with-drive child did not become ready"
wait_drive_state "$drive_c" attached 90 || fail_assert "fork child owns the new managed drive"
require_guest_drive "$fork_child" "$drive_c" "fork child"
fork_dev="$DEVICE"
fork_marker="DRIVE_E2E_S06C_${RUN_ID//[^[:alnum:]]/_}_$(random_urlsafe 8)"
guest_write_marker "$fork_child" "$fork_dev" /mnt/fork "$fork_marker" 4
guest_read_marker "$fork_child" "$fork_dev" /mnt/fork "$fork_marker" >/dev/null
guest_assert_no_extra_disk "$parent3"
http_get "/drives/$drive_c"
assert_eq "$(json_get '.state')" "attached" "fork drive attached to the child, not the source"
# A count greater than one cannot share one exclusive drive.
bad_fork=$(jq -cn --argjson drives "[$fork_attach]" '{count:2,timeout:300,attachedDrives:$drives}')
http_post "/sandboxes/$parent3/fork" "$bad_fork"
expect_code 400 "fork with attachedDrives and count>1 is rejected"
http_get "/sandboxes/$parent3"
assert_eq "$(json_get '.state')" "running" "rejected fork leaves the source running"
delete_sandbox_ok "$fork_child"
wait_drive_state "$drive_c" ready 90 || fail_assert "fork drive ready after child delete"
delete_drive_ok "$drive_c"
delete_sandbox_ok "$parent3"

# --- sibling isolation from the same template ----------------------------
sibling_a=$(create_sandbox_with_drives "[$(attach_drive_json "$drive_a" false /mnt/a)]" 600)
wait_sandbox_ready "$sibling_a" 300 || die "sibling A did not become ready"
require_guest_drive "$sibling_a" "$drive_a" "sibling A"
dev_a="$DEVICE"
guest_write_marker "$sibling_a" "$dev_a" /mnt/a "$marker_a" 4

sibling_b=$(create_sandbox_with_drives "[$(attach_drive_json "$drive_b" false /mnt/b)]" 600)
wait_sandbox_ready "$sibling_b" 300 || die "sibling B did not become ready"
require_guest_drive "$sibling_b" "$drive_b" "sibling B"
dev_b="$DEVICE"
guest_write_marker "$sibling_b" "$dev_b" /mnt/b "$marker_b" 4

guest_read_marker "$sibling_a" "$dev_a" /mnt/a "$marker_a" >/dev/null
guest_read_marker "$sibling_b" "$dev_b" /mnt/b "$marker_b" >/dev/null
guest_expect_ok "$sibling_a" "
  set -eu
  if grep -R -q '$marker_b' /mnt; then exit 1; fi
" sibling-a-isolation "sibling A cannot see sibling B's drive marker"
guest_expect_ok "$sibling_b" "
  set -eu
  if grep -R -q '$marker_a' /mnt; then exit 1; fi
" sibling-b-isolation "sibling B cannot see sibling A's drive marker"

delete_sandbox_ok "$sibling_a"
delete_sandbox_ok "$sibling_b"
wait_drive_state "$drive_a" ready 90 || fail_assert "sibling A drive ready after delete"
wait_drive_state "$drive_b" ready 90 || fail_assert "sibling B drive ready after delete"
delete_drive_ok "$drive_a"
delete_drive_ok "$drive_b"

scenario_finish passed passed
trap - EXIT
