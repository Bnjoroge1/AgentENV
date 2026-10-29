#!/usr/bin/env bash
# Host entry point for the managed-drive vs OverlayBD benchmark.
#
# Runs scripts/run.sh inside the managed-drive E2E harness container (privileged,
# host PID namespace, private dm-thin pool, loopback registry, isolated server),
# the same container the CI drive-tests job uses. Results land in
# benchmarks/managed-drive/results/<run-id>/.
#
# Prerequisites on the host (Linux, KVM, ublk, dm-thin, docker):
#   * release builds of server, aenv, uvm-ublk-daemon (a debug build distorts the
#     OverlayBD arm, which is userspace code):
#       cargo build --release -p agentenv --bin server -p aenv -p uvm-ublk -p uvm-ublk-daemon
#   * the runtime dependency tree (firecracker, guest kernel, tools, overlaybd, regctl)
#   * staged inputs: scripts/stage-inputs.sh
#
# Idle host: the numbers are only meaningful when nothing else loads the CPUs or
# the NVMe. Stop CI and other VMs first.
set -Eeuo pipefail

BENCH_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd -- "$BENCH_DIR/../.." && pwd)"
E2E_ROOT="$REPO_ROOT/scripts/tests/managed-drive-e2e"

usage() {
  cat <<'EOF'
Usage: bench.sh --deps DIR [options]

  --deps DIR         runtime dependency tree (AENV_DEPS_PATH)         [required]
  --build-dir DIR    directory with server, aenv, uvm-ublk-daemon      [target/release]
  --data-dir DIR     staged inputs; also holds harness state/evidence  [$BENCH_DATA or ~/bench/data]
  --results DIR      results root                                      [benchmarks/managed-drive/results]
  --run-id ID        run identifier                                    [bench-<UTC timestamp>]
  --arms "a b"       subset of: managed overlaybd rootfs tmpfs         [all]
  --cells "a b"      subset of: fio kubernetes node rust linux         [all]
  --reps N           replicates                                        [3]
  --upper-mode M     OverlayBD runtime upper: hybridLogStructured (default), logStructured, sparse
  --smoke            tiny run: 1 replicate, small fio/meta sizes, cells fio + node
  -h, --help
EOF
}

DEPS_DIR="" BUILD_DIR="$REPO_ROOT/target/release" DATA_DIR="${BENCH_DATA:-$HOME/bench/data}"
RESULTS_DIR="$BENCH_DIR/results" RUN_ID="bench-$(date -u +%Y%m%dT%H%M%SZ)"
ARMS="" CELLS="" REPS="" UPPER_MODE="" SMOKE=0
while (($#)); do
  case "$1" in
    --deps) DEPS_DIR=$2; shift 2 ;;
    --build-dir) BUILD_DIR=$2; shift 2 ;;
    --data-dir) DATA_DIR=$2; shift 2 ;;
    --results) RESULTS_DIR=$2; shift 2 ;;
    --run-id) RUN_ID=$2; shift 2 ;;
    --arms) ARMS=$2; shift 2 ;;
    --cells) CELLS=$2; shift 2 ;;
    --reps) REPS=$2; shift 2 ;;
    --upper-mode) UPPER_MODE=$2; shift 2 ;;
    --smoke) SMOKE=1; shift ;;
    -h | --help) usage; exit 0 ;;
    *) usage >&2; exit 64 ;;
  esac
done

fail() { printf 'bench.sh: %s\n' "$*" >&2; exit 1; }
[[ -n "$DEPS_DIR" ]] || { usage >&2; fail "--deps is required"; }
[[ "$RUN_ID" =~ ^[A-Za-z0-9_.-]+$ ]] || fail "run id has unsupported characters: $RUN_ID"
[[ -d "$DEPS_DIR" ]] || fail "dependency tree not found: $DEPS_DIR"
for binary in server aenv uvm-ublk-daemon; do
  [[ -x "$BUILD_DIR/$binary" ]] || fail "missing build artifact: $BUILD_DIR/$binary"
done
for image in base mirrors scratch; do
  [[ -s "$DATA_DIR/oci/$image.tar" ]] || fail "missing staged image $DATA_DIR/oci/$image.tar; run scripts/stage-inputs.sh"
