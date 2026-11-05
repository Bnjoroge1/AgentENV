#!/bin/bash
# publish-image-evidence.sh — adapter between the bake's evidence hook and the
# control-plane image-evidence API.
#
# The bake calls this after the preflight gate passes and the alias is
# published, with the arguments fixed by `--evidence-publish-script`:
#
#   --digest <ref@sha256:...> --provenance <json> --preflight <json> \
#   --alias <alias> --snapshot-id <id> --kernel <ver> --firecracker <ver>
#
# This translates that into the Preloop ingest contract
# (<preloop>/scripts/image-evidence/ingest.sh), which uploads the scan evidence
# produced by the image build (scan-meta.json, trivy-vuln.json,
# sbom.cdx.json, secrets.json) plus the preflight result and the deployment
# record. See docs/src/internals/golden-evidence-publishing.md.
#
# Environment:
#   PRELOOP_INGEST_SCRIPT  path to preloop/scripts/image-evidence/ingest.sh
#   IMAGE_EVIDENCE_DIR     dir holding the scan evidence for this digest
#   PRELOOP_API_URL        control-plane base URL
#   PRELOOP_API_TOKEN      publisher credential (never printed)
#
# Exit codes: 0 published (or best-effort retry recorded), 2 unusable input,
# 1 hard failure when PRELOOP_IMAGE_EVIDENCE_STRICT=1.
#
# A missing token or a session without API access is a warning, not a bake
# failure: the bake records a retry record and the evidence can be re-ingested
# later with the same command.
set -uo pipefail

die() { printf 'publish-image-evidence: %s\n' "$*" >&2; exit 2; }
note() { printf 'publish-image-evidence: %s\n' "$*" >&2; }

digest='' provenance='' preflight='' alias='' snapshot_id='' kernel='' firecracker=''
while (($#)); do
    case "$1" in
        --digest) digest=${2-}; shift 2 ;;
        --provenance) provenance=${2-}; shift 2 ;;
        --preflight) preflight=${2-}; shift 2 ;;
        --alias) alias=${2-}; shift 2 ;;
        --snapshot-id) snapshot_id=${2-}; shift 2 ;;
        --kernel) kernel=${2-}; shift 2 ;;
        --firecracker) firecracker=${2-}; shift 2 ;;
        --backend) shift 2 ;;                 # implied: aenv
        *) die "unknown argument: $1" ;;
    esac
done

[[ -n $digest ]] || die "--digest is required"
[[ $digest == *@sha256:* ]] || die "--digest must be ref@sha256:<hex>"
[[ -n $alias ]] || die "--alias is required"
ingest=${PRELOOP_INGEST_SCRIPT:-}
[[ -n $ingest && -x $ingest ]] || die "PRELOOP_INGEST_SCRIPT must point at preloop's scripts/image-evidence/ingest.sh"
evidence_dir=${IMAGE_EVIDENCE_DIR:-}
[[ -n $evidence_dir && -f $evidence_dir/scan-meta.json ]] || \
    die "IMAGE_EVIDENCE_DIR must hold scan-meta.json (got '${evidence_dir:-unset}')"
[[ -z $preflight || -f $preflight ]] || die "--preflight file does not exist: $preflight"

if [[ -z ${PRELOOP_API_URL:-} || -z ${PRELOOP_API_TOKEN:-} ]]; then
    note "PRELOOP_API_URL/PRELOOP_API_TOKEN not set; skipping publication (evidence kept at $evidence_dir)"
    exit 0
fi

deployment=$(mktemp "${TMPDIR:-/tmp}/aenv-deployment.XXXXXX") || die "mktemp failed"
trap 'rm -f "$deployment"' EXIT
python3 - "$deployment" "$alias" "$snapshot_id" "$kernel" "$firecracker" "$provenance" <<'PY' || die "could not build the deployment record"
import json, sys
out, alias, snapshot_id, kernel, firecracker, provenance = sys.argv[1:7]
record = {
    "backend": "aenv",
    "alias": alias,
    "snapshotId": snapshot_id,
    "kernel": kernel,
    "firecracker": firecracker,
    "provenanceFile": provenance,
}
json.dump(record, open(out, "w"), indent=2, sort_keys=True)
PY

args=(--digest "$digest" --evidence-dir "$evidence_dir" --deployment "$deployment"
      --alias "$alias" --snapshot-id "$snapshot_id" --kernel "$kernel"
      --firecracker "$firecracker" --backend aenv --kind build --best-effort)
[[ -n $preflight ]] && args+=(--preflight "$preflight")

if ! "$ingest" "${args[@]}"; then
    note "ingest failed for $digest; evidence kept at $evidence_dir"
    if [[ ${PRELOOP_IMAGE_EVIDENCE_STRICT:-0} == 1 ]]; then
        exit 1
    fi
    exit 0
fi
note "published evidence for $digest"
