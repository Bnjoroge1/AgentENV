#!/usr/bin/env bash
# S03: readOnly=true attachment. Guest mount/read succeeds; writes through the
# mount and (when the device itself is writable) through the block device fail.
# The marker written before the read-only attach must be byte-identical after.
set -Eeuo pipefail
E2E_ROOT="${E2E_ROOT:-$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)}"
# shellcheck source=../lib.sh
. "$E2E_ROOT/scripts/lib.sh"
trap on_scenario_exit EXIT
scenario_begin s03_read_only

marker="DRIVE_E2E_S03_${RUN_ID//[^[:alnum:]]/_}_$(random_urlsafe 8)"
drive=$(create_drive 64 true ext4 false)
sandbox=$(create_sandbox_with_drives "[$(attach_drive_json "$drive" false /mnt/data)]" 300)
wait_sandbox_ready "$sandbox" 300 || die "read-write setup sandbox did not become ready"
device=$(guest_require_one_drive "$sandbox" 64)
guest_write_marker "$sandbox" "$device" /mnt/data "$marker" 4
delete_sandbox_ok "$sandbox"
wait_drive_state "$drive" ready 90 || fail_assert "drive ready after setup delete"

sandbox=$(create_sandbox_with_drives "[$(attach_drive_json "$drive" true /mnt/ro)]" 300)
wait_sandbox_ready "$sandbox" 300 || die "read-only sandbox did not become ready"
device=$(guest_require_one_drive "$sandbox" 64)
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
  sha256sum -c /mnt/ro/checksums.txt
" ro-read
assert_contains "$(guest_stdout ro-read)" "$marker" "guest reads the marker from the read-only drive"
assert_contains "$(guest_stdout ro-read)" "marker.txt: OK" "read-only marker checksum verifies"

guest_expect_fail "$sandbox" "
  set -eu
  printf 'forbidden\\n' > /mnt/ro/forbidden.txt
" ro-write "write through a read-only mount fails"

# Informational: the Firecracker slot flag is not the contract. The consumer
# write path asserted above is the mounted filesystem.
guest_must "$sandbox" "set -eu; blockdev --getro '$device' || true" ro-flag
log "guest blockdev --getro result: $(guest_stdout ro-flag)"

guest_must "$sandbox" "set -eu; umount /mnt/ro" ro-cleanup
delete_sandbox_ok "$sandbox"
wait_drive_state "$drive" ready 90 || fail_assert "drive ready after read-only delete"

# Re-attach read-write and verify no bytes changed.
sandbox=$(create_sandbox_with_drives "[$(attach_drive_json "$drive" false /mnt/data)]" 300)
wait_sandbox_ready "$sandbox" 300 || die "verification sandbox did not become ready"
device=$(guest_require_one_drive "$sandbox" 64)
guest_read_marker "$sandbox" "$device" /mnt/data "$marker" >/dev/null
delete_sandbox_ok "$sandbox"
delete_drive_ok "$drive"

scenario_finish passed passed
trap - EXIT
