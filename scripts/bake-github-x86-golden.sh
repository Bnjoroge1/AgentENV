#!/usr/bin/env bash
# Bake a private AgentENV GitHub-hosted Ubuntu 24.04 x86_64 candidate by
# reusing Preloop's existing build-golden/provisioning path with AgentENV as
# the VM backend. The command never selects a production pool or overwrites an
# alias.
set -Eeuo pipefail
IFS=$'\n\t'

PRELOOP_BIN="${PRELOOP_BIN:-preloop}"
AENV_CLI="${PRELOOP_AENV_BINARY:-${AENV_CLI:-aenv}}"
RUNNER_BUNDLE="${PRELOOP_RUNNER_BUNDLE:-}"
OFFICIAL_IMAGE_TOML="${PRELOOP_OFFICIAL_IMAGE_TOML:-}"
ROOTFS_IMAGE="${AENV_GITHUB_X86_ROOTFS_IMAGE:-}"
ROOTFS_SOURCE_REF="${AENV_GITHUB_X86_ROOTFS_SOURCE_REF:-}"
KERNEL_IMAGE="${AENV_GITHUB_X86_KERNEL_IMAGE:-}"
EXPECTED_KERNEL="${AENV_GITHUB_X86_EXPECTED_KERNEL:-}"
FIRECRACKER_BINARY="${AENV_FIRECRACKER_BINARY:-}"
REGCTL_BIN="${AENV_REGCTL:-}"
REPOSITORY_CONFIG="${AENV_GITHUB_X86_REPOSITORY_CONFIG:-${AENV_CONFIG_PATH:-}}"
KVM_PROBE="${AENV_GITHUB_X86_KVM_PROBE:-}"
ALLOW_NON_DOGFOOD="${AENV_GITHUB_X86_ALLOW_NON_DOGFOOD:-0}"
PROVENANCE_OUTPUT="${AENV_GITHUB_X86_PROVENANCE_OUTPUT:-}"
FAMILY_PREFIX="${AENV_GITHUB_X86_GOLDEN_FAMILY_PREFIX:-preloop-x86-github24-}"
PROTECTED_ALIASES="${AENV_GITHUB_X86_PROTECTED_ALIASES:-preloop-x86-24-04-16g}"
LOCK_FILE="${AENV_GITHUB_X86_LOCK_FILE:-${TMPDIR:-/tmp}/agentenv-github-x86-golden.lock}"
STORAGE_GB="${AENV_GITHUB_X86_STORAGE_GB:-64}"
MEMORY_MIB="${AENV_GITHUB_X86_MEMORY_MIB:-16384}"
CPUS="${AENV_GITHUB_X86_CPUS:-4}"
TIMEOUT_SECS="${AENV_GITHUB_X86_TIMEOUT_SECS:-3600}"

WORK_DIR=""
CREDENTIALS_DIR=""
LOCK_DIR=""
BASE_SNAPSHOT=""
BASE_CLONE=""
CANDIDATE_SNAPSHOT_ID=""
CANDIDATE_CLONE=""
ROOTFS_DIGEST=""
SERVER_KERNEL_VERSION=""
SERVER_KERNEL_DIGEST=""
SERVER_ROOTFS_DIGEST=""
KERNEL_SHA256=""
FIRECRACKER_SHA256=""
FIRECRACKER_VERSION=""
NESTED_AGENTENV="unchecked"
ROOTFS_SOURCE_LABEL=""
ROOTFS_VERSION_LABEL=""
R2_ENDPOINT=""
R2_BUCKET=""
RETENTION_DELETED=()
RETENTION_SKIPPED=()

