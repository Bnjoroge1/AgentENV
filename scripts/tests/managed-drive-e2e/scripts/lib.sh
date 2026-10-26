#!/usr/bin/env bash
# Shared library for the managed-drive real-E2E harness.
#
# This harness is intentionally standalone (no cargo test, no mock backend,
# no shared aenv/preloop service). It drives the real HTTP API and a real
# Firecracker guest, and keeps every generated resource under
# $E2E_ROOT/state/$RUN_ID[-profile]. Cleanup only removes resources named in
# this run's ownership inventory.
set -Eeuo pipefail
IFS=$'\n\t'

E2E_ROOT="${E2E_ROOT:-$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)}"
# The container has no udev: let libdevmapper create /dev/mapper nodes itself
# so thin/cryptsetup can open the devices the engine maps.
export DM_DISABLE_UDEV=1
RUN_ID="${RUN_ID:-$(date -u +%Y%m%dT%H%M%SZ)-$$}"
PROFILE="${DRIVE_E2E_PROFILE:-main}"
SAFE_PROFILE="${PROFILE//[^[:alnum:]]/}"
STATE_ROOT="${DRIVE_E2E_STATE_ROOT:-$E2E_ROOT/state}"
EVIDENCE_ROOT="${DRIVE_E2E_EVIDENCE_ROOT:-$E2E_ROOT/evidence}"
EVIDENCE_DIR="$EVIDENCE_ROOT/$RUN_ID"
PROFILE_STATE="$STATE_ROOT/$RUN_ID-$SAFE_PROFILE"
STATE="$PROFILE_STATE"
case "$SAFE_PROFILE" in
  s10)  API_PORT="${DRIVE_E2E_API_PORT:-${DRIVE_E2E_S10_API_PORT:-18081}}" ;;
  s10a) API_PORT="${DRIVE_E2E_API_PORT:-${DRIVE_E2E_S10A_API_PORT:-18082}}" ;;
  s10b) API_PORT="${DRIVE_E2E_API_PORT:-${DRIVE_E2E_S10B_API_PORT:-18083}}" ;;
  *)    API_PORT="${DRIVE_E2E_API_PORT:-18080}" ;;
esac
API_BASE="http://127.0.0.1:$API_PORT"
REGISTRY_PORT="${DRIVE_E2E_REGISTRY_PORT:-5000}"
REGISTRY_BASE="http://127.0.0.1:$REGISTRY_PORT"
BASE_IMAGE="${DRIVE_E2E_BASE_IMAGE:-127.0.0.1:${REGISTRY_PORT}/library/ubuntu:24.04}"
SERVER_BIN="${DRIVE_E2E_SERVER_BIN:-/build/debug/server}"
AENV_BIN="${DRIVE_E2E_AENV_BIN:-/build/debug/aenv}"
UBLK_DAEMON_BIN="${DRIVE_E2E_UBLK_DAEMON:-/build/debug/uvm-ublk-daemon}"
DEPS_PATH="${DRIVE_E2E_DEPS:-$E2E_ROOT/state/deps}"
REGISTRY_BIN="${DRIVE_E2E_REGISTRY_BIN:-$E2E_ROOT/bin-prebuilt/registry}"
REGCTL="${DRIVE_E2E_REGCTL:-$DEPS_PATH/regctl/v0.11.5/regctl}"
REGISTRY_DATA="$STATE/registry/data"
REGISTRY_CONFIG="$STATE/registry/config.yml"
REGISTRY_PIDFILE="$STATE/registry/registry.pid"
SEED_TAR="${DRIVE_E2E_SEED_TAR:-$E2E_ROOT/state/seed/ubuntu-24.04-docker.tar}"
SEED_OCI="${DRIVE_E2E_SEED_OCI:-$E2E_ROOT/state/seed/oci}"
REGCTL_CONFIG="${DRIVE_E2E_REGCTL_CONFIG:-$STATE_ROOT/$RUN_ID-main/regctl/config.json}"
SERVER_PIDFILE="$STATE/server.pid"
SERVER_LOG="$STATE/logs/server.log"
POOL="${DRIVE_E2E_POOL:-aenv-e2e-$(printf '%s' "$RUN_ID$SAFE_PROFILE" | tr -cd '[:alnum:]' | cut -c1-40)}"
POOL_UUID="${DRIVE_E2E_POOL_UUID:-e2e-$(printf '%s' "$POOL" | tr -cd '[:alnum:]_.+-' | cut -c1-110)}"
POOL_DATA_MB="${DRIVE_E2E_POOL_DATA_MB:-4096}"
POOL_META_MB="${DRIVE_E2E_POOL_META_MB:-64}"
MAX_DRIVES="${DRIVE_E2E_MAX_DRIVES:-32}"
MAX_DRIVES_PER_SANDBOX="${DRIVE_E2E_MAX_DRIVES_PER_SANDBOX:-3}"
MAX_SIZE_MB="${DRIVE_E2E_MAX_SIZE_MB:-2048}"
MAX_TOTAL_SIZE_MB="${DRIVE_E2E_MAX_TOTAL_SIZE_MB:-16384}"
DATA_LIMIT_PERCENT="${DRIVE_E2E_DATA_LIMIT_PERCENT:-90}"
META_LIMIT_PERCENT="${DRIVE_E2E_META_LIMIT_PERCENT:-80}"
# Admission projects `used + metadata_reserve_blocks`, so the raw percentage
# stops below the limit by design.
META_RESERVE_BLOCKS="${DRIVE_E2E_META_RESERVE_BLOCKS:-16}"
# Test-only LUKS KDF cost. A real header is still LUKS2 + AES-XTS; only the
# Argon2id calibration is lowered, because formatting ~200 volumes at the
# production cost dominated the matrix runtime.
LUKS_ITER_TIME_MS="${DRIVE_E2E_LUKS_ITER_TIME_MS:-50}"
MIN_FREE_BYTES="${DRIVE_E2E_MIN_FREE_BYTES:-1073741824}"
HTTP_TIMEOUT="${DRIVE_E2E_HTTP_TIMEOUT:-90}"
GUEST_TIMEOUT="${DRIVE_E2E_GUEST_TIMEOUT:-180}"
START_TIMEOUT="${DRIVE_E2E_START_TIMEOUT:-180}"
SCENARIO_TIMEOUT="${DRIVE_E2E_SCENARIO_TIMEOUT:-600}"
KEEP_STATE="${DRIVE_E2E_KEEP_STATE:-0}"

export RUN_ID PROFILE E2E_ROOT STATE_ROOT EVIDENCE_ROOT

SCENARIO="${SCENARIO:-}"
SCENARIO_EVIDENCE=""
ASSERTIONS=0
FAILURES=0
ASSERTION_LOG=""
FAILURE_LOG=""
API_COUNTER=0
TMP_BODY=""
LAST_HTTP_BODY=""
LAST_HTTP_CODE=""

mkdir -p "$STATE"/{logs,tmp,registry,regctl,cli,cli-home,run,pool} \
         "$EVIDENCE_DIR"/{scenarios,api,host,guest,logs}
chmod 700 "$STATE" "$STATE"/{logs,tmp,registry,cli,cli-home,run,pool} 2>/dev/null || true
TMP_BODY="$STATE/tmp/http-body.$$"
: > "$TMP_BODY"
chmod 600 "$TMP_BODY"

umask 077

log() {
  local line
  line="$(date -u +%FT%TZ) [${SCENARIO:-setup}] $*"
  printf '%s\n' "$line" >&2
  if [[ -n "${SCENARIO_EVIDENCE:-}" ]]; then
    printf '%s\n' "$line" >> "$SCENARIO_EVIDENCE/commands.log"
  fi
  printf '%s\n' "$line" >> "$STATE/logs/harness.log"
}