done
command -v docker > /dev/null || fail "docker is required"

IMAGE="${DRIVE_E2E_CONTAINER_IMAGE:-aenv-drive-e2e:ci}"
REGISTRY_IMAGE="${DRIVE_E2E_REGISTRY_IMAGE:-registry:2}"
STATE_ROOT="$DATA_DIR/state"
EVIDENCE_ROOT="$DATA_DIR/evidence"
REGISTRY_BIN="$E2E_ROOT/bin-prebuilt/registry"
mkdir -p "$STATE_ROOT" "$EVIDENCE_ROOT" "$RESULTS_DIR" "$E2E_ROOT/bin-prebuilt"

if ! docker image inspect "$IMAGE" > /dev/null 2>&1; then docker build -t "$IMAGE" "$E2E_ROOT/docker"; fi
# The host-reference cell runs the guest script's fio profiles in the container
# itself; the stock harness image has neither fio nor GNU time, so derive one
# (cached by the base image id; bump the suffix when the package list changes).
RUN_IMAGE="aenv-drive-bench:fio-v2-$(docker image inspect -f '{{.Id}}' "$IMAGE" | sed 's/^sha256://' | cut -c1-12)"
if ! docker image inspect "$RUN_IMAGE" > /dev/null 2>&1; then
  printf 'FROM %s\nRUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends fio time && apt-get clean && rm -rf /var/lib/apt/lists/*\n' "$IMAGE" |
    docker build -q -t "$RUN_IMAGE" - > /dev/null
fi
if [[ ! -x "$REGISTRY_BIN" ]]; then
  docker image inspect "$REGISTRY_IMAGE" > /dev/null 2>&1 || docker pull -q "$REGISTRY_IMAGE"
  cid="bench-registry-extract-$$"
  docker create --name "$cid" "$REGISTRY_IMAGE" > /dev/null
  copied=0
  for source in /bin/registry /usr/bin/registry /go/bin/registry; do
    if docker cp "$cid:$source" "$REGISTRY_BIN.tmp" > /dev/null 2>&1; then
      mv "$REGISTRY_BIN.tmp" "$REGISTRY_BIN"
      copied=1
      break
    fi
  done
  docker rm -f "$cid" > /dev/null 2>&1 || true
  ((copied == 1)) || fail "could not find the registry binary in $REGISTRY_IMAGE"
  chmod 755 "$REGISTRY_BIN"
fi

device_args=()
for device in /dev/kvm /dev/mapper/control /dev/loop-control /dev/net/tun /dev/ublk-control; do
  [[ -e "$device" ]] && device_args+=(--device "$device")
done

env_args=()
forward() { [[ -n "${2:-}" ]] && env_args+=(--env "$1=$2"); return 0; }
if ((SMOKE)); then
  : "${REPS:=1}"
  : "${CELLS:=fio node}"
  export BENCH_FIO_SIZE=${BENCH_FIO_SIZE:-512M} BENCH_FIO_RUNTIME=${BENCH_FIO_RUNTIME:-4} \
    BENCH_FIO_RAMP=${BENCH_FIO_RAMP:-1} BENCH_META_FILES=${BENCH_META_FILES:-3000} \
    BENCH_META_DIRS=${BENCH_META_DIRS:-50}
fi
forward BENCH_ARMS "$ARMS"
forward BENCH_CELLS "$CELLS"
forward BENCH_REPS "$REPS"
forward BENCH_UPPER_MODE "$UPPER_MODE"
for knob in BENCH_FIO_SIZE BENCH_FIO_RUNTIME BENCH_FIO_RAMP BENCH_META_FILES BENCH_META_DIRS \
  BENCH_FIO_PROFILES BENCH_META_PHASES BENCH_VCPUS BENCH_MEM_MB BENCH_DISK_MB BENCH_TASK_TIMEOUT \
  BENCH_HOST_DROP BENCH_WARMUP BENCH_QUIESCE_S BENCH_HOST_DISK BENCH_CPU_GOVERNOR BENCH_HOSTREF DRIVE_E2E_KEEP_STATE \
  BENCH_IDLE_WAIT_S BENCH_IDLE_MAX_PCT BENCH_REP_START BENCH_FIO_COLD_READS \
  DRIVE_E2E_ONLY DRIVE_E2E_TRACE; do
  forward "$knob" "${!knob:-}"
