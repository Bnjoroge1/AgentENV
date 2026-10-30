#!/usr/bin/env bash
# Runs ON the Linux test host (cpane). Builds, stages, runs the isolated
# privileged container, collects results and cleans up. Normally invoked by
# ../run.sh over ssh; can also be run directly on the host.
#
#   remote.sh --commit <sha> --run-id <id> [--groups LIST] [--repeat N]
#             [--keep] [--rebuild] [--fc VERSION] [--kernel default|bake]
#             [--timeout SECONDS] [--cpus N] [--mem 12g]
#
# Layout (all under $VSOCK_E2E_BASE, default ~/vsock-impl/e2e):
#   src-<sha>/            product tree for the commit under test (staged by run.sh)
#   target/               cargo target dir (shared by every commit)
#   bin/<sha>/            server, vsock_e2e_server, aenv, uvm-ublk-daemon
#   deps/                 private AENV_DEPS_PATH tree (copied from /var/lib/aenv/deps read-only)
#   assets/               registry binary, seed OCI image, vsockhelper
#   runs/<run-id>/        harness copy, state/ (removed unless --keep), results/
set -Eeuo pipefail

HOST_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
HARNESS="$(dirname "$HOST_DIR")"
BASE="${VSOCK_E2E_BASE:-$HOME/vsock-impl/e2e}"
IMAGE="${VSOCK_E2E_IMAGE:-aenv-drive-e2e:20261023}"
MIN_FREE_GB_START="${VSOCK_E2E_MIN_FREE_GB_START:-38}"
ABORT_FREE_GB="${VSOCK_E2E_ABORT_FREE_GB:-35}"
TOOLS_SHA256="0303a6d6cb047bbe53fffc694ee4441b536bd392f001a8d51914807d9837eed5"
TOOLS_SRC="${VSOCK_E2E_TOOLS_DRIVE:-$HOME/vsock-impl/artifacts/tools-0.1.0-vsock.2.ext4}"
TOOLS_VERSION="0.1.0-vsock.2"

COMMIT="" RUN_ID="" GROUPS_ARG="all" REPEAT="" KEEP=0 REBUILD=0
FC_VERSION="1.15.1-patch-v1" KERNEL="default" TIMEOUT=14400 CPUS=16 MEM=12g
while (($#)); do
  case "$1" in
    --commit) COMMIT=$2; shift 2 ;;
    --run-id) RUN_ID=$2; shift 2 ;;
    --groups) GROUPS_ARG=$2; shift 2 ;;
    --repeat) REPEAT=$2; shift 2 ;;
    --keep) KEEP=1; shift ;;
    --rebuild) REBUILD=1; shift ;;
    --fc) FC_VERSION=$2; shift 2 ;;
    --kernel) KERNEL=$2; shift 2 ;;
    --timeout) TIMEOUT=$2; shift 2 ;;
    --cpus) CPUS=$2; shift 2 ;;
    --mem) MEM=$2; shift 2 ;;
    *) echo "unknown option $1" >&2; exit 64 ;;
  esac
done
[[ -n "$COMMIT" && -n "$RUN_ID" ]] || { echo "--commit and --run-id are required" >&2; exit 64; }
[[ "$RUN_ID" =~ ^[A-Za-z0-9_.-]+$ ]] || { echo "bad run id" >&2; exit 64; }

SRC="$BASE/src-$COMMIT"
BIN="$BASE/bin/$COMMIT"
DEPS="$BASE/deps"
ASSETS="$BASE/assets"
RUN_DIR="$BASE/runs/$RUN_ID"
STATE="$RUN_DIR/state"
RESULTS="$RUN_DIR/results"
NAME="vsock-e2e-${RUN_ID}-$(od -An -N6 -tx1 /dev/urandom | tr -d ' \n')"
CID_FILE="$RUN_DIR/container.id"
export PATH="$HOME/.cargo/bin:$PATH"

mkdir -p "$RESULTS" "$STATE"
HOSTLOG="$RESULTS/host.log"
log() { printf '[%s] %s\n' "$(date -u +%H:%M:%S)" "$*" | tee -a "$HOSTLOG" >&2; }
die() { log "FATAL: $*"; exit 1; }
free_gb() { df -BG --output=avail "$BASE" | tail -1 | tr -dc '0-9'; }

ABORTED_BY_DISK=0
WATCHDOG_PID=""
CONTAINER_STARTED=0
CONTAINER_ID=""
CLEANUP_FAILURE=0