usage() {
    cat <<'EOF'
Usage:
  scripts/bake-github-x86-golden.sh [options]

This command invokes Preloop's existing `build-golden` provisioning path with
PRELOOP_VM_BACKEND=agentenv. It requires the preloop binary and runner bundle;
it does not accept an ad-hoc provisioning script or invent a second baseline.

Required:
  --preloop PATH                 Preloop CLI with build-golden support
  --aenv PATH                    aenv CLI used by the AgentENV provider
  --runner-bundle PATH           Existing Linux preloop-runner bundle directory
  --official-image-toml PATH     Preloop official-image.toml from a pinned ref
  --kernel-image PATH            Installed guest kernel image (hashed only)
  --expected-kernel UNAME        Exact uname -r expected in restored guests
  --firecracker-binary PATH      Firecracker binary used by AgentENV
  --repository-config PATH       Readable AgentENV config with OSS/R2 backend

Optional:
  --rootfs-image IMAGE           Digest-pinned runner-images mirror reference
  --rootfs-source-ref IMAGE      Official amd64 pin authorizing a mirror
  --candidate-alias ALIAS        New alias under preloop-x86-github24-
  --family-prefix PREFIX        Alias family retained newest-only
  --protected-aliases A,B        Additional aliases excluded from retention
  --storage-gb GIB               Builder guest storage (default: 64)
  --memory-mib MIB               Builder memory (default: 16384)
  --cpus COUNT                   Builder vCPUs (default: 4)
  --timeout SECONDS              Sandbox TTL (default: 3600)
  --provenance-output PATH       Provenance JSON output path
  --kvm-probe PATH               Static KVM ioctl probe executable
  --allow-non-dogfood            Skip the guest ublk check (candidate cannot
                                 host nested AgentENV; KVM probe still runs)

AENV_URL/AENV_API_KEY may be supplied for a temporary 0600 aenv credential
file; otherwise the existing `aenv auth` credentials are used.
EOF
}

fail() { printf 'error: %s\n' "$*" >&2; exit 1; }
log() { printf '[github-x86-golden] %s\n' "$*"; }
require_cmd() { command -v "$1" >/dev/null 2>&1 || fail "required command not found: $1"; }
sha256_file() { sha256sum "$1" | awk '{print $1}'; }

shell_quote() {
    local value="$1"
    value=${value//\'/\'\\\'\'}
    printf "'%s'" "$value"
}

parse_args() {
    while (($#)); do
        case "$1" in
            --preloop) PRELOOP_BIN="$2"; shift 2 ;;
            --aenv) AENV_CLI="$2"; shift 2 ;;
            --runner-bundle) RUNNER_BUNDLE="$2"; shift 2 ;;
            --official-image-toml) OFFICIAL_IMAGE_TOML="$2"; shift 2 ;;
            --rootfs-image) ROOTFS_IMAGE="$2"; shift 2 ;;
            --rootfs-source-ref) ROOTFS_SOURCE_REF="$2"; shift 2 ;;
            --kernel-image) KERNEL_IMAGE="$2"; shift 2 ;;
            --expected-kernel) EXPECTED_KERNEL="$2"; shift 2 ;;
            --firecracker-binary) FIRECRACKER_BINARY="$2"; shift 2 ;;
            --repository-config) REPOSITORY_CONFIG="$2"; shift 2 ;;
            --candidate-alias) CANDIDATE_ALIAS="$2"; shift 2 ;;
            --family-prefix) FAMILY_PREFIX="$2"; shift 2 ;;
            --protected-aliases) PROTECTED_ALIASES="$2"; shift 2 ;;
            --storage-gb) STORAGE_GB="$2"; shift 2 ;;
            --memory-mib) MEMORY_MIB="$2"; shift 2 ;;
            --cpus) CPUS="$2"; shift 2 ;;
            --timeout) TIMEOUT_SECS="$2"; shift 2 ;;
            --provenance-output) PROVENANCE_OUTPUT="$2"; shift 2 ;;
            --kvm-probe) KVM_PROBE="$2"; shift 2 ;;
            --allow-non-dogfood) ALLOW_NON_DOGFOOD=1; shift ;;
            --lock-file) LOCK_FILE="$2"; shift 2 ;;
            -h|--help) usage; exit 0 ;;
            *) fail "unknown argument: $1 (use --help)" ;;
        esac
    done
}

