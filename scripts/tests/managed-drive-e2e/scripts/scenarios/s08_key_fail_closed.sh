#!/usr/bin/env bash
# S08: encryption key fail-closed behaviour. Missing/corrupt/mode/symlink master
# keys make the drive subsystem unavailable; a wrong but well-formed key is
# detected when a ready drive is verified. The correct key restores access.
set -Eeuo pipefail
E2E_ROOT="${E2E_ROOT:-$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)}"
# shellcheck source=../lib.sh
. "$E2E_ROOT/scripts/lib.sh"

key_path=$(master_key_path)
backup="$STATE/s08-master.key.backup"
restore_key() {
  if [[ -f "$backup" ]]; then
    rm -f "$key_path"
    cp -p "$backup" "$key_path"
    chmod 600 "$key_path"
  fi
}
s08_exit() {
  local rc=$?
  set +e
  restore_key
  if ! server_up; then
    stop_server KILL
    ( start_server recovery ) || true
  fi
  set -e
  if (( rc != 0 )); then scenario_finish failed failed; fi
  return $rc
}
trap s08_exit EXIT
scenario_begin s08_key_fail_closed

marker="DRIVE_E2E_S08_${RUN_ID//[^[:alnum:]]/_}_$(random_urlsafe 8)"
kd=$(create_drive 64 true ext4 false)
cp -p "$key_path" "$backup"
chmod 600 "$backup"
assert_master_key_shape
sandbox=$(create_sandbox_with_drives "[$(attach_drive_json "$kd" false /mnt/data)]" 3600)
wait_sandbox_ready "$sandbox" 300 || die "key-test sandbox did not become ready"
guest_require_one_drive "$sandbox" "$kd" || die "cannot resolve the attached drive in guest"
device=$DRIVE_DEV
assert_eq "$DRIVE_GUEST_SECTORS" "$DRIVE_HOST_SECTORS" "guest capacity matches dm-crypt payload ($DRIVE_HOST_BYTES bytes)"
guest_write_marker "$sandbox" "$device" /mnt/data "$marker" 4
http_post "/sandboxes/$sandbox/pause" '{}'
expect_code 204 "pause key-test sandbox"
wait_sandbox_state "$sandbox" paused 90 || fail_assert "key-test sandbox paused"
probe=$(create_drive 64 true none false)

attach_probe_body=$(jq -cn --arg tpl "$(base_template)" --arg id "$probe" \
  '{templateID:$tpl,timeout:300,secure:true,autoPause:false,
    attachedDrives:[{driveID:$id,readOnly:false,mountPath:"/mnt/probe",source:{driveID:$id}}]}')

fault_missing() { rm -f "$key_path"; }
fault_corrupt() { rm -f "$key_path"; printf 'not-a-master-key\n' > "$key_path"; chmod 600 "$key_path"; }
fault_mode() { chmod 0644 "$key_path"; }
fault_symlink() { rm -f "$key_path"; ln -s "$backup" "$key_path"; }

run_manager_unavailable_case() {
  local name=$1
  stop_server KILL
  kill_our_processes --keep-registry
  "fault_$name"
  start_server "key-$name"
  http_get "/drives"
  expect_code 500 "GET /drives fails closed with $name master key"
  http_get "/drives/$kd"
  expect_code 500 "GET drive fails closed with $name master key"
  http_post /sandboxes "$attach_probe_body"
  expect_code 500 "sandbox attach fails closed with $name master key"
  if [[ -n "$(json_get '.sandboxID // empty')" ]]; then fail_assert "attach with $name key created a sandbox"; fi
  restore_key
  stop_server TERM
  start_server "key-$name-restored"
  http_get "/drives"
  expect_code 200 "drive API recovers after restoring the $name-key file"
  http_get "/drives/$kd"
  assert_eq "$(json_get '.state')" "attached" "attached drive survives $name-key fault"
}

run_manager_unavailable_case missing
run_manager_unavailable_case corrupt
run_manager_unavailable_case mode
run_manager_unavailable_case symlink
assert_master_key_shape

