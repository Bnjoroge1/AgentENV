#!/usr/bin/env bash
# test-gate.sh - isolated tests for the bake's preflight gate.
#
# Sources scripts/bake-github-x86-golden.sh (sourcing only defines functions),
# replaces aenv and run-preflight.sh with mocks, and exercises the decision
# boundary: a failing preflight must delete the freshly captured candidate and
# refuse publication; a waived failure must pass; a passing preflight must
# continue; --skip-preflight must require its explicit acknowledgement.
#
# No real bake, VM, snapshot or network call is made.
# shellcheck disable=SC2034
set -Eeuo pipefail
IFS=$'\n\t'

here="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd -- "$here/../../.." && pwd)"
tmp="$(mktemp -d "${TMPDIR:-/tmp}/aenv-preflight-gate-test.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT
calls="$tmp/calls.log"
: >"$calls"
export AENV_CALLS="$calls"
export MOCK_MODE="$tmp/mode"
tests=0

pass() { tests=$((tests + 1)); printf 'ok %d - %s\n' "$tests" "$1"; }
fail_test() { printf 'not ok %d - %s\n' "$((tests + 1))" "$1" >&2; exit 1; }

# ---- mocks ---------------------------------------------------------------
fake_aenv="$tmp/aenv"
cat >"$fake_aenv" <<'SH'
#!/usr/bin/env bash
set -Eeuo pipefail
printf 'aenv %s\n' "$*" >>"$AENV_CALLS"
case "$1 $2" in
    "snapshot create")
        printf 'Created snapshot 01a1a83e-a6a2-7261-905a-8bb6a4b463cf\n'
        ;;
    "template delete")
        printf 'deleted %s\n' "$3" >>"$AENV_CALLS"
        ;;
    "snapshot ls")
        printf '[]\n'
        ;;
    *)
        ;;
esac
SH
chmod +x "$fake_aenv"

fake_preflight="$tmp/preflight"
cat >"$fake_preflight" <<'SH'
#!/usr/bin/env bash
set -Eeuo pipefail
out=''
waive=''
reason=''
target="$1"; shift
alias=''
while (($#)); do
    case "$1" in
        --out) out="$2"; shift 2 ;;
        --alias) alias="$2"; shift 2 ;;
        --waive) waive="$2"; shift 2 ;;
        --waive-reason) reason="$2"; shift 2 ;;
        *) shift ;;
    esac
done
printf 'preflight target=%s alias=%s waive=%s reason=%s\n' "$target" "$alias" "$waive" "$reason" >>"$AENV_CALLS"
mode="$(cat "$MOCK_MODE")"
case "$mode" in
    pass)
        jq -n '{gate:{status:"pass",unwaivedFailures:[],waivedFailures:[],warnings:[16]},waivers:[]}' >"$out"
        exit 0
        ;;
    fail)
        jq -n '{gate:{status:"fail",unwaivedFailures:[1,2,21],waivedFailures:[],warnings:[]},waivers:[]}' >"$out"
        exit 2
        ;;
    waived)
        jq -n --arg reason "$reason" '{gate:{status:"pass",unwaivedFailures:[],waivedFailures:[6],warnings:[]},waivers:[{items:[6],reason:$reason}]}' >"$out"
        exit 0
        ;;
    invalid)
        printf 'not json\n' >"$out"
        exit 2
        ;;
esac
SH
chmod +x "$fake_preflight"

config="$tmp/config.toml"
printf '[backend]\n' >"$config"
firecracker="$tmp/firecracker"
printf '#!/bin/sh\nexit 0\n' >"$firecracker"
chmod +x "$firecracker"

# ---- source the bake (defines functions only) ----------------------------
# shellcheck source=../../bake-github-x86-golden.sh
source "$repo/scripts/bake-github-x86-golden.sh"

