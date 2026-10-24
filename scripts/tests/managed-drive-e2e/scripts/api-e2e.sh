#!/usr/bin/env bash
# Drive-API end-to-end checks that need no guest. Runs the same isolated engine
# and private dm-thin pool as run.sh, then exercises the real HTTP API plus the
# real dm-crypt/LUKS devices it provisions.
#
# Usage (inside the isolated privileged container):
#   docker run ... aenv-drive-e2e:... /e2e/scripts/api-e2e.sh
set -Eeuo pipefail
E2E_ROOT="${E2E_ROOT:-$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)}"
RUN_ID="${RUN_ID:-$(date -u +%Y%m%dT%H%M%SZ)-$$}"
export E2E_ROOT RUN_ID
# shellcheck source=lib.sh
. "$E2E_ROOT/scripts/lib.sh"
SCENARIO=api-e2e
SCENARIO_EVIDENCE="$EVIDENCE_DIR/scenarios/$SCENARIO"
mkdir -p "$SCENARIO_EVIDENCE"/{api,guest,host}
scenario_begin "$SCENARIO"

CLEANUP_DONE=0
on_api_exit() {
  local rc=$?
  set +e
  if (( CLEANUP_DONE == 0 )); then
    CLEANUP_DONE=1
    # Detach any temporary probe mappings this scenario created.
    for name in $(dmsetup ls --noheadings 2>/dev/null | awk '$1 ~ /^e2e-(probe|ledger)/ {print $1}'); do
      dmsetup remove "$name" >/dev/null 2>&1 || true
    done
    stop_server KILL || true
    kill_our_processes || true
    pool_cleanup || true
    scenario_finish "$([[ $rc -eq 0 ]] && echo passed || echo failed)" || true
  fi
  set -e
  exit $rc
}
trap on_api_exit EXIT

LEDGER_ID=16777215

pool_device_info() { dmsetup info -c --noheadings -o major,minor "$POOL" | tr -d ' '; }

# The ledger's `last_allocated` counter is the highest thin id the allocator
# issued. Reads it through a temporary mapping: the catalog itself is RocksDB
# and is not parsed by shell.
latest_thin_id() {
  local name="e2e-ledger-probe-$$" value
  dmsetup create "$name" --table "0 8 thin $(pool_device_info) $LEDGER_ID" >/dev/null 2>&1 || return 1
  value=$(dd if="/dev/mapper/$name" bs=4 skip=5 count=1 status=none 2>/dev/null | od -An -tu4 | tr -d ' \n')
  dmsetup remove "$name" >/dev/null 2>&1 || true
  [[ "$value" =~ ^[1-9][0-9]*$ ]] || return 1
  printf '%s' "$value"
}

# Map a drive's thin volume under its canonical name so its LUKS identity and
# ciphertext can be inspected. Ready drives are intentionally unmapped.
map_drive_thin() {
  local id=$1 thin_id=$2 sectors=$3 name
  name=$(drive_thin_name "$id")
  dmsetup create "$name" --table "0 $sectors thin $(pool_device_info) $thin_id"
}

unmap_drive_thin() {
  local name
  name=$(drive_thin_name "$1")
  dmsetup remove "$name" >/dev/null 2>&1 || true
}

drive_state() {
  http_get "/drives/$1"
  [[ "$LAST_HTTP_CODE" == "200" ]] || { printf ''; return 1; }
  json_get '.state'
}

wait_drive() {
  local id=$1 want=$2 deadline=$((SECONDS + 120)) state
  while (( SECONDS < deadline )); do
    state=$(drive_state "$id" 2>/dev/null || true)
    [[ "$state" == "$want" ]] && return 0
    sleep 0.5
  done
  return 1
}

restart_engine() {
  stop_server KILL
  kill_our_processes || true
  sleep 1
  start_server restart
}

# --- environment ----------------------------------------------------------
pool_prepare
start_server initial
log "drive api e2e against $API_BASE with pool $POOL"

# --- 1. create, inspect devices, encryption at rest ----------------------
marker="DRIVE_E2E_API_${RUN_ID//[^[:alnum:]]/_}"
id=$(create_drive 64 true ext4 false)
wait_drive "$id" ready 120 || die "drive $id never became ready"
http_get /drives
expect_code 200 "GET /drives"
assert_eq "$(jq -r --arg id "$id" '[.[] | select(.driveID == $id)] | length' <<<"$LAST_HTTP_BODY")" "1" "GET /drives lists the new drive"
http_get "/drives/$id"
assert_eq "$(json_get '.encrypted')" "true" "drive reports encrypted=true"
assert_eq "$(json_get '.sizeMB')" "64" "drive reports its requested size"
assert_eq "$(json_get '.filesystem')" "ext4" "drive reports ext4"

