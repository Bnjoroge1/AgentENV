#!/usr/bin/env bash
# Bake several aenv GitHub-x86 candidates in a fixed order, building each
# series' image first when it is not already gated.
#
#   bake-candidates-in-order.sh --preloop PATH [--stamp YYYYMMDD] SERIES...
#
# For each SERIES (22.04, 24.04, 26.04) in the order given:
#   1. if evidence/<series>-amd64/scan-meta.json shows a passing gate, use that
#      image digest;
#   2. otherwise build the image with scripts/build-parity.sh --push, which
#      scans it and only pushes a clean image;
#   3. bake the candidate with bake-series.sh and let its preflight gate decide.
#
# One registry-heavy job runs at a time: a bake and an image build compete for
# the same link, and on a 12 GB image the difference is tens of minutes.
#
# A bake never starts on an image whose evidence says the secrets or
# vulnerability gate failed. scan-image.sh writes an evidence set even when it
# fails, so the file existing is not proof the image was published.
#
# Environment (all optional):
#   PRELOOP_BIN            CLI with build-golden + AgentENV backend (required)
#   BAKE_HOME             deployed tooling (default ~/aenv-bake)
#   BAKE_EVIDENCE_ROOT    where image evidence lives (default ~/evidence)
#   BAKE_WORKTREE         gh-runner-images checkout (default ~/gh-runner-images-bake)
#   BAKE_STAMP            tag stamp (default today, UTC)
#   BAKE_MIRROR           local registry the builds and bakes use
#                         (default 127.0.0.1:5050; empty disables mirroring)
set -euo pipefail

usage() {
    awk 'NR > 1 { if ($0 ~ /^#/) { sub(/^# ?/, ""); print } else { exit } }' "${BASH_SOURCE[0]}"
}

die() { printf 'bake-candidates: error: %s\n' "$*" >&2; exit 2; }

PRELOOP_BIN="${PRELOOP_BIN:-}"
BAKE_HOME="${BAKE_HOME:-$HOME/aenv-bake}"
EVIDENCE_ROOT="${BAKE_EVIDENCE_ROOT:-$HOME/evidence}"
WORKTREE="${BAKE_WORKTREE:-$HOME/gh-runner-images-bake}"
STAMP="${BAKE_STAMP:-$(date -u +%Y%m%d)}"
MIRROR="${BAKE_MIRROR-127.0.0.1:5050}"
STAMP_OVERRIDE=""
series_list=()

while (($# > 0)); do
    case "$1" in
        --preloop) PRELOOP_BIN="${2:-}"; shift 2 ;;
        --stamp) STAMP_OVERRIDE="${2:-}"; shift 2 ;;
        -h | --help) usage; exit 0 ;;
        -*) die "unknown option: $1" ;;
        *) series_list+=("$1"); shift ;;
    esac
done
[[ -n "$STAMP_OVERRIDE" ]] && STAMP="$STAMP_OVERRIDE"
[[ -n "$PRELOOP_BIN" ]] || die "--preloop (or PRELOOP_BIN) is required"
[[ -x "$PRELOOP_BIN" ]] || die "not executable: $PRELOOP_BIN"
((${#series_list[@]})) || die "give at least one SERIES"

declare -A SHORT=([22.04]=22 [24.04]=24 [26.04]=26)
REGCTL="${REGCTL:-$BAKE_HOME/bin/regctl}"
SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"

evidence_for() { printf '%s/%s-amd64/scan-meta.json' "$EVIDENCE_ROOT" "$1"; }

gate_ok() { # gate_ok SERIES
    local file
    file="$(evidence_for "$1")"
    [[ -s "$file" ]] || return 1
    [[ "$(jq -r '.gates.secrets // empty' "$file")" == pass ]] || return 1
    [[ "$(jq -r '.gates.vulnerabilities // empty' "$file")" == pass ]] || return 1
}

image_digest() { jq -r '.digest' "$(evidence_for "$1")"; }

build_image() { # build_image SERIES
    local series="$1" short="${SHORT[$1]}"
    [[ -n "$short" ]] || die "unknown series: $series"
    mkdir -p "$EVIDENCE_ROOT/${series}-amd64"
    printf 'bake-candidates: building the %s image\n' "$series" >&2
    local mirror_args=()
    [[ -n "$MIRROR" ]] && mirror_args=(--mirror-ref "$MIRROR/gh-runner-images:$series")
    ( cd "$WORKTREE" && PATH="$BAKE_HOME/bin:$PATH" \
        scripts/build-parity.sh --series "$series" --arch amd64 --push --stamp "$STAMP" \
        --evidence-dir "$EVIDENCE_ROOT/${series}-amd64" --layout-dir "/var/tmp/parity-${series}" \
        "${mirror_args[@]}" )
}

for series in "${series_list[@]}"; do
    short="${SHORT[$series]:-}"
    [[ -n "$short" ]] || die "series must be 22.04, 24.04 or 26.04, not $series"
    if ! gate_ok "$series"; then
        build_image "$series"
        gate_ok "$series" || die "$series image did not pass the gate (evidence: $(evidence_for "$series"))"
    fi
    digest="$(image_digest "$series")"
    tag="ghcr.io/preloopdev/gh-runner-images:ubuntu${short}-parity-amd64-v${STAMP}"
    alias="preloop-x86-github${short}-parity-618-${STAMP}"
    # Pull from loopback when the mirror holds this digest: the same bytes, but
    # no 12 GB download over a link that truncates large layers. The build above
    # already mirrored the gated layout, so this is a digest check in practice.
    ref="${tag}@${digest}"
    if [[ -n "$MIRROR" ]]; then
        have="$("$REGCTL" image digest "$MIRROR/gh-runner-images:$series" 2>/dev/null || true)"
        if [[ "$have" != "$digest" ]]; then
            printf 'bake-candidates: mirroring %s from the registry\n' "$series" >&2
            "$SCRIPT_DIR/mirror-image.sh" "ghcr.io/preloopdev/gh-runner-images@$digest" "$series" >&2 || \
                die "could not mirror $series"
            have="$("$REGCTL" image digest "$MIRROR/gh-runner-images:$series" 2>/dev/null || true)"
        fi
        [[ "$have" == "$digest" ]] || die "mirror for $series holds ${have:-nothing}, expected $digest"
        ref="$MIRROR/gh-runner-images@$digest"
    fi
    printf 'bake-candidates: %s -> %s as %s\n' "$series" "$ref" "$alias" >&2
    PRELOOP_BIN="$PRELOOP_BIN" BAKE_HOME="$BAKE_HOME" \
        "$BAKE_HOME/bake-series.sh" "$series" "$ref" "$alias" \
        "preloop-x86-github${short}-parity-618-20261103"
done
printf 'bake-candidates: all requested candidates baked\n' >&2