cleanup() {
    local status=$?
    set +e
    [[ -n "$CANDIDATE_CLONE" ]] && "$AENV_CLI" delete "$CANDIDATE_CLONE" >/dev/null 2>&1 || true
    [[ -n "$BASE_CLONE" ]] && "$AENV_CLI" delete "$BASE_CLONE" >/dev/null 2>&1 || true
    [[ -n "$CREDENTIALS_DIR" ]] && rm -rf "$CREDENTIALS_DIR"
    [[ -n "$LOCK_DIR" ]] && rmdir "$LOCK_DIR" >/dev/null 2>&1 || true
    [[ -n "$WORK_DIR" ]] && rm -rf "$WORK_DIR"
    if [[ "$status" -ne 0 ]]; then
        printf 'error: bake failed; no production pool or alias was switched\n' >&2
        [[ -n "$BASE_SNAPSHOT" ]] && printf 'builder snapshot remains: %s\n' "$BASE_SNAPSHOT" >&2
        [[ -n "$CANDIDATE_SNAPSHOT_ID" ]] && printf 'candidate snapshot remains: %s\n' "$CANDIDATE_SNAPSHOT_ID" >&2
    fi
    exit "$status"
}
trap cleanup EXIT

prepare_credentials() {
    local api_url="${AENV_URL:-}" api_key="${AENV_API_KEY:-}"
    [[ -z "$api_url" && -z "$api_key" ]] && return
    [[ -n "$api_url" && -n "$api_key" ]] || fail 'AENV_URL and AENV_API_KEY must be set together'
    CREDENTIALS_DIR="$WORK_DIR/credentials"
    mkdir -p "$CREDENTIALS_DIR/aenv"
    umask 077
    api_url="${api_url//\\/\\\\}"; api_url="${api_url//\"/\\\"}"
    api_key="${api_key//\\/\\\\}"; api_key="${api_key//\"/\\\"}"
    printf 'url = "%s"\napi_key = "%s"\n' "$api_url" "$api_key" > "$CREDENTIALS_DIR/aenv/credentials"
    chmod 600 "$CREDENTIALS_DIR/aenv/credentials"
    export XDG_CONFIG_HOME="$CREDENTIALS_DIR"
    unset AENV_API_KEY
}

read_official_pin() {
    [[ -r "$OFFICIAL_IMAGE_TOML" ]] || fail '--official-image-toml must be a readable file from a pinned Preloop ref'
    OFFICIAL_IMAGE_TOML_SHA256="$(sha256_file "$OFFICIAL_IMAGE_TOML")"
    OFFICIAL_IMAGE_PIN="$(python3 - "$OFFICIAL_IMAGE_TOML" <<'PY'
import sys, tomllib
with open(sys.argv[1], "rb") as fh:
    print(tomllib.load(fh)["official_runner_image_base_amd64"])
PY
)" || fail 'could not read official_runner_image_base_amd64 from official-image.toml'
    [[ "$OFFICIAL_IMAGE_PIN" == *runner-images*@sha256:* ]] || fail "official amd64 pin is not digest-pinned runner-images: $OFFICIAL_IMAGE_PIN"
    [[ "$OFFICIAL_IMAGE_PIN" =~ @sha256:[0-9a-fA-F]{64}$ ]] || fail "invalid official amd64 digest: $OFFICIAL_IMAGE_PIN"
    [[ -n "$ROOTFS_IMAGE" ]] || ROOTFS_IMAGE="$OFFICIAL_IMAGE_PIN"
    [[ "$ROOTFS_IMAGE" == *runner-images*@sha256:* ]] || fail "rootfs is not a digest-pinned runner-images reference: $ROOTFS_IMAGE"
    [[ "$ROOTFS_IMAGE" =~ @sha256:[0-9a-fA-F]{64}$ ]] || fail "invalid rootfs digest: $ROOTFS_IMAGE"
    if [[ "$ROOTFS_IMAGE" != "$OFFICIAL_IMAGE_PIN" ]]; then
        [[ "$ROOTFS_SOURCE_REF" == "$OFFICIAL_IMAGE_PIN" ]] || fail \
            'a mirror rootfs requires --rootfs-source-ref equal to official_runner_image_base_amd64'
    fi
    ROOTFS_DIGEST="${ROOTFS_IMAGE##*@}"
}