die() {
  local message=$1
  log "FATAL: $message"
  printf '%s\n' "$message" >> "$STATE/logs/fatal.log"
  exit 1
}

prereq_missing() {
  local message=$1
  log "PREREQUISITE MISSING: $message"
  mkdir -p "$EVIDENCE_DIR"
  printf '%s\n' "$message" >> "$EVIDENCE_DIR/prereq-missing.txt"
  exit 78
}

need_cmd() {
  command -v "$1" >/dev/null 2>&1 || prereq_missing "required command '$1' is missing from PATH"
}

need_file() {
  [[ -f "$1" ]] || prereq_missing "required file is missing: $1"
  [[ -x "$1" ]] || prereq_missing "required file is not executable: $1"
}

devtmpfs_mounted() {
  local fstype
  while IFS= read -r fstype; do
    [[ "$fstype" == "devtmpfs" ]] && return 0
  done < <(findmnt -rn -T /dev -o FSTYPE 2>/dev/null || true)
  return 1
}

require_devtmpfs() {
  devtmpfs_mounted || die "safe ublk device discovery requires devtmpfs mounted at /dev; run scripts/preflight.sh first"
}

random_urlsafe() {
  local n=${1:-32}
  head -c "$n" /dev/urandom | od -An -tx1 | tr -d ' \n'
}

init_run_secrets() {
  local key_file="$STATE/api.key"
  if [[ -f "$key_file" ]]; then
    API_KEY="$(cat "$key_file")"
  else
    API_KEY="e2e_$(random_urlsafe 24)"
    printf '%s\n' "$API_KEY" > "$key_file"
    chmod 600 "$key_file"
  fi
  export API_KEY
  mkdir -p "$STATE/cli/aenv" "$STATE/cli-home/.config/aenv"
  printf 'url = "%s"\napi_key = "%s"\n' "$API_BASE" "$API_KEY" \
    > "$STATE/cli/aenv/credentials"
  printf 'url = "%s"\napi_key = "%s"\n' "$API_BASE" "$API_KEY" \
    > "$STATE/cli-home/.config/aenv/credentials"
  chmod 700 "$STATE/cli/aenv" "$STATE/cli-home/.config/aenv"
  chmod 600 "$STATE/cli/aenv/credentials" "$STATE/cli-home/.config/aenv/credentials"
}

# ---------------------------------------------------------------- assertions

scenario_begin() {
  SCENARIO="$1"
  SCENARIO_EVIDENCE="$EVIDENCE_DIR/scenarios/$SCENARIO"
  mkdir -p "$SCENARIO_EVIDENCE"/{api,guest,host}
  ASSERTIONS=0
  FAILURES=0
  ASSERTION_LOG="$SCENARIO_EVIDENCE/assertions.log"
  FAILURE_LOG="$SCENARIO_EVIDENCE/failures.log"
  : > "$ASSERTION_LOG"
  : > "$FAILURE_LOG"
  : > "$SCENARIO_EVIDENCE/commands.log"
  jq -n \
    --arg scenario "$SCENARIO" --arg run "$RUN_ID" --arg profile "$PROFILE" \
    --arg started "$(date -u +%FT%TZ)" \
    '{scenario:$scenario,runID:$run,profile:$profile,startedAt:$started,status:"running",
      assertions:[],failures:[]}' > "$SCENARIO_EVIDENCE/result.json"
  log "scenario start"
}

_ok() {
  ASSERTIONS=$((ASSERTIONS + 1))
  printf 'PASS %s\n' "$1" >> "${ASSERTION_LOG:-/dev/stdout}"
  log "PASS $1"
}

fail_assert() {
  local message=$1
  FAILURES=$((FAILURES + 1))
  # Setup runs before `scenario_begin`, so the per-scenario logs may not exist
  # yet; keep the failure visible instead of failing on an empty redirect.
  printf 'FAIL %s\n' "$message" >> "${FAILURE_LOG:-/dev/stderr}"
  log "FAIL $message"
  return 1
}

scenario_finish() {
  local status=$1
  local requested_status="${2:-}"
  [[ -n "$SCENARIO_EVIDENCE" ]] || return 0
  [[ -f "$SCENARIO_EVIDENCE/result.json" ]] || return 0
  if [[ "$status" != "passed" && "$requested_status" == "passed" ]]; then
    status="failed"
  fi
  if (( FAILURES > 0 )); then status="failed"; fi
  local assertions_json failures_json
  assertions_json=$(jq -R -s 'split("\n") | map(select(length>0))' "$ASSERTION_LOG" 2>/dev/null || printf '[]')
  failures_json=$(jq -R -s 'split("\n") | map(select(length>0))' "$FAILURE_LOG" 2>/dev/null || printf '[]')
  jq -n \
    --arg scenario "$SCENARIO" --arg run "$RUN_ID" --arg profile "$PROFILE" \
    --arg status "$status" --arg finished "$(date -u +%FT%TZ)" \
    --argjson assertions "$assertions_json" --argjson failures "$failures_json" \
    '{scenario:$scenario,runID:$run,profile:$profile,finishedAt:$finished,status:$status,
      assertionCount:($assertions|length),failureCount:($failures|length),
      assertions:$assertions,failures:$failures}' > "$SCENARIO_EVIDENCE/result.json"
  log "scenario finish status=$status assertions=$ASSERTIONS failures=$FAILURES"
}

on_scenario_exit() {
  local rc=$?
  if [[ -n "$SCENARIO_EVIDENCE" && -f "$SCENARIO_EVIDENCE/result.json" ]]; then
    local status
    status=$(jq -r '.status // "running"' "$SCENARIO_EVIDENCE/result.json" 2>/dev/null || echo running)
    if [[ "$status" == "running" ]]; then
      scenario_finish "$([[ $rc -eq 0 ]] && echo passed || echo failed)" "$([[ $rc -eq 0 ]] && echo passed || echo failed)"
    fi
  fi
  return $rc
}

assert_eq() {
  local actual=$1 expected=$2 description=$3
  if [[ "$actual" == "$expected" ]]; then _ok "$description"; else fail_assert "$description (expected '$expected', got '$actual')"; fi
}

assert_ne() {
  local actual=$1 unexpected=$2 description=$3
  if [[ "$actual" != "$unexpected" ]]; then _ok "$description"; else fail_assert "$description (must not equal '$unexpected')"; fi
}

assert_contains() {
  local haystack=$1 needle=$2 description=$3
  if [[ "$haystack" == *"$needle"* ]]; then _ok "$description"; else fail_assert "$description (missing '$needle')"; fi
}

assert_file_contains() {
  local file=$1 needle=$2 description=$3
  grep -a -F -q -- "$needle" "$file" && _ok "$description" || fail_assert "$description (missing '$needle' in $file)"
}

assert_file_absent() {
  local file=$1 needle=$2 description=$3
  if grep -a -F -q -- "$needle" "$file"; then fail_assert "$description (found '$needle' in $file)"; else _ok "$description"; fi
}

assert_secret_absent_from_evidence() {
  local secret=$1 label=$2
  local hits
  # The harness runs with pipefail: grep exits 1 when nothing matches, which
  # would abort the scenario instead of recording the (good) absent result.
  hits=$({ grep -R -a -l -F -- "$secret" "$EVIDENCE_DIR" 2>/dev/null || true; } | wc -l | tr -d ' ')
  if [[ "$hits" == "0" ]]; then _ok "$label is absent from evidence"; else fail_assert "$label leaked into $hits evidence file(s)"; fi
}

