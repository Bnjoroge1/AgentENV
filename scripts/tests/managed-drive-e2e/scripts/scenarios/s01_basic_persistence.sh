#!/usr/bin/env bash
# S01: 1 GiB managed drive created over the API, attached read-write to a real
# guest, marker + checksums written and read back, detach/reattach persists data,
# and the CLI drive/start surface works against the same node.
set -Eeuo pipefail
E2E_ROOT="${E2E_ROOT:-$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)}"
# shellcheck source=../lib.sh
. "$E2E_ROOT/scripts/lib.sh"
trap on_scenario_exit EXIT
scenario_begin s01_basic_persistence

marker="DRIVE_E2E_S01_${RUN_ID//[^[:alnum:]]/_}_$(random_urlsafe 8)"
local_drive=$(create_drive 1024 true ext4 false)
attach=$(attach_drive_json "$local_drive" false /mnt/data)
sandbox=$(create_sandbox_with_drives "[$attach]" 600)
wait_sandbox_ready "$sandbox" 300 || die "sandbox with 1GiB drive did not become ready"
assert_eq "$(jq -r '.state' <<<"$(curl -fsS -H "X-API-Key: $API_KEY" "$API_BASE/drives/$local_drive")")" "attached" "drive state is attached while sandbox runs"
save_host_snapshot after-attach
guest_require_one_drive "$sandbox" "$local_drive" || die "cannot resolve the attached drive in guest"
device=$DRIVE_DEV
assert_eq "$DRIVE_GUEST_SECTORS" "$DRIVE_HOST_SECTORS" "guest capacity matches dm-crypt payload ($DRIVE_HOST_BYTES bytes)"
guest_write_marker "$sandbox" "$device" /mnt/data "$marker" 16
guest_read_marker "$sandbox" "$device" /mnt/data "$marker" >/dev/null
# The checksum file written by guest_write_marker must verify on this mount.
guest_must "$sandbox" "
  set -eu
  mkdir -p /mnt/data
  mount -t ext4 -o ro '$device' /mnt/data
  ( cd /mnt/data && sha256sum -c checksums.txt )
  umount /mnt/data
" checksum-after-write
delete_sandbox_ok "$sandbox"
wait_drive_state "$local_drive" ready 90 || fail_assert "persistent drive returned to ready after sandbox delete"

# Detach/reattach through a fresh sandbox.
sandbox=$(create_sandbox_with_drives "[$(attach_drive_json "$local_drive" false /mnt/data)]" 600)
wait_sandbox_ready "$sandbox" 300 || die "second sandbox did not become ready"
guest_require_one_drive "$sandbox" "$local_drive" || die "cannot resolve the attached drive in guest"
device=$DRIVE_DEV
assert_eq "$DRIVE_GUEST_SECTORS" "$DRIVE_HOST_SECTORS" "guest capacity matches dm-crypt payload ($DRIVE_HOST_BYTES bytes)"
guest_read_marker "$sandbox" "$device" /mnt/data "$marker" >/dev/null
delete_sandbox_ok "$sandbox"
wait_drive_state "$local_drive" ready 90 || fail_assert "drive ready after second delete"

# CLI surface: drive get and start --drive-id UUID:rw -d.
out="$SCENARIO_EVIDENCE/cli-drive-get.txt"
aenv_cli drive get "$local_drive" > "$out" 2> "$out.err" || fail_assert "aenv drive get failed"
assert_file_contains "$out" "$local_drive" "aenv drive get prints the drive id"
set +e
aenv_cli start "$(base_template)" --drive-id "$local_drive:rw" -d > "$SCENARIO_EVIDENCE/cli-start.out" 2> "$SCENARIO_EVIDENCE/cli-start.err"
cli_rc=$?
set -e
assert_eq "$cli_rc" "0" "aenv start --drive-id <uuid>:rw -d exits 0"
cli_sandbox=$(tail -n 1 "$SCENARIO_EVIDENCE/cli-start.out" | tr -d '[:space:]')
[[ "$cli_sandbox" =~ ^[0-9a-f-]{36}$ ]] || die "aenv start did not print a sandbox id: $cli_sandbox"
own sandbox "$cli_sandbox"
wait_sandbox_ready "$cli_sandbox" 300 || die "CLI-started sandbox did not become ready"
guest_require_one_drive "$cli_sandbox" "$local_drive" || die "cannot resolve the attached drive in guest"
device=$DRIVE_DEV
assert_eq "$DRIVE_GUEST_SECTORS" "$DRIVE_HOST_SECTORS" "guest capacity matches dm-crypt payload ($DRIVE_HOST_BYTES bytes)"
# `aenv start --drive-id` already mounted the drive at /mnt/<drive-id>; mounting
# the device at a second path fails with EBUSY, so read through the path the CLI
# chose (the helper unmounts and remounts read-only at that same path).
guest_read_marker "$cli_sandbox" "$device" "/mnt/$local_drive" "$marker" >/dev/null
delete_sandbox_ok "$cli_sandbox"
wait_drive_state "$local_drive" ready 90 || fail_assert "drive ready after CLI sandbox delete"

# Delete the drive and prove all engine resources are gone.
delete_drive_ok "$local_drive"
thin=$(drive_thin_name "$local_drive")
crypt=$(drive_crypt_name "$local_drive")
dm_assert_absent "$thin" "thin mapping removed after drive delete"
dm_assert_absent "$crypt" "LUKS mapper removed after drive delete"
assert_eq "$(dmsetup info "$POOL" >/dev/null 2>&1; echo $?)" "0" "private thin pool remains after drive delete"

scenario_finish passed passed
trap - EXIT
