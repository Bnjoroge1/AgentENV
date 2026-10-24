#!/usr/bin/env bash
# Host-side preparation for the managed-drive E2E harness. Runs on cpane as
# the Docker-capable user, NOT inside the harness container. It only writes
# files under $E2E_ROOT and inspects Docker images; it does not start servers,
# pools, VMs, or tests.
set -Eeuo pipefail
E2E_ROOT="${E2E_ROOT:-$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)}"
BASE_IMAGE_DOCKER="${DRIVE_E2E_DOCKER_BASE_IMAGE:-ubuntu:24.04}"
REGISTRY_IMAGE="${DRIVE_E2E_REGISTRY_IMAGE:-registry:2}"
CONTAINER_IMAGE="${DRIVE_E2E_CONTAINER_IMAGE:-aenv-drive-e2e:20261023}"
BUILD_DIR="${DRIVE_E2E_BUILD_DIR:-}"
SEED_TAR="$E2E_ROOT/state/seed/ubuntu-24.04-docker.tar"
mkdir -p "$E2E_ROOT/bin-prebuilt" "$E2E_ROOT/state/seed" "$E2E_ROOT/evidence"

fail() { printf 'ERROR: %s\n' "$*" >&2; exit 1; }
need() { command -v "$1" >/dev/null 2>&1 || fail "missing host command: $1"; }
need docker
need install
need stat
[[ -n "$BUILD_DIR" ]] || fail "set DRIVE_E2E_BUILD_DIR to the fresh private build target (do not use the stale build-target/debug tree)"

docker image inspect "$CONTAINER_IMAGE" >/dev/null 2>&1 \
  || fail "container image $CONTAINER_IMAGE is missing; build it with: docker build -t $CONTAINER_IMAGE $E2E_ROOT/docker"
docker image inspect "$REGISTRY_IMAGE" >/dev/null 2>&1 \
  || fail "registry image $REGISTRY_IMAGE is missing; pull it with: docker pull $REGISTRY_IMAGE"
docker image inspect "$BASE_IMAGE_DOCKER" >/dev/null 2>&1 \
  || fail "base image $BASE_IMAGE_DOCKER is missing; pull it with: docker pull $BASE_IMAGE_DOCKER"

# 1. Extract the static OCI registry binary so the harness can serve a local
#    registry on loopback without any Docker networking or host iptables rules.
if [[ ! -x "$E2E_ROOT/bin-prebuilt/registry" ]]; then
  cid="drive-e2e-registry-extract-$$"
  cleanup_cid() { docker rm -f "$cid" >/dev/null 2>&1 || true; }
  trap cleanup_cid EXIT
  docker create --name "$cid" "$REGISTRY_IMAGE" >/dev/null
  copied=0
  for source in /bin/registry /usr/bin/registry /go/bin/registry; do
    if docker cp "$cid:$source" "$E2E_ROOT/bin-prebuilt/registry.tmp" >/dev/null 2>&1; then
      mv "$E2E_ROOT/bin-prebuilt/registry.tmp" "$E2E_ROOT/bin-prebuilt/registry"
      copied=1
      break
    fi
  done
  docker rm -f "$cid" >/dev/null 2>&1 || true
  trap - EXIT
  (( copied == 1 )) || fail "could not find the registry binary in $REGISTRY_IMAGE"
  chmod 755 "$E2E_ROOT/bin-prebuilt/registry"
fi
file "$E2E_ROOT/bin-prebuilt/registry" >/dev/null 2>&1 || true

# 2. Save the base Docker image as a Docker-format tar. The harness imports it
#    into an OCI layout with regctl and pushes it to the loopback registry.
if [[ ! -s "$SEED_TAR" ]]; then
  tmp="$SEED_TAR.tmp.$$"
  docker save "$BASE_IMAGE_DOCKER" -o "$tmp"
  size=$(stat -c '%s' "$tmp")
  (( size > 10000000 )) || { rm -f "$tmp"; fail "docker save produced an unexpectedly small tar ($size bytes)"; }
  mv "$tmp" "$SEED_TAR"
fi
chmod 644 "$SEED_TAR"

# 3. Verify the private build target's executables.
for binary in server aenv uvm-ublk-daemon; do
  [[ -x "$BUILD_DIR/$binary" ]] || fail "missing build artifact: $BUILD_DIR/$binary (parent builds this; harness does not build)"
done

# 5. Runtime dependencies already staged under state/deps.
for path in \
  "$E2E_ROOT/state/deps/firecracker/1.15.1-patch-v1/firecracker" \
  "$E2E_ROOT/state/deps/kernel/vmlinux-6.1.175/vmlinux.bin" \
  "$E2E_ROOT/state/deps/tools/0.1.0/tools.ext4" \
  "$E2E_ROOT/state/deps/regctl/v0.11.5/regctl" \
  "$E2E_ROOT/state/deps/overlaybd/bin/overlaybd-create"; do
  [[ -f "$path" ]] || fail "missing staged runtime dependency: $path"
done

free_gb=$(df -BG --output=avail "$E2E_ROOT" | tail -1 | tr -dc '0-9')
(( ${free_gb:-0} >= 40 )) || fail "need at least 40 GiB free under $E2E_ROOT (have ${free_gb:-0} GiB)"

cat <<EOF
host preparation complete
  registry binary: $E2E_ROOT/bin-prebuilt/registry
  base image tar : $SEED_TAR
  build artifacts: $BUILD_DIR
  free disk      : ${free_gb} GiB

Next (parent executes; this script never starts the harness):
  RUN_ID=\$(date -u +%Y%m%dT%H%M%SZ)-\$\$
  docker run --rm --init --name "drive-e2e-\$RUN_ID" \\
    --network none --privileged \\
    --device /dev/kvm --device /dev/mapper/control --device /dev/loop-control \\
    --device /dev/net/tun --device /dev/ublk-control \\
    -v "$E2E_ROOT:/e2e" \\
    -v "$BUILD_DIR:/build:ro" \\
    -e RUN_ID="\$RUN_ID" \\
    -e DRIVE_E2E_SERVER_BIN=/build/server \\
    -e DRIVE_E2E_AENV_BIN=/build/aenv \\
    -e DRIVE_E2E_UBLK_DAEMON=/build/uvm-ublk-daemon \\
    -e DRIVE_E2E_STATE_ROOT=/e2e-state \\
    -e DRIVE_E2E_EVIDENCE_ROOT=/e2e-evidence \\
    -v "$E2E_ROOT/state/run:/e2e-state" \\
    -v "$E2E_ROOT/evidence:/e2e-evidence" \\
    $CONTAINER_IMAGE \\
    /e2e/scripts/run.sh
EOF
