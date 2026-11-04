#!/usr/bin/env bash
# prune-orphan-layers.sh - dry-run by default; --apply deletes unreferenced layers.
set -Eeuo pipefail
here="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
exec python3 "$here/prune_orphan_layers.py" "$@"
