#!/usr/bin/env bash
# S09: negative/validation matrix: auth, malformed inputs, missing/oversized
# drives, public hostPath rejection, mount paths, default readOnly, and the
# node-wide drive-count quota with recovery.
set -Eeuo pipefail
E2E_ROOT="${E2E_ROOT:-$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)}"
# shellcheck source=../lib.sh
. "$E2E_ROOT/scripts/lib.sh"
trap on_scenario_exit EXIT
scenario_begin s09_validation_negative

attach_body() {
  local drives_json=$1 body
  # A silently empty body here would reach the server without a content type
  # and come back 415, which reads like a validation result instead of a harness
  # bug. Fail on the malformed input instead.
  body=$(jq -cn --arg tpl "$(base_template)" --argjson drives "$drives_json" \
    '{templateID:$tpl,timeout:300,secure:true,autoPause:false,attachedDrives:$drives}') ||
    die "attach_body: attachedDrives is not valid JSON: $drives_json"
  printf '%s' "$body"
}

# --- authentication --------------------------------------------------------
http_get /drives no
expect_code 401 "GET /drives without an API key returns 401"
set +e
curl -sS --max-time 20 -o "$SCENARIO_EVIDENCE/api/auth-wrong.json" -w '%{http_code}' \
  -H "X-API-Key: wrong_$(random_urlsafe 16)" "$API_BASE/drives" > "$SCENARIO_EVIDENCE/api/auth-wrong.code"
set -e
assert_eq "$(cat "$SCENARIO_EVIDENCE/api/auth-wrong.code")" "401" "GET /drives with a wrong API key returns 401"

# --- malformed NewDrive bodies --------------------------------------------
for body in \
  '{"sizeMB":0}' \
  '{"sizeMB":-1}' \
  '{"sizeMB":1.5}' \
  '{"sizeMB":"eight"}' \
  '{"sizeMB":null}' \
  '{"sizeMB":999999}' \
  '{"sizeMB":32,"filesystem":"xfs"}' \
  '{"sizeMB":32,"encrypted":"yes"}' \
  '{"sizeMB":32,"ephemeral":"yes"}'
do
  http_post /drives "$body"
  expect_code_in "400 422" "invalid POST /drives rejected: $body"
done

# --- names and ids ---------------------------------------------------------
http_get /drives
expect_code 200 "GET /drives succeeds"
assert_eq "$(json_get 'type')" "array" "GET /drives returns a bare JSON array"
http_get /drives/not-a-uuid
expect_code 400 "GET /drives with a non-UUID id is a 400"
http_get /drives/00000000-0000-4000-8000-000000000000
expect_code 404 "GET unknown drive UUID is a 404"
assert_eq "$(json_get 'has("code") and has("message")')" "true" "drive errors use {code,message}"
http_delete /drives/00000000-0000-4000-8000-000000000000
expect_code 404 "DELETE unknown drive UUID is a 404"

# --- attachment validation -------------------------------------------------
drive=$(create_drive 64 true ext4 false)
valid_attach=$(attach_drive_json "$drive" false /mnt/valid)
missing_uuid="00000000-0000-4000-8000-00000000dead"

negative_attach() {
  local name=$1 drives_json=$2 expected=$3 description=$4
  http_post /sandboxes "$(attach_body "$drives_json")"
  expect_code_in "$expected" "$description"
  if [[ -n "$(json_get '.sandboxID // empty')" ]]; then fail_assert "$description created a sandbox"; fi
  printf '%s\n' "$LAST_HTTP_BODY" > "$SCENARIO_EVIDENCE/api/${name}-body.json"
}

negative_attach hostpath \
  "[{\"driveID\":\"$drive\",\"readOnly\":false,\"mountPath\":\"/mnt/hp\",\"source\":{\"hostPath\":\"/tmp/forbidden\"}}]" \
  "400 422" "public hostPath source is rejected"
negative_attach both-sources \
  "[{\"driveID\":\"$drive\",\"readOnly\":false,\"mountPath\":\"/mnt/both\",\"source\":{\"driveID\":\"$drive\",\"image\":\"docker.io/library/alpine:3.20\"}}]" \
  "400" "image + driveID source is rejected"
negative_attach mismatched-id \
  "[{\"driveID\":\"$missing_uuid\",\"readOnly\":false,\"mountPath\":\"/mnt/mismatch\",\"source\":{\"driveID\":\"$drive\"}}]" \
  "400" "top-level driveID must equal source.driveID"
negative_attach size-at-attach \
  "[{\"driveID\":\"$drive\",\"readOnly\":false,\"mountPath\":\"/mnt/size\",\"diskSizeMB\":64,\"source\":{\"driveID\":\"$drive\"}}]" \
  "400" "diskSizeMB is rejected for a managed drive"
negative_attach missing-drive \
  "[{\"driveID\":\"$missing_uuid\",\"readOnly\":false,\"mountPath\":\"/mnt/missing\",\"source\":{\"driveID\":\"$missing_uuid\"}}]" \
  "404" "attaching an unknown drive is a 404"
