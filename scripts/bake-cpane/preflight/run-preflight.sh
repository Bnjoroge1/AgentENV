#!/usr/bin/env bash
# run-preflight.sh - entry point for the golden pre-flight checklist.
#
#   run-preflight.sh <alias-or-snapshot> --series N --out <json> [options]
#
# All logic lives in run_preflight.py (python3 stdlib only); this wrapper exists
# so the bake and operators have one stable, short command. Every argument is
# passed through unchanged; run --help for the full option list.
#
# Item 5 shares the image gate's content pins. Pass them explicitly with
#
#   run-preflight.sh <target> --series N --out <json> \
#       --secret-allowlist scripts/secret-scan-allowlist.txt
#
# or export PREFLIGHT_SECRET_ALLOWLIST=<path> instead; it is the default for
# --secret-allowlist, so a bake can supply the pins without adding a flag. The
# file is read-only evidence: an absent file suppresses nothing and is recorded
# in provenance, and a fixture whose bytes changed fails the item.
#
# Exit status: 0 pass, 2 gate failure, 1 error.
set -Eeuo pipefail
here="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
exec python3 "$here/run_preflight.py" "$@"
