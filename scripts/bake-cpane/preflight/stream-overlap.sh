#!/bin/sh
# stream-overlap.sh - offset-aware CRNG clone test.
#
# Reads N bytes of /dev/urandom from each sandbox immediately after resume and
# compares every pair with stream_overlap.py. A positive shared run at any
# offset proves a cloned CSPRNG; no positive run is reported as UNPROVEN, never
# as independence. The caller (run-preflight.sh) maps unproven to FAIL.
#
#   stream-overlap.sh <outdir> <tag> <sandbox-id> [<sandbox-id> ...]
#
# PREFLIGHT_STREAM_BYTES may lower/raise the window only down to the 32 MiB
# floor; the bake pins it. Streams are deleted on success and on failure.
set -eu
out="$1"; tag="$2"; shift 2
[ "$#" -ge 2 ] || { echo "stream-overlap.sh needs at least two sandbox ids" >&2; exit 2; }
size="${PREFLIGHT_STREAM_BYTES:-67108864}"
[ "$size" -ge 33554432 ] || { echo "stream window $size is below the 32 MiB floor" >&2; exit 2; }
AENV_CLI="${AENV_CLI:-aenv}"
here=$(cd -- "$(dirname -- "$0")" && pwd)
mkdir -p "$out"
cleanup() { rm -f "$out/$tag".*.bin; }
trap cleanup EXIT INT TERM

i=0
for id in "$@"; do
    ( "$AENV_CLI" exec "$id" head -c "$size" /dev/urandom > "$out/$tag.$id.bin" ) &
    i=$((i + 1))
done
wait
for id in "$@"; do
    actual=$(wc -c < "$out/$tag.$id.bin" | tr -d ' ')
    [ "$actual" = "$size" ] || { echo "short stream from $id: $actual/$size bytes" >&2; exit 3; }
done

python3 "$here/stream_overlap.py" "$out" "$tag" "$size" "$@"