AENV_CLI="$fake_aenv"
PREFLIGHT_SCRIPT="$fake_preflight"
PREFLIGHT_VALIDATOR="$tmp/validate-noop.py"
printf 'exit(0)\n' >"$PREFLIGHT_VALIDATOR"
CANDIDATE_ALIAS="preloop-x86-github24-gate-test"
BASE_CLONE="01a1a83e-0000-0000-0000-000000000000"
CANDIDATE_SNAPSHOT_ID=""
WORK_DIR="$tmp/work"
mkdir -p "$WORK_DIR"
PREFLIGHT_OUTPUT="$tmp/preflight.json"
PROVENANCE_OUTPUT="$tmp/provenance.json"
PREFLIGHT_WAIVE=""
PREFLIGHT_WAIVE_REASON=""
PREFLIGHT_REQUIRE_VMGENID=0
PREFLIGHT_LATENCY=0
PREFLIGHT_SIBLINGS=3
PREFLIGHT_WORK_DIR=""
SKIP_PREFLIGHT=0
I_KNOW_UNCHECKED=0
IMAGE_SCAN_SCRIPT=""
IMAGE_SCAN_STATUS='not-run'
ROOTFS_IMAGE="example.invalid/runner@sha256:8f0a7c70028443280f6719fab6e2503c0c605029d38c9b951ef5f6edc5b6e47b"
REPOSITORY_CONFIG="$config"
FIRECRACKER_BINARY="$firecracker"
SERIES_NUMBER=24
PREFLIGHT_RESULT='null'
PREFLIGHT_STATUS='not-run'
# Provenance is tested by write_provenance's own callers; the gate test only
# needs to know it was invoked on failure.
write_provenance() { printf 'write_provenance\n' >>"$AENV_CALLS"; }

# ---- 1. failing preflight refuses and deletes the candidate --------------
printf 'fail\n' >"$MOCK_MODE"
capture_candidate >/dev/null
set +e
( enforce_preflight_gate ) >"$tmp/fail.out" 2>&1
rc=$?
set -e
[[ "$rc" -ne 0 ]] || fail_test "failing preflight exited 0"
grep -q "preflight refused publication" "$tmp/fail.out" || fail_test "failure message missing"
grep -q "deleted 01a1a83e-a6a2-7261-905a-8bb6a4b463cf" "$calls" || fail_test "candidate snapshot was not deleted"
grep -q '^write_provenance$' "$calls" || fail_test "failure provenance was not written"
pass "failing preflight blocks publication and deletes the aliased candidate"

# ---- 2. invalid preflight JSON also blocks -------------------------------
: >"$calls"
printf 'invalid\n' >"$MOCK_MODE"
CANDIDATE_SNAPSHOT_ID=""
capture_candidate >/dev/null
set +e
( enforce_preflight_gate ) >"$tmp/invalid.out" 2>&1
rc=$?
set -e
[[ "$rc" -ne 0 ]] || fail_test "invalid preflight JSON exited 0"
pass "invalid preflight JSON blocks publication"

# ---- 3. waived failure passes and the waiver is forwarded/recorded --------
: >"$calls"
printf 'waived\n' >"$MOCK_MODE"
PREFLIGHT_WAIVE="6"
PREFLIGHT_WAIVE_REASON="generic hostname policy not applicable to this test"
CANDIDATE_SNAPSHOT_ID=""
capture_candidate >/dev/null
( enforce_preflight_gate ) >"$tmp/waived.out" 2>&1 || { cat "$tmp/waived.out" >&2; fail_test "waived preflight did not pass"; }
grep -q "preflight target=01a1a83e-a6a2-7261-905a-8bb6a4b463cf alias=preloop-x86-github24-gate-test waive=6 reason=generic hostname policy not applicable to this test" "$calls" \
    || fail_test "waiver was not forwarded to run-preflight.sh"
jq -e '.waivers[0].items == [6] and .waivers[0].reason == "generic hostname policy not applicable to this test"' \
    "$PREFLIGHT_OUTPUT" >/dev/null || fail_test "waiver was not recorded in the preflight JSON"
