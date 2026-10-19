#!/usr/bin/env bash
# Regression guard: every deploy/docker-compose.yml service that runs the
# AgentENV server (and with it the uvm-ublk daemon) must set `pid: host`.
#
# The ublk kernel driver accepts START_DEV only when the daemon's getpid()
# equals the init-namespace tgid recorded when the daemon opened /dev/ublkcN.
# A daemon in a container's private PID namespace reports a namespace-local
# pid, so START_DEV fails with EINVAL ("start_dev ctrl request: Invalid
# argument (os error 22)").
set -Eeuo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
COMPOSE_FILE="${SCRIPT_DIR}/../../deploy/docker-compose.yml"
[[ -f "$COMPOSE_FILE" ]] || {
  echo "missing ${COMPOSE_FILE}" >&2
  exit 1
}
status=0
for service in agentenv-a agentenv-b; do
  # Body of the top-level service block: from its header to the next service
  # header or top-level key. Comment lines do not end the block.
  block="$(awk -v name="$service" '
    $0 == "  " name ":" { inside = 1; next }
    inside && /^(  [^ ]|[^ #])/ { inside = 0 }
    inside { print }
  ' "$COMPOSE_FILE")"
  if ! grep -qE '^    pid: host[[:space:]]*(#.*)?$' <<<"$block"; then
    echo "FAIL: service ${service} must set 'pid: host' (ublk START_DEV needs the init PID namespace)" >&2
    status=1
  fi
done
if [[ "$status" -eq 0 ]]; then
  echo "ok: agentenv services share the host PID namespace"
fi
exit "$status"
