#!/usr/bin/env bash
# Runs the vsock end-to-end harness on this machine: the entrypoint for CI
# (`make test-vsock-e2e`) and for any Linux dev box. run.sh is the wrapper that
# drives the cpane host over ssh instead. See README.md.
#
# Needs /dev/kvm, /dev/net/tun and /dev/ublk-control (load ublk_drv with
# scripts/tests/setup-ublk-access.sh), docker with buildx, make, and a built
# server, vsock_e2e_server, aenv and uvm-ublk-daemon (`make build-vsock-e2e`).
# It builds the guest tools drive from this checkout's tools-image/, so a relay
# change is tested before it is published; provisions the Firecracker, kernel,
# regctl and OverlayBD dependencies the manifest names into a private tree; and
# hands over to host/remote.sh, which runs everything else in an isolated
# privileged container.
#
# Optional environment:
#   VSOCK_E2E_BUILD_DIR      binaries (default: $CARGO_TARGET_DIR/debug, else target/debug)
#   VSOCK_E2E_BASE           work area; default $TMPDIR/vsock-e2e-<uid>, wiped before and after
#   VSOCK_E2E_RESULTS_DIR    results root (default: <harness>/results); the run writes <root>/<run-id>
#   VSOCK_E2E_RUN_ID, VSOCK_E2E_GROUPS (default s1,s3,s4,s5,s10,s11), VSOCK_E2E_REPEAT (1),
#   VSOCK_E2E_TIMEOUT (3600 s), VSOCK_E2E_CPUS, VSOCK_E2E_MEM
#   VSOCK_E2E_IMAGE          container image (aenv-drive-e2e:ci, built from the managed-drive
#                            harness's docker/Dockerfile when absent)
#   VSOCK_E2E_PID_HOST       1 shares the host PID namespace; ublk needs it before kernel
#                            7.0, so CI sets it. Default: private, like run.sh.
#   VSOCK_E2E_UPSTREAM_DEPS  stage from this deps tree instead of provisioning one
#   VSOCK_E2E_TOOLS_DRIVE, VSOCK_E2E_TOOLS_VERSION   use this tools ext4 instead of building one
#   VSOCK_E2E_MIN_FREE_GB_START (10), VSOCK_E2E_ABORT_FREE_GB (4)
set -Eeuo pipefail

HERE="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO="$(cd -- "$HERE/../../.." && pwd)"
MANIFEST="$REPO/config/deps_manifest.toml"
BUILD_DIR="${VSOCK_E2E_BUILD_DIR:-${CARGO_TARGET_DIR:-$REPO/target}/debug}"
RUN_ID="${VSOCK_E2E_RUN_ID:-ci-$(date -u +%Y%m%dT%H%M%SZ)}"
RESULTS_ROOT="${VSOCK_E2E_RESULTS_DIR:-$HERE/results}"
E2E_GROUPS="${VSOCK_E2E_GROUPS:-s1,s3,s4,s5,s10,s11}"
REPEAT="${VSOCK_E2E_REPEAT:-1}"
TIMEOUT="${VSOCK_E2E_TIMEOUT:-3600}"
IMAGE="${VSOCK_E2E_IMAGE:-aenv-drive-e2e:ci}"

fail() {
  echo "vsock-e2e: $*" >&2
  exit 1
}

need() {
  command -v "$1" >/dev/null 2>&1 || fail "missing host command: $1"
}

