#!/usr/bin/env bash
# Bake one GitHub-hosted runner golden series on cpane.
#
#   bake-series.sh SERIES ROOTFS_REF@DIGEST ALIAS [EXTRA_PROTECTED]
#
# SERIES is 22.04, 24.04 or 26.04; ROOTFS_REF@DIGEST is the digest-pinned
# runner-images export to bake from; ALIAS is the new inactive candidate alias;
# EXTRA_PROTECTED adds a comma-separated alias list that retention must keep.
#
# Thin wrapper around bake-github-x86-golden.sh: it pins the guest kernel,
# Firecracker, regctl and probe paths plus the captured resource tuple, keeps
# the lock and provenance in a persistent (never /tmp) directory, and passes
# --allow-non-dogfood because these candidates never host nested AgentENV.
#
# Dependencies: a deployed ~/aenv-bake (bake-github-x86-golden.sh,
# bin/regctl, bin/nested-kvm-probe), a Preloop checkout with the `preloop` CLI
# and official-image.toml, the released preloop-runner bundle from the Preloop
# release that matches that CLI, `aenv` on PATH, and the guest kernel and
# Firecracker under /var/lib/aenv/deps. Run as root (the repository config and
# /var/lib/aenv are not readable by an unprivileged account).
#
# Layout, all overridable:
#   BAKE_HOME           ~/aenv-bake                 deployed tooling, never /tmp
#   BAKE_TMPDIR         ~/aenv-bake-tmp             TMPDIR for this series
#   PRELOOP_BUILD       ~/preloop-build             Preloop checkout/build
#   BAKE_RUNNER_BUNDLE  ~/aenv-bake/runner-0.34.4   released preloop-runner
set -euo pipefail

SERIES=${1:-}
ROOTFS=${2:-}
ALIAS=${3:-}
EXTRA=${4:-}
if [ -z "$SERIES" ] || [ -z "$ROOTFS" ] || [ -z "$ALIAS" ]; then
    printf 'usage: %s SERIES ROOTFS_REF@DIGEST ALIAS [EXTRA_PROTECTED]\n' "$0" >&2
    exit 2
fi

BAKE_HOME=${BAKE_HOME:-$HOME/aenv-bake}
BAKE_TMPDIR=${BAKE_TMPDIR:-$HOME/aenv-bake-tmp}
PRELOOP_BUILD=${PRELOOP_BUILD:-$HOME/preloop-build}
BAKE_RUNNER_BUNDLE=${BAKE_RUNNER_BUNDLE:-$BAKE_HOME/runner-0.34.4}
# Guest kernel release. The supported kernel is the latest preloop release;
# preloop3 is the current default (ACPI + VMGenID). A captured snapshot keeps
# the kernel it was baked with, so this only selects the next bake.
BAKE_KERNEL=${BAKE_KERNEL:-6.18.0-preloop3}
VMGENID_ARGS=()
if [[ "$BAKE_KERNEL" =~ preloop([0-9]+) ]] && (( BASH_REMATCH[1] >= 3 )); then
    VMGENID_ARGS=(--require-vmgenid)
fi

case "$SERIES" in
    26.04) SHORT=26 ;;
    24.04) SHORT=24 ;;
    22.04) SHORT=22 ;;
    *)
        printf 'error: series must be 22.04, 24.04 or 26.04, not %s\n' "$SERIES" >&2
        exit 2
        ;;
esac

# Aliases that retention must keep: the pre-fix production candidate, plus the
# previous 24.04 parity candidate which is the rollback target.
PROTECTED="preloop-x86-24-04-16g"
[ "$SHORT" = 24 ] && PROTECTED="$PROTECTED,preloop-x86-github24-parity-618-20261101g"
[ -n "$EXTRA" ] && PROTECTED="$PROTECTED,$EXTRA"

mkdir -p "$BAKE_TMPDIR"
# Never delete the lock: acquiring it is the bake's atomic exclusion (flock, or
# an atomic mkdir on hosts without flock). Unlinking a lock another bake holds
# would let a second bake acquire a fresh inode and run concurrently. A stale
# lock file from a killed bake is harmless; flock ignores it once no process
# holds it.
exec env TMPDIR="$BAKE_TMPDIR" "$BAKE_HOME/bake-github-x86-golden.sh" \
    --preloop "$PRELOOP_BUILD/target/release/preloop" \
    --aenv /usr/local/bin/aenv \
    --runner-bundle "$BAKE_RUNNER_BUNDLE" \
    --official-image-toml "$PRELOOP_BUILD/official-image.toml" \
    --kernel-image "/var/lib/aenv/deps/kernel/$BAKE_KERNEL/vmlinux.bin" \
    --expected-kernel "$BAKE_KERNEL" \
    --modules-metadata-dir "/var/lib/aenv/deps/kernel/$BAKE_KERNEL" \
    --firecracker-binary /var/lib/aenv/deps/firecracker/1.16.1-preloop1/firecracker \
    --repository-config /var/lib/aenv/config/config.toml \
    --regctl "$BAKE_HOME/bin/regctl" \
    --kvm-probe "$BAKE_HOME/bin/nested-kvm-probe" \
    --rootfs-image "$ROOTFS" \
    --rootfs-source-ref ghcr.io/preloopdev/runner-images:ubuntu24-runner-large-latest@sha256:4f7e4be438e4eb9c0f23bebdec12cf1d25520876ad2052412ba18580919b7795 \
    --candidate-alias "$ALIAS" \
    --family-prefix "preloop-x86-github${SHORT}-" \
    --protected-aliases "$PROTECTED" \
    --provenance-output "$HOME/aenv-golden-${SERIES}-${ALIAS}.provenance.json" \
    "${VMGENID_ARGS[@]}" \
    --cpus 4 --memory-mib 8192 --storage-gb 64 \
    --allow-non-dogfood