expect_code() {
  local want=$1 description=$2
  if [[ "$LAST_HTTP_CODE" == "$want" ]]; then
    _ok "$description"
  else
    fail_assert "$description (expected HTTP $want, got $LAST_HTTP_CODE; body: $(printf '%s' "$LAST_HTTP_BODY" | head -c 400))"
  fi
}
expect_code_in() {
  local want=$1 description=$2 code
  local IFS=' '
  local -a allowed=()
  read -r -a allowed <<< "$want"
  for code in "${allowed[@]}"; do
    if [[ "$LAST_HTTP_CODE" == "$code" ]]; then _ok "$description (HTTP $code)"; return 0; fi
  done
  fail_assert "$description (expected HTTP one of [$want], got $LAST_HTTP_CODE; body: $(printf '%s' "$LAST_HTTP_BODY" | head -c 400))"
}


assert_rfc3339() {
  local value=$1 description=$2
  if [[ "$value" =~ ^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(\.[0-9]+)?Z$ ]]; then
    _ok "$description"
  else
    fail_assert "$description (not RFC3339: '$value')"
  fi
}

# ---------------------------------------------------------------------- HTTP

http_request() {
  local method=$1 path=$2 body=${3-} auth=${4:-yes}
  local counter slug out code
  API_COUNTER=$((API_COUNTER + 1))
  counter=$(printf '%03d' "$API_COUNTER")
  slug=$(printf '%s_%s' "$method" "$path" | tr -c '[:alnum:]_-' '_' | cut -c1-120)
  out="$SCENARIO_EVIDENCE/api/${counter}-${slug}.json"
  local -a args=(--silent --show-error --max-time "$HTTP_TIMEOUT" --output "$TMP_BODY" --write-out '%{http_code}' -X "$method")
  # Keep the response headers with the body: a status that disagrees with the
  # JSON `code` is otherwise impossible to diagnose from the evidence.
  args+=(--dump-header "${out%.json}.headers")
  args+=(-H 'accept: application/json')
  if [[ "$auth" == "yes" ]]; then args+=(-H "X-API-Key: $API_KEY"); fi
  if [[ -n "$body" ]]; then args+=(-H 'content-type: application/json' --data-binary "$body"); fi
  args+=("$API_BASE$path")
  set +e
  code=$(curl "${args[@]}" 2>"$SCENARIO_EVIDENCE/api/${counter}-${slug}.stderr")
  local rc=$?
  set -e
  if [[ $rc -ne 0 ]]; then
    LAST_HTTP_CODE="000"
    LAST_HTTP_BODY="curl failed rc=$rc: $(cat "$SCENARIO_EVIDENCE/api/${counter}-${slug}.stderr")"
    printf '%s\n' "$LAST_HTTP_BODY" > "$out"
    printf '%s\n' "000" > "$out.code"
    log "HTTP $method $path transport-error rc=$rc"
    return 0
  fi
  LAST_HTTP_CODE="$code"
  LAST_HTTP_BODY="$(cat "$TMP_BODY" 2>/dev/null || true)"
  # Never persist sandbox access tokens in evidence. The in-memory body keeps
  # them for callers that need the real value (the CLI reads them itself).
  if jq -e . >/dev/null 2>&1 <<<"$LAST_HTTP_BODY"; then
    jq 'walk(if type == "object" then del(.envdAccessToken, .trafficAccessToken) else . end)' \
      <<<"$LAST_HTTP_BODY" > "$out" 2>/dev/null || printf '%s\n' "$LAST_HTTP_BODY" > "$out"
  else
    printf '%s\n' "$LAST_HTTP_BODY" > "$out"
  fi
  printf '%s\n' "$code" > "$out.code"
  if [[ -n "$body" ]]; then printf '%s\n' "$body" > "$out.request.json"; fi
  log "HTTP $method $path -> $code"
  return 0
}

http_get() { http_request GET "$1" '' "${2:-yes}"; }
http_post() { http_request POST "$1" "$2" "${3:-yes}"; }
http_delete() { http_request DELETE "$1" '' "${2:-yes}"; }

json_get() { jq -r "$1" <<<"$LAST_HTTP_BODY"; }

golden_snapshot_id() {
  [[ -n "${DRIVE_E2E_GOLDEN_SNAPSHOT_ID:-}" ]] ||
    die "DRIVE_E2E_GOLDEN_SNAPSHOT_ID is missing; run scripts/r2-golden-prepare.sh first"
  printf '%s' "$DRIVE_E2E_GOLDEN_SNAPSHOT_ID"
}

r2_cache_audit() {
  local label=${1:?cache audit label is required}
  local output="$EVIDENCE_DIR/r2-cache-bytes.tsv"
  local cache_paths cache path allocated apparent
  local total_allocated=0 total_apparent=0 total_unknown=0

  cache_paths=$(python3 - "$STATE/config.toml" "$STATE" <<'PY'
import json
import sys
import tomllib
from pathlib import Path

config_path = Path(sys.argv[1])
state = Path(sys.argv[2]).resolve()

def safe_state_path(value, config_dir):
    if not value:
        return "UNKNOWN"
    path = Path(value)
    if not path.is_absolute():
        path = config_dir / path
    try:
        path = path.resolve(strict=False)
        path.relative_to(state)
    except (OSError, ValueError):
        return "UNKNOWN"
    return str(path)

def cache_dir(global_path, config_dir):
    path = Path(global_path)
    if not path.is_absolute():
        path = config_dir / path
    try:
        value = json.loads(path.read_text()).get("cacheConfig", {}).get("cacheDir")
    except (OSError, json.JSONDecodeError):
        return ""
    return value if isinstance(value, str) else ""

try:
    config = tomllib.loads(config_path.read_text())
    config_dir = config_path.parent
    home = Path(config.get("home_path", state / "home"))
    if not home.is_absolute():
        home = config_dir / home
    overlaybd = config.get("ublk", {}).get("overlaybd", {})
    rootfs_global = overlaybd.get("global_config_path") or str(home / "overlaybd/overlaybd-global.json")
    memory_global = config.get("memory_snapshot", {}).get("overlaybd_global_config_path") or str(home / "overlaybd/mem-overlaybd-global.json")
    snapshot_cache = config.get("snapshot", {}).get("local_cache_path", "")
    paths = (
        ("snapshot_artifacts", safe_state_path(snapshot_cache, config_dir)),
        ("rootfs_remote_blocks", safe_state_path(cache_dir(rootfs_global, config_dir), config_dir)),
        ("memory_remote_blocks", safe_state_path(cache_dir(memory_global, config_dir), config_dir)),
    )
except (OSError, tomllib.TOMLDecodeError):
    paths = tuple((name, "UNKNOWN") for name in ("snapshot_artifacts", "rootfs_remote_blocks", "memory_remote_blocks"))

for name, path in paths:
    print(f"{name}\t{path}")
PY
  ) || cache_paths=""
  if [[ -z "$cache_paths" ]]; then
    cache_paths=$'snapshot_artifacts\tUNKNOWN\nrootfs_remote_blocks\tUNKNOWN\nmemory_remote_blocks\tUNKNOWN'
  fi

  [[ -f "$output" ]] || printf 'label\tcache\tpath\tallocated_bytes\tapparent_bytes\ttransfer_bytes\n' > "$output"
  while IFS=$'\t' read -r cache path; do
    [[ -n "$cache" ]] || continue
    if [[ "$path" == "UNKNOWN" ]]; then
      allocated=UNKNOWN
      apparent=UNKNOWN
      total_unknown=1
    elif [[ -d "$path" ]]; then
      if ! allocated=$(du -s --block-size=1 -- "$path" | cut -f1) ||
         ! apparent=$(du -s --apparent-size --block-size=1 -- "$path" | cut -f1); then
        allocated=UNKNOWN
        apparent=UNKNOWN
        total_unknown=1
      else
        total_allocated=$((total_allocated + allocated))
        total_apparent=$((total_apparent + apparent))
      fi
    else
      allocated=0
      apparent=0
    fi
    printf '%s\t%s\t%s\t%s\t%s\tUNKNOWN\n' "$label" "$cache" "$path" "$allocated" "$apparent" >> "$output"
  done <<< "$cache_paths"
  if (( total_unknown )); then
    printf '%s\ttotal\t%s\tUNKNOWN\tUNKNOWN\tUNKNOWN\n' "$label" "$STATE" >> "$output"
  else
    printf '%s\ttotal\t%s\t%s\t%s\tUNKNOWN\n' "$label" "$STATE" "$total_allocated" "$total_apparent" >> "$output"
  fi
}

