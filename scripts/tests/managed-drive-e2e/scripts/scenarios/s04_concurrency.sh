#!/usr/bin/env bash
# S04: concurrent attach/delete safety, duplicate ids/mount paths, and the
# per-sandbox drive limit. Exactly one owner may win a race; no silent fallback.
set -Eeuo pipefail
E2E_ROOT="${E2E_ROOT:-$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)}"
# shellcheck source=../lib.sh
. "$E2E_ROOT/scripts/lib.sh"
trap on_scenario_exit EXIT
scenario_begin s04_concurrency

sandbox_body() {
  local drive=$1 mount=$2 metadata=$3
  jq -cn --arg tpl "$(base_template)" --arg id "$drive" --arg mount "$mount" --argjson meta "$metadata" \
    '{templateID:$tpl,timeout:300,secure:true,autoPause:false,metadata:$meta,
      attachedDrives:[{driveID:$id,readOnly:false,mountPath:$mount,source:{driveID:$id}}]}'
}

start_create() {
  local name=$1 body=$2
  curl -sS --max-time 240 -o "$SCENARIO_EVIDENCE/api/$name.json" -w '%{http_code}' \
    -X POST -H "X-API-Key: $API_KEY" -H 'content-type: application/json' \
    --data-binary "$body" "$API_BASE/sandboxes" > "$SCENARIO_EVIDENCE/api/$name.code" \
    2> "$SCENARIO_EVIDENCE/api/$name.err" &
  LAST_BG_PID=$!
}

# --- two launches race for the same drive ---------------------------------
race_drive=$(create_drive 64 true ext4 false)
start_create race-a "$(sandbox_body "$race_drive" /mnt/race-a '{"e2e_case":"race-a"}')"
p1=$LAST_BG_PID
start_create race-b "$(sandbox_body "$race_drive" /mnt/race-b '{"e2e_case":"race-b"}')"
p2=$LAST_BG_PID
wait "$p1" || true
wait "$p2" || true
code_a=$(cat "$SCENARIO_EVIDENCE/api/race-a.code")
code_b=$(cat "$SCENARIO_EVIDENCE/api/race-b.code")
log "concurrent attach codes: a=$code_a b=$code_b"
if [[ "$code_a" == "201" && "$code_b" == "201" ]]; then
  fail_assert "exclusive drive was attached by two concurrent sandboxes"
elif [[ "$code_a" == "201" || "$code_b" == "201" ]]; then
  _ok "exactly one concurrent attach succeeded (a=$code_a b=$code_b)"
else
  fail_assert "no concurrent attach succeeded (a=$code_a b=$code_b)"
fi
if [[ "$code_a" == "201" ]]; then
  winner_file="$SCENARIO_EVIDENCE/api/race-a.json"; winner_code=$code_a
else
  winner_file="$SCENARIO_EVIDENCE/api/race-b.json"; winner_code=$code_b
fi
winner_sandbox=$(jq -r '.sandboxID // empty' "$winner_file")
[[ -n "$winner_sandbox" ]] || die "winning create response has no sandboxID"
own sandbox "$winner_sandbox"
wait_sandbox_ready "$winner_sandbox" 300 || die "race winner did not become ready"
wait_drive_state "$race_drive" attached 60 || fail_assert "drive attached to race winner"
http_get "/v2/sandboxes"
if [[ "$LAST_HTTP_CODE" == "200" ]]; then
  marked=$(json_get '[.[] | select(.metadata.e2e_case=="race-a" or .metadata.e2e_case=="race-b")] | length')
  assert_eq "$marked" "1" "only the winning sandbox exists for the raced drive"
fi
delete_sandbox_ok "$winner_sandbox"
wait_drive_state "$race_drive" ready 90 || fail_assert "raced drive returned to ready"

# --- delete races with attach ---------------------------------------------
delete_race_drive=$(create_drive 64 true ext4 false)
del_body=$(sandbox_body "$delete_race_drive" /mnt/delete-race '{"e2e_case":"delete-race"}')
curl -sS --max-time 120 -o "$SCENARIO_EVIDENCE/api/delete-race.json" -w '%{http_code}' \
  -X DELETE -H "X-API-Key: $API_KEY" "$API_BASE/drives/$delete_race_drive" \
  > "$SCENARIO_EVIDENCE/api/delete-race.code" 2> "$SCENARIO_EVIDENCE/api/delete-race.err" &
pd=$!
start_create create-race "$del_body"
pc=$LAST_BG_PID
wait "$pd" || true
wait "$pc" || true
del_code=$(cat "$SCENARIO_EVIDENCE/api/delete-race.code")
create_code=$(cat "$SCENARIO_EVIDENCE/api/create-race.code")
log "delete/attach race codes: delete=$del_code create=$create_code"
if [[ "$del_code" == "204" && "$create_code" == "201" ]]; then
  fail_assert "drive delete and sandbox attach both succeeded"
