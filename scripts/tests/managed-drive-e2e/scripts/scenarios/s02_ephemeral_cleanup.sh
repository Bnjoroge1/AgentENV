#!/usr/bin/env bash
# S02: ephemeral vs persistent drives across terminal sandbox paths:
# delete, TTL timeout (autoPause=false), failed start, and a cancelled create.
set -Eeuo pipefail
E2E_ROOT="${E2E_ROOT:-$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)}"
# shellcheck source=../lib.sh
. "$E2E_ROOT/scripts/lib.sh"
trap on_scenario_exit EXIT
scenario_begin s02_ephemeral_cleanup

# --- delete path -----------------------------------------------------------
ephemeral=$(create_drive 64 true ext4 true)
persistent=$(create_drive 64 true ext4 false)
sandbox=$(create_sandbox_with_drives "[$(attach_drive_json "$ephemeral" false /mnt/eph),$(attach_drive_json "$persistent" false /mnt/per)]" 300)
wait_sandbox_ready "$sandbox" 300 || die "sandbox with ephemeral+persistent drives did not become ready"
assert_eq "$(http_get "/drives/$ephemeral"; json_get '.state')" "attached" "ephemeral drive attached before delete"
delete_sandbox_ok "$sandbox"
wait_drive_gone "$ephemeral" 90 || fail_assert "ephemeral drive deleted on sandbox delete"
wait_drive_state "$persistent" ready 90 || fail_assert "persistent drive returned to ready on sandbox delete"
dm_assert_absent "$(drive_thin_name "$ephemeral")" "ephemeral thin mapping removed on sandbox delete"
dm_assert_absent "$(drive_crypt_name "$ephemeral")" "ephemeral LUKS mapper removed on sandbox delete"
delete_drive_ok "$persistent"

# --- timeout path ----------------------------------------------------------
timeout_drive=$(create_drive 64 true ext4 true)
sandbox=$(create_sandbox_with_drives "[$(attach_drive_json "$timeout_drive" false /mnt/timeout)]" 5)
wait_sandbox_ready "$sandbox" 120 || die "TTL sandbox did not become ready"
wait_sandbox_gone "$sandbox" 90 || fail_assert "sandbox with 5s TTL was reaped"
unown sandbox "$sandbox"
wait_drive_gone "$timeout_drive" 90 || fail_assert "ephemeral drive deleted on sandbox timeout"

# --- failed start path -----------------------------------------------------
# max_drives_per_sandbox=3 in config. The first three reservations succeed and
# the fourth fails during launch; the fresh-start failure path must delete the
# ephemeral drives it reserved and leave the never-reserved fourth ready.
failed_ids=()
for n in 1 2 3 4; do failed_ids+=("$(create_drive 64 true ext4 true)"); done
attaches=$(jq -cn --arg a "${failed_ids[0]}" --arg b "${failed_ids[1]}" --arg c "${failed_ids[2]}" --arg d "${failed_ids[3]}" \
  '[{driveID:$a,readOnly:false,mountPath:"/mnt/f1",source:{driveID:$a}},
    {driveID:$b,readOnly:false,mountPath:"/mnt/f2",source:{driveID:$b}},
    {driveID:$c,readOnly:false,mountPath:"/mnt/f3",source:{driveID:$c}},
    {driveID:$d,readOnly:false,mountPath:"/mnt/f4",source:{driveID:$d}}]')
body=$(jq -cn --arg tpl "$(base_template)" --argjson drives "$attaches" \
  '{templateID:$tpl,timeout:300,secure:true,autoPause:false,attachedDrives:$drives}')
http_post /sandboxes "$body"
expect_code_in "400 409 500" "sandbox start with more than max_drives_per_sandbox fails"
if [[ -n "$(json_get '.sandboxID // empty')" ]]; then
  fail_assert "failed start must not return a sandbox"
else
  _ok "failed start returned no sandbox"
fi
if grep -a -q "already owns" <<<"$LAST_HTTP_BODY"; then
  # The launch reserved the first three before the fourth failed; the
  # fresh-start failure path must delete those ephemeral drives.
  for idx in 0 1 2; do
    wait_drive_gone "${failed_ids[$idx]}" 90 || fail_assert "ephemeral drive ${failed_ids[$idx]} deleted after failed start"
  done
