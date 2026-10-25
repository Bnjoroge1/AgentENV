#!/usr/bin/env bash
# S12: real guest restore from the existing read-only R2 golden snapshot.
# Every sandbox starts from that same immutable, diskless artifact and receives
# a new managed drive on POST /sandboxes before snapshot restore resumes. This
# is not a live-VM checkpoint or post-resume hotplug test: the API exposes
# attachedDrives at launch, not a separate running-sandbox attach operation.
set -Eeuo pipefail
E2E_ROOT="${E2E_ROOT:-$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)}"
# shellcheck source=../lib.sh
. "$E2E_ROOT/scripts/lib.sh"
trap on_scenario_exit EXIT
scenario_begin s12_r2_golden_disk

GOLDEN_ID="$(golden_snapshot_id)"
http_get "/snapshots/$GOLDEN_ID"
expect_code 200 "read existing R2 golden snapshot metadata"
assert_eq "$(json_get '.snapshotID')" "$GOLDEN_ID" "configured golden value is the API snapshot ID, not an alias"
DEFAULT_USER_API_EVIDENCE="$SCENARIO_EVIDENCE/api/default-user-fields.tsv"
printf 'resource_type\tresource_id\tdefault_user_field\tvalue\n' > "$DEFAULT_USER_API_EVIDENCE"
snapshot_user_field=$(jq -r 'if has("defaultUser") then "defaultUser" elif has("default_user") then "default_user" else "not-exposed" end' <<<"$LAST_HTTP_BODY")
snapshot_default_user=$(json_get '.defaultUser // .default_user // empty')
printf 'snapshot\t%s\t%s\t%s\n' "$GOLDEN_ID" "$snapshot_user_field" "$snapshot_default_user" >> "$DEFAULT_USER_API_EVIDENCE"

IDS_EVIDENCE="$SCENARIO_EVIDENCE/r2-golden-identities.tsv"
RAW_EVIDENCE="$SCENARIO_EVIDENCE/raw-ciphertext-markers.tsv"
IDENTITY_EVIDENCE="$SCENARIO_EVIDENCE/guest/default-user-identity.tsv"
MOUNT_EVIDENCE="$SCENARIO_EVIDENCE/guest/mount-ownership.tsv"
printf 'golden_snapshot_id\t%s\n' "$GOLDEN_ID" > "$IDS_EVIDENCE"
printf 'drive_id\tguest_marker\tplaintext_mapper_control\traw_ciphertext_result\n' > "$RAW_EVIDENCE"
printf 'sandbox_id\tlabel\tusername\tuid\tgid\tsudo_n_rc\tprivilege_path\n' > "$IDENTITY_EVIDENCE"
printf 'sandbox_id\tdrive_id\tmount_path\tdefault_uid\tdefault_gid\towner_before\tmode_before\towner_after\tmode_after\n' > "$MOUNT_EVIDENCE"
printf '%s\n' \
  'source_mode=immutable-existing-R2-snapshot' \
  'capture_or_publish=none' \
  'drive_binding=POST /sandboxes attachedDrives before first restore resume' \
  'hot_attach_endpoint=not exposed; API drive binding is launch-time attachedDrives before first restore resume' \
  'default_user_api_field=see default-user-fields.tsv; guest id/sudo evidence captured from envd session' \
  'capacity_semantics=usableMB=sizeMB-16MiB for this LUKS2 configuration; hard gate compares guest sectors with the exact host dm-crypt mapper' \
  > "$SCENARIO_EVIDENCE/api-compatibility.txt"
# A restore from the R2 snapshot is a direct API launch from the frozen source.
# No call below captures or publishes a replacement snapshot.
restore_from_golden() {
  local drives_json=$1 timeout_secs=${2:-600} label=${3:-restore}
  local body sandbox_id ownership sandbox_user_field sandbox_user
  body=$(jq -cn --arg golden "$GOLDEN_ID" --argjson timeout "$timeout_secs" \
    --argjson drives "$drives_json" \
    '{templateID:$golden,timeout:$timeout,secure:true,autoPause:false,attachedDrives:$drives}')
  declare -F r2_cache_audit >/dev/null || die "R2 cache byte audit helper is unavailable"
  r2_cache_audit "before-restore-$label"
  http_post /sandboxes "$body"
  expect_code 201 "restore frozen R2 golden with $(jq 'length' <<<"$drives_json") managed drive(s) ($label)"
  sandbox_id=$(json_get '.sandboxID // empty')
  [[ -n "$sandbox_id" ]] || die "golden restore returned no sandboxID ($label)"
  sandbox_user_field=$(jq -r 'if has("defaultUser") then "defaultUser" elif has("default_user") then "default_user" else "not-exposed" end' <<<"$LAST_HTTP_BODY")
  sandbox_user=$(json_get '.defaultUser // .default_user // empty')
  printf 'sandbox\t%s\t%s\t%s\n' "$sandbox_id" "$sandbox_user_field" "$sandbox_user" >> "$DEFAULT_USER_API_EVIDENCE"
  ownership=$(jq -cn --arg golden "$GOLDEN_ID" --arg label "$label" \
    --argjson drives "$drives_json" \
    '{source:"existing-r2-golden",goldenSnapshotID:$golden,label:$label,
      attachedDriveIDs:[$drives[].driveID]}')
  own sandbox "$sandbox_id" "$ownership"
  SANDBOX_ID="$sandbox_id"
  printf 'child_%s\t%s\n' "$label" "$sandbox_id" >> "$IDS_EVIDENCE"
  printf '%s' "$sandbox_id"
}