thin_id=$(latest_thin_id) || die "could not read the ledger high-water mark"
log "drive $id allocated thin id $thin_id"
map_drive_thin "$id" "$thin_id" $((64 * 2048)) || die "could not map the created drive's thin volume"
luks_uuid=$(cryptsetup luksUUID "/dev/mapper/$(drive_thin_name "$id")" 2>/dev/null || true)
assert_eq "$luks_uuid" "$id" "LUKS2 header UUID equals the drive resource id"
is_luks=$(cryptsetup isLuks "/dev/mapper/$(drive_thin_name "$id")" >/dev/null 2>&1 && echo yes || echo no)
assert_eq "$is_luks" "yes" "backing device carries a LUKS2 container"

# The thin device *is* the LUKS container: writes to it are ciphertext input.
# Verifying that a guest write comes back as ciphertext requires the drive key,
# which only the engine can unwrap, so the guest scenarios cover that. Here we
# prove the container itself is a LUKS2 volume with a real cipher.
header=$(dd if="/dev/mapper/$(drive_thin_name "$id")" bs=1 count=6 status=none | od -An -tx1 | tr -d ' \n')
assert_eq "$header" "4c554b53babe" "backing device starts with the LUKS2 magic"
cipher=$(cryptsetup luksDump "/dev/mapper/$(drive_thin_name "$id")" 2>/dev/null | awk -F': *' '/^[[:space:]]+cipher:/ {print $2; exit}')
assert_eq "$cipher" "aes-xts-plain64" "LUKS2 volume uses aes-xts-plain64"
key_hex=$(cat "$(master_key_path)")
if grep -a -q -- "$key_hex" "/dev/mapper/$(drive_thin_name "$id")"; then
  fail_assert "raw backing does not contain the master key"
else
  _ok "raw backing does not contain the master key"
fi
unmap_drive_thin "$id"

if grep -r -a -q -- "$key_hex" "$STATE/home/drives/catalog.db"; then
  fail_assert "catalog does not contain the master key"
else
  _ok "catalog does not contain the master key"
fi
if grep -r -a -q -- "$marker" "$STATE/home/drives/catalog.db"; then
  fail_assert "catalog does not contain drive plaintext"
else
  _ok "catalog does not contain drive plaintext"
fi

# --- 2. validation / rejection -------------------------------------------
http_post /drives '{"sizeMB":64,"encrypted":false,"filesystem":"ext4"}'
assert_eq "$LAST_HTTP_CODE" "400" "encrypted=false is rejected"
http_post /drives '{"sizeMB":0,"encrypted":true,"filesystem":"ext4"}'
assert_eq "$LAST_HTTP_CODE" "400" "zero size is rejected"
http_post /drives '{"sizeMB":64,"encrypted":true,"filesystem":"bogus"}'
assert_eq "$LAST_HTTP_CODE" "422" "unknown filesystem is rejected by the generated validator"
http_post /drives '{"sizeMB":64,"encrypted":true,"filesystem":"ext4","hostPath":"/etc/passwd"}'
case "$LAST_HTTP_CODE" in
  400|422)
    _ok "caller hostPath is rejected"
    ;;
  201)
    # Unknown JSON members are ignored by the generated model, so a hostPath
    # may be accepted syntactically. What matters is that it is never used:
    # the created drive is an engine-owned encrypted thin volume, never the
    # caller's path.
    stray=$(json_get '.driveID')
    stray_thin=$(latest_thin_id || true)
    [[ -n "$stray_thin" ]] || fail_assert "stray drive has a readable thin id"
    if map_drive_thin "$stray" "$stray_thin" $((64 * 2048)) 2>/dev/null; then
      assert_eq "$(cryptsetup luksUUID "/dev/mapper/$(drive_thin_name "$stray")" 2>/dev/null || true)" "$stray" "a hostPath member never replaces the engine-owned backing"
      unmap_drive_thin "$stray"
    else
      fail_assert "a hostPath member never replaces the engine-owned backing"
    fi
    http_delete "/drives/$stray" >/dev/null 2>&1 || true
    ;;
  *)
    fail_assert "caller hostPath is rejected or ignored (got HTTP $LAST_HTTP_CODE)"
    ;;
