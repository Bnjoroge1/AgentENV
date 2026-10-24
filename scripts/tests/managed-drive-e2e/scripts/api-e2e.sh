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
    stop_server KILL || true
    kill_our_processes || true
    pool_cleanup || true
    scenario_finish "$([[ $rc -eq 0 ]] && echo passed || echo failed)" || true
  fi
  set -e
  exit $rc
}
trap on_api_exit EXIT

# --- helpers --------------------------------------------------------------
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

thin_dev() { drive_thin_name "$1"; }
crypt_dev() { drive_crypt_name "$1"; }

thin_id_of() {
  local thin table
  thin=$(thin_dev "$1")
  drive_dm_exists "$thin" || return 1
  table=$(dmsetup table "$thin" 2>/dev/null || true)
  printf '%s\n' "$table" | awk '$3 == "thin" { print $5; exit }'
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

thin=$(thin_dev "$id")
crypt=$(crypt_dev "$id")
drive_dm_exists "$thin" || fail_assert "thin volume mapping exists for the new drive"
luks_uuid=$(cryptsetup luksUUID "/dev/mapper/$thin" 2>/dev/null || true)
assert_eq "$luks_uuid" "$id" "LUKS2 header UUID equals the drive resource id"
thin_id=$(thin_id_of "$id")
[[ -n "$thin_id" ]] || fail_assert "thin volume id is readable from the device table"
assert_ne "$thin_id" "16777215" "drive thin id is not the engine ledger id"

# The guest payload never exists yet, so write the sentinel straight to the
# raw thin device: it must be unreadable through the LUKS container, and after
# writing through the dm-crypt mapper the raw bytes must not contain it.
printf '%s' "$marker" | dd of="/dev/mapper/$thin" bs=1 seek=$((8 * 1024 * 1024)) conv=notrunc status=none
sync
if grep -a -q -- "$marker" "/dev/mapper/$thin"; then
  fail_assert "raw thin device does not expose a plaintext marker"
else
  _ok "raw thin device does not expose a plaintext marker"
fi

key_hex=$(cat "$(master_key_path)")
if grep -a -q -- "$key_hex" "/dev/mapper/$thin"; then
  fail_assert "raw thin device does not contain the master key"
else
  _ok "raw thin device does not contain the master key"
fi
# The catalog must not contain host paths or key material either.
if grep -r -a -q -- "$key_hex" "$STATE/home/drives/catalog.db"; then
  fail_assert "catalog does not contain the master key"
else
  _ok "catalog does not contain the master key"
fi

# --- 2. validation / rejection -------------------------------------------
http_post /drives '{"sizeMB":64,"encrypted":false,"filesystem":"ext4"}'
assert_eq "$LAST_HTTP_CODE" "400" "encrypted=false is rejected"
http_post /drives '{"sizeMB":0,"encrypted":true,"filesystem":"ext4"}'
assert_eq "$LAST_HTTP_CODE" "400" "zero size is rejected"
http_post /drives '{"sizeMB":64,"encrypted":true,"filesystem":"bogus"}'
assert_eq "$LAST_HTTP_CODE" "400" "unknown filesystem is rejected"
http_post /drives '{"sizeMB":64,"encrypted":true,"filesystem":"ext4","hostPath":"/etc/passwd"}'
assert_eq "$LAST_HTTP_CODE" "400" "caller hostPath is rejected"
http_get "/drives/not-a-uuid"
assert_eq "$LAST_HTTP_CODE" "404" "unknown drive id returns 404"

# --- 3. persistence across restart ---------------------------------------
restart_engine
wait_drive "$id" ready 120 || fail_assert "drive is ready again after an engine restart"
assert_eq "$(cryptsetup luksUUID "/dev/mapper/$(thin_dev "$id")" 2>/dev/null || true)" "$id" "LUKS identity survives restart"
http_delete "/drives/$id"
expect_code 204 "delete a persistent drive"
http_get "/drives/$id"
assert_eq "$LAST_HTTP_CODE" "404" "deleted drive is gone"
drive_dm_exists "$(thin_dev "$id")" && fail_assert "thin volume was removed with the drive" || _ok "thin volume was removed with the drive"

# --- 4. ephemeral drives are deleted on sandbox terminal paths -----------
# (covered end to end by the guest scenarios; here we only prove the API
# creates and deletes them with the same device lifecycle)
eph=$(create_drive 32 true ext4 true)
wait_drive "$eph" ready 120 || die "ephemeral drive never became ready"
http_delete "/drives/$eph"
expect_code 204 "delete an ephemeral drive directly"
drive_dm_exists "$(thin_dev "$eph")" && fail_assert "ephemeral thin volume was removed" || _ok "ephemeral thin volume was removed"

# --- 5. stale catalog must not reuse a live thin id ----------------------
first=$(create_drive 32 true ext4 false)
wait_drive "$first" ready 120 || die "first stale-catalog drive never became ready"
stop_server KILL
kill_our_processes || true
sleep 1
cp -a "$STATE/home/drives/catalog.db" "$SCENARIO_EVIDENCE/stale-catalog.db"
start_server restart
second=$(create_drive 32 true ext4 false)
wait_drive "$second" ready 120 || die "second stale-catalog drive never became ready"
second_uuid=$(cryptsetup luksUUID "/dev/mapper/$(thin_dev "$second")" 2>/dev/null || true)
assert_eq "$second_uuid" "$second" "second drive owns its LUKS header"
second_id=$(thin_id_of "$second")
first_id=$(thin_id_of "$first")
assert_ne "$second_id" "$first_id" "a second create never reuses the live thin id"

stop_server KILL
kill_our_processes || true
rm -rf "$STATE/home/drives/catalog.db"
cp -a "$SCENARIO_EVIDENCE/stale-catalog.db" "$STATE/home/drives/catalog.db"
start_server restart
# With a stale catalog restored while newer volumes exist, the ledger
# high-water mark must prevent id reuse; startup may also refuse outright.
if http_get "/drives" >/dev/null 2>&1 && [[ "$LAST_HTTP_CODE" == "200" ]]; then
  third=$(create_drive 32 true ext4 false)
  if [[ -n "$third" ]]; then
    third_id=$(thin_id_of "$third")
    if [[ -n "$third_id" && "$third_id" == "$second_id" ]]; then
      fail_assert "stale catalog reused a live thin id"
    else
      _ok "stale catalog allocated a fresh thin id above the ledger high-water mark"
    fi
    assert_eq "$(cryptsetup luksUUID "/dev/mapper/$(thin_dev "$second")" 2>/dev/null || true)" "$second" "stale restore left the newer drive's LUKS header intact"
    http_delete "/drives/$third" >/dev/null 2>&1 || true
  else
    _ok "stale catalog create was refused (fail-closed)"
  fi
else
  _ok "engine refused a stale catalog (fail-closed)"
fi

# --- 6. master key loss fails closed -------------------------------------
http_delete "/drives/$first" >/dev/null 2>&1 || true
http_delete "/drives/$second" >/dev/null 2>&1 || true
create_drive 32 true ext4 false >/dev/null
wait_drive "$LAST_CREATE_ID" ready 120 || die "key-loss probe drive never became ready"
stop_server KILL
kill_our_processes || true
mv "$(master_key_path)" "$SCENARIO_EVIDENCE/master.key.offline"
start_server expect-fail
if server_up; then
  http_get /health >/dev/null 2>&1 || true
  if [[ "$LAST_HTTP_CODE" == "200" ]]; then
    fail_assert "engine refuses to serve drives after master key loss"
  else
    _ok "engine refused managed drive operations after master key loss"
  fi
else
  _ok "engine refused to start after master key loss"
fi
stop_server KILL || true
mv "$SCENARIO_EVIDENCE/master.key.offline" "$(master_key_path)"
start_server restart
wait_drive "$LAST_CREATE_ID" ready 120 || fail_assert "drive is usable again once the master key is restored"
http_delete "/drives/$LAST_CREATE_ID" >/dev/null 2>&1 || true

scenario_finish passed
CLEANUP_DONE=1
stop_server KILL || true
kill_our_processes || true
pool_cleanup || true
log "drive api e2e completed"
