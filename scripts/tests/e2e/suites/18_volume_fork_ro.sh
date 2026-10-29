#!/usr/bin/env bash
set -euo pipefail

SUITE_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=/dev/null
source "${SUITE_DIR}/../lib/helpers.sh"
init_suite "18_volume_fork_ro"

log "Suite: Read-Only Volume Fork Lifecycle"

readonly VOLUME_MOUNT_PATH="/shared"
readonly VOLUME_SIZE_MB=16
run_name="volume-fork-ro-$(date +%s%N)"
volume_file="$(mktemp "${TMPDIR:-/tmp}/aenv-volume-fork-ro.XXXXXX")"
CREATED_VOLUME_IDS=()

cleanup_volume_fork_e2e() {
  local status=$?
  local sandbox_id volume_id
  for sandbox_id in "${_TRACKED_SANDBOX_IDS[@]}"; do
    api_delete "/sandboxes/${sandbox_id}" 2>/dev/null || true
  done
  for volume_id in "${CREATED_VOLUME_IDS[@]}"; do
    [[ -n "${volume_id}" ]] || continue
    api_delete "/volumes/${volume_id}" 2>/dev/null || true
  done
  _cleanup_e2e || true
  rm -f "${volume_file}"
  return "${status}"
}
trap cleanup_volume_fork_e2e EXIT

download_volume_file() {
  local sandbox_id="$1"
  local path="$2"
  local encoded_path
  encoded_path=$(jq -rn --arg path "${path}" '$path|@uri')
  _curl_do -s \
    -H "x-agentenv-sandbox-id: ${sandbox_id}" \
    -H "x-agentenv-target-port: ${AENV_ENVD_PORT}" \
    "${AENV_PROXY_URL}/files?path=${encoded_path}"
}

printf '%s\n' "${run_name}" >"${volume_file}"
api_post "/volumes" "$(jq -nc \
  --arg name "${run_name}-base" \
  --argjson size "${VOLUME_SIZE_MB}" \
  '{name: $name, sizeMB: $size, mode: "exclusive"}')"
assert_status "${HTTP_STATUS}" "201" "create writable base volume"
base_volume_id="$(echo "${HTTP_BODY}" | jq -r '.volumeID // empty')"
CREATED_VOLUME_IDS+=("${base_volume_id}")

api_post "/sandboxes-cold" "$(jq -nc \
  --arg image "${E2E_DEFAULT_USER_IMAGE}" \
  --arg volume_id "${base_volume_id}" \
  --arg mount_path "${VOLUME_MOUNT_PATH}" \
  '{image: $image, timeout: 300, autoPause: false, volumeMounts: [{name: $volume_id, path: $mount_path}]}')"
assert_status "${HTTP_STATUS}" "201" "create base-volume sandbox"
base_sandbox_id="$(echo "${HTTP_BODY}" | jq -r '.sandboxID // empty')"
track_sandbox "${base_sandbox_id}"
_curl_do -s -X POST \
  -H "x-agentenv-sandbox-id: ${base_sandbox_id}" \
  -H "x-agentenv-target-port: ${AENV_ENVD_PORT}" \
  -F "file=@${volume_file}" \
  "${AENV_PROXY_URL}/files?path=$(jq -rn --arg p "${VOLUME_MOUNT_PATH}/marker.txt" '$p|@uri')"
assert_status "${HTTP_STATUS}" "200" "seed base volume"

api_delete "/sandboxes/${base_sandbox_id}"
assert_status "${HTTP_STATUS}" "204" "publish base volume"

# Fork the published base into the immutable read-only seed used by the test.
api_post "/volumes" "$(jq -nc \
  --arg name "${run_name}-seed" \
  --argjson size "${VOLUME_SIZE_MB}" \
  --arg source "${base_volume_id}" \
  '{name: $name, sizeMB: $size, mode: "ro", fromVolume: $source}')"
assert_status "${HTTP_STATUS}" "201" "fork read-only seed volume"
seed_volume_id="$(echo "${HTTP_BODY}" | jq -r '.volumeID // empty')"
assert_not_empty "${seed_volume_id}" "read-only volume ID is present"
CREATED_VOLUME_IDS+=("${seed_volume_id}")

api_post "/sandboxes-cold" "$(jq -nc \
  --arg image "${E2E_DEFAULT_USER_IMAGE}" \
  --arg volume_id "${seed_volume_id}" \
  --arg mount_path "${VOLUME_MOUNT_PATH}" \
  '{image: $image, timeout: 300, autoPause: false, volumeMounts: [{name: $volume_id, path: $mount_path}]}')"
assert_status "${HTTP_STATUS}" "201" "create source sandbox with read-only volume"
source_sandbox_id="$(echo "${HTTP_BODY}" | jq -r '.sandboxID // empty')"
track_sandbox "${source_sandbox_id}"

api_post "/sandboxes/${source_sandbox_id}/fork" '{"count":1,"timeout":300}'
assert_status "${HTTP_STATUS}" "201" "fork sandbox with read-only volume"
child_sandbox_id="$(echo "${HTTP_BODY}" | jq -r '.[0].sandbox.sandboxID // empty')"
assert_not_empty "${child_sandbox_id}" "fork child ID is present"
track_sandbox "${child_sandbox_id}"

wait_for_sandbox_state "${child_sandbox_id}" "running" 60
download_volume_file "${child_sandbox_id}" "${VOLUME_MOUNT_PATH}/marker.txt"
assert_status "${HTTP_STATUS}" "200" "child reads shared read-only volume"
assert_eq "${HTTP_BODY%$'\n'}" "${run_name}" "child sees the source volume contents"

# Deleting the source must not invalidate the child's shared lease.
api_delete "/sandboxes/${source_sandbox_id}"
assert_status "${HTTP_STATUS}" "204" "delete source sandbox"
download_volume_file "${child_sandbox_id}" "${VOLUME_MOUNT_PATH}/marker.txt"
assert_status "${HTTP_STATUS}" "200" "child keeps its read-only lease after source deletion"
assert_eq "${HTTP_BODY%$'\n'}" "${run_name}" "child volume data survives source deletion"

# The child's lease keeps the shared volume in use until the child is deleted.
api_delete "/volumes/${seed_volume_id}"
assert_status "${HTTP_STATUS}" "409" "read-only volume is refused while the fork child leases it"

api_delete "/sandboxes/${child_sandbox_id}"
assert_status "${HTTP_STATUS}" "204" "delete fork child"
api_delete "/volumes/${seed_volume_id}"
assert_status "${HTTP_STATUS}" "204" "delete read-only volume after last lease is released"