# ----------------------------------------------------------------- ownership

own() {
  local kind=$1 id=$2 extra=${3:-}
  [[ -n "$extra" ]] || extra='{}'
  jq -e 'type == "object"' >/dev/null 2>&1 <<<"$extra" ||
    die "ownership metadata for $kind:$id must be a JSON object"
  local line
  line=$(jq -cn --arg run "$RUN_ID" --arg profile "$PROFILE" --arg kind "$kind" \
    --arg id "$id" --arg created "$(date -u +%FT%TZ)" --argjson extra "$extra" \
    '{run:$run,profile:$profile,kind:$kind,id:$id,createdAt:$created,extra:$extra}')
  printf '%s\n' "$line" >> "$STATE/ownership.jsonl"
  if [[ -n "$SCENARIO_EVIDENCE" ]]; then printf '%s\n' "$line" >> "$SCENARIO_EVIDENCE/ownership.jsonl"; fi
}

unown() {
  local kind=$1 id=$2
  [[ -f "$STATE/ownership.jsonl" ]] || return 0
  local tmp="$STATE/ownership.jsonl.tmp.$$"
  if jq -c --arg kind "$kind" --arg id "$id" 'select(.kind != $kind or .id != $id)' \
    "$STATE/ownership.jsonl" > "$tmp"; then
    mv "$tmp" "$STATE/ownership.jsonl"
  else
    rm -f "$tmp"
  fi
}

owned_ids() {
  local kind=$1
  [[ -f "$STATE/ownership.jsonl" ]] || return 0
  jq -r --arg kind "$kind" 'select(.kind==$kind) | .id' "$STATE/ownership.jsonl" | sort -u
}
write_config() {
  local snapshot_config="p2p_enabled = false"
  local golden_id="${DRIVE_E2E_GOLDEN_SNAPSHOT_ID:-}"
  local firecracker_config="" kernel_config="" tools_config=""
  if [[ -n "$golden_id" ]]; then
    local fc_version tools_version kernel_rel
    [[ -f "$STATE/r2-golden.json" ]] || die "R2 golden metadata missing; run scripts/r2-golden-prepare.sh first"
    [[ -f "$STATE/r2-golden-oss.toml" ]] || die "isolated OSS config missing; run scripts/r2-golden-prepare.sh first"
    fc_version=$(jq -er '.runtime_versions.firecracker_version | strings | select(test("^[A-Za-z0-9._+-]+$"))' "$STATE/r2-golden.json") ||
      die "golden metadata has no usable Firecracker version"
    tools_version=$(jq -er '.runtime_versions.tools_drive_version | strings | select(test("^[0-9A-Za-z.+-]+$"))' "$STATE/r2-golden.json") ||
      die "golden metadata has no usable tools-drive version"
    kernel_rel=$(jq -er '.active_node_kernel_deps_relative_path | strings | select(length > 0)' "$STATE/r2-golden.json") ||
      die "active node kernel dependency path is missing"
    [[ -x "$DEPS_PATH/firecracker/$fc_version/firecracker" ]] ||
      die "matching golden Firecracker binary is missing: $DEPS_PATH/firecracker/$fc_version/firecracker"
    [[ -f "$DEPS_PATH/tools/$tools_version/tools.ext4" ]] ||
      die "matching golden tools drive is missing: $DEPS_PATH/tools/$tools_version/tools.ext4"
    [[ -f "$DEPS_PATH/$kernel_rel" ]] ||
      die "active node kernel image from configured node settings is missing: $DEPS_PATH/$kernel_rel"
    snapshot_config=$(printf 'repository_backend = "oss"\nlocal_cache_path = "%s"\np2p_enabled = false' "$STATE/r2-snapshot-cache")
    firecracker_config=$(printf 'version = "%s"\nbinary_path = "%s"\n' "$fc_version" "$DEPS_PATH/firecracker/$fc_version/firecracker")
    kernel_config=$(printf '[kernel]\nimage_path = "%s"\n' "$DEPS_PATH/$kernel_rel")
    tools_config=$(printf '[tools]\nversion = "%s"\n' "$tools_version")
  fi
  cat > "$STATE/config.toml" <<EOF
home_path = "$STATE/home"
runtime_path = "$STATE/run"
deps_path = "$DEPS_PATH"
virtualization_mode = "kvm"

[firecracker]
$firecracker_config
cpu_affinity = "0-7"
log_level = "Info"

$kernel_config
$tools_config
[drive]
enabled = true
thin_pool = "$POOL"
max_size_mb = $MAX_SIZE_MB
max_total_size_mb = $MAX_TOTAL_SIZE_MB
max_drives = $MAX_DRIVES
max_drives_per_sandbox = $MAX_DRIVES_PER_SANDBOX
data_usage_limit_percent = $DATA_LIMIT_PERCENT
metadata_usage_limit_percent = $META_LIMIT_PERCENT
metadata_reserve_blocks = $META_RESERVE_BLOCKS
luks_iter_time_ms = $LUKS_ITER_TIME_MS
minimum_free_bytes = $MIN_FREE_BYTES
state_dir = "$STATE/home/drives"

[orchestrator]
default_sandbox_timeout_secs = 600
auto_evict_interval_ms = 1000

[snapshot]
$snapshot_config

[observability]
enabled = false

[sandbox_proxy]
domains = []

[pool]
low_watermark = 0
high_watermark = 0

[pool.network]
maintenance_enabled = false

[pool.block]
enabled = false
startup_prewarm = false

[pool.firecracker]
enabled = false
startup_prewarm = false

[ublk]
daemon_binary_path = "$UBLK_DAEMON_BIN"
daemon_metrics_listen_addr = ""
EOF
  chmod 600 "$STATE/config.toml"
  if [[ -n "$golden_id" ]]; then
    cat "$STATE/r2-golden-oss.toml" >> "$STATE/config.toml"
    cat >> "$STATE/config.toml" <<EOF

[image.cache]
root_dir = "$STATE/r2-image-cache"

[image.cache.remote_blocks]
max_size_gb = 2

[memory_snapshot.background_download]
enable = false
EOF
    chmod 600 "$STATE/config.toml"
  fi
}


# ------------------------------------------------------------------- waiting

wait_health() {
  local deadline=$((SECONDS + ${1:-120}))
  while (( SECONDS < deadline )); do
    if curl -fsS --max-time 3 "$API_BASE/health" >/dev/null 2>&1; then return 0; fi
    if [[ -f "$SERVER_PIDFILE" ]] && ! kill -0 "$(cat "$SERVER_PIDFILE")" 2>/dev/null; then
      return 1
    fi
    sleep 0.25
  done
  return 1
}

wait_drive_state() {
  local id=$1 expected=$2 timeout=${3:-60} deadline state
  deadline=$((SECONDS + timeout))
  while (( SECONDS < deadline )); do
    http_get "/drives/$id"
    if [[ "$LAST_HTTP_CODE" == "200" ]]; then
      state=$(json_get '.state')
      if [[ "$state" == "$expected" ]]; then return 0; fi
    fi
    sleep 0.25
  done
  http_get "/drives/$id"
  return 1
}

