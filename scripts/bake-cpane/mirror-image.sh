#!/bin/bash
# Copy an image into a persistent OCI layout, then into the local registry.
#
# GHCR's blob CDN truncates multi-GB layers on this link ("unexpected EOF"),
# and the sandbox service's own copy gives up after five attempts. The layout
# here is content-addressed, so a retry after a truncated blob resumes instead
# of re-downloading every layer that already arrived.
#
#   mirror-image.sh IMAGE_REF@sha256:... NAME
set -u
REF=${1:?image reference required}
NAME=${2:?short name required}
LAYOUT=${MIRROR_LAYOUT_ROOT:-/var/tmp}/mirror-$NAME
REGCTL=${REGCTL:-regctl}
REGISTRY=${REGISTRY:-127.0.0.1:5050}
export GODEBUG="${GODEBUG:-http2client=0}"
mkdir -p "$LAYOUT"

copied=0
for attempt in $(seq 1 40); do
    printf '%s attempt %s: layout copy\n' "$(date -u +%T)" "$attempt"
    if "$REGCTL" image copy --platform linux/amd64 "$REF" "ocidir://$LAYOUT:latest"; then
        copied=1
        break
    fi
    sleep 5
done
[ "$copied" = 1 ] || { echo "layout copy did not converge"; exit 1; }
"$REGCTL" image digest "ocidir://$LAYOUT:latest" || exit 1

for attempt in $(seq 1 10); do
    printf '%s attempt %s: local push\n' "$(date -u +%T)" "$attempt"
    if "$REGCTL" image copy "ocidir://$LAYOUT:latest" "$REGISTRY/gh-runner-images:$NAME"; then
        echo "local push complete"
        "$REGCTL" image digest "$REGISTRY/gh-runner-images:$NAME"
        exit 0
    fi
    sleep 5
done
echo "local push failed"
exit 1
