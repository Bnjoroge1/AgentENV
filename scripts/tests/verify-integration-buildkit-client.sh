#!/usr/bin/env bash
# Regression guard: the integration workflow must install the BuildKit client
# into the directory that BUILDCTL_BIN names.
#
# The compose e2e leg failed with
#   run /tmp/buildkit/buildctl: ... No such file or directory (os error 2)
# because the installer used `$RUNNER_TEMP` while `BUILDCTL_BIN` used
# `${{ runner.temp }}`. Those are the same path on a GitHub-hosted runner but
# not on the preloop guest, where RUNNER_TEMP is `<workspace>/../../_temp` and
# the context resolves to the OS temp directory. All three uses must be the
# same expression. (The `runner` context is not valid in a job-level `env:`,
# so the expression cannot be defined once for the whole job.)
set -Eeuo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
WORKFLOW="${SCRIPT_DIR}/../../.github/workflows/integration-tests.yml"
[[ -f "$WORKFLOW" ]] || {
  echo "missing ${WORKFLOW}" >&2
  exit 1
}
status=0
fail() {
  echo "FAIL: $*" >&2
  status=1
}

# One definition per e2e leg (single-node and docker-compose).
definitions="$(grep -cE '^[[:space:]]+BUILDCTL_BIN:' "$WORKFLOW" || true)"
[[ "$definitions" -eq 2 ]] ||
  fail "expected two BUILDCTL_BIN step env definitions, found ${definitions}"
BAD_BUILDCTL="$(grep -E '^[[:space:]]+BUILDCTL_BIN:' "$WORKFLOW" |
  grep -vF 'BUILDCTL_BIN: ${{ runner.temp }}/buildkit/buildctl' || true)"
[[ -z "$BAD_BUILDCTL" ]] ||
  fail "every BUILDCTL_BIN must be \${{ runner.temp }}/buildkit/buildctl: ${BAD_BUILDCTL}"

grep -qF 'install-buildctl.sh "${{ runner.temp }}/buildkit"' "$WORKFLOW" ||
  fail "Prepare BuildKit test client must install into \${{ runner.temp }}/buildkit"
grep -qF 'test -x "${{ runner.temp }}/buildkit/buildctl"' "$WORKFLOW" ||
  fail "Prepare BuildKit test client must assert the installed client is executable"

if grep -qF 'install-buildctl.sh "$RUNNER_TEMP' "$WORKFLOW"; then
  fail "installer must not use \$RUNNER_TEMP; it differs from \${{ runner.temp }} on the preloop guest"
fi

# The `runner` context is rejected in a job-level env by the workflow parser,
# so it must not appear there (this broke integration-tests.yml on the engine).
# A job-level `env:` sits at four spaces; step-level env is indented further.
if awk '
  /^  [A-Za-z0-9_-]+:[[:space:]]*$/ { job = $0 }
  /^    env:[[:space:]]*$/ { in_job_env = 1; next }
  in_job_env && /^      / {
    if ($0 ~ /runner\./) {
      printf "job-level env uses the runner context: %s %s\n", job, $0
      bad = 1
    }
    next
  }
  { in_job_env = 0 }
  END { exit bad ? 1 : 0 }
' "$WORKFLOW"; then :; else
  fail "job-level env must not use the runner context (not a valid GHA context there)"
fi

if [[ "$status" -eq 0 ]]; then
  echo "ok: the integration workflow installs the BuildKit client at BUILDCTL_BIN"
fi
exit "$status"