negative_attach uppercase-id \
  "[{\"driveID\":\"${drive^^}\",\"readOnly\":false,\"mountPath\":\"/mnt/upper\",\"source\":{\"driveID\":\"${drive^^}\"}}]" \
  "400 404" "uppercase managed drive id is rejected"
for path in "/" "/proc/raw" "/mnt/../escape" "/mnt/has:colon" "/mnt/has space" "/agentenv/data"; do
  negative_attach "mount-$(printf '%s' "$path" | tr -c '[:alnum:]' '_')" \
    "[{\"driveID\":\"$drive\",\"readOnly\":false,\"mountPath\":\"$path\",\"source\":{\"driveID\":\"$drive\"}}]" \
    "400" "invalid mountPath rejected: $path"
done
wait_drive_state "$drive" ready 30 || fail_assert "drive remains ready after invalid attach attempts"

# User drives are encrypted-only; plaintext creation is rejected even when the
# operator config permits it.
http_post /drives '{"sizeMB":32,"encrypted":false,"filesystem":"none","ephemeral":false}'
expect_code 400 "unencrypted drive create is rejected"

# --- default readOnly ------------------------------------------------------
default_attach=$(jq -cn --arg id "$drive" '{driveID:$id,source:{driveID:$id}}')
sandbox=$(create_sandbox_with_drives "[$default_attach]" 300)
wait_sandbox_ready "$sandbox" 300 || die "default-readOnly sandbox did not become ready"
guest_require_one_drive "$sandbox" "$drive" || die "cannot resolve the attached drive in guest"
device=$DRIVE_DEV
assert_eq "$DRIVE_GUEST_SECTORS" "$DRIVE_HOST_SECTORS" "guest capacity matches dm-crypt payload ($DRIVE_HOST_BYTES bytes)"
guest_must "$sandbox" "
  set -eu
  mkdir -p /mnt/default
  if mount -t ext4 -o rw '$device' /mnt/default 2>/tmp/default-mount.err; then
    echo mounted-rw
  else
    echo mount-rw-refused
  fi
" default-ro-mount
if [[ "$(guest_stdout default-ro-mount | head -n 1)" == "mounted-rw" ]]; then
  guest_expect_fail "$sandbox" "printf x > /mnt/default/forbidden" default-ro-write \
    "default readOnly=true rejects guest writes"
  guest_must "$sandbox" "set -eu; umount /mnt/default" default-ro-unmount
else
  _ok "default readOnly=true refuses a read-write mount"
fi
delete_sandbox_ok "$sandbox"
wait_drive_state "$drive" ready 60 || fail_assert "default readOnly drive ready after delete"

# --- deleted drive cannot be attached -------------------------------------
delete_drive_ok "$drive"
negative_attach deleted-drive \
  "[{\"driveID\":\"$drive\",\"readOnly\":false,\"mountPath\":\"/mnt/deleted\",\"source\":{\"driveID\":\"$drive\"}}]" \
  "404" "attaching a deleted drive is a 404"

# --- old raw-path CLI surface is gone -------------------------------------
set +e
aenv_cli start "$(base_template)" --drive /tmp/raw-drive > "$SCENARIO_EVIDENCE/cli-raw.out" 2> "$SCENARIO_EVIDENCE/cli-raw.err"
raw_cli_rc=$?
set -e
assert_ne "$raw_cli_rc" "0" "aenv start --drive raw path is rejected"
assert_file_contains "$SCENARIO_EVIDENCE/cli-raw.err" "unexpected argument" "CLI error names the unsupported --drive argument"

# --- node-wide drive-count quota and recovery -----------------------------
created=()
for _ in $(seq 1 64); do
  http_post /drives '{"sizeMB":40,"encrypted":true,"filesystem":"none","ephemeral":false}'
  if [[ "$LAST_HTTP_CODE" == "201" ]]; then
    id=$(json_get '.driveID')
    own drive "$id"
    created+=("$id")
    continue
  fi
  break
done
assert_eq "$LAST_HTTP_CODE" "409" "creating past max_drives is a 409"
assert_contains "$LAST_HTTP_BODY" "quota" "quota error names the limit"
assert_eq "${#created[@]}" "$MAX_DRIVES" "drive catalog reached the configured max_drives"
# Recovery: one delete frees one slot.
delete_drive_ok "${created[0]}"
unset 'created[0]'
http_post /drives '{"sizeMB":40,"encrypted":true,"filesystem":"none","ephemeral":false}'
expect_code 201 "drive create succeeds after freeing a quota slot"
replacement=$(json_get '.driveID')
own drive "$replacement"
delete_drive_ok "$replacement"
for id in "${created[@]}"; do delete_drive_ok "$id"; done
http_get /drives
assert_eq "$(json_get 'length')" "0" "negative-test scenario leaves no drives"

scenario_finish passed passed
trap - EXIT