wait_drive_gone() {
  local id=$1 timeout=${2:-60} deadline
  deadline=$((SECONDS + timeout))
  while (( SECONDS < deadline )); do
    http_get "/drives/$id"
    if [[ "$LAST_HTTP_CODE" == "404" ]]; then return 0; fi
    sleep 0.25
  done
  return 1
}

wait_sandbox_gone() {
  local id=$1 timeout=${2:-90} deadline
  deadline=$((SECONDS + timeout))
  while (( SECONDS < deadline )); do
    http_get "/sandboxes/$id"
    if [[ "$LAST_HTTP_CODE" == "404" ]]; then return 0; fi
    sleep 0.5
  done
  return 1
}

wait_sandbox_state() {
  local id=$1 expected=$2 timeout=${3:-60} deadline state
  deadline=$((SECONDS + timeout))
  while (( SECONDS < deadline )); do
    http_get "/sandboxes/$id"
    if [[ "$LAST_HTTP_CODE" == "200" ]]; then
      state=$(json_get '.state')
      if [[ "$state" == "$expected" ]]; then return 0; fi
    fi
    sleep 0.5
  done
  return 1
}

wait_sandbox_ready() {
  local id=$1 timeout=${2:-$START_TIMEOUT} deadline
  deadline=$((SECONDS + timeout))
  while (( SECONDS < deadline )); do
    http_get "/sandboxes/$id"
    if [[ "$LAST_HTTP_CODE" == "200" && "$(json_get '.state')" == "running" ]]; then
      if guest_exec "$id" 'true' "readiness" >/dev/null 2>&1; then return 0; fi
    fi
    sleep 0.5
  done
  return 1
}

# -------------------------------------------------------------- server setup


serve_env() {
  printf '%s\n' \
    "AENV_CONFIG_PATH=$STATE/config.toml" \
    "AENV_HOME_PATH=$STATE/home" \
    "AENV_RUNTIME_PATH=$STATE/run" \
    "AENV_API_KEY=$API_KEY" \
    "API_ADDR=127.0.0.1:$API_PORT" \
    "AENV_DRIVE_ENABLED=true" \
    "AENV_DRIVE_THIN_POOL=$POOL" \
    "AENV_DRIVE_STATE_DIR=$STATE/home/drives" \
    "AENV_UBLK_DAEMON_BINARY_PATH=$UBLK_DAEMON_BIN" \
    "AENV_UBLK_DAEMON_METRICS_LISTEN_ADDR=" \
    "DM_DISABLE_UDEV=1" \
    "REGCTL_CONFIG=$REGCTL_CONFIG" \
    "RUST_LOG=${RUST_LOG:-info,agentenv=debug}" \
    "LC_ALL=C"
}

start_server() {
  require_devtmpfs
  local mode=${1:-start}
  need_file "$SERVER_BIN"
  mkdir -p "$STATE/run" "$STATE/logs" "$STATE/home/drives"
  chmod 700 "$STATE/home/drives"
  write_config
  if [[ -f "$SERVER_PIDFILE" ]] && kill -0 "$(cat "$SERVER_PIDFILE")" 2>/dev/null; then
    die "server already running with pid $(cat "$SERVER_PIDFILE")"
  fi
  log "starting isolated server on $API_BASE (pool $POOL)"
  set +e
  (
    # shellcheck disable=SC2046
    env $(serve_env) nohup "$SERVER_BIN" --config "$STATE/config.toml" \
      >> "$SERVER_LOG" 2>&1 &
    echo $! > "$SERVER_PIDFILE"
  )
  local rc=$?
  set -e
  [[ $rc -eq 0 ]] || die "failed to spawn server"
  chmod 600 "$SERVER_PIDFILE"
  local pid
  pid=$(cat "$SERVER_PIDFILE")
  own process "$pid" "{\"role\":\"server\",\"port\":$API_PORT,\"mode\":\"$mode\"}"
  if ! wait_health 180; then
    tail -n 120 "$SERVER_LOG" >&2 || true
    die "server did not become healthy; see $SERVER_LOG"
  fi
  log "server healthy pid=$pid"
}

stop_server() {
  local signal=${1:-TERM}
  [[ -f "$SERVER_PIDFILE" ]] || return 0
  local pid
  pid=$(cat "$SERVER_PIDFILE")
  if ! kill -0 "$pid" 2>/dev/null; then
    rm -f "$SERVER_PIDFILE"
    return 0
  fi
  log "stopping server pid=$pid signal=$signal"
  kill "-$signal" "$pid" 2>/dev/null || true
  local deadline=$((SECONDS + 30))
  while (( SECONDS < deadline )); do
    if ! kill -0 "$pid" 2>/dev/null; then
      rm -f "$SERVER_PIDFILE"
      return 0
    fi
    sleep 0.25
  done
  log "server did not exit after SIG$signal; sending SIGKILL"
  kill -KILL "$pid" 2>/dev/null || true
  sleep 1
  rm -f "$SERVER_PIDFILE"
}

restart_server_crash() {
  stop_server KILL
  # Give the kernel a moment to release the API socket.
  sleep 1
  start_server restart
}

# --------------------------------------------------------------- local registry


registry_start() {
  need_file "$REGISTRY_BIN"
  mkdir -p "$REGISTRY_DATA"
  cat > "$REGISTRY_CONFIG" <<EOF
version: 0.1
log:
  level: info
  formatter: text
  output: stdout
storage:
  filesystem:
    rootdirectory: $REGISTRY_DATA
  delete:
    enabled: true
http:
  addr: 127.0.0.1:$REGISTRY_PORT
  headers:
    X-Content-Type-Options: [nosniff]
EOF
  chmod 600 "$REGISTRY_CONFIG"
  if [[ -f "$REGISTRY_PIDFILE" ]] && kill -0 "$(cat "$REGISTRY_PIDFILE")" 2>/dev/null; then
    log "registry already running pid=$(cat "$REGISTRY_PIDFILE")"
  else
    log "starting loopback OCI registry on $REGISTRY_BASE"
    nohup "$REGISTRY_BIN" serve "$REGISTRY_CONFIG" >> "$STATE/logs/registry.log" 2>&1 &
    echo $! > "$REGISTRY_PIDFILE"
    chmod 600 "$REGISTRY_PIDFILE"
    own process "$(cat "$REGISTRY_PIDFILE")" '{"role":"registry","bind":"127.0.0.1"}'
  fi
  local deadline=$((SECONDS + 30))
  while (( SECONDS < deadline )); do
    if curl -fsS --max-time 2 "$REGISTRY_BASE/v2/" >/dev/null 2>&1; then break; fi
    sleep 0.2
  done
  curl -fsS --max-time 3 "$REGISTRY_BASE/v2/" >/dev/null 2>&1 || die "local registry did not become ready; see $STATE/logs/registry.log"
  mkdir -p "$(dirname "$REGCTL_CONFIG")"
  REGCTL_CONFIG="$REGCTL_CONFIG" "$REGCTL" registry set "127.0.0.1:$REGISTRY_PORT" --tls disabled --skip-check >/dev/null
  chmod 600 "$REGCTL_CONFIG"
}

