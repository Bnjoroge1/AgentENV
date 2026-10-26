#!/usr/bin/env bash
# Host-side CI entrypoint for the managed-drive real E2E.
#
# Runs on the CI runner, not inside the harness container. It verifies the
# build artifacts, builds the harness image, seeds the loopback registry from a
# Docker-format base image, and runs the cold-image matrix in the same
# privileged container the cpane runs use. This entrypoint never uses the
# R2-golden profile: CI has no repository credentials and must fail closed
# rather than reach a production snapshot bucket.
#
# Required:
#   DRIVE_E2E_DEPS  runtime dependency tree (AENV_DEPS_PATH in CI)
# Optional:
#   DRIVE_E2E_BUILD_DIR    directory with server, aenv, uvm-ublk-daemon
#                          (default: $CARGO_TARGET_DIR/debug or target/debug)
#   DRIVE_E2E_RUN_ID       isolated run id (default: ci-<UTC timestamp>)
#   DRIVE_E2E_CONTAINER_IMAGE, DRIVE_E2E_DOCKER_BASE_IMAGE, DRIVE_E2E_REGISTRY_IMAGE
set -Eeuo pipefail

E2E_ROOT="${E2E_ROOT:-$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)}"
REPO_ROOT="${REPO_ROOT:-$(cd -- "$E2E_ROOT/../../.." && pwd)}"
BUILD_DIR="${DRIVE_E2E_BUILD_DIR:-${CARGO_TARGET_DIR:-$REPO_ROOT/target}/debug}"
DEPS_DIR="${DRIVE_E2E_DEPS:?DRIVE_E2E_DEPS must point at the runtime dependency tree}"
IMAGE="${DRIVE_E2E_CONTAINER_IMAGE:-aenv-drive-e2e:ci}"
BASE_IMAGE_DOCKER="${DRIVE_E2E_DOCKER_BASE_IMAGE:-ubuntu:24.04}"
REGISTRY_IMAGE="${DRIVE_E2E_REGISTRY_IMAGE:-registry:2}"
RUN_ID="${DRIVE_E2E_RUN_ID:-ci-$(date -u +%Y%m%dT%H%M%SZ)}"
STATE_ROOT="$E2E_ROOT/state/run"
EVIDENCE_ROOT="$E2E_ROOT/evidence"
SEED_DIR="$E2E_ROOT/state/seed"
SEED_TAR="$SEED_DIR/ubuntu-24.04-docker.tar"
REGISTRY_BIN="$E2E_ROOT/bin-prebuilt/registry"

fail() {
  printf 'ERROR: %s\n' "$*" >&2
  exit 1
}

need() {
  command -v "$1" >/dev/null 2>&1 || fail "missing host command: $1"
}

[[ "$RUN_ID" =~ ^[A-Za-z0-9_.-]+$ ]] || fail "RUN_ID contains unsupported characters: $RUN_ID"
[[ -d "$DEPS_DIR" ]] || fail "DRIVE_E2E_DEPS is not a directory: $DEPS_DIR"
for binary in server aenv uvm-ublk-daemon; do
  [[ -x "$BUILD_DIR/$binary" ]] || fail "missing build artifact: $BUILD_DIR/$binary"
done
need docker

if ! docker image inspect "$IMAGE" >/dev/null 2>&1; then
  docker build -t "$IMAGE" "$E2E_ROOT/docker"
fi
docker image inspect "$REGISTRY_IMAGE" >/dev/null 2>&1 || docker pull -q "$REGISTRY_IMAGE"
docker image inspect "$BASE_IMAGE_DOCKER" >/dev/null 2>&1 || docker pull -q "$BASE_IMAGE_DOCKER"

# The harness runs its own loopback OCI registry from a static binary so it
# never needs the Docker daemon after this point.
mkdir -p "$E2E_ROOT/bin-prebuilt" "$SEED_DIR" "$STATE_ROOT" "$EVIDENCE_ROOT"
if [[ ! -x "$REGISTRY_BIN" ]]; then
  cid="drive-e2e-registry-extract-$$"
  trap 'docker rm -f "$cid" >/dev/null 2>&1 || true' EXIT
  docker create --name "$cid" "$REGISTRY_IMAGE" >/dev/null
  copied=0
  for source in /bin/registry /usr/bin/registry /go/bin/registry; do
    if docker cp "$cid:$source" "$REGISTRY_BIN.tmp" >/dev/null 2>&1; then
      mv "$REGISTRY_BIN.tmp" "$REGISTRY_BIN"
      copied=1
      break
    fi
  done
  docker rm -f "$cid" >/dev/null 2>&1 || true
  trap - EXIT
  (( copied == 1 )) || fail "could not find the registry binary in $REGISTRY_IMAGE"
  chmod 755 "$REGISTRY_BIN"
fi

if [[ ! -s "$SEED_TAR" ]]; then
  tmp="$SEED_TAR.tmp.$$"
  docker save "$BASE_IMAGE_DOCKER" -o "$tmp"
  size=$(stat -c '%s' "$tmp")
  (( size > 10000000 )) || {
    rm -f "$tmp"
    fail "docker save produced an unexpectedly small tar ($size bytes)"
  }
  mv "$tmp" "$SEED_TAR"
