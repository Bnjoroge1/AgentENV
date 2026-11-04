#!/usr/bin/env bash
# run-preflight.sh - entry point for the golden pre-flight checklist.
#
#   run-preflight.sh <alias-or-snapshot> --series N --out <json> [options]
#
# All logic lives in run_preflight.py (python3 stdlib only); this wrapper exists
# so the bake and operators have one stable, short command. Run with --help for
# the full option list. Exit status: 0 pass, 2 gate failure, 1 error.
set -Eeuo pipefail
here="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
exec python3 "$here/run_preflight.py" "$@"