verify_rootfs_manifest() {
    [[ -n "$REGCTL_BIN" ]] || REGCTL_BIN="$(command -v regctl || true)"
    [[ -n "$REGCTL_BIN" && -x "$REGCTL_BIN" ]] || fail 'regctl is required for rootfs source/architecture verification'
    local manifest config architecture os source version
    manifest="$("$REGCTL_BIN" image manifest --format raw-body "$ROOTFS_IMAGE")" || fail 'could not read rootfs manifest'
    config="$("$REGCTL_BIN" image config "$ROOTFS_IMAGE")" || fail 'could not read rootfs config'
    architecture="$(jq -r '.architecture // empty' <<<"$config")"
    os="$(jq -r '.os // empty' <<<"$config")"
    source="$(jq -r '.config.Labels["org.opencontainers.image.source"] // .config.Labels["org.opencontainers.image.documentation"] // empty' <<<"$config")"
    version="$(jq -r '.config.Labels["org.opencontainers.image.version"] // empty' <<<"$config")"
    [[ "$architecture" == amd64 && "$os" == linux ]] || fail "rootfs config is not linux/amd64"
    [[ "$source" == https://github.com/preloopdev/runner-image-blobs/tree/* ]] || fail \
        'rootfs config is not sourced from preloopdev/runner-image-blobs'
    [[ "$version" == ubuntu24-*amd64 || "$version" == ubuntu24-*x86_64 ]] || fail \
        'rootfs config is not an Ubuntu 24.04 x86_64 runner export'
    ROOTFS_SOURCE_LABEL="$source"
    ROOTFS_VERSION_LABEL="$version"
    jq -e . <<<"$manifest" >/dev/null || fail 'rootfs manifest is invalid JSON'
}

verify_host_and_r2() {
    [[ -s "$KERNEL_IMAGE" ]] || fail 'kernel image missing; install the selected guest kernel before running the bake'
    [[ -n "$EXPECTED_KERNEL" ]] || fail '--expected-kernel is required; host file swaps are never assumed to affect guests'
    [[ -x "$FIRECRACKER_BINARY" ]] || fail 'Firecracker binary is missing or not executable'
    [[ -d "$RUNNER_BUNDLE" && -x "$RUNNER_BUNDLE/preloop-runner" ]] || fail \
        'runner bundle must contain an executable preloop-runner'
    [[ -x "$PRELOOP_BIN" ]] || fail 'Preloop CLI is missing or not executable'
    [[ -x "$AENV_CLI" ]] || fail 'aenv CLI is missing or not executable'
    [[ -x "$KVM_PROBE" ]] || fail 'static KVM ioctl probe is required (--kvm-probe)'
    KERNEL_SHA256="$(sha256_file "$KERNEL_IMAGE")"
    FIRECRACKER_SHA256="$(sha256_file "$FIRECRACKER_BINARY")"
    FIRECRACKER_VERSION="$($FIRECRACKER_BINARY --version 2>/dev/null | head -n1 || true)"
    [[ -n "$FIRECRACKER_VERSION" ]] || fail 'could not identify Firecracker with --version'
    local r2_info
    r2_info="$(python3 - "$REPOSITORY_CONFIG" <<'PY'
import json, sys, tomllib
with open(sys.argv[1], "rb") as fh:
    cfg = tomllib.load(fh)
if cfg.get("snapshot", {}).get("repository_backend") != "oss":
    raise SystemExit("snapshot.repository_backend is not oss")
oss = cfg.get("backend", {}).get("oss", {})
endpoint, bucket = oss.get("endpoint", ""), oss.get("bucket", "")
if not endpoint or not bucket or "r2.cloudflarestorage.com" not in endpoint:
    raise SystemExit("backend.oss is not a Cloudflare R2 endpoint with a bucket")
if not (oss.get("credential_process") or (oss.get("access_key_id") and oss.get("access_key_secret"))):
    raise SystemExit("backend.oss has no credential_process or complete static credentials")
print(json.dumps({"endpoint": endpoint, "bucket": bucket}))
PY
)" || fail 'repository config must select an authenticated Cloudflare R2 OSS backend'
    R2_ENDPOINT="$(jq -r '.endpoint' <<<"$r2_info")"
    R2_BUCKET="$(jq -r '.bucket' <<<"$r2_info")"
    [[ "$CPUS" =~ ^[1-9][0-9]*$ && "$MEMORY_MIB" =~ ^[1-9][0-9]*$ && "$STORAGE_GB" =~ ^[1-9][0-9]*$ ]] \
        || fail 'CPU, memory, and storage values must be positive integers'
}

acquire_lock() {
    mkdir -p "$(dirname "$LOCK_FILE")"
    if command -v flock >/dev/null 2>&1; then
        exec 9>"$LOCK_FILE"
        flock -n 9 || fail "another bake holds $LOCK_FILE"
    else
        LOCK_DIR="${LOCK_FILE}.d"
        mkdir "$LOCK_DIR" 2>/dev/null || fail "another bake holds $LOCK_FILE"
    fi
}

new_alias() {
    if [[ -z "$CANDIDATE_ALIAS" ]]; then
        CANDIDATE_ALIAS="${FAMILY_PREFIX}${EXPECTED_KERNEL//[^A-Za-z0-9]/-}-$(date -u +%Y%m%dT%H%M%SZ)"
    fi
    [[ "$CANDIDATE_ALIAS" == "$FAMILY_PREFIX"* ]] || fail "candidate must be inside $FAMILY_PREFIX"
    [[ "$CANDIDATE_ALIAS" =~ ^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$ ]] || fail 'invalid candidate alias'
    local snapshots
    snapshots="$("$AENV_CLI" snapshot ls --output json)" || fail 'could not list snapshots before bake'
    if jq -e --arg alias "$CANDIDATE_ALIAS" 'any(.[]; ((.names // []) | index($alias)) != null)' <<<"$snapshots" >/dev/null; then
        fail "candidate alias already exists: $CANDIDATE_ALIAS"
    fi
}

build_base_snapshot() {
    local output="$WORK_DIR/golden.json"
    local home="$WORK_DIR/preloop-home"
    mkdir -p "$home"
    log "running existing Preloop build-golden with AgentENV backend"
    PRELOOP_VM_BACKEND=agentenv \
    PRELOOP_AENV_BINARY="$AENV_CLI" \
    PRELOOP_HOME="$home" \
    PRELOOP_REQUIRE_BASE_DIGEST=1 \
    PRELOOP_RUNNER_BASE_IMAGE="$ROOTFS_IMAGE" \
    PRELOOP_GOLDEN_NAME_PREFIX="agentenv-github-x86-$(date +%s)-$$" \
    PRELOOP_RUNNER_CPUS="$CPUS" \
    PRELOOP_RUNNER_MEMORY_MIB="$MEMORY_MIB" \
    PRELOOP_RUNNER_STORAGE_GB="$STORAGE_GB" \
    "$PRELOOP_BIN" build-golden \
        --runner-bundle "$RUNNER_BUNDLE" \
        --base-image "$ROOTFS_IMAGE" \
        --storage-gb "$STORAGE_GB" \
        --output "$output" >/dev/null
    BASE_SNAPSHOT="$(python3 - "$output" <<'PY'
import json, sys
with open(sys.argv[1]) as fh:
    value = json.load(fh)
if value.get("provider") != "agentenv" or not value.get("snapshot"):
    raise SystemExit("build-golden did not produce an AgentENV snapshot descriptor")
print(value["snapshot"])
PY
)" || fail 'could not read AgentENV snapshot descriptor from build-golden'
    log "build-golden published base snapshot: $BASE_SNAPSHOT"
}