else
  # A pre-reservation validation refusal created no ownership; nothing is
  # expected to be deleted. Record the actual body for inspection.
  printf '%s\n' "$LAST_HTTP_BODY" > "$SCENARIO_EVIDENCE/failed-start-refusal.json"
  _ok "failed start refused before reserving drives"
fi
wait_drive_state "${failed_ids[3]}" ready 90 || fail_assert "fourth never-reserved ephemeral drive stays ready"
delete_drive_ok "${failed_ids[3]}"

# --- cancelled create path -------------------------------------------------
cancel_drive=$(create_drive 64 true ext4 true)
cancel_body=$(jq -cn --arg tpl "$(base_template)" --arg id "$cancel_drive" \
  '{templateID:$tpl,timeout:300,secure:true,autoPause:false,
    metadata:{e2e_case:"cancel"},attachedDrives:[{driveID:$id,readOnly:false,mountPath:"/mnt/cancel",source:{driveID:$id}}]}')
set +e
curl -sS --max-time 1 -o "$SCENARIO_EVIDENCE/cancel-create.json" -w '%{http_code}' \
  -X POST -H "X-API-Key: $API_KEY" -H 'content-type: application/json' \
  --data-binary "$cancel_body" "$API_BASE/sandboxes" > "$SCENARIO_EVIDENCE/cancel-create.code" 2> "$SCENARIO_EVIDENCE/cancel-create.err"
cancel_rc=$?
set -e
log "cancelled create curl rc=$cancel_rc code=$(cat "$SCENARIO_EVIDENCE/cancel-create.code" 2>/dev/null || true)"
cancel_state=""
deadline=$((SECONDS + 120))
while (( SECONDS < deadline )); do
  http_get "/drives/$cancel_drive"
  if [[ "$LAST_HTTP_CODE" == "404" ]]; then cancel_state="deleted"; break; fi
  if [[ "$LAST_HTTP_CODE" == "200" ]]; then
    cancel_state=$(json_get '.state')
    case "$cancel_state" in
      ready|failed) break ;;
      attached|reserved)
        http_get "/v2/sandboxes"
        if [[ "$LAST_HTTP_CODE" == "200" ]]; then
          cancel_sandbox=$(json_get '[.[] | select(.metadata.e2e_case=="cancel")][0].sandboxID // empty')
          if [[ -n "$cancel_sandbox" ]]; then
            log "cancelled request actually created sandbox $cancel_sandbox; deleting it"
            own sandbox "$cancel_sandbox"
            delete_sandbox_ok "$cancel_sandbox"
          fi
        fi
        ;;
    esac
  fi
  sleep 0.5
done
case "$cancel_state" in
  deleted) _ok "cancelled create left no drive (ephemeral deleted)" ;;
  ready) _ok "cancelled create rolled the reservation back to ready" ;;
  failed) _ok "cancelled create marked the drive failed without leaving it attached" ;;
  *) fail_assert "cancelled create left drive in unexpected state '$cancel_state'" ;;
esac
http_get "/v2/sandboxes"
if [[ "$LAST_HTTP_CODE" == "200" ]]; then
  leftover=$(json_get '[.[] | select(.metadata.e2e_case=="cancel")] | length')
  assert_eq "$leftover" "0" "cancelled create left no sandbox behind"
fi
if [[ "$cancel_state" == "ready" ]]; then delete_drive_ok "$cancel_drive"; fi

