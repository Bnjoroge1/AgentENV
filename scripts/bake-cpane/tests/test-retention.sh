#!/usr/bin/env bash
# test-retention.sh - fake-repository tests for golden retirement and layer prune.
set -Eeuo pipefail
IFS=$'\n\t'
here="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd -- "$here/../../.." && pwd)"
tmp="$(mktemp -d "${TMPDIR:-/tmp}/aenv-retention-test.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT
tests=0
pass() { tests=$((tests + 1)); printf 'ok %d - %s\n' "$tests" "$1"; }
fail_test() { printf 'not ok %d - %s\n' "$((tests + 1))" "$1" >&2; exit 1; }

fake_aenv="$tmp/aenv"
cat >"$fake_aenv" <<'SH'
#!/usr/bin/env bash
set -Eeuo pipefail
printf 'aenv %s\n' "$*" >>"$FAKE_CALLS"
case "$1 $2" in
    "ls --output") cat "$FAKE_LS" ;;
    "template delete")
        printf '%s\n' "$3" >>"$FAKE_DELETES"
        if grep -qxF "$3" "$FAKE_FAIL" 2>/dev/null; then exit 1; fi
        ;;
esac
SH
chmod +x "$fake_aenv"
: >"$tmp/calls"; : >"$tmp/deletes"; : >"$tmp/fail"
printf '[]\n' >"$tmp/ls-empty"
printf '[{"sandboxID":"s1","alias":"preloop-x86-github24-parity-618-20261102"}]\n' >"$tmp/ls-inuse"
printf '[{"sandboxID":"s2","alias":"preloop-x86-github24-parity-618-20261102","state":"paused"}]\n' >"$tmp/ls-paused"
export FAKE_CALLS="$tmp/calls" FAKE_DELETES="$tmp/deletes" FAKE_FAIL="$tmp/fail"
export FAKE_LS="$tmp/ls-empty"

python3 - "$tmp/inventory.json" <<'PY'
import json,sys
ids=["r-new","r-old1","r-old2","r-prot","r-bad","r-22","r-legacy","r-legacy2","r-unknown","r-template"]
aliases=[
 ("preloop-x86-github24-parity-618-20261104","r-new"),
 ("preloop-x86-github24-parity-618-20261103","r-old1"),
 ("preloop-x86-github24-parity-618-20261102","r-old2"),
 ("preloop-x86-github24-parity-618-20261101g","r-prot"),
 ("preloop-x86-github24-badname","r-bad"),
 ("preloop-x86-github22-parity-618-20261103","r-22"),
 ("agentenv-github-x86-1-2-builder-pack-abc","r-legacy"),
 ("agentenv-github-x86-1-2-builder-pack-def","r-legacy2"),
 ("mainsnap-x","r-unknown"),
 ("preloop-x86-github24-parity-618-20261100","r-template"),
]
records=[]
for i in ids:
 source={"Template":{"build":{"status":"ready"}}} if i=="r-template" else {"Sandbox":{"source_sandbox_id":"s"}}
 records.append({"id":i,"key":f"catalog/records/{i}.json","size":100,"body":{"id":i,"source":source}})
layers=[{"key":f"managed-layers/sha256:{n}","digest":f"sha256:{n}","size":size} for n,size in [("a",1000),("b",2000),("c",3000),("d",4000),("e",5000),("f",6000),("orphan",7000)]]
record_layers={"r-new":["sha256:a"],"r-old1":["sha256:a","sha256:b"],"r-old2":["sha256:b","sha256:c"],"r-prot":["sha256:d"],"r-22":["sha256:e"],"r-legacy":["sha256:c"],"r-legacy2":["sha256:c"],"r-template":["sha256:f"],"r-unknown":[],"r-bad":[]}
artifacts=[{"snapshotId":i,"prefix":f"artifacts/{i}","count":1,"bytes":100} for i in ids]
inv={"aliases":[{"name":n,"key":f"catalog/aliases/{n}.json","size":38,"snapshotId":i} for n,i in aliases],"records":records,"recordLayers":record_layers,"layers":layers,"artifacts":artifacts,"aliasesMissingRecords":[]}
json.dump(inv,open(sys.argv[1],"w"),indent=2)
PY