# The value of `version` in the manifest table `[$1]`.
manifest_version() {
  awk -v table="$1" '
    $0 == "[" table "]" { inside = 1; next }
    /^\[/ { inside = 0 }
    inside && /^version[[:space:]]*=/ { split($0, parts, "\""); print parts[2]; exit }
  ' "$MANIFEST"
}

# Build the guest tools drive from tools-image/ at this commit. The artifact
# image holds the tools rootfs; pack it into an ext4 file the way
# .github/workflows/tools-image.yml does, but as root inside the harness image
# so the files are root-owned, as they are in the converted production image.
build_tools_drive() {
  local version=$1 out=$2 tag=agentenv-tools:vsock-e2e cid
  make -C "$REPO/tools-image" build TOOLS_VERSION="$version" IMAGE="$tag"
  cid="$(docker create "$tag")"
  docker export "$cid" | docker run --rm -i --network none -v "$(dirname "$out"):/out" "$IMAGE" \
    bash -euo pipefail -c '
      mkdir /rootfs
      tar -x -C /rootfs
      truncate -s 32M /out/drive.tmp
      mkfs.ext4 -q -F -L aenv-tools -d /rootfs /out/drive.tmp
      chown '"$(id -u):$(id -g)"' /out/drive.tmp
      mv /out/drive.tmp /out/'"$(basename "$out")"
  docker rm "$cid" >/dev/null
  docker rmi "$tag" >/dev/null 2>&1 || true
}

[[ "$RUN_ID" =~ ^[A-Za-z0-9_.-]+$ ]] || fail "RUN_ID contains unsupported characters: $RUN_ID"
for binary in server vsock_e2e_server aenv uvm-ublk-daemon; do
  [[ -x "$BUILD_DIR/$binary" ]] || fail "missing build artifact $BUILD_DIR/$binary (make build-vsock-e2e)"
done
for device in /dev/kvm /dev/net/tun /dev/ublk-control; do
  [[ -e "$device" ]] || fail "missing $device (ublk_drv: scripts/tests/setup-ublk-access.sh)"
done
need docker
need make
docker buildx version >/dev/null 2>&1 || fail "docker buildx is required to build the tools drive"

if [[ -n "${VSOCK_E2E_BASE:-}" ]]; then
  BASE="$VSOCK_E2E_BASE"
else
  BASE="${TMPDIR:-/tmp}/vsock-e2e-$(id -u)"
  rm -rf "$BASE"
  trap 'rm -rf "$BASE" 2>/dev/null || true' EXIT
fi
mkdir -p "$BASE/artifacts"

docker image inspect "$IMAGE" >/dev/null 2>&1 \
  || docker build -t "$IMAGE" "$REPO/scripts/tests/managed-drive-e2e/docker"

tools_version="${VSOCK_E2E_TOOLS_VERSION:-$(manifest_version tools)}"
[[ -n "$tools_version" ]] || fail "no [tools] version in $MANIFEST"
tools_drive="${VSOCK_E2E_TOOLS_DRIVE:-}"
if [[ -z "$tools_drive" ]]; then
  tools_drive="$BASE/artifacts/tools.ext4"
  build_tools_drive "$tools_version" "$tools_drive"
fi
[[ -s "$tools_drive" ]] || fail "tools drive missing or empty: $tools_drive"
tools_sha="$(sha256sum "$tools_drive" | cut -d' ' -f1)"
echo "vsock-e2e: tools $tools_version sha256 $tools_sha"

upstream_deps="${VSOCK_E2E_UPSTREAM_DEPS:-}"
if [[ -z "$upstream_deps" ]]; then
  upstream_deps="$BASE/upstream-deps"
  # The explicit drive keeps provisioning off the (possibly unpublished)
  # ghcr tools image; everything else comes from the manifest.
  printf '[tools]\nversion = "%s"\ndrive_path = "%s"\n' "$tools_version" "$tools_drive" >"$BASE/setup.toml"
  mkdir -p "$upstream_deps" "$BASE/setup-home" "$BASE/setup-run"
  AENV_DEPS_PATH="$upstream_deps" AENV_HOME_PATH="$BASE/setup-home" AENV_RUNTIME_PATH="$BASE/setup-run" \
    "$BUILD_DIR/server" --config "$BASE/setup.toml" --setup-only
fi

cpus="${VSOCK_E2E_CPUS:-$(nproc)}"
mem="${VSOCK_E2E_MEM:-$(awk '/^MemTotal:/ { gib = int($2 * 3 / 4 / 1048576); if (gib > 12) gib = 12; print gib "g" }' /proc/meminfo)}"
fc_version="$(manifest_version firecracker.kvm)"
commit="$(git -C "$REPO" rev-parse --short=12 HEAD 2>/dev/null || echo unknown)"

export VSOCK_E2E_BASE="$BASE" VSOCK_E2E_BUILD_DIR="$BUILD_DIR" VSOCK_E2E_UPSTREAM_DEPS="$upstream_deps"
export VSOCK_E2E_IMAGE="$IMAGE" VSOCK_E2E_PID_HOST="${VSOCK_E2E_PID_HOST:-0}"
export VSOCK_E2E_TOOLS_VERSION="$tools_version" VSOCK_E2E_TOOLS_DRIVE="$tools_drive" VSOCK_E2E_TOOLS_SHA256="$tools_sha"
kernel_version="$(manifest_version kernel.kvm)"
export VSOCK_E2E_KERNEL_VERSION="$kernel_version"
export VSOCK_E2E_MIN_FREE_GB_START="${VSOCK_E2E_MIN_FREE_GB_START:-10}" VSOCK_E2E_ABORT_FREE_GB="${VSOCK_E2E_ABORT_FREE_GB:-4}"

echo "vsock-e2e: run=$RUN_ID commit=$commit groups=$E2E_GROUPS repeat=$REPEAT fc=${fc_version:-default} image=$IMAGE build=$BUILD_DIR"
set +e
"$HERE/host/remote.sh" --commit "$commit" --run-id "$RUN_ID" --groups "$E2E_GROUPS" --repeat "$REPEAT" \
  --timeout "$TIMEOUT" --cpus "$cpus" --mem "$mem" ${fc_version:+--fc "$fc_version"}
rc=$?
set -e

out="$RESULTS_ROOT/$RUN_ID"
mkdir -p "$out"
cp -a "$BASE/runs/$RUN_ID/results/." "$out/" 2>/dev/null || echo "vsock-e2e: no results to collect" >&2
if [[ -f "$out/RESULTS.md" ]]; then
  sed -n 1,40p "$out/RESULTS.md"
fi
echo "vsock-e2e: exit rc=$rc; results in $out"
exit "$rc"
