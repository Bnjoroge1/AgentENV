#!/usr/bin/env bash
# bake-series.sh SERIES ROOTFS_REF@DIGEST ALIAS [EXTRA_PROTECTED]
#
# PRELOOP_BIN overrides the Preloop CLI. It must be a build that still has
# `preloop build-golden` with the AgentENV backend: preloopdev/preloop dropped
# that path (`golden build` is SmolVM-only now), so the CLI is built from
# b3b409680 with the AgentENV DNS fix (no per-sandbox resolver there).
# Updated for the merged gate: preloop3 kernel, --require-vmgenid, the latency
# benchmark (item 23) and the evidence hook.
set -euo pipefail
SERIES=$1; ROOTFS=$2; ALIAS=$3; EXTRA=${4:-}
case "$SERIES" in
  26.04) SHORT=26 ;;
  24.04) SHORT=24 ;;
  22.04) SHORT=22 ;;
  *) echo "bad series" >&2; exit 2 ;;
esac
PROTECTED="preloop-x86-24-04-16g"
[ "$SHORT" = 24 ] && PROTECTED="$PROTECTED,preloop-x86-github24-parity-618-20261101g"
[ -n "$EXTRA" ] && PROTECTED="$PROTECTED,$EXTRA"
KERNEL=${BAKE_KERNEL:-6.18.0-preloop4}
# Optional in-bake image gate: when set, the bake scans the rootfs layers with
# that script before the first VM starts, fails on a dirty image, and records
# the result in provenance. Images are gated at publish too; this proves the
# bytes this bake actually pulled.
SCAN_ARGS=()
if [[ -n "${BAKE_IMAGE_SCAN_SCRIPT:-}" ]]; then
    [[ -x "$BAKE_IMAGE_SCAN_SCRIPT" ]] || {
        printf 'error: BAKE_IMAGE_SCAN_SCRIPT is not executable: %s\n' "$BAKE_IMAGE_SCAN_SCRIPT" >&2
        exit 2
    }
    SCAN_ARGS=(--image-scan-script "$BAKE_IMAGE_SCAN_SCRIPT")
fi
rm -f /home/bnjoroge/aenv-bake-tmp/agentenv-github-x86-golden.lock
exec env TMPDIR=/home/bnjoroge/aenv-bake-tmp \
  PRELOOP_SKIP_DISK_PREFLIGHT=1 \
  AENV_CLIENT_REQUEST_TIMEOUT_SECS=7200 \
  PRELOOP_AENV_TTL_SECS="${PRELOOP_AENV_TTL_SECS:-7200}" \
  PRELOOP_AENV_KEEP_RUNNING_ON_STOP=1 \
  PREFLIGHT_SECRET_ALLOWLIST=/var/tmp/aenv-deploy/scripts/bake-cpane/preflight/testdata/secret-scan-allowlist.txt \
  PRELOOP_API_URL="${PRELOOP_API_URL:-}" PRELOOP_API_TOKEN="${PRELOOP_API_TOKEN:-}" \
  PRELOOP_INGEST_SCRIPT="${PRELOOP_INGEST_SCRIPT:-}" IMAGE_EVIDENCE_DIR="${IMAGE_EVIDENCE_DIR:-}" \
  /var/tmp/aenv-deploy/scripts/bake-github-x86-golden.sh \
  --preloop "${PRELOOP_BIN:-/home/bnjoroge/preloop-build/target/release/preloop}" \
  --aenv /usr/local/bin/aenv \
  --runner-bundle ${BAKE_RUNNER_BUNDLE:-/home/bnjoroge/aenv-bake/runner-0.34.4} \
  --official-image-toml /home/bnjoroge/preloop-build/official-image.toml \
  --kernel-image /var/lib/aenv/deps/kernel/${KERNEL}/vmlinux.bin \
  --expected-kernel ${KERNEL} \
  --modules-metadata-dir /var/lib/aenv/deps/kernel/${KERNEL} \
  --firecracker-binary /var/lib/aenv/deps/firecracker/1.16.1-preloop1/firecracker \
  --repository-config /var/lib/aenv/config/config.toml \
  --regctl /home/bnjoroge/aenv-bake/bin/regctl \
  --kvm-probe /home/bnjoroge/aenv-bake/bin/nested-kvm-probe \
  --rootfs-image "$ROOTFS" \
  ${SCAN_ARGS[@]+"${SCAN_ARGS[@]}"} \
  --rootfs-source-ref ghcr.io/preloopdev/runner-images:ubuntu24-runner-large-latest@sha256:4f7e4be438e4eb9c0f23bebdec12cf1d25520876ad2052412ba18580919b7795 \
  --candidate-alias "$ALIAS" \
  --family-prefix "preloop-x86-github${SHORT}-" \
  --protected-aliases "$PROTECTED" \
  --provenance-output "/home/bnjoroge/aenv-golden-${SERIES}-provenance.json" \
  --cpus 4 --memory-mib 8192 --storage-gb 64 \
  --require-vmgenid --measure-latency 30 \
  --evidence-publish-script /var/tmp/aenv-deploy/scripts/bake-cpane/publish-image-evidence.sh \
  --allow-non-dogfood