registry_seed_image() {
  need_file "$REGCTL"
  if REGCTL_CONFIG="$REGCTL_CONFIG" "$REGCTL" manifest get "$BASE_IMAGE" >/dev/null 2>&1; then
    log "base image already present in local registry: $BASE_IMAGE"
    return 0
  fi
  if [[ -d "$SEED_OCI" ]] && REGCTL_CONFIG="$REGCTL_CONFIG" "$REGCTL" manifest get "ocidir://$SEED_OCI:ubuntu" >/dev/null 2>&1; then
    # Preferred seed: a complete OCI layout staged on the host. `docker save`
    # from a containerd image store can emit an index that references a
    # manifest blob omitted from the tar, which makes tar import fail.
    log "copying base image from local OCI layout: $SEED_OCI"
    REGCTL_CONFIG="$REGCTL_CONFIG" "$REGCTL" image copy "ocidir://$SEED_OCI:ubuntu" "$BASE_IMAGE"
  elif [[ -f "$SEED_TAR" ]]; then
    log "importing docker image tar into OCI layout: $SEED_TAR"
    mkdir -p "$SEED_OCI"
    if ! REGCTL_CONFIG="$REGCTL_CONFIG" "$REGCTL" manifest get "ocidir://$SEED_OCI:ubuntu" >/dev/null 2>&1; then
      REGCTL_CONFIG="$REGCTL_CONFIG" "$REGCTL" image import "ocidir://$SEED_OCI:ubuntu" "$SEED_TAR" --name ubuntu:24.04
    fi
    REGCTL_CONFIG="$REGCTL_CONFIG" "$REGCTL" image copy "ocidir://$SEED_OCI:ubuntu" "$BASE_IMAGE"
  elif [[ "${DRIVE_E2E_ALLOW_EGRESS:-0}" == "1" ]]; then
    log "no seed tar; copying $BASE_IMAGE from upstream (egress explicitly allowed)"
    REGCTL_CONFIG="$REGCTL_CONFIG" "$REGCTL" image copy "docker.io/library/ubuntu:24.04" "$BASE_IMAGE"
  else
    prereq_missing "no base image seed: create $SEED_TAR on the host with 'docker save ubuntu:24.04 -o $SEED_TAR' or set DRIVE_E2E_ALLOW_EGRESS=1"
  fi
  REGCTL_CONFIG="$REGCTL_CONFIG" "$REGCTL" manifest get "$BASE_IMAGE" >/dev/null || die "base image import verification failed"
  log "base image ready: $BASE_IMAGE"
}

registry_stop() {
  [[ -f "$REGISTRY_PIDFILE" ]] || return 0
  local pid
  pid=$(cat "$REGISTRY_PIDFILE")
  if kill -0 "$pid" 2>/dev/null; then kill -TERM "$pid" 2>/dev/null || true; fi
  rm -f "$REGISTRY_PIDFILE"
}

# ------------------------------------------------------------------- template

base_template() {
  local envfile="$STATE/base.env"
  [[ -f "$envfile" ]] || die "base template not bootstrapped; run scripts/template.sh"
  # shellcheck disable=SC1090
  . "$envfile"
  [[ -n "${BASE_TEMPLATE:-}" ]] || die "BASE_TEMPLATE missing in $envfile"
  printf '%s' "$BASE_TEMPLATE"
}

bootstrap_template() {
  local envfile="$STATE/base.env"
  if [[ -f "$envfile" ]]; then
    # shellcheck disable=SC1090
    . "$envfile"
    if [[ -n "${BASE_TEMPLATE:-}" ]]; then
      http_get "/snapshots/$BASE_TEMPLATE"
      if [[ "$LAST_HTTP_CODE" == "200" ]]; then
        log "reusing base template $BASE_TEMPLATE"
        return 0
      fi
    fi
  fi
  log "bootstrapping base template from $BASE_IMAGE"
  local body
  body=$(jq -cn --arg image "$BASE_IMAGE" '{image:$image,timeout:600,secure:true,autoPause:false}')
  http_post /sandboxes-cold "$body"
  expect_code 201 "create cold bootstrap sandbox"
  local sid
  sid=$(json_get '.sandboxID')
  own sandbox "$sid"
  wait_sandbox_ready "$sid" 300 || die "cold bootstrap sandbox did not become ready"
  local alias="drive-e2e-base-$(printf '%s' "$RUN_ID" | tr -cd '[:alnum:]' | cut -c1-32)"
  body=$(jq -cn --arg name "$alias" '{name:$name}')
  http_post "/sandboxes/$sid/snapshots" "$body"
  expect_code 201 "snapshot bootstrap sandbox"
  local snapshot
  snapshot=$(json_get '.snapshotID')
  [[ -n "$snapshot" && "$snapshot" != "null" ]] || die "snapshot bootstrap returned no snapshotID"
  own template "$snapshot" "{\"source\":\"bootstrap\"}"
  printf 'BASE_TEMPLATE=%s\nBASE_IMAGE=%s\n' "$snapshot" "$BASE_IMAGE" > "$envfile"
  chmod 600 "$envfile"
  http_delete "/sandboxes/$sid"
  expect_code_in "204 404" "delete bootstrap sandbox"
  unown sandbox "$sid"
  # Prove the template starts and envd works.
  body=$(jq -cn --arg tpl "$snapshot" '{templateID:$tpl,timeout:300,secure:true,autoPause:false}')
  http_post /sandboxes "$body"
  expect_code 201 "start warm sandbox from new base template"
  sid=$(json_get '.sandboxID')
  own sandbox "$sid"
  wait_sandbox_ready "$sid" 300 || die "warm sandbox from base template did not become ready"
  http_delete "/sandboxes/$sid"
  expect_code_in "204 404" "delete warm template probe sandbox"
  unown sandbox "$sid"
  log "base template ready: $snapshot"
}

# --------------------------------------------------------------- guest access

guest_exec() {
  local sandbox=$1 script=$2 name=${3:-guest}
  local out="$SCENARIO_EVIDENCE/guest/${name}.out"
  local err="$SCENARIO_EVIDENCE/guest/${name}.err"
  local rc errexit=0
  # Restore the caller's errexit state instead of forcing it on: helpers such as
  # guest_expect_fail run with errexit disabled on purpose, and re-enabling it
  # here made a non-zero rc abort the scenario before it could assert on it.
  case $- in *e*) errexit=1 ;; esac
  set +e
  (
    export XDG_CONFIG_HOME="$STATE/cli"
    export HOME="$STATE/cli-home"
    timeout "$GUEST_TIMEOUT" "$AENV_BIN" exec "$sandbox" -- bash -c "$script"
  ) >"$out" 2>"$err"
  rc=$?
  if (( errexit == 1 )); then set -e; fi
  printf '%s\n' "$rc" > "$SCENARIO_EVIDENCE/guest/${name}.rc"
  return $rc
}

guest_must() {
  local sandbox=$1 script=$2 name=${3:-guest}
  if ! guest_exec "$sandbox" "$script" "$name"; then
    log "guest command failed: $name"
    tail -n 60 "$SCENARIO_EVIDENCE/guest/${name}.err" >&2 || true
    tail -n 60 "$SCENARIO_EVIDENCE/guest/${name}.out" >&2 || true
    die "guest command failed: $name (sandbox $sandbox)"
  fi
}

guest_stdout() { cat "$SCENARIO_EVIDENCE/guest/$1.out"; }

# ----------------------------------------------------------------- drives API

create_drive() {
  local size_mb=$1 encrypted=${2:-true} filesystem=${3:-ext4} ephemeral=${4:-false}
  local body id
  body=$(jq -cn --argjson size "$size_mb" --argjson enc "$encrypted" \
    --arg fs "$filesystem" --argjson eph "$ephemeral" \
    '{sizeMB:$size,encrypted:$enc,filesystem:$fs,ephemeral:$eph}')
  http_post /drives "$body"
  expect_code 201 "create drive sizeMB=$size_mb encrypted=$encrypted filesystem=$filesystem ephemeral=$ephemeral"
  id=$(json_get '.driveID')
  [[ "$id" =~ ^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$ ]] || die "create drive returned invalid id '$id'"
  assert_eq "$(json_get '.sizeMB')" "$size_mb" "drive sizeMB matches request"
  assert_eq "$(json_get '.encrypted')" "$encrypted" "drive encrypted matches request"
  assert_eq "$(json_get '.filesystem')" "$filesystem" "drive filesystem matches request"
  assert_eq "$(json_get '.ephemeral')" "$ephemeral" "drive ephemeral matches request"
  assert_eq "$(json_get '.state')" "ready" "new drive is ready"
  assert_rfc3339 "$(json_get '.createdAt')" "drive createdAt is RFC3339"
  own drive "$id"
  DRIVE_ID="$id"
  DRIVE_SIZE_MB="$size_mb"
  printf '%s' "$id"
}