if grep -q "deleted 01a1a83e-a6a2-7261-905a-8bb6a4b463cf" "$calls"; then
    fail_test "waived candidate was deleted"
fi
pass "waived failure passes, is forwarded, and is recorded"

# ---- 4. passing preflight continues --------------------------------------
: >"$calls"
printf 'pass\n' >"$MOCK_MODE"
PREFLIGHT_WAIVE=""
PREFLIGHT_WAIVE_REASON=""
CANDIDATE_SNAPSHOT_ID=""
capture_candidate >/dev/null
( enforce_preflight_gate && printf 'would-start-candidate\n' ) >"$tmp/pass.out" 2>&1 \
    || fail_test "passing preflight did not continue"
grep -q "would-start-candidate" "$tmp/pass.out" || fail_test "gate did not return control"
if grep -q "deleted " "$calls"; then fail_test "passing candidate was deleted"; fi
pass "passing preflight publishes (gate returns control)"

# ---- 5. --skip-preflight requires the acknowledgement ---------------------
set +e
( SKIP_PREFLIGHT=1; I_KNOW_UNCHECKED=0; validate_preflight_options ) >"$tmp/skip1.out" 2>&1
rc=$?
set -e
[[ "$rc" -ne 0 ]] || fail_test "--skip-preflight without acknowledgement was accepted"
grep -q -- '--i-know-this-publishes-an-unchecked-golden' "$tmp/skip1.out" \
    || fail_test "skip refusal message missing"
pass "--skip-preflight without acknowledgement is refused"

SKIP_PREFLIGHT=1
I_KNOW_UNCHECKED=1
validate_preflight_options
enforce_preflight_gate
jq -e '.gate.status == "skipped"' <<<"$PREFLIGHT_RESULT" >/dev/null || fail_test "skipped preflight result was not recorded"
pass "--skip-preflight with acknowledgement is recorded and continues"

# ---- 6. waive without a reason is refused --------------------------------
SKIP_PREFLIGHT=0
set +e
( PREFLIGHT_WAIVE=19; PREFLIGHT_WAIVE_REASON=""; validate_preflight_options ) >"$tmp/waive.out" 2>&1
rc=$?
set -e
[[ "$rc" -ne 0 ]] || fail_test "--preflight-waive without a reason was accepted"
pass "--preflight-waive requires a recorded reason"

# Item 19 is a hard gate: the shell refuses its waiver before any VM exists.
set +e
( PREFLIGHT_WAIVE=19; PREFLIGHT_WAIVE_REASON="docker parent policy"; validate_preflight_options ) \
    >"$tmp/waive19.out" 2>&1
rc=$?
set -e
[[ "$rc" -ne 0 ]] || fail_test "item 19 waiver was accepted by the bake"
grep -q 'protected items 1,2,3,4,5,16,19,20' "$tmp/waive19.out" \
    || fail_test "item 19 refusal message missing"
pass "item 19 waiver is refused (hard gate)"

# ---- 7. image scan hook: fail early, pass, and absent ---------------------
scan_fail="$tmp/scan-fail.sh"
printf '#!/bin/sh\nexit 1\n' >"$scan_fail"
chmod +x "$scan_fail"
set +e
( IMAGE_SCAN_SCRIPT="$scan_fail"; run_image_scan ) >"$tmp/scan-fail.out" 2>&1
rc=$?
set -e
[[ "$rc" -ne 0 ]] || fail_test "failing image scan did not abort the bake"
grep -q "image layer scan FAILED" "$tmp/scan-fail.out" || fail_test "image scan failure message missing"
pass "failing image layer scan aborts the bake early"

scan_pass="$tmp/scan-pass.sh"
printf '#!/bin/sh\necho "scan ok"\n' >"$scan_pass"
chmod +x "$scan_pass"
IMAGE_SCAN_SCRIPT="$scan_pass"
run_image_scan >/dev/null 2>&1 || fail_test "passing image scan did not pass"
[[ "$IMAGE_SCAN_STATUS" = pass ]] || fail_test "passing image scan status was $IMAGE_SCAN_STATUS"
pass "passing image layer scan is recorded"