restore_with_drive() {
  local drive_id=$1 read_only=$2 mount_path=$3 timeout_secs=${4:-600} label=${5:-child}
  local attachment
  attachment=$(attach_drive_json "$drive_id" "$read_only" "$mount_path")
  restore_from_golden "[$attachment]" "$timeout_secs" "$label"
}

wait_attached_drive() {
  local id=$1 label=$2
  wait_drive_state "$id" attached 90 || fail_assert "$label drive is attached in the API catalog"
}

assert_clean_drive_mappings() {
  local id=$1 label=$2
  dm_assert_absent "$(drive_thin_name "$id")" "$label thin mapping is absent"
  dm_assert_absent "$(drive_crypt_name "$id")" "$label LUKS mapping is absent"
}

assert_guest_capacity_matches_mapper() {
  local sandbox_id=$1 drive_id=$2 description=$3
  if ! guest_require_one_drive "$sandbox_id" "$drive_id" >/dev/null; then
    fail_assert "$description guest drive discovery and host dm-crypt capacity lookup succeed"
    return 1
  fi
  assert_eq "$DRIVE_GUEST_SECTORS" "$DRIVE_HOST_SECTORS" \
    "$description guest sectors match the exact host dm-crypt mapper capacity"
  assert_eq "$DRIVE_HOST_BYTES" "$((DRIVE_HOST_SECTORS * 512))" \
    "$description dm-crypt mapper bytes convert to its 512-byte sectors"
  GUEST_DRIVE_DEVICE="$DRIVE_DEV"
}