retire="$root/scripts/bake-cpane/retire-old-goldens.sh"
prune="$root/scripts/bake-cpane/prune-orphan-layers.sh"
base=(--series 24 --published preloop-x86-github24-parity-618-20261104 --inventory "$tmp/inventory.json" --aenv "$fake_aenv" --i-understand)

# 1 dry-run keep 1
: >"$tmp/calls"; : >"$tmp/deletes"
"$retire" "${base[@]}" --keep 1 --manifest-out "$tmp/dry.json" >/dev/null
[[ ! -s "$tmp/deletes" ]] || fail_test "dry-run deleted aliases"
jq -e '[.planned[].alias] | sort == ["preloop-x86-github24-parity-618-20261102","preloop-x86-github24-parity-618-20261103"]' "$tmp/dry.json" >/dev/null \
    || fail_test "keep-1 plan is not the two older aliases"
jq -e '.unknown[0].alias == "mainsnap-x"' "$tmp/dry.json" >/dev/null || fail_test "unknown alias not classified"
jq -e '.otherSeries[0].alias == "preloop-x86-github22-parity-618-20261103"' "$tmp/dry.json" >/dev/null || fail_test "other series not classified"
jq -e '.kept[] | select(.alias == "preloop-x86-github24-parity-618-20261101g")' "$tmp/dry.json" >/dev/null || fail_test "protected alias not kept"
jq -e '.skipped[] | select(.alias == "preloop-x86-github24-badname")' "$tmp/dry.json" >/dev/null || fail_test "unparseable name not skipped"
jq -e '.refused[] | select(.alias == "preloop-x86-github24-parity-618-20261100")' "$tmp/dry.json" >/dev/null || fail_test "non-golden template not refused"
pass "dry-run keep-1 plans only the older family aliases"

# 1b --apply is refused without the explicit acknowledgement
: >"$tmp/deletes"
set +e
"$retire" --series 24 --published preloop-x86-github24-parity-618-20261104 \
    --inventory "$tmp/inventory.json" --aenv "$fake_aenv" --keep 1 --apply \
    --manifest-out "$tmp/noack.json" >/dev/null 2>&1
rc=$?
set -e
[[ "$rc" -ne 0 ]] || fail_test "retire --apply ran without --i-understand"
[[ ! -s "$tmp/deletes" ]] || fail_test "retire deleted aliases without acknowledgement"
pass "retire --apply requires --i-understand"

# 2 apply keep 1
: >"$tmp/calls"; : >"$tmp/deletes"
"$retire" "${base[@]}" --keep 1 --apply --manifest-out "$tmp/apply.json" >/dev/null
grep -qx 'preloop-x86-github24-parity-618-20261103' "$tmp/deletes" || fail_test "old1 not deleted"
grep -qx 'preloop-x86-github24-parity-618-20261102' "$tmp/deletes" || fail_test "old2 not deleted"
if grep -qx 'preloop-x86-github24-parity-618-20261101g' "$tmp/deletes"; then fail_test "protected alias deleted"; fi
jq -e '(.deleted | length) == 2 and (.failures | length) == 0' "$tmp/apply.json" >/dev/null || fail_test "apply manifest wrong"
pass "apply keep-1 deletes the two older aliases and nothing else"

# 3 keep 2 keeps the newest older alias
: >"$tmp/deletes"
"$retire" "${base[@]}" --keep 2 --apply --manifest-out "$tmp/keep2.json" >/dev/null
if grep -qx 'preloop-x86-github24-parity-618-20261103' "$tmp/deletes"; then fail_test "keep-2 deleted the newest older alias"; fi
grep -qx 'preloop-x86-github24-parity-618-20261102' "$tmp/deletes" || fail_test "keep-2 did not delete the older alias"
pass "keep-2 preserves one rollback slot"

