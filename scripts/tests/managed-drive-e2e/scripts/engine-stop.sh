#!/usr/bin/env bash
# Stop the isolated engine for the current RUN_ID (used by the pentest probes,
# which invoke their restart hooks through a plain shell).
set -Eeuo pipefail
E2E_ROOT="${E2E_ROOT:-$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)}"
export E2E_ROOT
# shellcheck source=lib.sh
. "$E2E_ROOT/scripts/lib.sh"
stop_server "${1:-KILL}"