guest_exec() {
    local sandbox="$1"; shift
    "$AENV_CLI" exec "$sandbox" -- "$@"
}

guest_capture() {
    local sandbox="$1"; shift
    guest_exec "$sandbox" "$@" 2>/dev/null
}

assert_kernel() {
    local sandbox="$1" actual
    actual="$(guest_capture "$sandbox" uname -r | awk 'NF { v=$0 } END { print v }')" || fail 'guest did not answer uname -r'
    [[ "$actual" == "$EXPECTED_KERNEL" ]] || fail "guest kernel mismatch: got $actual, expected $EXPECTED_KERNEL"
}

validate_clone() {
    local sandbox="$1" runner_out
    local ready=0
    for _ in $(seq 1 120); do
        if guest_capture "$sandbox" /bin/true >/dev/null 2>&1; then ready=1; break; fi
        sleep 1
    done
    [[ "$ready" == 1 ]] || fail 'restored clone did not become exec-ready'
    assert_kernel "$sandbox"
    guest_exec "$sandbox" /bin/bash -lc 'set -eu; command -v git gh curl jq docker dockerd >/dev/null; git --version; gh --version | head -n1; docker --version; dockerd --version' >/dev/null \
        || fail 'restored clone is missing GitHub tools or service binaries'
    local guest_runner=/tmp/agentenv-preloop-runner
    "$AENV_CLI" upload "$sandbox" "$RUNNER_BUNDLE/preloop-runner" "$guest_runner" >/dev/null \
        || fail 'could not upload runner binary for restored-clone validation'
    runner_out="$(guest_capture "$sandbox" /bin/bash -lc "chmod 0755 $(shell_quote "$guest_runner") && $(shell_quote "$guest_runner") --version && rm -f $(shell_quote "$guest_runner")")" \
        || fail 'restored clone runner validation failed'
    [[ -n "$runner_out" ]] || fail 'runner returned no version'
    local guest_probe=/tmp/agentenv-kvm-probe
    "$AENV_CLI" upload "$sandbox" "$KVM_PROBE" "$guest_probe" >/dev/null \
        || fail 'could not upload nested KVM ioctl probe'
    guest_exec "$sandbox" /bin/bash -lc "chmod 0755 $(shell_quote "$guest_probe") && $(shell_quote "$guest_probe") && rm -f $(shell_quote "$guest_probe")" \
        || fail 'nested KVM ioctl probe failed'
    assert_ublk "$sandbox"
}

