#!/usr/bin/env bash
# retire-old-goldens.sh - dry-run by default; --apply deletes older family goldens.
set -Eeuo pipefail
here="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
exec python3 "$here/retire_old_goldens.py" "$@"