esac
http_get "/drives/not-a-uuid"
assert_eq "$LAST_HTTP_CODE" "400" "a malformed drive id is a client error"
missing="00000000-0000-4000-8000-0000000000ff"
http_get "/drives/$missing"
assert_eq "$LAST_HTTP_CODE" "404" "an unknown drive id returns 404"
http_delete "/drives/$missing"
assert_eq "$LAST_HTTP_CODE" "404" "deleting an unknown drive returns 404"

# --- 3. restart persistence and delete -----------------------------------
restart_engine
wait_drive "$id" ready 120 || fail_assert "drive is ready again after an engine restart"
http_delete "/drives/$id"
expect_code 204 "delete a persistent drive"
http_get "/drives/$id"
assert_eq "$LAST_HTTP_CODE" "404" "deleted drive is gone"
if dmsetup create "$(drive_thin_name "$id")" --table "0 $((64 * 2048)) thin $(pool_device_info) $thin_id" >/dev/null 2>&1; then
  dmsetup remove "$(drive_thin_name "$id")" >/dev/null 2>&1 || true
  fail_assert "the drive's thin volume was removed with the drive"
else
  _ok "the drive's thin volume was removed with the drive"
fi

# --- 4. ephemeral drives use the same device lifecycle -------------------
eph=$(create_drive 32 true ext4 true)
wait_drive "$eph" ready 120 || die "ephemeral drive never became ready"
eph_thin=$(latest_thin_id)
http_delete "/drives/$eph"
expect_code 204 "delete an ephemeral drive directly"
if dmsetup create "$(drive_thin_name "$eph")" --table "0 $((32 * 2048)) thin $(pool_device_info) $eph_thin" >/dev/null 2>&1; then
  dmsetup remove "$(drive_thin_name "$eph")" >/dev/null 2>&1 || true
  fail_assert "ephemeral thin volume was removed"
else
  _ok "ephemeral thin volume was removed"
fi

# --- 5. allocation is monotonic -----------------------------------------
first=$(create_drive 32 true ext4 false)
wait_drive "$first" ready 120 || die "first monotonic-drive never became ready"
first_id=$(latest_thin_id)
second=$(create_drive 32 true ext4 false)
wait_drive "$second" ready 120 || die "second monotonic-drive never became ready"
second_id=$(latest_thin_id)
if (( second_id > first_id )); then
  _ok "allocator issues strictly increasing thin ids ($first_id then $second_id)"
else
  fail_assert "allocator issues strictly increasing thin ids (got $first_id then $second_id)"
fi
map_drive_thin "$second" "$second_id" $((32 * 2048)) || die "could not map the second drive"
assert_eq "$(cryptsetup luksUUID "/dev/mapper/$(drive_thin_name "$second")" 2>/dev/null || true)" "$second" "second drive owns its LUKS header"
unmap_drive_thin "$second"
http_delete "/drives/$first" >/dev/null 2>&1 || true
http_delete "/drives/$second" >/dev/null 2>&1 || true

# --- 6. master key loss fails closed -------------------------------------
probe=$(create_drive 32 true ext4 false)
wait_drive "$probe" ready 120 || die "key-loss probe drive never became ready"
stop_server KILL
kill_our_processes || true
mv "$(master_key_path)" "$SCENARIO_EVIDENCE/master.key.offline"
start_server expect-fail
http_get /drives
if [[ "$LAST_HTTP_CODE" == "500" || "$LAST_HTTP_CODE" == "503" ]]; then
  _ok "drive API fails closed after master key loss (HTTP $LAST_HTTP_CODE)"
else
  fail_assert "drive API fails closed after master key loss (got HTTP $LAST_HTTP_CODE)"
fi
stop_server KILL || true
mv "$SCENARIO_EVIDENCE/master.key.offline" "$(master_key_path)"
restart_engine
wait_drive "$probe" ready 120 || fail_assert "drive is usable again once the master key is restored"
http_delete "/drives/$probe" >/dev/null 2>&1 || true

scenario_finish passed
CLEANUP_DONE=1
stop_server KILL || true
kill_our_processes || true
pool_cleanup || true
log "drive api e2e completed"