# --- POST /drives disconnect policy ---------------------------------------
# A lost response may leave a durable listable record or safely roll back; it
# must never leave a permanent creating/deleting row or an untracked device.
http_get /drives
expect_code 200 "list drives before disconnect probe"
before_ids="$SCENARIO_EVIDENCE/disconnect-before.ids"
json_get '.[].driveID' | sort -u > "$before_ids"
dm_before="$SCENARIO_EVIDENCE/disconnect-dm-before.txt"
dmsetup ls --noheadings 2>/dev/null | awk '$1 ~ /^aenv-drive-/ {print $1}' | sort -u > "$dm_before" || true
disc_body='{"sizeMB":64,"encrypted":true,"filesystem":"none","ephemeral":false}'
set +e
curl -sS --max-time 0.1 -o "$SCENARIO_EVIDENCE/disconnect-drive.json" -w '%{http_code}' \
  -X POST -H "X-API-Key: $API_KEY" -H 'content-type: application/json' \
  --data-binary "$disc_body" "$API_BASE/drives" \
  > "$SCENARIO_EVIDENCE/disconnect-drive.code" 2> "$SCENARIO_EVIDENCE/disconnect-drive.err"
disc_rc=$?
set -e
log "POST /drives disconnect probe rc=$disc_rc code=$(cat "$SCENARIO_EVIDENCE/disconnect-drive.code" 2>/dev/null || true)"
disc_id=$(jq -r '.driveID // empty' "$SCENARIO_EVIDENCE/disconnect-drive.json" 2>/dev/null || true)
deadline=$((SECONDS + 120))
while (( SECONDS < deadline )); do
  http_get /drives
  if [[ "$LAST_HTTP_CODE" == "200" ]]; then
    now_ids="$SCENARIO_EVIDENCE/disconnect-now.ids"
    json_get '.[].driveID' | sort -u > "$now_ids"
    bad=$(json_get '[.[] | select(.state=="creating" or .state=="deleting")] | length')
    new_count=$(comm -13 "$before_ids" "$now_ids" | sed '/^$/d' | wc -l | tr -d ' ')
    if [[ "$bad" == "0" && "$new_count" == "0" ]]; then break; fi
    if [[ "$bad" == "0" && "$new_count" -gt 0 ]]; then
      # Every new record must be terminal ready/failed before cleanup.
      new_bad=0
      while IFS= read -r nid; do
        [[ -n "$nid" ]] || continue
        nstate=$(jq -r --arg id "$nid" '.[] | select(.driveID==$id) | .state' <<<"$LAST_HTTP_BODY")
        case "$nstate" in ready|failed) ;; *) new_bad=1 ;; esac
      done < <(comm -13 "$before_ids" "$now_ids")
      [[ "$new_bad" == "0" ]] && break
    fi
  fi
  sleep 0.5
done
http_get /drives
expect_code 200 "list drives after disconnect probe"
bad=$(json_get '[.[] | select(.state=="creating" or .state=="deleting")] | length')
assert_eq "$bad" "0" "no permanent creating/deleting record after a disconnected drive create"
after_ids="$SCENARIO_EVIDENCE/disconnect-after.ids"
json_get '.[].driveID' | sort -u > "$after_ids"
new_ids="$SCENARIO_EVIDENCE/disconnect-new.ids"
comm -13 "$before_ids" "$after_ids" | sed '/^$/d' > "$new_ids" || true
if [[ -n "$disc_id" ]]; then printf '%s\n' "$disc_id" >> "$new_ids"; sort -u -o "$new_ids" "$new_ids"; fi
while IFS= read -r id; do
  [[ -n "$id" ]] || continue
  http_get "/drives/$id"
  if [[ "$LAST_HTTP_CODE" == "200" ]]; then
    state=$(json_get '.state')
    case "$state" in
      ready|failed) _ok "disconnected create left a terminal listable resource ($state); cleaning it" ;;
      *) fail_assert "disconnected create left drive $id in state $state" ;;
    esac
    delete_drive_ok "$id" || true
  else
    _ok "disconnected create rolled back drive $id (HTTP $LAST_HTTP_CODE)"
  fi
done < "$new_ids"
dm_after="$SCENARIO_EVIDENCE/disconnect-dm-after.txt"
dmsetup ls --noheadings 2>/dev/null | awk '$1 ~ /^aenv-drive-/ {print $1}' | sort -u > "$dm_after" || true
untracked=$(comm -13 "$dm_before" "$dm_after" | grep -v '^aenv-drive-ledger$' | sed '/^$/d' | wc -l | tr -d ' ' || true)
assert_eq "$untracked" "0" "disconnected drive create left no untracked device-mapper object"

scenario_finish passed passed
trap - EXIT