guest_capture_identity() {
  local sandbox_id=$1 label=$2 name="identity-$2"
  local script output guest_rc username uid gid sudo_rc privilege_path
  script="
    set -eu
    uid=\$(id -u)
    gid=\$(id -g)
    username=\$(id -un)
    if [ \"\$uid\" -eq 0 ]; then
      sudo_n_rc=0
      privilege_path=root
    elif ! command -v sudo >/dev/null 2>&1; then
      sudo_n_rc=127
      privilege_path=sudo-missing
    elif sudo -n true; then
      sudo_n_rc=0
      privilege_path=sudo-n
    else
      sudo_n_rc=\$?
      privilege_path=sudo-denied
    fi
    printf 'guest_username=%s\\n' \"\$username\"
    printf 'guest_uid=%s\\n' \"\$uid\"
    printf 'guest_gid=%s\\n' \"\$gid\"
    printf 'sudo_n_rc=%s\\n' \"\$sudo_n_rc\"
    printf 'privilege_path=%s\\n' \"\$privilege_path\"
    [ \"\$sudo_n_rc\" -eq 0 ] || exit \"\$sudo_n_rc\"
  "
  output="$SCENARIO_EVIDENCE/guest/$name.out"
  if guest_exec "$sandbox_id" "$script" "$name"; then
    guest_rc=0
  else
    guest_rc=$(cat "$SCENARIO_EVIDENCE/guest/$name.rc")
  fi
  username=$(awk -F= '$1 == "guest_username" {print $2; exit}' "$output")
  uid=$(awk -F= '$1 == "guest_uid" {print $2; exit}' "$output")
  gid=$(awk -F= '$1 == "guest_gid" {print $2; exit}' "$output")
  sudo_rc=$(awk -F= '$1 == "sudo_n_rc" {print $2; exit}' "$output")
  privilege_path=$(awk -F= '$1 == "privilege_path" {print $2; exit}' "$output")
  printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\n' \
    "$sandbox_id" "$label" "$username" "$uid" "$gid" \
    "${sudo_rc:-missing}" "${privilege_path:-unknown}" >> "$IDENTITY_EVIDENCE"
  if [[ "$guest_rc" != 0 || ! "$uid" =~ ^[0-9]+$ || ! "$gid" =~ ^[0-9]+$ ]]; then
    fail_assert "guest identity/root probe failed for $label (guest_rc=${guest_rc:-unknown}, sudo_n_rc=${sudo_rc:-missing}, path=${privilege_path:-unknown})"
    return 1
  fi
  GUEST_USERNAME="$username"
  GUEST_UID="$uid"
  GUEST_GID="$gid"
  GUEST_SUDO_N_RC="$sudo_rc"
  GUEST_PRIVILEGE_PATH="$privilege_path"
}

guest_privileged_exec() {
  local sandbox_id=$1 script=$2 name=$3 quoted wrapper
  printf -v quoted '%q' "$script"
  wrapper="set -eu
if [ \"\$(id -u)\" -eq 0 ]; then
  exec bash -c $quoted
fi
command -v sudo >/dev/null 2>&1
sudo -n true
exec sudo -n bash -c $quoted"
  guest_exec "$sandbox_id" "$wrapper" "$name"
}

guest_privileged_must() {
  local sandbox_id=$1 script=$2 name=$3
  if ! guest_privileged_exec "$sandbox_id" "$script" "$name"; then
    fail_assert "privileged guest command failed: $name (sandbox $sandbox_id)"
    return 1
  fi
}

guest_privileged_expect_fail() {
  local sandbox_id=$1 script=$2 name=$3 description=$4 rc
  if guest_privileged_exec "$sandbox_id" "$script" "$name"; then
    fail_assert "$description (privileged guest command unexpectedly succeeded)"
  else
    rc=$?
    _ok "$description (privileged guest command rc=$rc)"
  fi
}

guest_default_must() {
  local sandbox_id=$1 script=$2 name=$3 rc
  if guest_exec "$sandbox_id" "$script" "$name"; then
    _ok "default-user guest command succeeds: $name"
  else
    rc=$(cat "$SCENARIO_EVIDENCE/guest/$name.rc")
    fail_assert "default-user guest command failed: $name (rc=$rc)"
    return 1
  fi
}

# The new ext4 root starts root-owned after mkfs. This touches only the
# run-owned guest disk: record ownership/mode, chown its mount root to the
# snapshot's actual default UID/GID, then perform data writes as that user.
guest_prepare_writable_mount() {
  local sandbox_id=$1 device=$2 mount_path=$3 drive_id=$4 label=$5 script output
  local owner_before mode_before owner_after mode_after
  script="
    set -eu
    mkdir -p '$mount_path'
    if ! mountpoint -q '$mount_path'; then
      mount -t ext4 '$device' '$mount_path'
    fi
    mount_options=\$(findmnt -no OPTIONS '$mount_path')
    case \",\$mount_options,\" in
      *,rw,*) ;;
      *) printf 'mount_options=%s\\n' \"\$mount_options\"; exit 75 ;;
    esac
    owner_before=\$(stat -c '%u:%g' '$mount_path')
    mode_before=\$(stat -c '%a' '$mount_path')
    printf 'mount_options=%s\\n' \"\$mount_options\"
    printf 'mount_owner_before=%s\\n' \"\$owner_before\"
    printf 'mount_mode_before=%s\\n' \"\$mode_before\"
    chown '$GUEST_UID:$GUEST_GID' '$mount_path'
    owner_after=\$(stat -c '%u:%g' '$mount_path')
    mode_after=\$(stat -c '%a' '$mount_path')
    printf 'mount_owner_after=%s\\n' \"\$owner_after\"
    printf 'mount_mode_after=%s\\n' \"\$mode_after\"
  "
  guest_privileged_must "$sandbox_id" "$script" "mount-owner-$label"
  output="$SCENARIO_EVIDENCE/guest/mount-owner-$label.out"
  owner_before=$(awk -F= '$1 == "mount_owner_before" {print $2; exit}' "$output")
  mode_before=$(awk -F= '$1 == "mount_mode_before" {print $2; exit}' "$output")
  owner_after=$(awk -F= '$1 == "mount_owner_after" {print $2; exit}' "$output")
  mode_after=$(awk -F= '$1 == "mount_mode_after" {print $2; exit}' "$output")
  assert_eq "$owner_after" "$GUEST_UID:$GUEST_GID" \
    "$label mounted filesystem root belongs to the guest default user after test setup"
  printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' \
    "$sandbox_id" "$drive_id" "$mount_path" "$GUEST_UID" "$GUEST_GID" \
    "$owner_before" "$mode_before" "$owner_after" "$mode_after" >> "$MOUNT_EVIDENCE"
  guest_default_must "$sandbox_id" "set -eu; test -w '$mount_path'; printf 'default_user_mount_writable=verified\\n'" \
    "default-user-writable-$label"
}

guest_mount_readonly_root() {
  local sandbox_id=$1 device=$2 mount_path=$3 label=$4 script
  script="
    set -eu
    mkdir -p '$mount_path'
    if mountpoint -q '$mount_path'; then umount '$mount_path'; fi
    mount -t ext4 -o ro '$device' '$mount_path'
    mount_options=\$(findmnt -no OPTIONS '$mount_path')
    case \",\$mount_options,\" in
      *,ro,*) ;;
      *) printf 'mount_options=%s\\n' \"\$mount_options\"; exit 75 ;;
    esac
    printf 'readonly_mount_options=%s\\n' \"\$mount_options\"
    printf 'readonly_mount_owner=%s\\n' \"\$(stat -c '%u:%g' '$mount_path')\"
    printf 'readonly_mount_mode=%s\\n' \"\$(stat -c '%a' '$mount_path')\"
  "
  guest_privileged_must "$sandbox_id" "$script" "mount-readonly-$label"
}

guest_unmount_root() {
  local sandbox_id=$1 mount_path=$2 label=$3 script
  script="
    set -eu
    if mountpoint -q '$mount_path'; then umount '$mount_path'; fi
  "
  guest_privileged_must "$sandbox_id" "$script" "unmount-$label"
}