cleanup() {
  local rc=$?
  trap - EXIT INT TERM
  set +e
  [[ -n "$WATCHDOG_PID" ]] && kill "$WATCHDOG_PID" 2>/dev/null
  if [[ "$CONTAINER_STARTED" == 1 && -s "$CID_FILE" ]]; then
    cid=$(cat "$CID_FILE")
    if docker inspect "$cid" >/dev/null 2>&1; then
      log "cleanup: removing container id=$cid name=$NAME"
      if ! timeout 60 docker rm -f "$cid" >/dev/null 2>&1; then
        CLEANUP_FAILURE=1
      fi
    fi
  fi
  # State written by root inside the container: hand it back before deleting.
  if [[ -d "$RUN_DIR" ]]; then
    timeout 120 docker run --rm --network none -v "$RUN_DIR:/x" "$IMAGE" \
      chown -R "$(id -u):$(id -g)" /x >/dev/null 2>&1
  fi
  [[ "$CLEANUP_FAILURE" == 1 ]] && echo "container removal failed: id=$(cat "$CID_FILE" 2>/dev/null) name=$NAME" >>"$RESULTS/host-cleanup.txt"
  if [[ "$KEEP" == 1 || "$CLEANUP_FAILURE" == 1 ]]; then
    [[ "$CLEANUP_FAILURE" == 1 ]] && log "cleanup failure: preserving state at $STATE"
    log "state kept at $STATE (--keep or cleanup failure)"
  else
    rm -rf "$STATE"
    log "state removed: $STATE"
  fi
  [[ "$CLEANUP_FAILURE" == 1 ]] && rc=1
  [[ "$ABORTED_BY_DISK" == 1 ]] && rc=75
  log "host phase exit rc=$rc"
  exit "$rc"
}
trap cleanup EXIT INT TERM