IMAGE_SCAN_SCRIPT=""
run_image_scan >/dev/null 2>&1 || fail_test "absent image scan script did not return"
[[ "$IMAGE_SCAN_STATUS" = warn:* ]] || fail_test "absent image scan did not record a WARN"
pass "absent image layer scan script is recorded as a WARN"

# ---- 8. evidence publish hook: pass, fail+warn+retry, absent ---------------
EXPECTED_KERNEL="6.18.0-preloop2"
FIRECRACKER_VERSION="Firecracker v1.16.1"
EVIDENCE_RETRY_FILE="$tmp/evidence-retry.jsonl"
evidence_ok="$tmp/evidence-ok.sh"
cat >"$evidence_ok" <<'SH'
#!/bin/sh
printf 'evidence %s\n' "$*" >>"$AENV_CALLS"
exit 0
SH
chmod +x "$evidence_ok"
EVIDENCE_PUBLISH_SCRIPT="$evidence_ok"
run_evidence_publish >/dev/null 2>&1 || fail_test "evidence publish success returned nonzero"
[[ "$EVIDENCE_PUBLISH_STATUS" = pass ]] || fail_test "evidence publish status was $EVIDENCE_PUBLISH_STATUS"
grep -q -- '--digest example.invalid/runner@sha256:' "$calls" || fail_test "evidence digest arg missing"
grep -q -- '--alias preloop-x86-github24-gate-test' "$calls" || fail_test "evidence alias arg missing"
pass "evidence publish passes and forwards the documented args"

evidence_bad="$tmp/evidence-bad.sh"
cat >"$evidence_bad" <<'SH'
#!/bin/sh
exit 7
SH
chmod +x "$evidence_bad"
EVIDENCE_PUBLISH_SCRIPT="$evidence_bad"
run_evidence_publish >/dev/null 2>&1 || fail_test "evidence publish failure aborted the bake"
[[ "$EVIDENCE_PUBLISH_STATUS" = warn ]] || fail_test "evidence publish failure status was $EVIDENCE_PUBLISH_STATUS"
jq -e '.digest | startswith("example.invalid/runner@sha256:")' "$EVIDENCE_RETRY_FILE" >/dev/null \
    || fail_test "evidence retry record has no digest"
jq -e '.args | index("--alias") != null and index("preloop-x86-github24-gate-test") != null' "$EVIDENCE_RETRY_FILE" >/dev/null \
    || fail_test "evidence retry record has no documented args"
pass "failing evidence publish warns and appends a retry record"

EVIDENCE_PUBLISH_SCRIPT=""
run_evidence_publish >/dev/null 2>&1 || fail_test "absent evidence script returned nonzero"
[[ "$EVIDENCE_PUBLISH_STATUS" = skipped:* ]] || fail_test "absent evidence script status was $EVIDENCE_PUBLISH_STATUS"
pass "absent evidence publish script is skipped"

# ---- 9. preflight policy helpers (items 19/20) ----------------------------
python3 "$here/test-preflight-logic.py" >"$tmp/logic.out" 2>&1 \
    || { cat "$tmp/logic.out" >&2; fail_test "preflight policy helper tests failed"; }
pass "preflight policy helpers (item 19/20, CHECK aggregation)"

# ---- 10. guest-verify host-key check fails on ANY key ---------------------
mkdir -p "$tmp/ssh-empty" "$tmp/ssh-keys"
: >"$tmp/ssh-keys/ssh_host_ed25519_key"
sed -n '/^check_ssh_host_keys()/,/^}/p' "$repo/scripts/bake-cpane/guest-verify.sh" >"$tmp/hostkey.sh"
emit() { printf 'CHECK %s %s - %s\n' "$1" "$2" "$3"; }
. "$tmp/hostkey.sh"
out=$(SSH_HOST_DIR="$tmp/ssh-empty" check_ssh_host_keys)
case "$out" in *" PASS "*) ;; *) fail_test "empty ssh dir did not PASS: $out" ;; esac
out=$(SSH_HOST_DIR="$tmp/ssh-keys" check_ssh_host_keys)
case "$out" in *" FAIL "*) ;; *) fail_test "host key did not FAIL: $out" ;; esac
pass "guest-verify FAILs on any baked SSH host key regardless of mtime"