guest_write_durable_marker() {
  local sandbox_id=$1 drive_id=$2 device=$3 mount_path=$4 marker=$5 label=$6
  guest_capture_identity "$sandbox_id" "$label"
  guest_prepare_writable_mount "$sandbox_id" "$device" "$mount_path" "$drive_id" "$label"
  guest_default_must "$sandbox_id" "
    set -eu
    i=0
    while [ \$i -lt 256 ]; do
      printf '%s\\n' '$marker'
      i=\$((i+1))
    done > '$mount_path/marker.txt'
    sync -f '$mount_path/marker.txt'
    ( cd '$mount_path' && sha256sum marker.txt > checksums.txt )
    sync -f '$mount_path/checksums.txt'
    sync '$mount_path'
    printf 'filesystem_sync=completed\\n'
    cat '$mount_path/checksums.txt'
  " "durable-write-$label"
  guest_unmount_root "$sandbox_id" "$mount_path" "$label"
  assert_eq "$(cat "$SCENARIO_EVIDENCE/guest/durable-write-$label.rc")" "0" \
    "$label guest durable write as the default user exits 0"
  assert_contains "$(guest_stdout "durable-write-$label")" "filesystem_sync=completed" \
    "$label guest reports file and filesystem sync completed"
}

guest_read_durable_marker() {
  local sandbox_id=$1 device=$2 mount_path=$3 marker=$4 label=$5 name="read-$5"
  guest_mount_readonly_root "$sandbox_id" "$device" "$mount_path" "$label"
  guest_default_must "$sandbox_id" "
    set -eu
    test -r '$mount_path/marker.txt'
    test \"\$(head -n 1 '$mount_path/marker.txt')\" = '$marker'
    ( cd '$mount_path' && sha256sum -c checksums.txt )
    printf 'guest_readback=verified\\n'
  " "$name"
  guest_unmount_root "$sandbox_id" "$mount_path" "$label"
  assert_eq "$(cat "$SCENARIO_EVIDENCE/guest/$name.rc")" "0" \
    "$label default-user readback exits 0"
  assert_contains "$(guest_stdout "$name")" "marker.txt: OK" \
    "$label default-user verifies the durable marker checksum"
}

mapper_scan_has() {
  local mapper=$1 marker=$2
  local -a pipeline_rc
  drive_dm_exists "$mapper" || return 2
  set +e
  set +o pipefail
  # Avoid grep -q: it closes the pipe early and can make dd report SIGPIPE,
  # which would hide an incomplete scan of this exact device-mapper target.
  dd if="/dev/mapper/$mapper" bs=1M status=none 2>/dev/null \
    | LC_ALL=C grep -a -F -- "$marker" >/dev/null
  pipeline_rc=("${PIPESTATUS[@]}")
  set -o pipefail
  set -e
  [[ ${pipeline_rc[0]} -eq 0 ]] || return 2
  return "${pipeline_rc[1]}"
}

assert_plaintext_mapper_contains() {
  local drive_id=$1 marker=$2 description=$3
  local mapper rc=0
  mapper=$(drive_crypt_name "$drive_id")
  mapper_scan_has "$mapper" "$marker" || rc=$?
  if [[ $rc -eq 0 ]]; then
    _ok "$description"
  else
    fail_assert "$description (decrypted mapper $mapper scan rc=$rc)"
  fi
}

assert_raw_ciphertext_absent() {
  local drive_id=$1 marker=$2 description=$3
  local mapper rc=0
  mapper=$(drive_thin_name "$drive_id")
  mapper_scan_has "$mapper" "$marker" || rc=$?
  if [[ $rc -eq 1 ]]; then
    _ok "$description"
  else
    fail_assert "$description (raw backing mapper $mapper scan rc=$rc)"
  fi
}

assert_guest_write_ciphertext_evidence() {
  local drive_id=$1 marker=$2 label=$3
  # The positive control is preceded by the guest's actual mounted-filesystem
  # write, sync, unmount, and fresh guest readback. The decrypted host mapper
  # confirms those same guest bytes exist before testing ciphertext absence.
  assert_plaintext_mapper_contains "$drive_id" "$marker" \
    "$label guest-written marker is visible in the decrypted mapper positive control"
  assert_raw_ciphertext_absent "$drive_id" "$marker" \
    "$label guest-written marker is absent from the raw encrypted backing device"
  printf '%s\t%s\tpresent-after-guest-write\tabsent\n' "$drive_id" "$marker" >> "$RAW_EVIDENCE"
}


# Read the immutable source before creating children; it remains the same source
# for every restore in this scenario.
restore_from_golden '[]' 600 diskless-control >/dev/null
control="$SANDBOX_ID"
wait_sandbox_ready "$control" 300 || die "diskless golden control restore did not become ready"
  r2_cache_audit after-diskless-control-ready
guest_assert_no_extra_disk "$control"

