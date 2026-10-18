#!/bin/bash
set -euo pipefail
IFS=$'\n\t'

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
COMMON_SH="${SCRIPT_DIR}/../lib/common.sh"
if [[ ! -f "$COMMON_SH" ]]; then
    echo "Missing helper: ${COMMON_SH}" >&2
    exit 1
fi
# shellcheck source=/dev/null
source "$COMMON_SH"
LOG_TAG=TEST

require_cmd docker
require_cmd timeout
require_cmd cargo

DOCKER_CMD=(docker)
if ! docker info >/dev/null 2>&1; then
    if command -v sudo >/dev/null 2>&1 && sudo -n docker info >/dev/null 2>&1; then
        DOCKER_CMD=(sudo docker)
        warn "Docker requires sudo; using sudo for Docker commands."
    else
        die "Docker daemon not available. Start Docker or ensure your user can access it."
    fi
fi

CONTAINER_NAME="${ENVD_CONTAINER_NAME:-envd}"
IMAGE="${ENVD_IMAGE:-ghcr.io/lsx-s-software/envd-debug:latest}"
PLATFORM="${DOCKER_PLATFORM:-linux/amd64}"
PORTS_RAW="${ENVD_PORTS:-49983 2345 9999 8000 8001}"
PORTS_RAW="${PORTS_RAW//,/ }"
READY_PORT="${ENVD_READY_PORT:-49983}"
START_TIMEOUT_SECS="${ENVD_START_TIMEOUT_SECS:-120}"

# Probe whether something already listens on 127.0.0.1:$1 (same mechanism as
# the readiness check below).
port_owned() {
    timeout 1 bash -c "echo > /dev/tcp/127.0.0.1/$1" 2>/dev/null
}

# Inside an AgentENV guest the guest's own envd already owns the control port,
# so the container cannot publish the same host port. Publish the control port
# on the first free host port in that case and point the tests at it.
HOST_READY_PORT="$READY_PORT"
if port_owned "$READY_PORT"; then
    for candidate in $(seq 15000 15099); do
        if ! port_owned "$candidate"; then
            HOST_READY_PORT="$candidate"
            break
        fi
    done
    if [[ "$HOST_READY_PORT" == "$READY_PORT" ]]; then
        die "Host port ${READY_PORT} is already in use and no free replacement was found in 15000-15099."
    fi
    warn "Host port ${READY_PORT} is already in use; publishing envd's control port on ${HOST_READY_PORT} instead."
fi

cleanup() {
    log "Stopping envd container..."
    "${DOCKER_CMD[@]}" rm -f "$CONTAINER_NAME" >/dev/null 2>&1 || true
}

trap cleanup EXIT

# Ensure no pre-existing envd container interferes
"${DOCKER_CMD[@]}" rm -f "$CONTAINER_NAME" >/dev/null 2>&1 || true

# Start envd in a Docker container
docker_args=(
    --name "$CONTAINER_NAME"
    --platform "$PLATFORM"
    --privileged
    --cgroupns=host
    --rm
    -d
)

IFS=$' \t\n' read -r -a PORTS <<< "$PORTS_RAW"
for port in "${PORTS[@]}"; do
    [[ -n "$port" ]] || continue
    if [[ "$port" == "$READY_PORT" ]]; then
        docker_args+=(-p "${HOST_READY_PORT}:${port}")
    elif port_owned "$port"; then
        warn "Host port ${port} is already in use; not publishing it."
    else
        docker_args+=(-p "${port}:${port}")
    fi
done

docker_args+=("$IMAGE" /usr/bin/envd -isnotfc)

log "Starting envd container..."
"${DOCKER_CMD[@]}" run "${docker_args[@]}"

# Wait for envd to start
log "Waiting for envd to be ready on port ${HOST_READY_PORT}..."
ready=0
for ((i=1; i<=START_TIMEOUT_SECS; i++)); do
    if ! "${DOCKER_CMD[@]}" ps --format '{{.Names}}' | grep -qx "$CONTAINER_NAME"; then
        warn "envd container exited early."
        "${DOCKER_CMD[@]}" logs "$CONTAINER_NAME" || true
        exit 1
    fi

    if timeout 1 bash -c "echo > /dev/tcp/127.0.0.1/${HOST_READY_PORT}" 2>/dev/null; then
        ready=1
        break
    fi

    sleep 1
done

if [[ "$ready" -ne 1 ]]; then
    warn "Timeout waiting for envd to start."
    "${DOCKER_CMD[@]}" logs "$CONTAINER_NAME" || true
    exit 1
fi

log "envd is ready. Running tests..."
ENVD_TEST_ADDR="http://127.0.0.1:${HOST_READY_PORT}" cargo test -p envd