assert_ublk() {
    # Nested AgentENV means the CI guest becomes a host: it needs the ublk
    # block backend (CONFIG_BLK_DEV_UBLK) and /dev/ublk-control, not just KVM.
    local sandbox="$1" ublk_config ublk_dev
    if [[ "$ALLOW_NON_DOGFOOD" == "1" ]]; then
        NESTED_AGENTENV="skipped-non-dogfood"
        log "guest ublk check skipped (--allow-non-dogfood): candidate is not nested-AgentENV capable"
        return
    fi
    ublk_config="$(guest_capture "$sandbox" /bin/bash -c \
        'zcat /proc/config.gz 2>/dev/null || cat "/boot/config-$(uname -r)" 2>/dev/null' \
        | grep -c '^CONFIG_BLK_DEV_UBLK=[ym]' || true)"
    [[ "$ublk_config" -ge 1 ]] || fail \
        'guest kernel lacks CONFIG_BLK_DEV_UBLK (nested AgentENV needs /dev/ublk-control); rebuild the kernel or pass --allow-non-dogfood'
    ublk_dev="$(guest_capture "$sandbox" /bin/bash -c \
        'modprobe ublk_drv 2>/dev/null; test -c /dev/ublk-control && echo yes' | tr -d '[:space:]')"
    [[ "$ublk_dev" == "yes" ]] || fail \
        'guest has CONFIG_BLK_DEV_UBLK but /dev/ublk-control is missing; nested AgentENV sandboxes cannot start'
    NESTED_AGENTENV="ublk-capable"
    log "guest ublk check passed: CONFIG_BLK_DEV_UBLK set and /dev/ublk-control present"
}

verify_server_metadata() {
    local templates record build_source
    templates="$("$AENV_CLI" template ls --output json)" || fail 'could not read server template metadata'
    record="$(jq -cer --arg alias "$CANDIDATE_ALIAS" '.[] | select((.names // []) | index($alias))' <<<"$templates")" \
        || fail 'candidate alias is not visible in server template metadata'
    SERVER_KERNEL_VERSION="$(jq -r '.kernelVersion // empty' <<<"$record")"
    SERVER_KERNEL_DIGEST="$(jq -r '.kernelImageDigest // empty' <<<"$record")"
    build_source="$(jq -c '.buildSource // {}' <<<"$record")"
    SERVER_ROOTFS_DIGEST="$(jq -r '.imageDigest // empty' <<<"$build_source")"
    [[ "$SERVER_KERNEL_VERSION" == "$EXPECTED_KERNEL" ]] || fail \
        "server metadata kernel mismatch: got $SERVER_KERNEL_VERSION, expected $EXPECTED_KERNEL"
    [[ "$SERVER_KERNEL_DIGEST" == "sha256:$KERNEL_SHA256" || "$SERVER_KERNEL_DIGEST" == "$KERNEL_SHA256" ]] || fail \
        "server metadata kernel digest mismatch: got $SERVER_KERNEL_DIGEST, expected $KERNEL_SHA256"
    [[ -z "$SERVER_ROOTFS_DIGEST" || "$SERVER_ROOTFS_DIGEST" == "$ROOTFS_DIGEST" ]] || fail \
        "server metadata rootfs digest mismatch: got $SERVER_ROOTFS_DIGEST, expected $ROOTFS_DIGEST"
}