marker_a="R2_GOLDEN_A_${RUN_ID//[^[:alnum:]]/_}_$(random_urlsafe 8)"
marker_b="R2_GOLDEN_B_${RUN_ID//[^[:alnum:]]/_}_$(random_urlsafe 8)"
marker_ro="R2_GOLDEN_RO_${RUN_ID//[^[:alnum:]]/_}_$(random_urlsafe 8)"
create_drive 64 true ext4 false >/dev/null
drive_a="$DRIVE_ID"
create_drive 64 true ext4 false >/dev/null
drive_b="$DRIVE_ID"
assert_ne "$drive_a" "$drive_b" "independent golden children receive distinct drive IDs"
printf 'drive_child_a\t%s\ndrive_child_b\t%s\n' "$drive_a" "$drive_b" >> "$IDS_EVIDENCE"

# These are independent restores of the same existing R2 snapshot. The
# encrypted drive is bound in the launch request and available before the
# snapshot-restored guest resumes; no new golden is captured or published.
restore_with_drive "$drive_a" false /mnt/r2-a 600 child-a >/dev/null
child_a="$SANDBOX_ID"
restore_with_drive "$drive_b" false /mnt/r2-b 600 child-b >/dev/null
child_b="$SANDBOX_ID"
assert_ne "$child_a" "$child_b" "golden restores have distinct child sandbox IDs"
wait_sandbox_ready "$child_a" 300 || die "golden child A did not become ready"
  r2_cache_audit after-child-a-ready
wait_sandbox_ready "$child_b" 300 || die "golden child B did not become ready"
wait_attached_drive "$drive_a" "golden child A"
  r2_cache_audit after-child-b-ready
wait_attached_drive "$drive_b" "golden child B"

assert_guest_capacity_matches_mapper "$child_a" "$drive_a" "golden child A"
dev_a="$GUEST_DRIVE_DEVICE"
assert_guest_capacity_matches_mapper "$child_b" "$drive_b" "golden child B"
dev_b="$GUEST_DRIVE_DEVICE"
guest_write_durable_marker "$child_a" "$drive_a" "$dev_a" /mnt/r2-a "$marker_a" child-a
guest_write_durable_marker "$child_b" "$drive_b" "$dev_b" /mnt/r2-b "$marker_b" child-b
guest_read_durable_marker "$child_a" "$dev_a" /mnt/r2-a "$marker_a" child-a
guest_read_durable_marker "$child_b" "$dev_b" /mnt/r2-b "$marker_b" child-b
assert_eq "$(cat "$SCENARIO_EVIDENCE/guest/read-child-a.rc")" "0" "golden child A fresh guest readback exits 0"
assert_eq "$(cat "$SCENARIO_EVIDENCE/guest/read-child-b.rc")" "0" "golden child B fresh guest readback exits 0"
assert_guest_write_ciphertext_evidence "$drive_a" "$marker_a" child-a
assert_guest_write_ciphertext_evidence "$drive_b" "$marker_b" child-b

# Each sibling sees only its own disk marker, and a separate diskless restore
# from the golden sees neither marker.
guest_mount_readonly_root "$child_a" "$dev_a" /mnt/r2-isolation sibling-a
guest_default_must "$child_a" "
  set -eu
  grep -a -F -q '$marker_a' /mnt/r2-isolation/marker.txt
  if grep -a -F -q '$marker_b' /mnt/r2-isolation/marker.txt; then exit 41; else rc=\$?; [ \$rc -eq 1 ] || exit \$rc; fi
  printf 'sibling_marker_absent=verified\\n'
" sibling-a-isolation
guest_unmount_root "$child_a" /mnt/r2-isolation sibling-a
guest_mount_readonly_root "$child_b" "$dev_b" /mnt/r2-isolation sibling-b
guest_default_must "$child_b" "
  set -eu
  grep -a -F -q '$marker_b' /mnt/r2-isolation/marker.txt
  if grep -a -F -q '$marker_a' /mnt/r2-isolation/marker.txt; then exit 42; else rc=\$?; [ \$rc -eq 1 ] || exit \$rc; fi
  printf 'sibling_marker_absent=verified\\n'
" sibling-b-isolation
guest_unmount_root "$child_b" /mnt/r2-isolation sibling-b
assert_contains "$(guest_stdout sibling-a-isolation)" "sibling_marker_absent=verified" \
  "golden child A cannot see child B's marker"
assert_contains "$(guest_stdout sibling-b-isolation)" "sibling_marker_absent=verified" \
  "golden child B cannot see child A's marker"
guest_default_must "$control" "
  set -eu
  if grep -R -a -F -q '$marker_a' /mnt; then exit 43; else rc=\$?; [ \$rc -eq 1 ] || exit \$rc; fi
  if grep -R -a -F -q '$marker_b' /mnt; then exit 44; else rc=\$?; [ \$rc -eq 1 ] || exit \$rc; fi
  printf 'diskless_parent_markers_absent=verified\\n'
" diskless-control-isolation
guest_assert_no_extra_disk "$control"
assert_contains "$(guest_stdout diskless-control-isolation)" "diskless_parent_markers_absent=verified" \
  "diskless golden control cannot see either child's marker"