# The settle script guards the same condition before capture.
python3 - "$repo/scripts/bake-github-x86-golden.sh" >"$tmp/settle.sh" <<'PY'
import sys
from pathlib import Path
s = Path(sys.argv[1]).read_text()
start = s.index("cat <<'GUEST_SYSTEMD'\n") + len("cat <<'GUEST_SYSTEMD'\n")
end = s.index("\nGUEST_SYSTEMD\n}", start)
print(s[start:end])
PY
grep -q 'ssh_host_\* exists in the base clone at settle time' "$tmp/settle.sh" \
    || fail_test "settle script lost the early host-key guard"
bash -n "$tmp/settle.sh" || fail_test "settle script no longer parses"
pass "settle script fails early when host keys exist before capture"

# ---- 11. cleanup deletes failed candidate and builder ---------------------
: >"$calls"
CANDIDATE_ALIAS="preloop-x86-github24-gate-test"
CANDIDATE_SNAPSHOT_ID="01a1a83e-a6a2-7261-905a-8bb6a4b463cf"
BASE_SNAPSHOT="01a1a83e-0000-0000-0000-000000000001"
CANDIDATE_CLONE="01a1a83e-0000-0000-0000-000000000002"
BASE_CLONE="01a1a83e-0000-0000-0000-000000000003"
WORK_DIR="$tmp/cleanup-work"
CREDENTIALS_DIR=""
LOCK_DIR=""
mkdir -p "$WORK_DIR"
set +e
( false; cleanup ) >"$tmp/cleanup.out" 2>&1
rc=$?
set -e
[[ "$rc" -ne 0 ]] || fail_test "cleanup lost the failure status"
grep -q '^deleted 01a1a83e-a6a2-7261-905a-8bb6a4b463cf$' "$calls" \
    || fail_test "cleanup did not delete the failed candidate"
grep -q '^deleted 01a1a83e-0000-0000-0000-000000000001$' "$calls" \
    || fail_test "cleanup did not delete the failed builder"
pass "failure cleanup deletes candidate and builder"

: >"$calls"
CANDIDATE_SNAPSHOT_ID="01a1a83e-a6a2-7261-905a-8bb6a4b463cf"
BASE_SNAPSHOT="01a1a83e-0000-0000-0000-000000000001"
CANDIDATE_CLONE=""
BASE_CLONE=""
WORK_DIR="$tmp/cleanup-work-ok"
CREDENTIALS_DIR=""
LOCK_DIR=""
mkdir -p "$WORK_DIR"
( true; cleanup ) >/dev/null 2>&1 || true
if grep -q '^deleted ' "$calls"; then fail_test "success cleanup deleted a published candidate"; fi
pass "success cleanup keeps the candidate"

# ---- 12. stream floor and secret-scan hardening ---------------------------
set +e
( PREFLIGHT_STREAM_BYTES=4096 "$here/stream-overlap.sh" "$tmp/stream-floor" tag a b ) \
    >"$tmp/stream-floor.out" 2>&1
rc=$?
set -e
[[ "$rc" -ne 0 ]] || fail_test "a 4 KiB stream window was accepted"
grep -q 'below the 32 MiB floor' "$tmp/stream-floor.out" \
    || fail_test "stream floor message missing"
pass "stream window below the 32 MiB floor is refused"

grep -q 'grep -rlaE' "$repo/scripts/bake-cpane/preflight/preflight-guest.sh" \
    || fail_test "journal/token scan is not binary-safe"