drive_thin_name() { printf 'aenv-drive-%s' "$(printf '%s' "$1" | tr -d '-')"; }
drive_crypt_name() { printf 'aenv-drive-%s-crypt' "$(printf '%s' "$1" | tr -d '-')"; }

drive_dm_exists() { dmsetup info "$1" >/dev/null 2>&1; }

delete_drive_ok() {
  local id=$1
  http_delete "/drives/$id"
  expect_code_in "204 404" "delete drive $id"
  if [[ "$LAST_HTTP_CODE" == "204" ]]; then unown drive "$id"; fi
  wait_drive_gone "$id" 30 || fail_assert "drive $id still present after delete"
}

attach_drive_json() {
  local id=$1 read_only=${2:-false} mount=${3:-/mnt/$1}
  jq -cn --arg id "$id" --argjson ro "$read_only" --arg mount "$mount" \
    '{driveID:$id,readOnly:$ro,mountPath:$mount,source:{driveID:$id}}'
}

create_sandbox_with_drives() {
  local drives_json=$1 timeout=${2:-300} metadata_json=${3:-null}
  local body id
  body=$(jq -cn --arg tpl "$(base_template)" --argjson timeout "$timeout" \
    --argjson drives "$drives_json" --argjson meta "$metadata_json" \
    '{templateID:$tpl,timeout:$timeout,secure:true,autoPause:false,attachedDrives:$drives}
     + (if $meta == null then {} else {metadata:$meta} end)')
  http_post /sandboxes "$body"
  expect_code 201 "create sandbox with $(jq 'length' <<<"$drives_json") drive(s)"
  id=$(json_get '.sandboxID')
  [[ -n "$id" && "$id" != "null" ]] || die "sandbox create returned no sandboxID"
  own sandbox "$id"
  SANDBOX_ID="$id"
  printf '%s' "$id"
}

create_cold_sandbox_with_drives() {
  local drives_json=$1 timeout=${2:-300}
  local body id
  body=$(jq -cn --arg image "$BASE_IMAGE" --argjson timeout "$timeout" \
    --argjson drives "$drives_json" \
    '{image:$image,timeout:$timeout,secure:true,autoPause:false,attachedDrives:$drives}')
  http_post /sandboxes-cold "$body"
  expect_code 201 "create cold sandbox with $(jq 'length' <<<"$drives_json") drive(s)"
  id=$(json_get '.sandboxID')
  own sandbox "$id"
  SANDBOX_ID="$id"
  printf '%s' "$id"
}

delete_sandbox_ok() {
  local id=$1
  http_delete "/sandboxes/$id"
  expect_code_in "204 404" "delete sandbox $id"
  wait_sandbox_gone "$id" 90 || fail_assert "sandbox $id still present after delete"
  unown sandbox "$id"
}

server_up() { curl -fsS --max-time 3 "$API_BASE/health" >/dev/null 2>&1; }

cleanup_scope() {
  local file=$1 id
  [[ -f "$file" ]] || return 0
  if ! server_up; then return 0; fi
  while IFS= read -r id; do
    [[ -n "$id" ]] || continue
    curl -sS --max-time 30 -o /dev/null -X DELETE -H "X-API-Key: $API_KEY" "$API_BASE/sandboxes/$id" || true
  done < <(jq -r 'select(.kind=="sandbox") | .id' "$file" 2>/dev/null | sort -u)
  while IFS= read -r id; do
    [[ -n "$id" ]] || continue
    curl -sS --max-time 30 -o /dev/null -X DELETE -H "X-API-Key: $API_KEY" "$API_BASE/drives/$id" || true
  done < <(jq -r 'select(.kind=="drive") | .id' "$file" 2>/dev/null | sort -u)
}

guest_expect_fail() {
  local sandbox=$1 script=$2 name=$3 description=$4
  local rc
  set +e
  guest_exec "$sandbox" "$script" "$name"
  rc=$?
  set -e
  if [[ $rc -ne 0 ]]; then _ok "$description (rc=$rc)"; else fail_assert "$description (command unexpectedly succeeded)"; fi
}

guest_expect_ok() {
  local sandbox=$1 script=$2 name=$3 description=$4
  if guest_exec "$sandbox" "$script" "$name"; then _ok "$description"; else fail_assert "$description (guest command failed)"; fi
}

aenv_cli() {
  (
    export XDG_CONFIG_HOME="$STATE/cli"
    export HOME="$STATE/cli-home"
    timeout "$GUEST_TIMEOUT" "$AENV_BIN" "$@"
  )
}

# -------------------------------------------------------------- guest scripts

guest_disk_lines() {
  local id=$1
  local base_disks="${DRIVE_E2E_GUEST_BASE_DISKS:-vda vdb}"
  local script
  script=$(cat <<EOF
set -eu
for d in /sys/block/vd*; do
  n=\${d##*/}
  case " $base_disks " in
    *" \$n "*) continue ;;
  esac
  size=\$(cat "\$d/size")
  [ "\$size" -gt 16 ] || continue
  printf '%s %s\\n' "\$n" "\$size"
done
EOF
)
  guest_must "$id" "$script" disks
  guest_stdout disks
}

guest_require_one_drive() {
  local id=$1 drive_id=$2
  local lines count dev sectors crypt_name host_bytes host_sectors audit
  DRIVE_DEV=""
  DRIVE_GUEST_SECTORS=""
  DRIVE_HOST_BYTES=""
  DRIVE_HOST_SECTORS=""
  DRIVE_CRYPT_MAPPER=""
  lines=$(guest_disk_lines "$id") || return 1
  count=$(printf '%s\n' "$lines" | sed '/^$/d' | wc -l | tr -d ' ')
  if [[ "$count" != "1" ]]; then
    log "guest $id sees $count user block drives; expected exactly one"
    return 1
  fi
  dev=$(printf '%s\n' "$lines" | awk 'NF{print $1; exit}')
  sectors=$(printf '%s\n' "$lines" | awk 'NF{print $2; exit}')
  if [[ -z "$dev" || ! "$sectors" =~ ^[0-9]+$ ]]; then
    log "guest $id did not report a valid attached block device"
    return 1
  fi
  crypt_name=$(drive_crypt_name "$drive_id")
  if ! drive_dm_exists "$crypt_name"; then
    log "drive $drive_id has no active dm-crypt mapper: $crypt_name"
    return 1
  fi
  if ! host_bytes=$(blockdev --getsize64 "/dev/mapper/$crypt_name"); then
    log "cannot read dm-crypt capacity for drive $drive_id"
    return 1
  fi
  if [[ ! "$host_bytes" =~ ^[0-9]+$ ]] || (( host_bytes % 512 != 0 )); then
    log "dm-crypt capacity is not a sector-aligned byte count for drive $drive_id"
    return 1
  fi
  host_sectors=$((host_bytes / 512))
  DRIVE_DEV="/dev/$dev"
  DRIVE_GUEST_SECTORS=$sectors
  DRIVE_HOST_BYTES=$host_bytes
  DRIVE_HOST_SECTORS=$host_sectors
  DRIVE_CRYPT_MAPPER=$crypt_name
  audit="$SCENARIO_EVIDENCE/guest/drive-capacity.tsv"
  [[ -f "$audit" ]] || printf 'sandbox_id\tdrive_id\tguest_device\tguest_sectors\tdm_crypt_bytes\tdm_crypt_sectors\n' > "$audit"
  printf '%s\t%s\t%s\t%s\t%s\t%s\n' "$id" "$drive_id" "$DRIVE_DEV" "$sectors" "$host_bytes" "$host_sectors" >> "$audit"
}

guest_mount_rw() {
  local id=$1 dev=$2 mnt=$3
  guest_must "$id" "
    set -eu
    mkdir -p '$mnt'
    if mountpoint -q '$mnt'; then exit 0; fi
    mount -t ext4 '$dev' '$mnt'
  " "mount-rw-$(basename "$mnt")"
}

guest_umount() {
  local id=$1 mnt=$2
  guest_must "$id" "
    set -eu
    if mountpoint -q '$mnt'; then umount '$mnt'; fi
  " "umount-$(basename "$mnt")"
}

guest_write_marker() {
  local id=$1 dev=$2 mnt=$3 marker=$4 bytes=${5:-8}
  guest_mount_rw "$id" "$dev" "$mnt"
  guest_must "$id" "
    set -eu
    i=0
    while [ \$i -lt 4096 ]; do printf '%s\n' '$marker'; i=\$((i+1)); done > '$mnt/marker.txt'
    dd if=/dev/zero of='$mnt/blob.bin' bs=1M count=$bytes conv=fsync status=none
    sync
    ( cd '$mnt' && sha256sum marker.txt blob.bin > checksums.txt )
    cat '$mnt/checksums.txt'
  " "write-$(basename "$mnt")"
  guest_umount "$id" "$mnt"
}

guest_read_marker() {
  local id=$1 dev=$2 mnt=$3 marker=$4
  guest_must "$id" "
    set -eu
    mkdir -p '$mnt'
    if mountpoint -q '$mnt'; then umount '$mnt'; fi
    mount -t ext4 -o ro '$dev' '$mnt'
    test \"\$(head -n 1 '$mnt/marker.txt')\" = '$marker'
    cat '$mnt/checksums.txt'
    ( cd '$mnt' && sha256sum -c checksums.txt )
    umount '$mnt'
  " "read-$(basename "$mnt")"
  guest_stdout "read-$(basename "$mnt")"
}

guest_assert_no_extra_disk() {
  local id=$1
  local lines
  lines=$(guest_disk_lines "$id")
  assert_eq "$(printf '%s\n' "$lines" | sed '/^$/d' | wc -l | tr -d ' ')" "0" \
    "fork has no inherited managed block drive"
}

# --------------------------------------------------------------- host inspect

master_key_path() { printf '%s/home/drives/secrets/master.key' "$STATE"; }

assert_master_key_shape() {
  local path mode dirmode
  path=$(master_key_path)
  [[ -f "$path" ]] || die "master key missing at $path"
  [[ ! -L "$path" ]] || die "master key must not be a symlink"
  mode=$(stat -c '%a' "$path")
  dirmode=$(stat -c '%a' "$(dirname "$path")")
  assert_eq "$mode" "600" "master key file mode is 0600"
  assert_eq "$dirmode" "700" "master key directory mode is 0700"
  assert_eq "$(wc -c < "$path" | tr -d ' ')" "64" "master key is 32 bytes hex"
  grep -Eq '^[0-9a-f]{64}$' "$path" || fail_assert "master key is canonical lowercase hex"
}

raw_scan_has() {
  local drive_id=$1 needle=$2
  local thin rc
  thin=$(drive_thin_name "$drive_id")
  drive_dm_exists "$thin" || return 2
  set +o pipefail
  dd if="/dev/mapper/$thin" bs=1M status=none 2>/dev/null | LC_ALL=C grep -a -F -q -m1 -- "$needle"
  rc=$?
  set -o pipefail
  return $rc
}

raw_scan_absent_assert() {
  local drive_id=$1 needle=$2 description=$3
  local rc=0
  raw_scan_has "$drive_id" "$needle" || rc=$?
  if [[ $rc -eq 1 ]]; then _ok "$description"; else fail_assert "$description (scan rc=$rc)"; fi
}

raw_scan_present_assert() {
  local drive_id=$1 needle=$2 description=$3
  local rc=0
  raw_scan_has "$drive_id" "$needle" || rc=$?
  if [[ $rc -eq 0 ]]; then _ok "$description"; else fail_assert "$description (scan rc=$rc)"; fi
}

dm_assert_absent() {
  local name=$1 description=$2
  if drive_dm_exists "$name"; then fail_assert "$description (dm $name still exists)"; else _ok "$description"; fi
}

# The command line of a pid, empty once the process has exited. The harness
# shares the host PID namespace, so /proc lists unrelated short-lived processes
# that vanish between the glob and the read; the shell itself prints the failed
# redirection, so the whole group is silenced rather than just `tr`.
proc_cmdline() {
  { tr '\0' ' ' < "/proc/$1/cmdline"; } 2>/dev/null || true
}

# Process/cmdline scans: only our own state path or owned pids are considered.
our_process_pids() {
  local pid cmd
  for pid in /proc/[0-9]*; do
    pid=${pid##*/}
    cmd=$(proc_cmdline "$pid")
    [[ "$cmd" == *"$STATE"* ]] && printf '%s\n' "$pid"
  done
}

scan_cmdlines_for() {
  local needle=$1
  local pid cmd found=0
  for pid in /proc/[0-9]*; do
    pid=${pid##*/}
    cmd=$(proc_cmdline "$pid")
    [[ "$cmd" == *"$needle"* ]] && { found=1; printf '%s %s\n' "$pid" "$cmd" >> "$SCENARIO_EVIDENCE/host/cmdline-matches.txt"; }
  done
  return $((1 - found))
}

save_host_snapshot() {
  local name=${1:-inventory}
  {
    echo "timestamp=$(date -u +%FT%TZ)"
    echo "--- dmsetup ls ---"
    dmsetup ls --noheadings 2>&1 || true
    echo "--- thin pool status ---"
    dmsetup status "$POOL" 2>&1 || true
    echo "--- cryptsetup status ---"
    for name in $(dmsetup ls --noheadings 2>/dev/null | awk '$1 ~ /^aenv-drive-/ && $1 ~ /-crypt$/ {print $1}'); do
      echo "[$name]"
      cryptsetup status "$name" 2>&1 || true
    done
    echo "--- our processes ---"
    for pid in $(our_process_pids); do
      echo "pid=$pid $(proc_cmdline "$pid")"
    done
  } > "$SCENARIO_EVIDENCE/host/${name}.txt"
}

# ------------------------------------------------------------------ summaries

write_summary() {
  local summary="$EVIDENCE_DIR/summary.json"
  local text="$EVIDENCE_DIR/summary.txt"
  local files=()
  local f
  while IFS= read -r -d '' f; do files+=("$f"); done < <(find "$EVIDENCE_DIR/scenarios" -name result.json -print0 2>/dev/null | sort -z)
  if (( ${#files[@]} > 0 )); then
    jq -s '.' "${files[@]}" > "$summary"
  else
    printf '[]\n' > "$summary"
  fi
  {
    echo "managed-drive E2E run $RUN_ID"
    echo "evidence: $EVIDENCE_DIR"
    echo
    jq -r '.[] | "\(.status|ascii_upcase) \(.scenario) (\(.assertionCount) assertions, \(.failureCount) failures)"' "$summary"
    echo
    echo "state: $STATE (kept=$KEEP_STATE)"
    echo "ownership: $STATE/ownership.jsonl"
  } > "$text"
  cat "$text"
}


# shellcheck source=pool.sh
. "$E2E_ROOT/scripts/pool.sh"

# Resolve the versioned regctl binary if the manifest path moved.
if [[ ! -x "$REGCTL" ]]; then
  REGCTL=$(find "$DEPS_PATH/regctl" -maxdepth 3 -type f -name regctl 2>/dev/null | head -n 1 || true)
fi

init_run_secrets
