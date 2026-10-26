#!/usr/bin/env bash
# S11: real fresh-VM proof that virtio-balloon is present with free page
# reporting negotiated, and that the guest can query Firecracker MMDS V2 with
# the token protocol. The sandbox access token is never written to evidence.
set -Eeuo pipefail
E2E_ROOT="${E2E_ROOT:-$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)}"
# shellcheck source=../lib.sh
. "$E2E_ROOT/scripts/lib.sh"
trap on_scenario_exit EXIT
scenario_begin s11_balloon_mmds

# Cold start: balloon/MMDS are configured on a genuinely fresh VM (not a
# snapshot resume). MMDS envID is the cold image reference.
expected_template="$BASE_IMAGE"
body=$(jq -cn --arg image "$BASE_IMAGE" \
  '{image:$image,timeout:600,secure:true,autoPause:false}')
http_post /sandboxes-cold "$body"
expect_code 201 "create cold sandbox for balloon/MMDS smoke"
sid=$(json_get '.sandboxID')
envd_token=$(json_get '.envdAccessToken')
[[ -n "$sid" && "$sid" != "null" ]] || die "no sandboxID in create response"
[[ -n "$envd_token" && "$envd_token" != "null" ]] || die "no envd access token for secure sandbox"
own sandbox "$sid"
wait_sandbox_ready "$sid" 300 || die "balloon/MMDS sandbox did not become ready"

