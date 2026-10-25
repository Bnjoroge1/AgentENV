#!/usr/bin/env bash
# S07: at-rest encryption. Guest writes a unique marker through a real ext4
# mount; after sync the underlying thin device must contain a LUKS2 header and
# must not contain the marker. A directly written raw control proves the scan
# detects the same marker. Also scans API/state/logs and process argv.
set -Eeuo pipefail
E2E_ROOT="${E2E_ROOT:-$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)}"
# shellcheck source=../lib.sh
. "$E2E_ROOT/scripts/lib.sh"
trap on_scenario_exit EXIT
scenario_begin s07_encryption_at_rest

marker="DRIVE_E2E_S07_${RUN_ID//[^[:alnum:]]/_}_$(random_urlsafe 12)"
assert_master_key_shape

# --- encrypted drive -------------------------------------------------------
enc=$(create_drive 256 true ext4 false)
enc_sandbox=$(create_sandbox_with_drives "[$(attach_drive_json "$enc" false /mnt/enc)]" 600)
wait_sandbox_ready "$enc_sandbox" 300 || die "encrypted-drive sandbox did not become ready"
guest_require_one_drive "$enc_sandbox" "$enc" || die "cannot resolve the attached drive in guest"
enc_dev=$DRIVE_DEV
assert_eq "$DRIVE_GUEST_SECTORS" "$DRIVE_HOST_SECTORS" "guest capacity matches dm-crypt payload ($DRIVE_HOST_BYTES bytes)"
guest_write_marker "$enc_sandbox" "$enc_dev" /mnt/enc "$marker" 8
guest_must "$enc_sandbox" "set -eu; sync" encrypted-sync
sync
thin=$(drive_thin_name "$enc")
crypt=$(drive_crypt_name "$enc")
drive_dm_exists "$thin" || die "encrypted drive thin mapping missing: $thin"
drive_dm_exists "$crypt" || die "encrypted drive LUKS mapper missing: $crypt"
cryptsetup isLuks "/dev/mapper/$thin" > "$SCENARIO_EVIDENCE/host/luks-header.txt" 2>&1 || fail_assert "encrypted backing has a LUKS2 header"
luks_uuid=$(cryptsetup luksUUID "/dev/mapper/$thin" 2>/dev/null || true)
assert_eq "$luks_uuid" "$enc" "LUKS2 header UUID equals the drive resource id"
cryptsetup status "$crypt" > "$SCENARIO_EVIDENCE/host/crypt-status.txt" 2>&1
if grep -Eiq 'luks2|is active' "$SCENARIO_EVIDENCE/host/crypt-status.txt"; then
  _ok "LUKS mapper is active for the attached drive"
else
  fail_assert "cryptsetup status did not describe an active LUKS mapper"
fi
raw_scan_absent_assert "$enc" "$marker" "guest marker is absent from raw LUKS ciphertext"
# The catalog is a RocksDB directory; scan every file in it for the marker.
if grep -r -a -q -- "$marker" "$STATE/home/drives/catalog.db"; then
  fail_assert "marker is absent from the drive catalog"
else
  _ok "marker is absent from the drive catalog"
fi
assert_file_absent "$STATE/home/logs/server.log" "$marker" "marker is absent from the server log"
printf 'raw scan driver=%s status=absent\n' "$thin" > "$SCENARIO_EVIDENCE/host/raw-encrypted-scan.txt"

# --- raw-scan positive control (no unencrypted drives are allowed anymore) --
# Allocate a throwaway thin volume directly in the private pool, write the
# sentinel to its raw area, and prove the scan detects it. The volume is
# removed afterwards; it is not a managed drive and has no catalog row.
control_thin_id=2000000
control_thin="e2e-raw-scan-control"
dmsetup message "$POOL" 0 "create_thin $control_thin_id"
dmsetup create "$control_thin" --table "0 $((64 * 2048)) thin $POOL $control_thin_id"
dmsetup mknodes "$control_thin" >/dev/null 2>&1 || true
own dm "$control_thin" '{"role":"raw-scan-control"}'
printf '%s' "$marker" | dd of="/dev/mapper/$control_thin" bs=1 seek=$((32 * 1024 * 1024)) conv=notrunc status=none
sync
if grep -a -q -- "$marker" "/dev/mapper/$control_thin"; then
  _ok "raw scan detects a sentinel written directly to a thin device (control)"
else
  fail_assert "raw scan detects a sentinel written directly to a thin device (control)"
fi
dmsetup remove "$control_thin"
dmsetup message "$POOL" 0 "delete $control_thin_id"

# --- catalog / argv / key-material scans ----------------------------------
key_path=$(master_key_path)
key_hex=$(cat "$key_path")
# Wrapped-key envelopes are stored as JSON values inside RocksDB, so the
# algorithm tag and ciphertext are greppable even though the catalog is not
# a JSON file any more.
if grep -r -a -q '"algorithm":"AES-256-GCM"' "$STATE/home/drives/catalog.db"; then
  _ok "encrypted drive stores a wrapped-key envelope"
else
  fail_assert "encrypted drive stores a wrapped-key envelope"
fi
if grep -r -a -q '"ciphertext":"' "$STATE/home/drives/catalog.db"; then
  _ok "wrapped key ciphertext is present"
else
  fail_assert "wrapped key ciphertext is present"
fi
# No per-drive plaintext key files are allowed. The RocksDB catalog directory
# and the identity files are the only expected entries.
key_files=$(find "$STATE/home/drives" -type f ! -path "*/catalog.db/*" ! -name master.key ! -name pool-id -print 2>/dev/null | wc -l | tr -d ' ')
assert_eq "$key_files" "0" "drive state contains no per-drive key files"

# Sample argv while a fresh encrypted drive is provisioned. cryptsetup receives
# the key on stdin (--key-file -), never argv.
sample="$SCENARIO_EVIDENCE/host/argv-samples.txt"
: > "$sample"
(
  for _ in $(seq 1 80); do
    for p in /proc/[0-9]*/cmdline; do
      line=$(tr '\0' ' ' < "$p" 2>/dev/null || true)
      case "$line" in
        *cryptsetup*|*dmsetup*|*mkfs.ext4*|*"$SERVER_BIN"*|*firecracker*|*uvm-ublk*)
          printf '%s\n' "$line" >> "$sample" ;;
      esac
    done
    sleep 0.05
  done
) &
sampler=$!
probe=$(create_drive 64 true ext4 false)
wait "$sampler" || true
assert_file_absent "$sample" "$key_hex" "master key never appears in process argv"
assert_file_absent "$sample" "$API_KEY" "API key never appears in process argv"
assert_file_absent "$STATE/home/logs/server.log" "$key_hex" "master key never appears in the server log"
assert_file_absent "$STATE/home/logs/server.log" "$API_KEY" "API key never appears in the server log"
delete_drive_ok "$probe"

delete_sandbox_ok "$enc_sandbox"
wait_drive_state "$enc" ready 90 || fail_assert "encrypted drive ready after delete"
delete_drive_ok "$enc"
dm_assert_absent "$(drive_thin_name "$enc")" "encrypted thin mapping removed"
dm_assert_absent "$(drive_crypt_name "$enc")" "encrypted LUKS mapper removed"

scenario_finish passed passed
trap - EXIT