fi

device_args=()
for device in /dev/kvm /dev/mapper/control /dev/loop-control /dev/net/tun /dev/ublk-control; do
  [[ -e "$device" ]] && device_args+=(--device "$device")
done

optional_env=()
# CI keeps the state until collect_state_logs copies the server/daemon logs into
# the evidence tree, then removes it.
optional_env+=(--env "DRIVE_E2E_KEEP_STATE=1")
if [[ -n "${DRIVE_E2E_KEEP_STATE:-}" && "${DRIVE_E2E_KEEP_STATE}" != "1" ]]; then
  optional_env+=(--env "DRIVE_E2E_KEEP_STATE=$DRIVE_E2E_KEEP_STATE")
fi
if [[ -n "${DRIVE_E2E_MIN_FREE_GIB:-}" ]]; then
  optional_env+=(--env "DRIVE_E2E_MIN_FREE_GIB=$DRIVE_E2E_MIN_FREE_GIB")
fi
# Focused local runs: limit the matrix and/or trace one scenario.
for knob in DRIVE_E2E_ONLY DRIVE_E2E_TRACE; do
  if [[ -n "${!knob:-}" ]]; then
    optional_env+=(--env "$knob=${!knob}")
  fi
done

# The harness writes evidence as root (it runs uid 0 in the container) and
# enables umask 077 after creating the top-level tree, so nested run
# directories are not readable by the CI user. Hand the tree back after every
# run, including failures.
cleanup_evidence_owner() {
  [[ -d "$EVIDENCE_ROOT" ]] || return 0
  docker run --rm --mount "type=bind,src=$EVIDENCE_ROOT,dst=/evidence" "$IMAGE" \
    chown -R "$(id -u):$(id -g)" /evidence >/dev/null 2>&1 || true
}

# The server and ublk-daemon logs live under the per-run state directory, which
# the harness deletes after a clean run. Keep them in the uploaded evidence so a
# failing guest boot reports why, then remove the root-owned state.
collect_state_logs() {
  [[ -d "$STATE_ROOT" ]] || return 0
  docker run --rm \
    --mount "type=bind,src=$STATE_ROOT,dst=/state" \
    --mount "type=bind,src=$EVIDENCE_ROOT,dst=/evidence" \
    --env RUN_ID="$RUN_ID" \
    "$IMAGE" sh -c '
      for dir in /state/"$RUN_ID"-*; do
        [ -d "$dir" ] || continue
        dest="/evidence/$RUN_ID/state/$(basename "$dir")"
        mkdir -p "$dest"
        for sub in logs home/logs home/overlaybd; do
          [ -d "$dir/$sub" ] || continue
          out="$dest/$(printf %s "$sub" | tr / -)"
          mkdir -p "$out"
          cp -a "$dir/$sub/." "$out/" 2>/dev/null || true
        done
        rm -rf "$dir"
      done' >/dev/null 2>&1 || true
}

on_ci_exit() {
  collect_state_logs
  cleanup_evidence_owner
}
trap on_ci_exit EXIT

printf 'running managed-drive E2E: run=%s image=%s build=%s deps=%s evidence=%s/%s\n' \
  "$RUN_ID" "$IMAGE" "$BUILD_DIR" "$DEPS_DIR" "$EVIDENCE_ROOT" "$RUN_ID"

# The ublk daemon runs inside this container. Kernels older than 7.0 accept
# UBLK_CMD_START_DEV only when the pid the daemon passes equals the init-namespace
# tgid recorded at open(/dev/ublkcN); in a private PID namespace getpid() never
# matches and START_DEV fails with EINVAL. Share the host PID namespace. Process
# cleanup in the harness is scoped to this run's state directory, so it cannot
# touch unrelated host processes.
docker run --rm --init --name "drive-e2e-$RUN_ID" \
  --network bridge --pid=host --privileged "${device_args[@]}" \
  --mount "type=bind,src=$E2E_ROOT,dst=/e2e" \
  --mount "type=bind,src=$BUILD_DIR,dst=/build,readonly" \
  --mount "type=bind,src=$DEPS_DIR,dst=/node-deps,readonly" \
  --mount "type=bind,src=$STATE_ROOT,dst=/e2e-state" \
  --mount "type=bind,src=$EVIDENCE_ROOT,dst=/e2e-evidence" \
  --env RUN_ID="$RUN_ID" \
  --env DRIVE_E2E_BOOT_MODE=cold \
  --env DRIVE_E2E_NON_R2_CASE=1 \
  --env DRIVE_E2E_SERVER_BIN=/build/server \
  --env DRIVE_E2E_AENV_BIN=/build/aenv \
  --env DRIVE_E2E_UBLK_DAEMON=/build/uvm-ublk-daemon \
  --env DRIVE_E2E_DEPS=/node-deps \
  --env DRIVE_E2E_STATE_ROOT=/e2e-state \
  --env DRIVE_E2E_EVIDENCE_ROOT=/e2e-evidence \
  "${optional_env[@]}" \
  "$IMAGE" /e2e/scripts/run.sh