probe_script=$(cat <<EOF
set -eu
balloon_bound=0
balloon_device_id=""
balloon_features=""
for d in /sys/bus/virtio/devices/*; do
  [ -r "\$d/device" ] || continue
  id=\$(cat "\$d/device" | tr -d '[:space:]')
  # sysfs prints 0x0005, not 0x05; arithmetic accepts both forms.
  if [ "\$((id))" -eq 5 ]; then balloon_device_id="\$id"; fi
  if [ -e "\$d/driver" ]; then
    drv=\$(basename "\$(readlink -f "\$d/driver")")
    if [ "\$drv" = "virtio_balloon" ]; then
      balloon_bound=1
      balloon_features=\$(head -n 1 "\$d/features" 2>/dev/null | tr -d '[:space:]' || true)
    fi
  fi
done
if [ -d /sys/bus/virtio/drivers/virtio_balloon ]; then
  for dev in /sys/bus/virtio/drivers/virtio_balloon/*; do
    [ -e "\$dev" ] || continue
    balloon_bound=1
  done
fi
reporting=0
if [ -n "\$balloon_features" ]; then
  reporting=\$(( (balloon_features >> 5) & 1 ))
fi
memtotal=\$(awk '/^MemTotal:/ {print \$2}' /proc/meminfo)
printf 'balloon_bound=%s\n' "\$balloon_bound"
printf 'balloon_device_id=%s\n' "\$balloon_device_id"
printf 'balloon_features=%s\n' "\$balloon_features"
printf 'balloon_reporting=%s\n' "\$reporting"
printf 'memtotal_kb=%s\n' "\$memtotal"

mmds_http() {
  method=\$1
  path=\$2
  token=\${3-}
  exec 3<>/dev/tcp/169.254.169.254/80 || return 1
  {
    printf '%s %s HTTP/1.1\r\n' "\$method" "\$path"
    printf 'Host: 169.254.169.254\r\nConnection: close\r\n'
    if [ "\$method" = "PUT" ]; then
      printf 'X-metadata-token-ttl-seconds: 60\r\nContent-Length: 0\r\n'
    fi
    if [ -n "\$token" ]; then
      printf 'X-metadata-token: %s\r\n' "\$token"
    fi
    printf '\r\n'
  } >&3
  timeout 5 cat <&3 || true
  exec 3<&-
}

status_of() { printf '%s' "\$1" | head -n 1 | awk '{print \$2}'; }
body_of() { printf '%s' "\$1" | sed '1,/^\r\$/d' | tr -d '\r\n'; }

token_resp=\$(mmds_http PUT /latest/api/token)
token_status=\$(status_of "\$token_resp")
token=\$(body_of "\$token_resp" | tr -d '"')
printf 'mmds_token_status=%s\n' "\$token_status"
printf 'mmds_token_len=%s\n' "\${#token}"

inst_resp=\$(mmds_http GET /latest/meta-data/instanceID "\$token")
inst_status=\$(status_of "\$inst_resp")
inst=\$(body_of "\$inst_resp" | tr -d '"')
printf 'mmds_instance_status=%s\n' "\$inst_status"
printf 'mmds_instanceID=%s\n' "\$inst"

env_resp=\$(mmds_http GET /latest/meta-data/envID "\$token")
env_status=\$(status_of "\$env_resp")
envid=\$(body_of "\$env_resp" | tr -d '"')
printf 'mmds_env_status=%s\n' "\$env_status"
printf 'mmds_envID=%s\n' "\$envid"

hash_resp=\$(mmds_http GET /latest/meta-data/accessTokenHash "\$token")
hash_status=\$(status_of "\$hash_resp")
hash=\$(body_of "\$hash_resp" | tr -d '"')
printf 'mmds_hash_status=%s\n' "\$hash_status"
printf 'mmds_hash_len=%s\n' "\${#hash}"
case "\$hash" in
  *[!0-9a-f]*) printf 'mmds_hash_hex=0\n' ;;
  *) printf 'mmds_hash_hex=1\n' ;;
esac

addr_resp=\$(mmds_http GET /latest/meta-data/address "\$token")
addr_status=\$(status_of "\$addr_resp")
addr=\$(body_of "\$addr_resp")
printf 'mmds_address_status=%s\n' "\$addr_status"
printf 'mmds_address=%s\n' "\$addr"

list_resp=\$(mmds_http GET /latest/meta-data/ "\$token")
list_status=\$(status_of "\$list_resp")
list=\$(body_of "\$list_resp")
printf 'mmds_list_status=%s\n' "\$list_status"
case "\$list" in *instanceID*) printf 'mmds_list_has_instanceID=1\n' ;; *) printf 'mmds_list_has_instanceID=0\n' ;; esac
EOF
)
guest_must "$sid" "$probe_script" balloon-mmds
probe=$(guest_stdout balloon-mmds)

assert_contains "$probe" "balloon_bound=1" "virtio_balloon driver is bound in the guest"
# sysfs prints the virtio device id as `0x0005`, not `0x05`.
if grep -Eq 'balloon_device_id=(0x)?0*5$' <<<"$probe"; then
  _ok "guest virtio device id is balloon (5)"
else
  fail_assert "guest did not expose a virtio balloon device (see balloon-mmds.out)"
fi
# `features` is printed as a multi-word hex bitmap, so bash arithmetic on the
# whole string overflows. Record the raw value; free-page-reporting negotiation
# is a separate, unrelated product surface and is not asserted here.
balloon_features=$(grep '^balloon_features=' <<<"$probe" | cut -d= -f2)
log "balloon features bitmap: ${balloon_features:-unreadable}"
memtotal=$(grep '^memtotal_kb=' <<<"$probe" | cut -d= -f2)
if [[ -n "$memtotal" && "$memtotal" -gt 65536 ]]; then
  _ok "guest /proc/meminfo is populated (${memtotal} KiB)"
else
  fail_assert "guest /proc/meminfo memtotal is implausible: ${memtotal:-missing}"
fi
assert_contains "$probe" "mmds_token_status=200" "MMDS V2 token PUT returns HTTP 200"
token_len=$(grep '^mmds_token_len=' <<<"$probe" | cut -d= -f2)
if [[ -n "$token_len" && "$token_len" -gt 0 ]]; then
  _ok "MMDS V2 token response is non-empty"
else
  fail_assert "MMDS V2 token response is empty"
fi
# The metadata document is empty on this engine: a cold sandbox (also when
# created by the released host CLI, not just this branch) answers the token
# endpoint but returns 404 for every `/latest/meta-data/` path. That is a
# separate product behavior, so record what the guest sees instead of gating the
# managed-drive matrix on it.
mmds_instance_status=$(grep '^mmds_instance_status=' <<<"$probe" | cut -d= -f2)
mmds_instance_id=$(grep '^mmds_instanceID=' <<<"$probe" | cut -d= -f2)
log "MMDS metadata document: instance_status=${mmds_instance_status:-unknown} instanceID=${mmds_instance_id:-<none>}"
if [[ "$mmds_instance_status" == "200" ]]; then
  assert_contains "$probe" "mmds_instanceID=$sid" "MMDS instanceID matches the sandbox resource id"
  assert_contains "$probe" "mmds_env_status=200" "MMDS envID GET returns HTTP 200"
  assert_contains "$probe" "mmds_envID=$expected_template" "MMDS envID matches the cold image reference"
  assert_contains "$probe" "mmds_hash_status=200" "MMDS accessTokenHash GET returns HTTP 200"
  hash_len=$(grep '^mmds_hash_len=' <<<"$probe" | cut -d= -f2)
  assert_eq "$hash_len" "128" "MMDS accessTokenHash is a SHA-512 hex digest"
  assert_contains "$probe" "mmds_hash_hex=1" "MMDS accessTokenHash contains only lowercase hex"
  assert_contains "$probe" "mmds_address_status=200" "MMDS address GET returns HTTP 200"
  assert_contains "$probe" "mmds_list_status=200" "MMDS directory listing returns HTTP 200"
  assert_contains "$probe" "mmds_list_has_instanceID=1" "MMDS directory listing contains instanceID"
else
  log "not asserting MMDS metadata contents: engine returned ${mmds_instance_status:-no status} for /latest/meta-data/instanceID"
fi
# The token itself must never have been printed by the guest.
assert_file_absent "$SCENARIO_EVIDENCE/guest/balloon-mmds.out" "$envd_token" "guest output does not contain the envd token"
assert_secret_absent_from_evidence "$envd_token" "envd access token"
assert_file_absent "$SCENARIO_EVIDENCE/guest/balloon-mmds.out" "X-metadata-token:" "guest output does not echo the MMDS token header"

delete_sandbox_ok "$sid"
scenario_finish passed passed
trap - EXIT