grep -q '_scan_failed' "$repo/scripts/bake-cpane/preflight/preflight-guest.sh" \
    || fail_test "secret scan has no timeout/error failure path"
grep -q 'PREFLIGHT_END' "$repo/scripts/bake-cpane/preflight/preflight-guest.sh" \
    || fail_test "guest sentinel missing"
pass "secret scans fail closed and the guest sentinel is present"

if grep -q 'AENV_GITHUB_X86_PREFLIGHT_WAIVE\|AENV_GITHUB_X86_SKIP_PREFLIGHT' \
    "$repo/scripts/bake-github-x86-golden.sh"; then
    fail_test "waiver/skip is still configurable from the environment"
fi
pass "waiver and skip are CLI-only"

# item 21 is waivable only while clone_reseal is not active. The bake accepts
# the flag here; run_preflight refuses it at finish() once clone_reseal is
# active (tested by test-preflight-logic.py).
set +e
( PREFLIGHT_WAIVE=21; PREFLIGHT_WAIVE_REASON="clone_reseal not active"; validate_preflight_options ) \
    >"$tmp/waive21.out" 2>&1
rc=$?
set -e
[[ "$rc" -eq 0 ]] || fail_test "item 21 waiver was rejected while clone_reseal is absent"
pass "item 21 waiver is accepted only while clone_reseal is absent"


# ---- 13. retirement is post-gate, non-blocking and recorded --------------
fake_retire="$tmp/retire"
cat >"$fake_retire" <<'SH'
#!/usr/bin/env bash
set -Eeuo pipefail
out=''
all="$*"
while (($#)); do
    case "$1" in
        --manifest-out) out="$2"; shift 2 ;;
        *) shift ;;
    esac
done
printf 'retire %s\n' "$all" >>"$AENV_CALLS"
printf '{"status":"ok","planned":[],"deleted":[],"bytesFreed":0}\n' >"$out"
exit "${RETIRE_FAKE_RC:-0}"
SH
chmod +x "$fake_retire"
RETIRE_SCRIPT="$fake_retire"
RETIREMENT_OUTPUT="$tmp/retirement.json"
RETIRE_KEEP=2
PROTECTED_ALIASES="protected-a"
BUILDER_PACK_ALIAS="agentenv-github-x86-1-2-builder-pack-abc"
REPOSITORY_CONFIG="$config"
CANDIDATE_ALIAS="preloop-x86-github24-gate-test"
WORK_DIR="$tmp/retire-work"; mkdir -p "$WORK_DIR"
: >"$calls"
run_retirement >/dev/null
[[ "$RETIREMENT_STATUS" == ok ]] || fail_test "retirement status was not recorded as ok"
grep -q -- '--apply' "$calls" || fail_test "retirement did not run with --apply"
grep -q -- '--i-understand' "$calls" || fail_test "retirement did not acknowledge --apply"
grep -q -- '--keep 2' "$calls" || fail_test "retirement keep was not forwarded"
grep -q -- '--protected-aliases protected-a' "$calls" || fail_test "protected aliases were not forwarded"
grep -q -- '--builder-pack agentenv-github-x86-1-2-builder-pack-abc' "$calls" || fail_test "builder pack was not forwarded"
pass "post-gate retirement runs with --apply and records the manifest"

: >"$calls"
export RETIRE_FAKE_RC=1
run_retirement >/dev/null
[[ "$RETIREMENT_STATUS" == warn ]] || fail_test "retirement failure was not recorded as warn"
pass "retirement failure is a warning, not a bake failure"

unset RETIRE_FAKE_RC
RETIRE_SCRIPT="$tmp/retire-does-not-exist"
RETIREMENT_STATUS='not-run'
run_retirement >/dev/null
[[ "$RETIREMENT_STATUS" == skipped* ]] || fail_test "missing retirement script was not skipped"
pass "missing retirement script is skipped with a warning"

printf '1..%d\n' "$tests"
