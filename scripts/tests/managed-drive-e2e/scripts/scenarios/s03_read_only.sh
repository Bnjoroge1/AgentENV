#!/usr/bin/env bash
# S03: readOnly=true attachment. Guest mount/read succeeds; writes through the
# mounted filesystem and the raw guest block device are rejected. Data written
# through the guest filesystem before attachment remains byte-identical.
set -Eeuo pipefail
E2E_ROOT="${E2E_ROOT:-$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)}"
# shellcheck source=../lib.sh
. "$E2E_ROOT/scripts/lib.sh"
trap on_scenario_exit EXIT
scenario_begin s03_read_only

marker="DRIVE_E2E_S03_${RUN_ID//[^[:alnum:]]/_}_$(random_urlsafe 8)"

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
drive=$(create_drive 64 true ext4 false)
sandbox=$(create_sandbox_with_drives "[$(attach_drive_json "$drive" false /mnt/data)]" 300)
wait_sandbox_ready "$sandbox" 300 || die "read-write setup sandbox did not become ready"
require_guest_drive "$sandbox" "$drive" "read-write setup"
device="$DEVICE"
guest_write_marker "$sandbox" "$device" /mnt/data "$marker" 4
delete_sandbox_ok "$sandbox"
wait_drive_state "$drive" ready 90 || fail_assert "drive ready after setup delete"

sandbox=$(create_sandbox_with_drives "[$(attach_drive_json "$drive" true /mnt/ro)]" 300)
wait_sandbox_ready "$sandbox" 300 || die "read-only sandbox did not become ready"
require_guest_drive "$sandbox" "$drive" "read-only sandbox"
device="$DEVICE"
save_host_snapshot read-only-attached

# Mount rw is allowed to fail (Firecracker read-only device) or to succeed
# (snapshot slot); if it succeeds, a write through the mount must fail.
guest_must "$sandbox" "
  set -eu
  mkdir -p /mnt/ro
  if mount -t ext4 -o rw '$device' /mnt/ro 2>/tmp/ro-mount.err; then
    echo mounted-rw
  else
    echo mount-rw-refused
    cat /tmp/ro-mount.err
  fi
" ro-mount-probe
rw_probe=$(guest_stdout ro-mount-probe | head -n 1)
if [[ "$rw_probe" == "mounted-rw" ]]; then
  guest_expect_fail "$sandbox" "
    set -eu
    printf 'should-not-write\\n' > /mnt/ro/forbidden.txt
  " ro-mount-write "write through a read-write mount of a read-only drive fails"
  guest_must "$sandbox" "set -eu; umount /mnt/ro" ro-unmount
else
  _ok "read-write mount of a read-only drive was refused"
fi

# Read-only mount and data integrity.
guest_must "$sandbox" "
  set -eu
  if mountpoint -q /mnt/ro; then umount /mnt/ro; fi
  mount -t ext4 -o ro '$device' /mnt/ro
  head -n 1 /mnt/ro/marker.txt
  ( cd /mnt/ro && sha256sum -c checksums.txt )
" ro-read
assert_contains "$(guest_stdout ro-read)" "$marker" "guest reads the marker from the read-only drive"
assert_contains "$(guest_stdout ro-read)" "marker.txt: OK" "read-only marker checksum verifies"

guest_expect_fail "$sandbox" "
  set -eu
  printf 'forbidden\\n' > /mnt/ro/forbidden.txt
" ro-write "write through a read-only mount fails"

# Read-only is a consumer contract: a guest-root process must not bypass it
# through the raw virtio block device, even when the restored slot is writable.
guest_expect_fail "$sandbox" "
  set -eu
  test -b '$device'
  dd if=/dev/zero of='$device' bs=4096 count=1 conv=notrunc,fsync status=none
" ro-raw-device-write "write through the raw device of a read-only drive fails"
raw_write_stderr=$(cat "$SCENARIO_EVIDENCE/guest/ro-raw-device-write.err")
if grep -Eiq 'read-only file system|input/output error|i/o error' <<<"$raw_write_stderr"; then
  _ok "raw-device write was rejected by the read-only backing path"
else
  fail_assert "raw-device write failed for an unexpected reason: $raw_write_stderr"
fi
guest_must "$sandbox" "
  set -eu
  ( cd /mnt/ro && sha256sum -c checksums.txt )
" ro-integrity-after-raw-probe

guest_must "$sandbox" "set -eu; umount /mnt/ro" ro-cleanup
delete_sandbox_ok "$sandbox"
wait_drive_state "$drive" ready 90 || fail_assert "drive ready after read-only delete"

# Re-attach read-write and verify no bytes changed.
sandbox=$(create_sandbox_with_drives "[$(attach_drive_json "$drive" false /mnt/data)]" 300)
wait_sandbox_ready "$sandbox" 300 || die "verification sandbox did not become ready"
require_guest_drive "$sandbox" "$drive" "read-only reattach verification"
device="$DEVICE"
guest_read_marker "$sandbox" "$device" /mnt/data "$marker" >/dev/null
delete_sandbox_ok "$sandbox"
delete_drive_ok "$drive"

scenario_finish passed passed
trap - EXIT