capture_candidate() {
    local output
    output="$("$AENV_CLI" snapshot create "$BASE_CLONE" --name "$CANDIDATE_ALIAS")" \
        || fail 'candidate snapshot capture/publication failed'
    CANDIDATE_SNAPSHOT_ID="$(awk '$1 == "Created" && $2 == "snapshot" { print $3; exit }' <<<"$output")"
    [[ -n "$CANDIDATE_SNAPSHOT_ID" ]] || fail 'candidate snapshot output did not contain an ID'
    log "published candidate snapshot: $CANDIDATE_SNAPSHOT_ID"
}

retire_old_candidates() {
    local snapshots sandboxes record id alias in_use
    snapshots="$("$AENV_CLI" snapshot ls --output json)" || fail 'could not enumerate snapshots for retention'
    sandboxes="$("$AENV_CLI" ls --output json)" || fail 'could not enumerate sandboxes for retention safety'
    while IFS= read -r record; do
        id="$(jq -r '.snapshotID' <<<"$record")"; in_use=0
        mapfile -t aliases < <(jq -r '.names[]?' <<<"$record")
        for alias in "${aliases[@]}"; do
            if [[ ",$PROTECTED_ALIASES," == *",$alias,"* ]] || jq -e --arg id "$id" --arg alias "$alias" 'any(.[]; (.templateID == $id) or (.alias == $alias))' <<<"$sandboxes" >/dev/null; then
                in_use=1
            fi
        done
        [[ "$in_use" -eq 0 ]] || { RETENTION_SKIPPED+=("$id:in-use"); continue; }
        if "$AENV_CLI" template delete "$id" >/dev/null 2>&1; then RETENTION_DELETED+=("$id"); else RETENTION_SKIPPED+=("$id:delete-failed"); fi
    done < <(jq -c --arg prefix "$FAMILY_PREFIX" --arg keep "$CANDIDATE_ALIAS" '.[] | select(any((.names // [])[]?; startswith($prefix))) | select(any((.names // [])[]?; . == $keep) | not) | select(all((.names // [])[]?; startswith($prefix)))' <<<"$snapshots")
}