delete_sandbox_ok "$child_b"
wait_drive_state "$drive_b" ready 90 || fail_assert "child B drive returns to ready after delete"
assert_clean_drive_mappings "$drive_b" "child B drive after delete"
delete_sandbox_ok "$control"
# Read-only coverage uses the same encrypted drive first seeded through an
# actual writable guest mapper, then bound readOnly=true in a fresh golden
# restore. Test both the mounted filesystem path and direct raw block writes.
create_drive 64 true ext4 false >/dev/null
drive_ro="$DRIVE_ID"
printf 'drive_read_only\t%s\n' "$drive_ro" >> "$IDS_EVIDENCE"
restore_with_drive "$drive_ro" false /mnt/r2-ro-seed 600 ro-seed >/dev/null
ro_seed="$SANDBOX_ID"
wait_sandbox_ready "$ro_seed" 300 || die "read-only seed child did not become ready"
  r2_cache_audit after-read-only-seed-ready
wait_attached_drive "$drive_ro" "read-only seed child"
assert_guest_capacity_matches_mapper "$ro_seed" "$drive_ro" "read-only seed child"
ro_seed_dev="$GUEST_DRIVE_DEVICE"
guest_write_durable_marker "$ro_seed" "$drive_ro" "$ro_seed_dev" /mnt/r2-ro-seed "$marker_ro" ro-seed
guest_read_durable_marker "$ro_seed" "$ro_seed_dev" /mnt/r2-ro-seed "$marker_ro" ro-seed
assert_guest_write_ciphertext_evidence "$drive_ro" "$marker_ro" ro-seed
delete_sandbox_ok "$ro_seed"
wait_drive_state "$drive_ro" ready 90 || fail_assert "seeded read-only test drive returned to ready"
assert_clean_drive_mappings "$drive_ro" "read-only seed drive after detach"

restore_with_drive "$drive_ro" true /mnt/r2-ro 600 readonly-child >/dev/null
ro_child="$SANDBOX_ID"
wait_sandbox_ready "$ro_child" 300 || die "read-only golden child did not become ready"
  r2_cache_audit after-read-only-child-ready
wait_attached_drive "$drive_ro" "read-only golden child"
assert_guest_capacity_matches_mapper "$ro_child" "$drive_ro" "read-only golden child"
ro_dev="$GUEST_DRIVE_DEVICE"
guest_capture_identity "$ro_child" readonly-child
guest_mount_readonly_root "$ro_child" "$ro_dev" /mnt/r2-ro readonly-child
guest_default_must "$ro_child" "
  set -eu
  test -r /mnt/r2-ro/marker.txt
  test \"\$(head -n 1 /mnt/r2-ro/marker.txt)\" = '$marker_ro'
  ( cd /mnt/r2-ro && sha256sum -c checksums.txt )
" readonly-child-read
assert_contains "$(guest_stdout readonly-child-read)" "marker.txt: OK" \
  "read-only child default user reads the durable guest-written marker"
guest_privileged_expect_fail "$ro_child" \
  "set -eu; printf 'forbidden\\n' > /mnt/r2-ro/forbidden.txt" \
  readonly-mount-write "read-only child rejects root's mounted filesystem write"
guest_privileged_expect_fail "$ro_child" \
  "set -eu; dd if=/dev/zero of='$ro_dev' bs=4096 count=1 conv=notrunc,fsync status=none" \
  readonly-raw-device-write "read-only child rejects root's raw block-device write"
mount_write_stderr=$(cat "$SCENARIO_EVIDENCE/guest/readonly-mount-write.err")
if grep -Eiq 'read-only file system' <<<"$mount_write_stderr"; then
  _ok "root mounted write was rejected by the read-only filesystem"
else
  fail_assert "mounted write failed for an unexpected reason: $mount_write_stderr"
fi
raw_write_stderr=$(cat "$SCENARIO_EVIDENCE/guest/readonly-raw-device-write.err")
if grep -Eiq 'read-only file system|input/output error|i/o error' <<<"$raw_write_stderr"; then
  _ok "root raw-device write was rejected by the read-only backing path"
else
  fail_assert "raw-device write failed for an unexpected reason: $raw_write_stderr"
fi
guest_default_must "$ro_child" "
  set -eu
  test \"\$(head -n 1 /mnt/r2-ro/marker.txt)\" = '$marker_ro'
  ( cd /mnt/r2-ro && sha256sum -c checksums.txt )
  printf 'marker_after_write_probes=unchanged\\n'
" readonly-child-integrity
assert_contains "$(guest_stdout readonly-child-integrity)" "marker_after_write_probes=unchanged" \
  "read-only mount and raw write probes preserve the original marker"
guest_unmount_root "$ro_child" /mnt/r2-ro readonly-child
assert_guest_write_ciphertext_evidence "$drive_ro" "$marker_ro" readonly-child