# Everything this run could have left on the host, reported in host-cleanup.txt.
host_leak_report() {
  {
    echo "== containers named $NAME"
    docker ps -a --filter "name=$NAME" --format '{{.Names}} {{.Status}}'
    echo "== firecracker/aenv/ublk processes with cwd or cmdline under $RUN_DIR"
    for p in /proc/[0-9]*; do
      pid=${p#/proc/}
      cwd=$(readlink "$p/cwd" 2>/dev/null) || continue
      cmd=$(tr '\0' ' ' <"$p/cmdline" 2>/dev/null)
      if [[ "$cwd" == "$RUN_DIR"* || "$cmd" == *"$RUN_DIR"* ]]; then echo "LEAK pid=$pid cwd=$cwd cmd=$cmd"; fi
    done
    echo "== mounts under $RUN_DIR"
    grep -F "$RUN_DIR" /proc/mounts || true
    echo "== ublk devices now vs before"
    ls /dev/ublkb* 2>/dev/null | sort >"$RESULTS/ublk-after.txt" || true
    diff "$RESULTS/ublk-before.txt" "$RESULTS/ublk-after.txt" && echo "no change"
    echo "== free disk"
    df -h "$BASE" | tail -1
  } >"$RESULTS/host-cleanup.txt" 2>&1
  cat "$RESULTS/host-cleanup.txt" >>"$HOSTLOG"
}

# ---------------------------------------------------------------- preflight
log "run=$RUN_ID commit=$COMMIT groups=$GROUPS_ARG fc=$FC_VERSION kernel=$KERNEL"
[[ -d "$SRC" ]] || die "product source $SRC missing (run.sh stages it)"
for dev in /dev/kvm /dev/net/tun /dev/ublk-control; do [[ -e "$dev" ]] || die "missing $dev"; done
command -v docker >/dev/null || die "docker missing"
[[ "$(free_gb)" -ge "$MIN_FREE_GB_START" ]] || die "only $(free_gb) GiB free under $BASE (need $MIN_FREE_GB_START)"
ls /dev/ublkb* 2>/dev/null | sort >"$RESULTS/ublk-before.txt" || true
{
  echo "host: $(hostname) kernel $(uname -r) load $(cut -d' ' -f1-3 /proc/loadavg)"
  free -g | sed -n 2p
  echo "free disk GiB: $(free_gb)"
  docker --version
} | tee -a "$HOSTLOG" >&2

# -------------------------------------------------------------------- build
if [[ ! -f "$BIN/.ok" || "$REBUILD" == 1 ]]; then
  log "building $COMMIT (release, nice -n 10, -j 8)"
  "$HARNESS/server-shim/gen.sh" "$SRC"
  (
    cd "$SRC"
    export CARGO_TARGET_DIR="$BASE/target"
    nice -n 10 cargo build --release -j 8 -p agentenv --bin server --bin vsock_e2e_server
    nice -n 10 cargo build --release -j 8 -p aenv
    nice -n 10 cargo build --release -j 8 -p uvm-ublk-daemon
  ) >"$RESULTS/build.log" 2>&1 || { tail -40 "$RESULTS/build.log" >&2; die "cargo build failed (see $RESULTS/build.log)"; }
  mkdir -p "$BIN"
  for b in server vsock_e2e_server aenv uvm-ublk-daemon; do
    install -m 0755 "$BASE/target/release/$b" "$BIN/$b"
  done
  (cd "$SRC" && cat src/sandbox/vsock/mod.rs >/dev/null) # source sanity
  date -u +%FT%TZ >"$BIN/.ok"
  log "build ok; free disk $(free_gb) GiB"
else
  log "reusing binaries $BIN"
fi
[[ "$(free_gb)" -ge "$ABORT_FREE_GB" ]] || die "disk below $ABORT_FREE_GB GiB after build"

# --------------------------------------------------------------------- deps
stage_deps() {
  local up=/var/lib/aenv/deps
  mkdir -p "$DEPS/firecracker" "$DEPS/kernel" "$DEPS/tools"
  for v in 1.15.1-patch-v1 v1.17.0-preloop.1; do
    [[ -x "$DEPS/firecracker/$v/firecracker" ]] || { mkdir -p "$DEPS/firecracker/$v"; cp -a "$up/firecracker/$v/." "$DEPS/firecracker/$v/"; }
  done
  [[ -f "$DEPS/kernel/vmlinux-6.1.175/vmlinux.bin" ]] || { mkdir -p "$DEPS/kernel/vmlinux-6.1.175"; cp "$up/kernel/vmlinux-6.1.175/vmlinux.bin" "$DEPS/kernel/vmlinux-6.1.175/"; }
  [[ -f "$DEPS/kernel/6.1.175-preloop4/vmlinux.bin" ]] || { mkdir -p "$DEPS/kernel/6.1.175-preloop4"; cp "$up/kernel/6.1.175-preloop4/vmlinux.bin" "$DEPS/kernel/6.1.175-preloop4/"; }
  [[ -d "$DEPS/overlaybd" ]] || cp -a "$up/overlaybd" "$DEPS/overlaybd"
  [[ -d "$DEPS/regctl" ]] || cp -a "$up/regctl" "$DEPS/regctl"
  [[ -f "$DEPS/tools/0.1.0/tools.ext4" ]] || { mkdir -p "$DEPS/tools/0.1.0"; cp "$up/tools/0.1.0/tools.ext4" "$DEPS/tools/0.1.0/"; }
  local dst="$DEPS/tools/$TOOLS_VERSION/tools.ext4"
  if [[ ! -f "$dst" ]]; then
    [[ -f "$TOOLS_SRC" ]] || die "vsock tools drive missing: $TOOLS_SRC"
    mkdir -p "$(dirname "$dst")"
    cp "$TOOLS_SRC" "$dst"
  fi
  [[ "$(sha256sum "$dst" | cut -d' ' -f1)" == "$TOOLS_SHA256" ]] || die "tools drive sha256 mismatch for $dst"
  log "deps staged ($(du -sh "$DEPS" | cut -f1)); tools $TOOLS_VERSION sha256 verified"
}
stage_deps

# ------------------------------------------------------------------- assets
stage_assets() {
  mkdir -p "$ASSETS"
  if [[ ! -x "$ASSETS/registry" ]]; then
    local cid="vsock-e2e-regx-$RUN_ID"
    docker create --name "$cid" registry:2 >/dev/null
    for p in /bin/registry /usr/bin/registry /go/bin/registry; do
      if docker cp "$cid:$p" "$ASSETS/registry.tmp" >/dev/null 2>&1; then mv "$ASSETS/registry.tmp" "$ASSETS/registry"; break; fi
    done
    docker rm -f "$cid" >/dev/null 2>&1 || true
    [[ -x "$ASSETS/registry" ]] || { chmod 755 "$ASSETS/registry" 2>/dev/null || die "could not extract the registry binary"; }
  fi
  if [[ ! -d "$ASSETS/seed-oci" ]]; then
    # ubuntu:24.04 as an OCI layout. A complete layout cannot come from `docker
    # save` on a containerd image store, so reuse the layout staged for the
    # managed-drive harness (read-only copy; provenance in README).
    local seed="${VSOCK_E2E_SEED_OCI:-$HOME/incr/DriveE2E/state/seed/oci}"
    [[ -d "$seed" ]] || die "seed OCI layout not found at $seed (set VSOCK_E2E_SEED_OCI)"
    cp -a "$seed" "$ASSETS/seed-oci"
  fi
  # Static guest helper (hostile-guest tool).
  if [[ ! -x "$ASSETS/vsockhelper" || "$HARNESS/guest/vsockhelper.c" -nt "$ASSETS/vsockhelper" ]]; then
    gcc -O2 -static -o "$ASSETS/vsockhelper" "$HARNESS/guest/vsockhelper.c" || die "gcc -static of vsockhelper failed"
  fi
  install -m 0644 "$TOOLS_SRC" "$ASSETS/tools-$TOOLS_VERSION.ext4" 2>/dev/null || true
}
stage_assets
[[ -x "$ASSETS/registry" ]] || chmod 755 "$ASSETS/registry"

# ---------------------------------------------------------------- container
rm -rf "$RUN_DIR/harness"
mkdir -p "$RUN_DIR/harness"
cp -a "$HARNESS/." "$RUN_DIR/harness/"

DEVICES=()
for d in /dev/kvm /dev/net/tun /dev/ublk-control /dev/loop-control /dev/mapper/control; do
  [[ -e "$d" ]] && DEVICES+=(--device "$d")
done

# Hard disk watchdog: the container id is recorded only after a successful
# `docker create`; no pre-existing resource can be killed by cleanup.
DOCKER_ARGS=(
  --rm --init --name "$NAME" --network none --privileged "${DEVICES[@]}"
  --cpus "$CPUS" --memory "$MEM" --memory-swap "$MEM"
  --mount "type=bind,src=$RUN_DIR/harness,dst=/harness,readonly"
  --mount "type=bind,src=$BIN,dst=/bin-e2e,readonly"
  --mount "type=bind,src=$DEPS,dst=/deps"
  --mount "type=bind,src=$ASSETS,dst=/assets,readonly"
  --mount "type=bind,src=$STATE,dst=/state"
  --mount "type=bind,src=$RESULTS,dst=/results"
  -e "E2E_RUN_ID=$RUN_ID" -e "E2E_COMMIT=$COMMIT" -e "E2E_GROUPS=$GROUPS_ARG"
  -e "E2E_REPEAT=$REPEAT" -e "E2E_FC_VERSION=$FC_VERSION" -e "E2E_KERNEL=$KERNEL"
  -e "E2E_TOOLS_VERSION=$TOOLS_VERSION" -e "E2E_HOST_UID=$(id -u)" -e "E2E_HOST_GID=$(id -g)"
  -e "E2E_ABORT_FREE_GB=$ABORT_FREE_GB"
)
log "creating container $NAME (cpus=$CPUS mem=$MEM network=none privileged)"
set +e
CONTAINER_ID=$(timeout 90 docker create "${DOCKER_ARGS[@]}" "$IMAGE" bash /harness/host/container-entry.sh)
create_rc=$?
set -e
(( create_rc == 0 && ${#CONTAINER_ID} > 0 )) || die "docker create failed (rc=$create_rc)"
printf '%s\n' "$CONTAINER_ID" >"$CID_FILE"
chmod 600 "$CID_FILE"
CONTAINER_STARTED=1

(
  while sleep 15; do
    if [[ "$(free_gb)" -lt "$ABORT_FREE_GB" ]]; then
      echo "DISK-ABORT free=$(free_gb)G" >>"$HOSTLOG"
      docker kill "$CONTAINER_ID" >/dev/null 2>&1
      touch "$RUN_DIR/.disk-abort"
      exit 0
    fi
  done
) &
WATCHDOG_PID=$!

log "starting container $NAME id=$CONTAINER_ID"
set +e
timeout --signal=TERM --kill-after=90 "$TIMEOUT" docker start -a "$CONTAINER_ID" 2>&1 | tee "$RESULTS/container.log" >&2
rc=${PIPESTATUS[0]}
set -e
log "container exited rc=$rc"
if [[ -f "$RUN_DIR/.disk-abort" ]]; then
  ABORTED_BY_DISK=1
  log "ABORTED: free disk fell below ${ABORT_FREE_GB} GiB"
fi
exit "$rc"