# --- wrong but well-formed key --------------------------------------------
wrong=$(create_drive 64 true ext4 false)
wrong_sandbox=$(create_sandbox_with_drives "[$(attach_drive_json "$wrong" false /mnt/wrong)]" 300)
wait_sandbox_ready "$wrong_sandbox" 300 || die "wrong-key sandbox did not become ready"
delete_sandbox_ok "$wrong_sandbox"
wait_drive_state "$wrong" ready 90 || fail_assert "wrong-key drive ready"

stop_server KILL
kill_our_processes --keep-registry
rm -f "$key_path"
random_urlsafe 32 > "$key_path"
chmod 600 "$key_path"
start_server key-wrong
http_get "/drives/$wrong"
expect_code 200 "well-formed wrong key still allows reading drive metadata"
assert_eq "$(json_get '.state')" "failed" "reconcile marks a ready encrypted drive failed under a wrong key"
wrong_attach=$(jq -cn --arg tpl "$(base_template)" --arg id "$wrong" \
  '{templateID:$tpl,timeout:300,secure:true,autoPause:false,
    attachedDrives:[{driveID:$id,readOnly:false,mountPath:"/mnt/wrong",source:{driveID:$id}}]}')
http_post /sandboxes "$wrong_attach"
expect_code_in "409 500" "attach with a wrong master key fails closed"
if [[ -n "$(json_get '.sandboxID // empty')" ]]; then fail_assert "wrong key attach created a sandbox"; fi
http_delete "/drives/$wrong"
expect_code_in "204 404" "failed drive remains deletable under a wrong key"
wait_drive_gone "$wrong" 30 || true
unown drive "$wrong"

restore_key
stop_server TERM
start_server key-wrong-restored
assert_master_key_shape
# Correct key works on a fresh drive.
fresh=$(create_drive 64 true ext4 false)
fresh_sandbox=$(create_sandbox_with_drives "[$(attach_drive_json "$fresh" false /mnt/fresh)]" 300)
wait_sandbox_ready "$fresh_sandbox" 300 || die "post-recovery sandbox did not become ready"
guest_require_one_drive "$fresh_sandbox" "$fresh" || die "cannot resolve the attached drive in guest"
fresh_dev=$DRIVE_DEV
assert_eq "$DRIVE_GUEST_SECTORS" "$DRIVE_HOST_SECTORS" "fresh guest capacity matches dm-crypt payload ($DRIVE_HOST_BYTES bytes)"
fresh_marker="DRIVE_E2E_S08_FRESH_${RUN_ID//[^[:alnum:]]/_}_$(random_urlsafe 8)"
guest_write_marker "$fresh_sandbox" "$fresh_dev" /mnt/fresh "$fresh_marker" 2
guest_read_marker "$fresh_sandbox" "$fresh_dev" /mnt/fresh "$fresh_marker" >/dev/null
delete_sandbox_ok "$fresh_sandbox"
delete_drive_ok "$fresh"

# --- resume the original paused sandbox with the correct key --------------
http_post "/sandboxes/$sandbox/resume" '{}'
expect_code 201 "resume key-test sandbox after key recovery"
wait_sandbox_ready "$sandbox" 300 || die "key-test sandbox did not resume"
guest_require_one_drive "$sandbox" "$kd" || die "cannot resolve the attached drive in guest"
device=$DRIVE_DEV
assert_eq "$DRIVE_GUEST_SECTORS" "$DRIVE_HOST_SECTORS" "guest capacity matches dm-crypt payload ($DRIVE_HOST_BYTES bytes)"
guest_read_marker "$sandbox" "$device" /mnt/data "$marker" >/dev/null
delete_sandbox_ok "$sandbox"
wait_drive_state "$kd" ready 90 || fail_assert "key-test drive ready after delete"
delete_drive_ok "$kd"
delete_drive_ok "$probe"
assert_master_key_shape

scenario_finish passed passed
trap - EXIT