# 4 in-use alias refused
: >"$tmp/deletes"; export FAKE_LS="$tmp/ls-inuse"
"$retire" "${base[@]}" --keep 1 --apply --manifest-out "$tmp/inuse.json" >/dev/null
if grep -qx 'preloop-x86-github24-parity-618-20261102' "$tmp/deletes"; then fail_test "in-use alias deleted"; fi
jq -e '.refused[] | select(.alias == "preloop-x86-github24-parity-618-20261102" and .reason == "sandbox-in-use")' "$tmp/inuse.json" >/dev/null \
    || fail_test "in-use refusal not recorded"
pass "alias with a running sandbox is refused"

# 4b paused sandboxes are listed by `aenv ls` and refused too
: >"$tmp/deletes"; export FAKE_LS="$tmp/ls-paused"
"$retire" "${base[@]}" --keep 1 --apply --manifest-out "$tmp/paused.json" >/dev/null
if grep -qx 'preloop-x86-github24-parity-618-20261102' "$tmp/deletes"; then
    fail_test "an alias with a paused sandbox was deleted"
fi
jq -e '.refused[] | select(.alias == "preloop-x86-github24-parity-618-20261102" and .reason == "sandbox-in-use")' \
    "$tmp/paused.json" >/dev/null || fail_test "paused-sandbox refusal not recorded"
jq -e '.sandboxStates == ["paused"]' "$tmp/paused.json" >/dev/null \
    || fail_test "manifest did not record the paused sandbox state"
pass "alias with a paused sandbox is refused and the state is recorded"
export FAKE_LS="$tmp/ls-empty"

# 5 partial failure recorded
: >"$tmp/deletes"; printf '%s\n' 'preloop-x86-github24-parity-618-20261103' >"$tmp/fail"
set +e
"$retire" "${base[@]}" --keep 1 --apply --manifest-out "$tmp/partial.json" >/dev/null
rc=$?
set -e
[[ "$rc" -ne 0 ]] || fail_test "partial failure returned success"
jq -e '.failures | length == 1' "$tmp/partial.json" >/dev/null || fail_test "partial failure not recorded"
grep -qx 'preloop-x86-github24-parity-618-20261102' "$tmp/deletes" || fail_test "partial failure aborted later deletes"
: >"$tmp/fail"
pass "partial failure is recorded and does not abort the rest"

# 6 legacy artifacts require the explicit flag
: >"$tmp/deletes"
"$retire" "${base[@]}" --keep 1 --apply --manifest-out "$tmp/legacy-no.json" >/dev/null
if grep -qx 'agentenv-github-x86-1-2-builder-pack-abc' "$tmp/deletes"; then fail_test "legacy artifact deleted without flag"; fi
"$retire" "${base[@]}" --keep 1 --include-legacy-bake-artifacts --apply --manifest-out "$tmp/legacy-yes.json" >/dev/null
grep -qx 'agentenv-github-x86-1-2-builder-pack-abc' "$tmp/deletes" || fail_test "legacy artifact not deleted with flag"
if grep -qx 'mainsnap-x' "$tmp/deletes"; then fail_test "unknown alias deleted"; fi
pass "legacy bake artifacts need the explicit flag; unknown names never delete"

# 7 builder-pack deletion targets only the exact name from the bake
: >"$tmp/deletes"
"$retire" "${base[@]}" --keep 1 --builder-pack agentenv-github-x86-1-2-builder-pack-abc \
    --apply --manifest-out "$tmp/builder-pack.json" >/dev/null
grep -qx 'agentenv-github-x86-1-2-builder-pack-abc' "$tmp/deletes" \
    || fail_test "exact builder pack was not deleted"
if grep -qx 'agentenv-github-x86-1-2-builder-pack-def' "$tmp/deletes"; then
    fail_test "a different builder pack was deleted"
fi
if grep -qx 'preloop-x86-github24-parity-618-20261101g' "$tmp/deletes"; then
    fail_test "protected alias deleted with builder pack"
