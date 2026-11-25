#!/usr/bin/env bash
# Single entry point of the vsock end-to-end harness. See README.md.
#
#   scripts/tests/vsock-e2e/run.sh [options]
#
#   --commit REF      product commit to test (default: branch feat/vsock-core, else HEAD)
#   --host USER@HOST  ssh target of the Linux/KVM test host (default $VSOCK_E2E_HOST or bnjoroge@cpane)
#   --local           this machine IS the test host (Linux, KVM, docker); no ssh
#   --groups LIST     comma list from: baseline,s1,s2,s3,s4,s5,s6,s7,s8,s9,s10  (default all)
#   --repeat N        override the per-group repeat count (default: 3, s7/s8: 5)
#   --fc VERSION      Firecracker version under deps/firecracker (default v1.17.0-preloop.1;
#                     1.15.1-patch-v1 cannot resume 6.18.0-preloop3 snapshots)
#   --kernel NAME     guest kernel: default or bake (both 6.18.0-preloop3)
#   --keep            keep the remote state dir (home/run/logs/work dirs) after the run
#   --rebuild         rebuild binaries even if cached for this commit
#   --run-id ID       run id (default: UTC timestamp)
#   --timeout SEC     hard wall-clock limit for the container (default 14400)
#   --results-dir DIR where results are copied (default: <harness>/results)
set -Eeuo pipefail
export COPYFILE_DISABLE=1

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="$(cd "$HERE/../../.." && pwd)"
HOST="${VSOCK_E2E_HOST:-bnjoroge@cpane}"
SSH_OPTS=(-o ConnectTimeout=15 -o IdentityAgent=none -o IdentitiesOnly=yes -o ServerAliveInterval=30 -o ServerAliveCountMax=20 -i "${VSOCK_E2E_SSH_KEY:-$HOME/.ssh/id_ed25519}")
BASE_REMOTE='$HOME/vsock-impl/e2e'
# Disk gates travel to the host explicitly: ssh does not forward the caller's
# environment, and the node may legitimately run this harness with less free
# space than the historical default.
REMOTE_ENV="VSOCK_E2E_MIN_FREE_GB_START=${VSOCK_E2E_MIN_FREE_GB_START:-38} VSOCK_E2E_ABORT_FREE_GB=${VSOCK_E2E_ABORT_FREE_GB:-35} VSOCK_E2E_TOOLS_VERSION=${VSOCK_E2E_TOOLS_VERSION:-} VSOCK_E2E_TOOLS_SHA256=${VSOCK_E2E_TOOLS_SHA256:-} VSOCK_E2E_TOOLS_DRIVE=${VSOCK_E2E_TOOLS_DRIVE:-}"
LOCAL=0 COMMIT_REF="" RUN_ID="$(date -u +%Y%m%dT%H%M%SZ)" RESULTS_DIR="$HERE/results"
REMOTE_ARGS=()

while (($#)); do
  case "$1" in
    --commit) COMMIT_REF=$2; shift 2 ;;
    --host) HOST=$2; shift 2 ;;
    --local) LOCAL=1; shift ;;
    --run-id) RUN_ID=$2; shift 2 ;;
    --results-dir) RESULTS_DIR=$2; shift 2 ;;
    --groups|--repeat|--fc|--kernel|--timeout|--cpus|--mem) REMOTE_ARGS+=("$1" "$2"); shift 2 ;;
    --keep|--rebuild) REMOTE_ARGS+=("$1"); shift ;;
    -h|--help) sed -n 2,20p "${BASH_SOURCE[0]}"; exit 0 ;;
    *) echo "unknown option: $1" >&2; exit 64 ;;
  esac
done

if [[ -z "$COMMIT_REF" ]]; then
  if git -C "$REPO" rev-parse --verify -q feat/vsock-core >/dev/null; then COMMIT_REF=feat/vsock-core; else COMMIT_REF=HEAD; fi
fi
COMMIT="$(git -C "$REPO" rev-parse --short=12 "$COMMIT_REF^{commit}")"
LOCAL_OUT="$RESULTS_DIR/$RUN_ID"
mkdir -p "$LOCAL_OUT"
echo "vsock-e2e: run=$RUN_ID commit=$COMMIT ($COMMIT_REF) host=$([[ $LOCAL == 1 ]] && echo local || echo "$HOST")" | tee "$LOCAL_OUT/run.log"

if [[ "$LOCAL" == 1 ]]; then
  BASE="${VSOCK_E2E_BASE:-$HOME/vsock-impl/e2e}"
  mkdir -p "$BASE/src-$COMMIT"
  [[ -f "$BASE/src-$COMMIT/Cargo.toml" ]] || git -C "$REPO" archive "$COMMIT" | tar -x -C "$BASE/src-$COMMIT"
  set +e
  "$HERE/host/remote.sh" --commit "$COMMIT" --run-id "$RUN_ID" ${REMOTE_ARGS[@]+"${REMOTE_ARGS[@]}"} 2>&1 | tee -a "$LOCAL_OUT/run.log"
  rc=${PIPESTATUS[0]}
  set -e
  cp -a "$BASE/runs/$RUN_ID/results/." "$LOCAL_OUT/" 2>/dev/null || true
else
  ssh "${SSH_OPTS[@]}" "$HOST" "mkdir -p $BASE_REMOTE/src-$COMMIT $BASE_REMOTE/harness-stage-$RUN_ID && [ -f $BASE_REMOTE/src-$COMMIT/Cargo.toml ] && echo 'product tree already staged' || echo 'staging product tree'" | tee -a "$LOCAL_OUT/run.log"
  if ! ssh "${SSH_OPTS[@]}" "$HOST" "[ -f $BASE_REMOTE/src-$COMMIT/Cargo.toml ]"; then
    git -C "$REPO" archive "$COMMIT" | ssh "${SSH_OPTS[@]}" "$HOST" "tar -x -C $BASE_REMOTE/src-$COMMIT"
  fi
  tar -C "$HERE" --exclude=./results --exclude='__pycache__' -c . | ssh "${SSH_OPTS[@]}" "$HOST" "tar -x -C $BASE_REMOTE/harness-stage-$RUN_ID"
  set +e
  ssh "${SSH_OPTS[@]}" "$HOST" "env $REMOTE_ENV bash $BASE_REMOTE/harness-stage-$RUN_ID/host/remote.sh --commit $COMMIT --run-id $RUN_ID ${REMOTE_ARGS[*]-}" 2>&1 | tee -a "$LOCAL_OUT/run.log"
  rc=${PIPESTATUS[0]}
  set -e
  ssh "${SSH_OPTS[@]}" "$HOST" "tar -C $BASE_REMOTE/runs/$RUN_ID/results -c ." | tar -x -C "$LOCAL_OUT" || echo "WARNING: could not fetch results" >&2
  ssh "${SSH_OPTS[@]}" "$HOST" "rm -rf $BASE_REMOTE/harness-stage-$RUN_ID" || true
fi

echo "vsock-e2e: exit rc=$rc; results in $LOCAL_OUT (RESULTS.md, raw/)"
[[ -f "$LOCAL_OUT/RESULTS.md" ]] && sed -n 1,40p "$LOCAL_OUT/RESULTS.md"
exit "$rc"