# A read-only child is also deleted cleanly; reattach writable to verify that
# failed writes did not alter the persisted data, then delete the owned drive.
delete_sandbox_ok "$ro_child"
wait_drive_state "$drive_ro" ready 90 || fail_assert "read-only child drive returns to ready after delete"
assert_clean_drive_mappings "$drive_ro" "read-only drive after child delete"
restore_with_drive "$drive_ro" false /mnt/r2-ro-verify 600 ro-verify >/dev/null
ro_verify="$SANDBOX_ID"
wait_sandbox_ready "$ro_verify" 300 || die "read-only drive verification child did not become ready"
  r2_cache_audit after-read-only-verification-ready
wait_attached_drive "$drive_ro" "read-only verification child"
assert_guest_capacity_matches_mapper "$ro_verify" "$drive_ro" "read-only drive verification child"
ro_verify_dev="$GUEST_DRIVE_DEVICE"
guest_capture_identity "$ro_verify" ro-verify
guest_read_durable_marker "$ro_verify" "$ro_verify_dev" /mnt/r2-ro-verify "$marker_ro" ro-verify
assert_eq "$(cat "$SCENARIO_EVIDENCE/guest/read-ro-verify.rc")" "0" \
  "read-only drive marker survives rejected mount and raw-device writes"
delete_sandbox_ok "$ro_verify"
wait_drive_state "$drive_ro" ready 90 || fail_assert "verified read-only test drive returns to ready"
assert_clean_drive_mappings "$drive_ro" "read-only drive after verification child delete"
# Restart the isolated server with the child paused, then resume the same
# child and prove the guest marker and drive reservation survived reconciliation.
http_post "/sandboxes/$child_a/pause" '{}'
expect_code 204 "pause R2 golden child A before isolated server restart"
wait_sandbox_state "$child_a" paused 90 || fail_assert "golden child A is paused before server restart"
http_get "/drives/$drive_a"
assert_eq "$(json_get '.state')" "attached" "paused R2 child retains its attached-drive catalog owner"
stop_server KILL
kill_our_processes
sleep 1
start_server r2-golden-restart
http_get "/sandboxes/$child_a"
expect_code 200 "paused R2 child catalog record survives isolated server restart"
assert_eq "$(json_get '.state')" "paused" "R2 child remains paused after server restart"
http_get "/drives/$drive_a"
assert_eq "$(json_get '.state')" "attached" "R2 drive catalog remains attached after server restart"
http_post "/sandboxes/$child_a/resume" '{}'
expect_code 201 "resume R2 golden child after isolated server restart"
wait_sandbox_ready "$child_a" 300 || die "R2 golden child did not resume after server restart"
  r2_cache_audit after-child-a-restart-resume
assert_guest_capacity_matches_mapper "$child_a" "$drive_a" "R2 child after isolated server restart"
dev_a="$GUEST_DRIVE_DEVICE"
guest_capture_identity "$child_a" child-a-after-restart
guest_read_durable_marker "$child_a" "$dev_a" /mnt/r2-a "$marker_a" child-a-after-restart
assert_eq "$(cat "$SCENARIO_EVIDENCE/guest/read-child-a-after-restart.rc")" "0" \
  "R2 child guest marker readback exits 0 after server restart"
delete_sandbox_ok "$child_a"
wait_drive_state "$drive_a" ready 90 || fail_assert "child A drive returns to ready after delete"
assert_clean_drive_mappings "$drive_a" "child A drive after delete"

for drive_id in "$drive_a" "$drive_b" "$drive_ro"; do
  delete_drive_ok "$drive_id"
  assert_clean_drive_mappings "$drive_id" "deleted persistent drive $drive_id"
done
save_host_snapshot after-persistent-golden-cleanup

# TTL cleanup uses an owned ephemeral disk and checks both the API catalog and
# exact DM names after the guest expires.
create_drive 64 true ext4 true >/dev/null
timeout_drive="$DRIVE_ID"
printf 'drive_timeout\t%s\n' "$timeout_drive" >> "$IDS_EVIDENCE"
restore_with_drive "$timeout_drive" false /mnt/r2-timeout 30 timeout-child >/dev/null
timeout_child="$SANDBOX_ID"
wait_sandbox_ready "$timeout_child" 180 || die "R2 golden timeout child did not become ready"
  r2_cache_audit after-timeout-child-ready
wait_attached_drive "$timeout_drive" "timed R2 golden child"
assert_guest_capacity_matches_mapper "$timeout_child" "$timeout_drive" "timed R2 golden child"
if drive_dm_exists "$(drive_thin_name "$timeout_drive")"; then
  _ok "timed ephemeral drive has its exact thin mapping before timeout"
else
  fail_assert "timed ephemeral drive thin mapping is absent before timeout"
fi
if drive_dm_exists "$(drive_crypt_name "$timeout_drive")"; then
  _ok "timed ephemeral drive has its exact LUKS mapping before timeout"
else
  fail_assert "timed ephemeral drive LUKS mapping is absent before timeout"