fi
if grep -qx 'mainsnap-x' "$tmp/deletes"; then
    fail_test "foreign alias deleted with builder pack"
fi
jq -e '.planned[] | select(.alias == "agentenv-github-x86-1-2-builder-pack-abc" and .reason == "builder-pack")' \
    "$tmp/builder-pack.json" >/dev/null || fail_test "builder pack not recorded as builder-pack"
pass "builder-pack deletion only targets the exact name from the bake"

# 8 prune dry-run
"$prune" --inventory "$tmp/inventory.json" --manifest-out "$tmp/prune.json" >/dev/null
jq -e '.orphanCount == 1 and .orphanBytes == 7000' "$tmp/prune.json" >/dev/null || fail_test "orphan calculation wrong"
pass "prune reports the one unreferenced layer"

# 9 prune refuses while a live bake holds an exclusive lock
lock="$tmp/bake.lock"
python3 - "$lock" <<'PY' &
import fcntl, sys, time
handle = open(sys.argv[1], "w")
fcntl.flock(handle, fcntl.LOCK_EX)
time.sleep(30)
PY
holder=$!
sleep 0.5
set +e
"$prune" --inventory "$tmp/inventory.json" --lock-file "$lock" >"$tmp/prune-lock.json" 2>&1
rc=$?
set -e
kill "$holder" 2>/dev/null || true
wait "$holder" 2>/dev/null || true
[[ "$rc" -ne 0 ]] || fail_test "prune ignored a live bake lock"
grep -q 'bake-in-progress' "$tmp/prune-lock.json" || fail_test "prune live-lock refusal missing"
pass "prune refuses while a live bake lock is held"

# A leftover lock file with no holder is stale and must not block prune.
: >"$tmp/stale.lock"
"$prune" --inventory "$tmp/inventory.json" --lock-file "$tmp/stale.lock" >/dev/null \
    || fail_test "prune treated a stale lock file as a live bake"
pass "prune ignores a stale lock file"

# 10 prune refuses an unparsable record
jq '.records[0].parseError="bad"' "$tmp/inventory.json" >"$tmp/bad-inventory.json"
set +e
"$prune" --inventory "$tmp/bad-inventory.json" >/dev/null
rc=$?
set -e
[[ "$rc" -ne 0 ]] || fail_test "prune accepted an unparsable record"
pass "prune refuses on an unparsable record"

# 10b a null body is unparsable, not an empty reference set
jq '.records[0].body=null' "$tmp/inventory.json" >"$tmp/null-body.json"
set +e
"$prune" --inventory "$tmp/null-body.json" >"$tmp/null-body.out" 2>&1
rc=$?
set -e
[[ "$rc" -ne 0 ]] || fail_test "prune accepted a null record body"
grep -q 'unparsable-record' "$tmp/null-body.out" || fail_test "null-body refusal missing"
pass "prune refuses a null record body"

# 10c an alias pointing at a missing record is a hard refusal
jq '.aliasesMissingRecords=["ghost"]' "$tmp/inventory.json" >"$tmp/missing-record.json"
set +e
"$prune" --inventory "$tmp/missing-record.json" >"$tmp/missing-record.out" 2>&1
rc=$?
set -e
[[ "$rc" -ne 0 ]] || fail_test "prune accepted aliasesMissingRecords"
grep -q 'aliases-missing-records' "$tmp/missing-record.out" || fail_test "missing-record refusal missing"
pass "prune refuses an alias whose record is missing"

# 10d a record missing from recordLayers cannot be proven unreferenced
jq 'del(.recordLayers["r-new"])' "$tmp/inventory.json" >"$tmp/unmapped.json"
set +e
"$prune" --inventory "$tmp/unmapped.json" >"$tmp/unmapped.out" 2>&1
rc=$?
set -e
[[ "$rc" -ne 0 ]] || fail_test "prune accepted a record outside the layer map"
grep -q 'records-without-layer-map' "$tmp/unmapped.out" || fail_test "unmapped-record refusal missing"
pass "prune refuses a record outside recordLayers"

printf '1..%d\n' "$tests"