done
git_sha=$(git -C "$REPO_ROOT" rev-parse HEAD 2> /dev/null || echo unknown)
if [[ -n "$(git -C "$REPO_ROOT" status --porcelain 2> /dev/null || true)" ]]; then git_sha="$git_sha+dirty"; fi

owner_args=(--mount "type=bind,src=$RESULTS_DIR,dst=/results-chown")
handback() {
  docker run --rm "${owner_args[@]}" --mount "type=bind,src=$EVIDENCE_ROOT,dst=/evidence-chown" "$IMAGE" \
    chown -R "$(id -u):$(id -g)" /results-chown /evidence-chown > /dev/null 2>&1 || true
}
trap handback EXIT

printf 'managed-drive benchmark: run=%s build=%s deps=%s data=%s results=%s/%s\n' \
  "$RUN_ID" "$BUILD_DIR" "$DEPS_DIR" "$DATA_DIR" "$RESULTS_DIR" "$RUN_ID"

# --pid=host: the ublk START_DEV pid check on kernels older than 7.0 compares
# against the init-namespace tgid (see ci-run.sh).
docker run --rm --init --name "bench-$RUN_ID" \
  --network bridge --pid=host --privileged "${device_args[@]}" \
  --mount "type=bind,src=$E2E_ROOT,dst=/e2e" \
  --mount "type=bind,src=$BENCH_DIR,dst=/bench-src,readonly" \
  --mount "type=bind,src=$BUILD_DIR,dst=/build,readonly" \
  --mount "type=bind,src=$DEPS_DIR,dst=/node-deps,readonly" \
  --mount "type=bind,src=$DATA_DIR,dst=/bench-data,readonly" \
  --mount "type=bind,src=$STATE_ROOT,dst=/e2e-state" \
  --mount "type=bind,src=$EVIDENCE_ROOT,dst=/e2e-evidence" \
  --mount "type=bind,src=$RESULTS_DIR,dst=/bench-results" \
  --env RUN_ID="$RUN_ID" \
  --env BENCH_GIT_SHA="$git_sha" --env BENCH_HOSTNAME="$(hostname)" \
  --env DRIVE_E2E_BOOT_MODE=cold --env DRIVE_E2E_NON_R2_CASE=1 \
  --env DRIVE_E2E_SERVER_BIN=/build/server \
  --env DRIVE_E2E_AENV_BIN=/build/aenv \
  --env DRIVE_E2E_UBLK_DAEMON=/build/uvm-ublk-daemon \
  --env DRIVE_E2E_DEPS=/node-deps \
  --env DRIVE_E2E_STATE_ROOT=/e2e-state \
  --env DRIVE_E2E_EVIDENCE_ROOT=/e2e-evidence \
  --env DRIVE_E2E_SEED_TAR=/bench-data/oci/base.tar \
  --env DRIVE_E2E_POOL_DATA_MB="${DRIVE_E2E_POOL_DATA_MB:-122880}" \
  --env DRIVE_E2E_POOL_META_MB="${DRIVE_E2E_POOL_META_MB:-512}" \
  --env DRIVE_E2E_MAX_SIZE_MB=65536 --env DRIVE_E2E_MAX_TOTAL_SIZE_MB=262144 \
  --env DRIVE_E2E_MAX_DRIVES=8 --env DRIVE_E2E_MAX_DRIVES_PER_SANDBOX=4 \
  --env DRIVE_E2E_DATA_LIMIT_PERCENT=95 \
  --env DRIVE_E2E_LUKS_ITER_TIME_MS=2000 --env RUST_LOG="${RUST_LOG:-info}" \
  --env DRIVE_E2E_HTTP_TIMEOUT=600 --env DRIVE_E2E_START_TIMEOUT=600 \
  --env DRIVE_E2E_MIN_FREE_GIB="${DRIVE_E2E_MIN_FREE_GIB:-60}" \
  "${env_args[@]}" \
  "$RUN_IMAGE" /bench-src/scripts/run.sh