fi
save_host_snapshot before-timeout-cleanup
wait_sandbox_gone "$timeout_child" 120 || fail_assert "R2 child with a 30-second TTL is reaped"
unown sandbox "$timeout_child"
wait_drive_gone "$timeout_drive" 120 || fail_assert "ephemeral R2 child drive is removed after timeout"
unown drive "$timeout_drive"
assert_clean_drive_mappings "$timeout_drive" "timed-out ephemeral drive"
http_get "/drives/$timeout_drive"
expect_code 404 "timed-out ephemeral drive is absent from the drive catalog"
save_host_snapshot after-timeout-cleanup

# A four-drive launch exceeds the isolated harness per-sandbox quota (three).
# Depending on whether reservation starts before the quota refusal, the first
# three ephemeral drives must either be rolled back/deleted or remain ready;
# every exact mapping must be absent and every catalog row must be terminal.
failed_ids=()
for n in 1 2 3 4; do
  create_drive 64 true ext4 true >/dev/null
  failed_ids+=("$DRIVE_ID")
done
printf 'drive_failed_start_1\t%s\ndrive_failed_start_2\t%s\ndrive_failed_start_3\t%s\ndrive_failed_start_4\t%s\n' \
  "${failed_ids[0]}" "${failed_ids[1]}" "${failed_ids[2]}" "${failed_ids[3]}" >> "$IDS_EVIDENCE"
failed_attaches=$(jq -cn --arg a "${failed_ids[0]}" --arg b "${failed_ids[1]}" \
  --arg c "${failed_ids[2]}" --arg d "${failed_ids[3]}" \
  '[{driveID:$a,readOnly:false,mountPath:"/mnt/r2-fail-1",source:{driveID:$a}},
    {driveID:$b,readOnly:false,mountPath:"/mnt/r2-fail-2",source:{driveID:$b}},
    {driveID:$c,readOnly:false,mountPath:"/mnt/r2-fail-3",source:{driveID:$c}},
    {driveID:$d,readOnly:false,mountPath:"/mnt/r2-fail-4",source:{driveID:$d}}]')
failed_body=$(jq -cn --arg golden "$GOLDEN_ID" --argjson drives "$failed_attaches" \
  '{templateID:$golden,timeout:300,secure:true,autoPause:false,attachedDrives:$drives}')
  r2_cache_audit before-failed-start
http_post /sandboxes "$failed_body"
failed_sandbox=$(json_get '.sandboxID // empty')
if [[ -n "$failed_sandbox" ]]; then
  own sandbox "$failed_sandbox" '{"source":"unexpected-failed-start"}'
  printf 'unexpected_failed_start_sandbox\t%s\n' "$failed_sandbox" >> "$IDS_EVIDENCE"
fi
expect_code_in "400 409 500" "R2 golden restore with four drives fails the configured per-sandbox limit"
assert_eq "$(json_get '.sandboxID // empty')" "" "failed R2 restore returns no sandbox ID"
printf '%s\n' "$LAST_HTTP_BODY" > "$SCENARIO_EVIDENCE/api/failed-start-refusal.json"
if grep -a -q 'already owns' <<<"$LAST_HTTP_BODY"; then
  for index in 0 1 2; do
    wait_drive_gone "${failed_ids[$index]}" 90 || fail_assert "reserved ephemeral failed-start drive ${failed_ids[$index]} is deleted"
    unown drive "${failed_ids[$index]}"
    assert_clean_drive_mappings "${failed_ids[$index]}" "rolled-back failed-start drive ${failed_ids[$index]}"
    http_get "/drives/${failed_ids[$index]}"
    expect_code 404 "rolled-back failed-start drive ${failed_ids[$index]} is absent from catalog"
  done
else
  for index in 0 1 2; do
    wait_drive_state "${failed_ids[$index]}" ready 90 || fail_assert "pre-reservation failed-start drive ${failed_ids[$index]} stays ready"
    assert_clean_drive_mappings "${failed_ids[$index]}" "unreserved failed-start drive ${failed_ids[$index]}"
    delete_drive_ok "${failed_ids[$index]}"
    unown drive "${failed_ids[$index]}"
    assert_clean_drive_mappings "${failed_ids[$index]}" "deleted failed-start drive ${failed_ids[$index]}"
  done
fi
wait_drive_state "${failed_ids[3]}" ready 90 || fail_assert "fourth unreserved failed-start drive remains ready"
assert_clean_drive_mappings "${failed_ids[3]}" "fourth failed-start drive before delete"
delete_drive_ok "${failed_ids[3]}"
unown drive "${failed_ids[3]}"
assert_clean_drive_mappings "${failed_ids[3]}" "fourth failed-start drive after delete"
save_host_snapshot after-failed-start-cleanup

# Preserve all observed guest command exit codes (including read-only negative
# probes) alongside IDs and sync/raw-ciphertext evidence for the operator.
{
  printf 'guest_command\texit_code\n'
  for rc_file in "$SCENARIO_EVIDENCE"/guest/*.rc; do
    [[ -f "$rc_file" ]] || continue
    printf '%s\t%s\n' "${rc_file##*/}" "$(cat "$rc_file")"
  done
} > "$SCENARIO_EVIDENCE/guest-exit-codes.tsv"

scenario_finish passed passed
trap - EXIT