elif [[ "$del_code" == "204" ]]; then
  _ok "delete won the race; attach failed (create=$create_code)"
  wait_drive_gone "$delete_race_drive" 30 || fail_assert "deleted race drive is gone"
elif [[ "$create_code" == "201" ]]; then
  _ok "attach won the race; delete was refused (delete=$del_code)"
  race_sandbox=$(jq -r '.sandboxID // empty' "$SCENARIO_EVIDENCE/api/create-race.json")
  own sandbox "$race_sandbox"
  wait_sandbox_ready "$race_sandbox" 300 || die "attach race winner did not become ready"
  wait_drive_state "$delete_race_drive" attached 60 || fail_assert "attach race winner owns the drive"
  delete_sandbox_ok "$race_sandbox"
  wait_drive_state "$delete_race_drive" ready 90 || fail_assert "attach race drive ready after delete"
  delete_drive_ok "$delete_race_drive"
else
  fail_assert "delete/attach race produced no successful operation (delete=$del_code create=$create_code)"
fi

# --- duplicate ids and mount paths ----------------------------------------
dup_drive=$(create_drive 64 true ext4 false)
dup_attach=$(jq -cn --arg id "$dup_drive" \
  '[{driveID:$id,readOnly:false,mountPath:"/mnt/dup1",source:{driveID:$id}},
    {driveID:$id,readOnly:false,mountPath:"/mnt/dup2",source:{driveID:$id}}]')
body=$(jq -cn --arg tpl "$(base_template)" --argjson drives "$dup_attach" \
  '{templateID:$tpl,timeout:300,secure:true,autoPause:false,attachedDrives:$drives}')
http_post /sandboxes "$body"
expect_code_in "400" "duplicate attached drive ids rejected"
wait_drive_state "$dup_drive" ready 30 || fail_assert "drive stays ready after duplicate-id rejection"

second=$(create_drive 64 true ext4 false)
dup_mount=$(jq -cn --arg a "$dup_drive" --arg b "$second" \
  '[{driveID:$a,readOnly:false,mountPath:"/mnt/same",source:{driveID:$a}},
    {driveID:$b,readOnly:false,mountPath:"/mnt/same",source:{driveID:$b}}]')
body=$(jq -cn --arg tpl "$(base_template)" --argjson drives "$dup_mount" \
  '{templateID:$tpl,timeout:300,secure:true,autoPause:false,attachedDrives:$drives}')
http_post /sandboxes "$body"
expect_code_in "400" "duplicate attached mount paths rejected"
wait_drive_state "$dup_drive" ready 30 || fail_assert "first drive ready after mount-duplication rejection"
wait_drive_state "$second" ready 30 || fail_assert "second drive ready after mount-duplication rejection"

overlap=$(jq -cn --arg a "$dup_drive" --arg b "$second" \
  '[{driveID:$a,readOnly:false,mountPath:"/mnt/x",source:{driveID:$a}},
    {driveID:$b,readOnly:false,mountPath:"/mnt/x/y",source:{driveID:$b}}]')
body=$(jq -cn --arg tpl "$(base_template)" --argjson drives "$overlap" \
  '{templateID:$tpl,timeout:300,secure:true,autoPause:false,attachedDrives:$drives}')
http_post /sandboxes "$body"
expect_code_in "400" "overlapping attached mount paths rejected"
wait_drive_state "$dup_drive" ready 30 || fail_assert "first drive ready after overlap rejection"
wait_drive_state "$second" ready 30 || fail_assert "second drive ready after overlap rejection"
delete_drive_ok "$dup_drive"
delete_drive_ok "$second"

# --- per-sandbox limit: persistent drives stay ready ----------------------
limit_ids=()
for n in 1 2 3 4; do limit_ids+=("$(create_drive 64 true ext4 false)"); done
attaches=$(jq -cn --arg a "${limit_ids[0]}" --arg b "${limit_ids[1]}" --arg c "${limit_ids[2]}" --arg d "${limit_ids[3]}" \
  '[{driveID:$a,readOnly:false,mountPath:"/mnt/l1",source:{driveID:$a}},
    {driveID:$b,readOnly:false,mountPath:"/mnt/l2",source:{driveID:$b}},
    {driveID:$c,readOnly:false,mountPath:"/mnt/l3",source:{driveID:$c}},
    {driveID:$d,readOnly:false,mountPath:"/mnt/l4",source:{driveID:$d}}]')
body=$(jq -cn --arg tpl "$(base_template)" --argjson drives "$attaches" \
  '{templateID:$tpl,timeout:300,secure:true,autoPause:false,attachedDrives:$drives}')
http_post /sandboxes "$body"
expect_code_in "400 409 500" "per-sandbox drive limit rejects a fifth attachment"
for id in "${limit_ids[@]}"; do
  wait_drive_state "$id" ready 90 || fail_assert "persistent drive $id released after limit-rejected start"
  delete_drive_ok "$id"
done

scenario_finish passed passed
trap - EXIT