write_provenance() {
    [[ -n "$PROVENANCE_OUTPUT" ]] || PROVENANCE_OUTPUT="$PWD/agentenv-github-x86-${CANDIDATE_ALIAS}.provenance.json"
    local cfg_hash deleted skipped
    cfg_hash="$(sha256_file "$REPOSITORY_CONFIG")"
    deleted="$(printf '%s\n' "${RETENTION_DELETED[@]}" | jq -Rsc 'split("\n")|map(select(length>0))')"
    skipped="$(printf '%s\n' "${RETENTION_SKIPPED[@]}" | jq -Rsc 'split("\n")|map(select(length>0))')"
    mkdir -p "$(dirname "$PROVENANCE_OUTPUT")"
    jq -n --arg generated_at "$(date -u +%Y-%m-%dT%H:%M:%SZ)" --arg alias "$CANDIDATE_ALIAS" --arg id "$CANDIDATE_SNAPSHOT_ID" \
      --arg rootfs "$ROOTFS_IMAGE" --arg digest "$ROOTFS_DIGEST" --arg pin "$OFFICIAL_IMAGE_PIN" --arg toml "$OFFICIAL_IMAGE_TOML" \
      --arg toml_sha256 "$OFFICIAL_IMAGE_TOML_SHA256" --arg kernel "$KERNEL_IMAGE" --arg kernel_sha256 "$KERNEL_SHA256" \
      --arg expected_kernel "$EXPECTED_KERNEL" --arg firecracker "$FIRECRACKER_BINARY" --arg firecracker_sha256 "$FIRECRACKER_SHA256" \
      --arg firecracker_version "$FIRECRACKER_VERSION" --arg backend "oss" --arg endpoint "$R2_ENDPOINT" --arg bucket "$R2_BUCKET" \
      --arg config "$REPOSITORY_CONFIG" --arg config_sha256 "$cfg_hash" --arg family "$FAMILY_PREFIX" \
      --arg rootfs_source_label "$ROOTFS_SOURCE_LABEL" --arg rootfs_version_label "$ROOTFS_VERSION_LABEL" \
      --arg server_kernel "$SERVER_KERNEL_VERSION" --arg server_kernel_digest "$SERVER_KERNEL_DIGEST" --arg server_rootfs_digest "$SERVER_ROOTFS_DIGEST" \
      --argjson deleted "$deleted" --argjson skipped "$skipped" --arg nested "$NESTED_AGENTENV" \
      '{schemaVersion:1,generatedAt:$generated_at,candidate:{alias:$alias,snapshotID:$id},rootfs:{image:$rootfs,digest:$digest,officialAmd64Pin:$pin,officialImageToml:$toml,officialImageTomlSha256:$toml_sha256,sourceLabel:$rootfs_source_label,versionLabel:$rootfs_version_label},kernel:{image:$kernel,sha256:$kernel_sha256,expectedUnameRelease:$expected_kernel,serverKernelVersion:$server_kernel,serverKernelDigest:$server_kernel_digest,serverRootfsDigest:$server_rootfs_digest},firecracker:{binary:$firecracker,sha256:$firecracker_sha256,version:$firecracker_version},snapshotRepository:{backendDeclared:$backend,endpoint:$endpoint,bucket:$bucket,config:$config,configSha256:$config_sha256,backendEvidence:"operator-supplied active-config path; AgentENV API does not expose backend identity"},retention:{familyPrefix:$family,deletedSnapshotIDs:$deleted,skippedSnapshotIDs:$skipped,managedLayersGarbageCollected:false},validation:{coldBoot:true,restoredClone:true,serverKernelMetadataVerified:true,productionPoolSwitched:false,nestedAgentENV:$nested}}' > "$PROVENANCE_OUTPUT"
}

main() {
    parse_args "$@"
    require_cmd python3; require_cmd jq; require_cmd sha256sum; require_cmd awk; require_cmd sleep
    WORK_DIR="$(mktemp -d "${TMPDIR:-/tmp}/agentenv-github-x86.XXXXXX")"
    acquire_lock; prepare_credentials; read_official_pin; verify_rootfs_manifest; verify_host_and_r2; new_alias
    build_base_snapshot
    BASE_CLONE="$("$AENV_CLI" start "$BASE_SNAPSHOT" --timeout "$TIMEOUT_SECS" -d | awk 'NF { v=$NF } END { print v }')"
    [[ -n "$BASE_CLONE" ]] || fail 'could not start build-golden snapshot clone'
    validate_clone "$BASE_CLONE"
    capture_candidate
    "$AENV_CLI" delete "$BASE_CLONE" >/dev/null 2>&1 || true; BASE_CLONE=""
    CANDIDATE_CLONE="$("$AENV_CLI" start "$CANDIDATE_ALIAS" --timeout "$TIMEOUT_SECS" -d | awk 'NF { v=$NF } END { print v }')"
    [[ -n "$CANDIDATE_CLONE" ]] || fail 'could not restore candidate alias'
    validate_clone "$CANDIDATE_CLONE"
    verify_server_metadata
    if "$AENV_CLI" template delete "$BASE_SNAPSHOT" >/dev/null 2>&1; then
        BASE_SNAPSHOT=""
    else
        fail 'candidate validated but temporary build-golden snapshot could not be deleted'
    fi
    retire_old_candidates
    write_provenance
    log "validated inactive candidate $CANDIDATE_ALIAS"
}

main "$@"
