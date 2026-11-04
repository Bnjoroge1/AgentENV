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
UBLK_PROBE="${AENV_GITHUB_X86_UBLK_PROBE:-}"
CI_RUNTIME_DIR="${AENV_GITHUB_X86_CI_RUNTIME_DIR:-}"
CANDIDATE_ALIAS="${AENV_GITHUB_X86_CANDIDATE_ALIAS:-}"
ALLOW_NON_DOGFOOD="${AENV_GITHUB_X86_ALLOW_NON_DOGFOOD:-0}"
PROVENANCE_OUTPUT="${AENV_GITHUB_X86_PROVENANCE_OUTPUT:-}"
FAMILY_PREFIX="${AENV_GITHUB_X86_GOLDEN_FAMILY_PREFIX:-preloop-x86-github24-}"
PROTECTED_ALIASES="${AENV_GITHUB_X86_PROTECTED_ALIASES:-preloop-x86-24-04-16g}"
LOCK_FILE="${AENV_GITHUB_X86_LOCK_FILE:-${TMPDIR:-/tmp}/agentenv-github-x86-golden.lock}"
# The captured candidate permanently reports this tuple: AgentENV persists the
# resources in the snapshot and a restore ignores later requests, so the values
# here are what every sandbox from the alias will have. They match hosted
# ubuntu-24.04 (4 vCPU, 16 GiB) and the engine's runner disk. verify_clone_shape
# checks both started clones against them.
STORAGE_GB="${AENV_GITHUB_X86_STORAGE_GB:-128}"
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
UBLK_PROBE_CHECK="not-run"
CI_RUNTIME_SEEDED=""
GUEST_KVM_ACCESS="not-applied"
KERNEL_SERVER_VERIFIED=false
KERNEL_SERVER_CHECK="not run"
ROOTFS_SOURCE_LABEL=""
ROOTFS_VERSION_LABEL=""
R2_ENDPOINT=""
R2_BUCKET=""
RETENTION_DELETED=()
RETENTION_SKIPPED=()
ROOTFS_SERVER_CHECK='not-run'
PARITY_RESERVOIR_BASE='{"status":"not-run"}'
PARITY_RESERVOIR_CANDIDATE='{"status":"not-run"}'
SHAPE_BASE='{"status":"not-run"}'
SHAPE_CANDIDATE='{"status":"not-run"}'
MODULES_METADATA_DIR="${AENV_GITHUB_X86_MODULES_METADATA_DIR:-}"
MODULES_DIR="${AENV_GITHUB_X86_MODULES_DIR:-}"
MODULES_ARCHIVE=""
MODULES_ARCHIVE_SHA256=""
MODULES_FILE_COUNT=0
KERNEL_DIR_NAME=""
MODULES_BUILTIN_FILE=""
MODULES_BUILTIN_SHA256=""
MODULES_BUILTIN_MODINFO_FILE=""
MODULES_BUILTIN_MODINFO_SHA256=""
GUEST_KERNEL_RELEASE=""
GUEST_MODULES_DEPMOD_RC=""
GUEST_MODULE_PROBES_BASE='[]'
GUEST_MODULE_PROBES_CANDIDATE='[]'
# Guest systemd evidence recorded in provenance (finalize_guest_systemd_boot, verify_guest_systemd_boot).
GUEST_SYSTEMD_BOOT_BASE='null'
GUEST_SYSTEMD_BOOT_CANDIDATE='null'
# Built-in features every guest must resolve through modprobe. ublk_drv is added when
# nested AgentENV is required (see verify_guest_module_metadata).
GUEST_BUILTIN_MODULES=(overlay tun fuse nbd)
GUEST_ABSENT_MODULE=aenv_bake_absent_module
# Runs in the guest as the runner: per module name, a dry-run modprobe and a real
# modprobe through sudo. Prints "name dry_run_rc load_rc" for each name.
# shellcheck disable=SC2016
GUEST_MODPROBE_PROBE='
for name in "$@"; do
    dry=0; load=0
    modprobe -n -v "$name" >/dev/null 2>&1 || dry=$?
    sudo -n modprobe "$name" >/dev/null 2>&1 || load=$?
    echo "$name $dry $load"
done
'

# Runs as the runner in a restored clone and prints one key=value line per
# observable of the guest-parity fixes this cycle adds. Those fixes live in
# Preloop's per-machine bootstrap rather than in the image, so the bake records
# their state and warns (see verify_parity_reservoir).
# shellcheck disable=SC2016
GUEST_PARITY_PROBE='
set -u
printf "resolvTarget=%s\n" "$(readlink -f /etc/resolv.conf 2>/dev/null || printf missing)"
printf "resolvNameservers=%s\n" "$(sed -n "s/^nameserver[[:space:]]*//p" /etc/resolv.conf 2>/dev/null | tr "\n" " ")"
printf "resolvedUpstreams=%s\n" "$(resolvectl dns 2>/dev/null | sed -n "s/^Global:[[:space:]]*//p")"
printf "pingMode=%s\n" "$(stat -c %A /usr/bin/ping 2>/dev/null || printf missing)"
caps="$(getcap /usr/bin/ping 2>/dev/null || true)"
printf "pingCapabilities=%s\n" "${caps:-none}"
/usr/bin/ping -c1 -W2 127.0.0.1 >/dev/null 2>&1
printf "pingRunnerRc=%s\n" "$?"
printf "hostsBakeLeak=%s\n" "$(grep -c -E "10[.]1[.]0[.]|cloudapp[.]net" /etc/hosts 2>/dev/null || printf 0)"
if [ -r /etc/docker/daemon.json ]; then
    printf "dockerDaemonJson=%s\n" "$(tr -d "\n" < /etc/docker/daemon.json)"
else
    printf "dockerDaemonJson=absent\n"
fi
'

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
  --kernel-image PATH            Installed guest kernel image (hashed only); its
                                 directory is named for uname -r and holds modules.builtin
  --expected-kernel UNAME        Exact uname -r expected in restored guests
  --firecracker-binary PATH      Firecracker binary used by AgentENV
  --repository-config PATH       Readable AgentENV config with OSS/R2 backend

Optional:
  --rootfs-image IMAGE           Digest-pinned runner-images mirror reference
  --rootfs-source-ref IMAGE      Official amd64 pin authorizing a mirror
  --candidate-alias ALIAS        New alias under preloop-x86-github24-
  --family-prefix PREFIX        Alias family retained newest-only
  --protected-aliases A,B        Additional aliases excluded from retention
  --storage-gb GIB               Builder guest storage (default: 128)
  --memory-mib MIB               Builder memory (default: 16384)
  --cpus COUNT                   Builder vCPUs (default: 4)
  --timeout SECONDS              Sandbox TTL (default: 3600)
  --provenance-output PATH       Provenance JSON output path
  --kvm-probe PATH               Static KVM ioctl probe executable
  --ublk-probe PATH              Static ublk ABI probe (required unless --allow-non-dogfood);
                                 it must create and delete a ublk device through the
                                 ioctl-encoded control commands AgentENV uses
  --ci-runtime-dir DIR           Seed the pinned kernel and Firecracker/helper into the
                                 golden at DIR (absolute guest path), for the nested
                                 AgentENV CI jobs to install from the image
  --modules-metadata-dir DIR     modules.builtin[.modinfo] directory (default: kernel image dir)
  --modules-dir DIR              Full installed module tree to copy into the golden
                                 (/lib/modules/<uname>); enables loadable-module parity
  --regctl PATH                  regctl for OCI manifest/config provenance
  --allow-non-dogfood            Skip the guest ublk check and its ublk_drv probe (candidate
                                 cannot host nested AgentENV; KVM and other module probes still run)
  -h, --help                     Show this help

AENV_URL/AENV_API_KEY may be supplied for a temporary 0600 aenv credential
file; otherwise the existing `aenv auth` credentials are used.
EOF
}

fail() { printf 'error: %s\n' "$*" >&2; exit 1; }

# Highest GLIBC symbol version a dynamically linked binary requires, as
# "2.<minor>" (empty for a static binary). Catches a runner bundle built on a
# newer distro before it is uploaded into a guest that cannot run it; the fix is
# to build with `cargo zigbuild` (as release-runner.yml does) or to use the
# released preloop-runner asset.
runner_max_glibc() {
    strings "$1" 2>/dev/null | grep -oE 'GLIBC_2\.[0-9]+' | sort -V | tail -n1 | sed 's/^GLIBC_//'
}

version_le() { # version_le A B -> true when A <= B (GNU sort -V)
    [ "$(printf '%s\n%s\n' "$1" "$2" | sort -V | tail -n1)" = "$2" ]
}

# Fail before any guest starts when the bundle runner needs a newer glibc than
# the rootfs series provides. The runner is only used for the bake's restored
# clone validation; production ships the low-glibc release asset.
verify_runner_glibc() {
    local runner="$RUNNER_BUNDLE/preloop-runner" max
    max="$(runner_max_glibc "$runner")"
    [ -n "$max" ] || return 0   # static runner: nothing to compare
    if ! version_le "$max" "$SERIES_GLIBC"; then
        fail "runner bundle requires GLIBC_$max but $ROOTFS_VERSION_LABEL provides $SERIES_GLIBC; build the runner with cargo zigbuild or point --runner-bundle at the released preloop-runner asset"
    fi
    log "runner bundle $runner requires GLIBC_$max <= series $ROOTFS_VERSION_LABEL ($SERIES_GLIBC)"
}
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
            --ublk-probe) UBLK_PROBE="$2"; shift 2 ;;
            --ci-runtime-dir) CI_RUNTIME_DIR="$2"; shift 2 ;;
            --regctl) REGCTL_BIN="$2"; shift 2 ;;
            --modules-metadata-dir) MODULES_METADATA_DIR="$2"; shift 2 ;;
            --modules-dir) MODULES_DIR="$2"; shift 2 ;;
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
    [[ "$source" == https://github.com/preloopdev/runner-image-blobs/tree/* ]] \
        || [[ "$source" == https://github.com/ChristopherHX/runner-image-blobs/tree/* ]] \
        || [[ "$source" == https://github.com/preloopdev/gh-runner-images* ]] || fail \
        'rootfs config is not sourced from a pinned runner-image-blobs or gh-runner-images tree'
    [[ "$version" == ubuntu2[246]*amd64 || "$version" == ubuntu2[246]*x86_64 ]] || fail \
        'rootfs config is not an Ubuntu 22.04/24.04/26.04 x86_64 runner export'
    ROOTFS_SOURCE_LABEL="$source"
    ROOTFS_VERSION_LABEL="$version"
    case "$version" in
        ubuntu22*) SERIES_GLIBC=2.35 ;;
        ubuntu24*) SERIES_GLIBC=2.39 ;;
        ubuntu26*) SERIES_GLIBC=2.41 ;;
        *) SERIES_GLIBC=2.39 ;;
    esac
    jq -e . <<<"$manifest" >/dev/null || fail 'rootfs manifest is invalid JSON'
}

verify_kernel_metadata() {
    # The kernel image directory is named for the release the guest must boot, and
    # the kernel build's module index sits next to vmlinux.bin. Both are checked
    # here, before any sandbox exists, and against the guest's uname -r later.
    KERNEL_DIR_NAME="$(basename "$(dirname "$KERNEL_IMAGE")")"
    [[ "$KERNEL_DIR_NAME" == "$EXPECTED_KERNEL" ]] || fail \
        "kernel image directory '$KERNEL_DIR_NAME' does not match --expected-kernel '$EXPECTED_KERNEL'; install the image as <release>/vmlinux.bin"
    MODULES_METADATA_DIR="${MODULES_METADATA_DIR:-$(dirname "$KERNEL_IMAGE")}"
    if [[ -n "$MODULES_DIR" ]]; then
        [[ -d "$MODULES_DIR" ]] || fail "modules directory does not exist: $MODULES_DIR"
        [[ "$(basename "$MODULES_DIR")" == "$EXPECTED_KERNEL" ]] || fail \
            "modules directory '$(basename "$MODULES_DIR")' does not match --expected-kernel '$EXPECTED_KERNEL'"
        for f in modules.dep modules.alias modules.builtin; do
            [[ -s "$MODULES_DIR/$f" ]] || fail "full module tree is missing $MODULES_DIR/$f"
        done
        MODULES_METADATA_DIR="$MODULES_DIR"
        MODULES_FILE_COUNT="$(find "$MODULES_DIR/kernel" -type f \( -name '*.ko' -o -name '*.ko.gz' -o -name '*.ko.xz' -o -name '*.ko.zst' \) | wc -l | tr -d ' ')"
        [[ "$MODULES_FILE_COUNT" -gt 100 ]] || fail "full module tree has only $MODULES_FILE_COUNT loadable modules"
    fi
    MODULES_BUILTIN_FILE="$MODULES_METADATA_DIR/modules.builtin"
    [[ -s "$MODULES_BUILTIN_FILE" ]] || fail \
        "modules.builtin is missing or empty in $MODULES_METADATA_DIR; the kernel build must ship it next to vmlinux.bin, and the bake does not run without it"
    if grep -qvE '^kernel/[^[:space:]]+[.]ko$' "$MODULES_BUILTIN_FILE"; then
        fail "$MODULES_BUILTIN_FILE is not a modules.builtin list: every line must be kernel/<path>.ko"
    fi
    MODULES_BUILTIN_SHA256="$(sha256_file "$MODULES_BUILTIN_FILE")"
    MODULES_BUILTIN_MODINFO_FILE="$MODULES_METADATA_DIR/modules.builtin.modinfo"
    if [[ -e "$MODULES_BUILTIN_MODINFO_FILE" ]]; then
        [[ -s "$MODULES_BUILTIN_MODINFO_FILE" ]] || fail "$MODULES_BUILTIN_MODINFO_FILE is empty"
        MODULES_BUILTIN_MODINFO_SHA256="$(sha256_file "$MODULES_BUILTIN_MODINFO_FILE")"
    else
        MODULES_BUILTIN_MODINFO_FILE=""
    fi
    log "module metadata from $MODULES_METADATA_DIR: modules.builtin sha256=$MODULES_BUILTIN_SHA256"
}

verify_host_and_r2() {
    [[ -s "$KERNEL_IMAGE" ]] || fail 'kernel image missing; install the selected guest kernel before running the bake'
    [[ -n "$EXPECTED_KERNEL" ]] || fail '--expected-kernel is required; host file swaps are never assumed to affect guests'
    verify_kernel_metadata
    [[ -x "$FIRECRACKER_BINARY" ]] || fail 'Firecracker binary is missing or not executable'
    [[ -d "$RUNNER_BUNDLE" && -x "$RUNNER_BUNDLE/preloop-runner" ]] || fail \
        'runner bundle must contain an executable preloop-runner'
    verify_runner_glibc
    [[ -x "$PRELOOP_BIN" ]] || fail 'Preloop CLI is missing or not executable'
    [[ -x "$AENV_CLI" ]] || fail 'aenv CLI is missing or not executable'
    [[ -x "$KVM_PROBE" ]] || fail 'static KVM ioctl probe is required (--kvm-probe)'
    if [[ "$ALLOW_NON_DOGFOOD" != "1" ]]; then
        [[ -x "$UBLK_PROBE" ]] || fail 'static ublk ABI probe is required (--ublk-probe)'
    fi
    if [[ -n "$CI_RUNTIME_DIR" ]]; then
        [[ "$CI_RUNTIME_DIR" == /* ]] || fail '--ci-runtime-dir must be an absolute guest path'
    fi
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
    [[ "$actual" == "$KERNEL_DIR_NAME" ]] || fail "guest kernel $actual does not match the kernel image directory $KERNEL_DIR_NAME"
    GUEST_KERNEL_RELEASE="$actual"
}

# The official runner image ships /dev/kvm as root:kvm 0660 (the guest's default
# udev rule) and the runner user outside the kvm group, and `aenv exec` starts
# processes with only the user's primary group, so the runner cannot open
# /dev/kvm. Preloop's golden contract does not run for the official image.
# Mirror GitHub's hosted-runner rule (MODE 0666) and group membership on the
# BASE clone only, before capture: the candidate clone is validated without
# this step, which proves the change survived the snapshot.
finalize_guest_kvm_access() {
    local sandbox="$1"
    log 'granting the runner /dev/kvm access in the base clone before capture'
    guest_exec "$sandbox" sudo -n sh -c '
        set -eu
        getent group kvm >/dev/null || groupadd -r kvm
        id -nG runner | tr " " "\n" | grep -qx kvm || usermod -aG kvm runner
        chgrp kvm /dev/kvm
        chmod 0666 /dev/kvm
        modprobe fuse >/dev/null 2>&1 || true
        modprobe tun >/dev/null 2>&1 || true
        [ -e /dev/fuse ] || mknod -m 0666 /dev/fuse c 10 229
        [ -e /dev/net/tun ] || { install -d -m 0755 /dev/net; mknod -m 0666 /dev/net/tun c 10 200; }
        chmod 0666 /dev/fuse /dev/net/tun
        install -d /etc/udev/rules.d
        printf "KERNEL==\"kvm\", GROUP=\"kvm\", MODE=\"0666\", OPTIONS+=\"static_node=kvm\"\n" > /etc/udev/rules.d/99-preloop-kvm.rules
        [ "$(stat -c %a /dev/kvm)" = 666 ]
        getent group kvm | grep -qE "(:|,)runner(,|$)"
    ' || fail 'could not grant the runner /dev/kvm access in the base clone'
    GUEST_KVM_ACCESS="world-rw-0666+runner-in-kvm-group (applied by bake finalize step)"
}

# Built-in kernel features are not loadable modules: modprobe resolves them only
# through the module index under /lib/modules/<uname -r>, and the official runner
# image has none for this kernel. Install the kernel build's modules.builtin (and
# modules.builtin.modinfo when shipped) on the base clone before capture, index it
# with depmod, and verify. Built-in modules ignore module parameters (nbd
# nbds_max=64 has no effect; only the nbd.nbds_max boot argument sets it), so the
# bake proves resolution, not parameter values.
finalize_guest_module_metadata() {
    local sandbox="$1" kver="$2" depmod_rc=0 depmod_out
    local guest_builtin=/tmp/agentenv-modules.builtin
    local guest_modinfo=/tmp/agentenv-modules.builtin.modinfo
    local guest_archive=/tmp/agentenv-modules.tar.gz
    if [[ -n "$MODULES_DIR" ]]; then
        log "installing full kernel module tree for $kver ($MODULES_FILE_COUNT modules) in the base clone before capture"
        MODULES_ARCHIVE="$WORK_DIR/modules-$kver.tar.gz"
        tar -C "$(dirname "$MODULES_DIR")" -czf "$MODULES_ARCHIVE" "$(basename "$MODULES_DIR")"
        MODULES_ARCHIVE_SHA256="$(sha256_file "$MODULES_ARCHIVE")"
        "$AENV_CLI" upload "$sandbox" "$MODULES_ARCHIVE" "$guest_archive" >/dev/null \
            || fail 'could not upload full kernel module tree to the base clone'
        # shellcheck disable=SC2016
        guest_exec "$sandbox" sudo -n sh -c '
            set -eu
            install -d -m 0755 -o root -g root /lib/modules
            tar -xzf "$1" -C /lib/modules
            rm -f "$1"
            test -s "/lib/modules/$2/modules.dep"
            test -s "/lib/modules/$2/modules.builtin"
        ' sh "$guest_archive" "$kver" || fail 'could not install full kernel module tree in the base clone'
    else
        log "installing modules.builtin for $kver in the base clone before capture"
        "$AENV_CLI" upload "$sandbox" "$MODULES_BUILTIN_FILE" "$guest_builtin" >/dev/null \
            || fail 'could not upload modules.builtin to the base clone'
        if [[ -n "$MODULES_BUILTIN_MODINFO_FILE" ]]; then
            "$AENV_CLI" upload "$sandbox" "$MODULES_BUILTIN_MODINFO_FILE" "$guest_modinfo" >/dev/null \
                || fail 'could not upload modules.builtin.modinfo to the base clone'
        fi
        # shellcheck disable=SC2016
        guest_exec "$sandbox" sudo -n sh -c '
            set -eu
            dir="/lib/modules/$1"
            install -d -m 0755 -o root -g root "$dir"
            install -m 0644 -o root -g root "$2" "$dir/modules.builtin"
            if [ -f "$3" ]; then install -m 0644 -o root -g root "$3" "$dir/modules.builtin.modinfo"; fi
            rm -f "$2" "$3"
        ' sh "$kver" "$guest_builtin" "$guest_modinfo" || fail 'could not install modules.builtin in the base clone'
    fi
    depmod_out="$(guest_exec "$sandbox" sudo -n depmod -a "$kver" 2>&1)" || depmod_rc=$?
    GUEST_MODULES_DEPMOD_RC="$depmod_rc"
    [[ "$depmod_rc" -eq 0 ]] || fail "depmod -a $kver failed (rc $depmod_rc): $depmod_out"
    [[ -z "$depmod_out" ]] || log "depmod -a $kver: $depmod_out"
    verify_guest_module_metadata base "$sandbox" "$kver"
}

# Proves the index the guest resolves is the one the bake installed: the index
# files match the host copies (owner, mode, sha256), depmod wrote
# modules.builtin.bin, and every built-in feature resolves through a dry-run
# modprobe (as the runner) and a real modprobe (through sudo), while an absent
# name fails both ways. Runs after the install on the base clone and again on the
# restored candidate.
verify_guest_module_metadata() {
    local label="$1" sandbox="$2" kver="$3" dir name dry load expect ok count failed
    local names=("${GUEST_BUILTIN_MODULES[@]}") probe_out probes='[]'
    dir="/lib/modules/$kver"
    [[ "$ALLOW_NON_DOGFOOD" == "1" ]] || names+=(ublk_drv)
    if [[ -n "$MODULES_DIR" ]]; then
        guest_exec "$sandbox" test -s "$dir/modules.dep" >/dev/null 2>&1 || fail \
            "guest $label clone: $dir/modules.dep is missing"
        local guest_module_count
        guest_module_count="$(guest_capture "$sandbox" sh -c \
            'find "$1/kernel" -type f \( -name "*.ko" -o -name "*.ko.gz" -o -name "*.ko.xz" -o -name "*.ko.zst" \) | wc -l' sh "$dir" \
            | tr -d ' ')" || fail "guest $label clone: could not count installed modules"
        [[ "$guest_module_count" == "$MODULES_FILE_COUNT" ]] || fail \
            "guest $label clone: $guest_module_count modules installed, expected $MODULES_FILE_COUNT"
        log "guest $label clone: full module tree present ($guest_module_count modules)"
    fi
    guest_exec "$sandbox" test -s "$dir/modules.builtin.bin" >/dev/null 2>&1 || fail \
        "guest $label clone: $dir/modules.builtin.bin is missing; depmod did not index the built-in modules"
    verify_guest_module_file "$label" "$sandbox" "$dir/modules.builtin" "$MODULES_BUILTIN_SHA256"
    if [[ -n "$MODULES_BUILTIN_MODINFO_FILE" ]]; then
        verify_guest_module_file "$label" "$sandbox" "$dir/modules.builtin.modinfo" "$MODULES_BUILTIN_MODINFO_SHA256"
    fi
    probe_out="$(guest_capture "$sandbox" sh -c "$GUEST_MODPROBE_PROBE" probe "${names[@]}" "$GUEST_ABSENT_MODULE")" \
        || fail "guest $label clone: modprobe probe did not run"
    while IFS=' ' read -r name dry load; do
        expect=present; ok=false
        if [[ "$name" == "$GUEST_ABSENT_MODULE" ]]; then
            expect=absent
            if [[ "$dry" -ne 0 && "$load" -ne 0 ]]; then ok=true; fi
        elif [[ "$dry" -eq 0 && "$load" -eq 0 ]]; then
            ok=true
        fi
        probes="$(jq -c --arg m "$name" --arg e "$expect" --argjson d "$dry" --argjson l "$load" --argjson ok "$ok" \
            '. + [{module:$m, expect:$e, modprobeDryRunRc:$d, sudoModprobeRc:$l, ok:$ok}]' <<<"$probes")"
    done <<<"$probe_out"
    count="$(jq length <<<"$probes")"
    [[ "$count" -eq $(( ${#names[@]} + 1 )) ]] || fail \
        "guest $label clone: modprobe probe returned $count rows, expected $(( ${#names[@]} + 1 ))"
    failed="$(jq -r '[.[] | select(.ok | not) | "\(.module) expect=\(.expect) dryRunRc=\(.modprobeDryRunRc) sudoRc=\(.sudoModprobeRc)"] | join("; ")' <<<"$probes")"
    [[ -z "$failed" ]] || fail "guest $label clone: modprobe does not resolve as required: $failed"
    case "$label" in
        base) GUEST_MODULE_PROBES_BASE="$probes" ;;
        candidate) GUEST_MODULE_PROBES_CANDIDATE="$probes" ;;
        *) fail "internal: unknown module verification label: $label" ;;
    esac
    log "guest $label clone: module metadata verified ($count modprobe rows; index sha256 matches host)"
}

# Owner, mode, and sha256 of one installed module-index file, checked against the host.
verify_guest_module_file() {
    local label="$1" sandbox="$2" path="$3" want_sha256="$4" out mode owner group guest_sha256
    # shellcheck disable=SC2016
    out="$(guest_capture "$sandbox" sh -c 'set -eu; stat -c "%a %U %G" "$1"; sha256sum "$1"' sh "$path")" \
        || fail "guest $label clone: cannot stat or hash $path"
    IFS=' ' read -r mode owner group <<<"$(head -n1 <<<"$out")"
    guest_sha256="$(tail -n1 <<<"$out" | awk '{ print $1 }')"
    [[ "$mode $owner $group" == "644 root root" ]] || fail \
        "guest $label clone: $path is mode $mode owner $owner group $group, expected 0644 root root"
    [[ "$guest_sha256" == "$want_sha256" ]] || fail \
        "guest $label clone: $path sha256 $guest_sha256 does not match the host copy $want_sha256"
}

# A captured candidate permanently reports the resources it was built with:
# AgentENV persists the tuple in the snapshot and a restore passes no resource
# flags, so a candidate baked with the wrong shape can never be resized from the
# engine environment. `aenv snapshot ls` exposes no resource fields, so the shape
# is read from the server's sandbox listing for the running clone. The build
# clone is only reported (build-golden may legitimately answer differently); the
# restored candidate must match the bake's own flags exactly.
verify_clone_shape() {
    local label="$1" sandbox="$2" mode="$3" listing record shape_json want_disk message
    want_disk=$((STORAGE_GB * 1024))
    listing="$("$AENV_CLI" ls --output json)" || fail "could not read sandbox listings for the $label shape check"
    record="$(jq -c --arg id "$sandbox" '.[] | select(.sandboxID == $id)' <<<"$listing" | head -n1)"
    [[ -n "$record" ]] || fail "$label clone $sandbox is not in the sandbox listing; cannot verify its resource shape"
    local actual_cpus actual_memory actual_disk
    actual_cpus="$(jq -r '.cpuCount // empty' <<<"$record")"
    actual_memory="$(jq -r '.memoryMB // empty' <<<"$record")"
    actual_disk="$(jq -r '.diskSizeMB // empty' <<<"$record")"
    [[ -n "$actual_cpus" && -n "$actual_memory" && -n "$actual_disk" ]] || fail \
        "$label clone $sandbox reports no cpuCount/memoryMB/diskSizeMB; the server sandbox listing changed"
    shape_json="$(jq -c -n --argjson cpus "$actual_cpus" --argjson memory "$actual_memory" --argjson disk "$actual_disk" \
        '{cpuCount:$cpus, memoryMiB:$memory, diskMiB:$disk}')"
    message="$label clone $sandbox reports ${actual_cpus} vCPU / ${actual_memory} MiB / ${actual_disk} MiB, wanted ${CPUS} vCPU / ${MEMORY_MIB} MiB / ${want_disk} MiB"
    if [[ "$actual_cpus" == "$CPUS" && "$actual_memory" == "$MEMORY_MIB" && "$actual_disk" == "$want_disk" ]]; then
        log "$message (verified)"
    elif [[ "$mode" == fail ]]; then
        fail "$message; a snapshot's resources are immutable on restore, so the captured candidate would keep the wrong shape"
    else
        log "warning: $message (not enforced on the build clone)"
    fi
    case "$label" in
        base) SHAPE_BASE="$shape_json" ;;
        candidate) SHAPE_CANDIDATE="$shape_json" ;;
        *) fail "internal: unknown shape label: $label" ;;
    esac
}

# Post-restore reservoir of the guest-parity fixes this cycle adds. They live in
# Preloop's per-machine bootstrap, not in this image, so the bake records what a
# bare restored clone shows and warns on a regression instead of failing. All of
# it was measured on cpane (see docs/src/internals/bake-cpane-runbook.md):
#   - the golden's /etc/resolv.conf is the static file the guest kernel's
#     ipconfig writes from the firecracker `ip=` boot argument, so a container on
#     a user-defined network is given ExtServers host(<that server>) and cannot
#     resolve /etc/hosts-only names. Naming the systemd-resolved stub
#     (127.0.0.53) first makes docker use ExtServers host(127.0.0.53) and
#     resolves them, but on AgentENV resolved takes its upstreams from this file
#     alone (eth0 has no DHCP/systemd-networkd provider): a file that names only
#     127.0.0.53, or a bare symlink to /run/systemd/resolve/stub-resolv.conf,
#     leaves resolved with no upstream and breaks every external lookup while
#     /etc/hosts names still answer. Keeping the non-loopback nameserver on the
#     next line keeps both working across restores and resolved restarts.
#   - /usr/bin/ping is neither capability-tagged nor setuid, so the runner only
#     pings when the guest allows unprivileged ICMP.
#   - /etc/hosts still carries the bake host's Azure mapping.
verify_parity_reservoir() {
    local label="$1" sandbox="$2" out notes_json record
    local resolv_target resolv_nameservers resolv_first resolved_upstreams ping_mode ping_caps ping_rc hosts_leak daemon_json
    local docker_out storage_driver cgroup_driver
    local -a notes=()
    out="$(guest_capture "$sandbox" /bin/sh -c "$GUEST_PARITY_PROBE")" \
        || fail "guest $label clone: parity reservoir probe did not run"
    resolv_target="$(sed -n 's/^resolvTarget=//p' <<<"$out")"
    resolv_nameservers="$(sed -n 's/^resolvNameservers=//p' <<<"$out" | sed -e 's/[[:space:]]*$//')"
    resolved_upstreams="$(sed -n 's/^resolvedUpstreams=//p' <<<"$out" | sed -e 's/[[:space:]]*$//')"
    resolv_first="${resolv_nameservers%% *}"
    ping_mode="$(sed -n 's/^pingMode=//p' <<<"$out")"
    ping_caps="$(sed -n 's/^pingCapabilities=//p' <<<"$out")"
    ping_rc="$(sed -n 's/^pingRunnerRc=//p' <<<"$out")"
    hosts_leak="$(sed -n 's/^hostsBakeLeak=//p' <<<"$out")"
    daemon_json="$(sed -n 's/^dockerDaemonJson=//p' <<<"$out")"
    [[ -n "$resolv_target" ]] || fail "guest $label clone: parity reservoir probe returned no resolv.conf state"
    if [[ "$resolv_target" != /run/systemd/resolve/stub-resolv.conf && "$resolv_first" != 127.0.0.53 ]]; then
        notes+=("resolv.conf ($resolv_target) starts with '${resolv_first:-none}' instead of the systemd-resolved stub 127.0.0.53, so containers on a user-defined network get ExtServers host(${resolv_first:-none}) and cannot resolve /etc/hosts-only names")
    fi
    if [[ -z "$resolved_upstreams" ]]; then
        notes+=("systemd-resolved reports no upstream DNS server (resolvectl dns Global is empty), so every external lookup through the stub fails even though /etc/hosts names still answer; AgentENV's eth0 has no DHCP/systemd-networkd provider, so resolved takes its upstreams from /etc/resolv.conf alone and a file that names only 127.0.0.53 leaves it with none - keep the non-loopback nameserver after 127.0.0.53 (a plain 'nameserver 127.0.0.53' file or a bare symlink to the stub is not enough here) or pin DNS= in /etc/systemd/resolved.conf.d/")
    fi
    if [[ "${ping_rc:-1}" != "0" ]]; then
        notes+=("the runner cannot ping (rc ${ping_rc:-unknown}; mode $ping_mode, capabilities ${ping_caps:-none}); parity expects cap_net_raw+ep or setuid on /usr/bin/ping, or an unprivileged ping_group_range")
    fi
    if [[ "${hosts_leak:-0}" != "0" ]]; then
        notes+=("/etc/hosts still carries ${hosts_leak} line(s) from the bake host (10.1.0.x/cloudapp.net); the leaked Azure mapping must not reach a sandbox")
    fi
    docker_out="$(guest_capture "$sandbox" sudo -n docker info --format '{{.Driver}} {{.CgroupDriver}}' 2>/dev/null || true)"
    if [[ -z "$docker_out" ]]; then
        notes+=("the docker daemon did not answer docker info; container DNS and storage parity are unverified")
    else
        storage_driver="${docker_out%% *}"
        cgroup_driver="${docker_out##* }"
        [[ "$storage_driver" == overlay2 ]] || notes+=("docker storage driver is $storage_driver, expected overlay2")
        [[ "$cgroup_driver" == systemd ]] || notes+=("docker cgroup driver is $cgroup_driver, expected systemd")
    fi
    if [[ -n "$daemon_json" && "$daemon_json" != absent ]] && jq -e '(.dns // []) | length > 0' <<<"$daemon_json" >/dev/null 2>&1; then
        notes+=("/etc/docker/daemon.json pins docker's dns ($(jq -c '.dns' <<<"$daemon_json")); a loopback pin overrides the host-file resolver path and breaks every container lookup, and any pin bypasses /etc/hosts resolution, so prefer the systemd-resolved stub in /etc/resolv.conf")
    fi
    notes_json="$(printf '%s\n' "${notes[@]}" | jq -Rsc 'split("\n") | map(select(length > 0))')"
    record="$(jq -c -n --arg label "$label" --arg resolvTarget "$resolv_target" --arg resolvNameservers "$resolv_nameservers" \
        --arg resolvedUpstreams "$resolved_upstreams" \
        --arg pingMode "$ping_mode" --arg pingCapabilities "$ping_caps" --argjson pingRunnerRc "${ping_rc:-null}" \
        --argjson hostsBakeHostLines "${hosts_leak:-0}" --arg dockerInfo "$docker_out" --arg dockerDaemonJson "$daemon_json" \
        --argjson notes "$notes_json" \
        '{label:$label, verdict:(if ($notes | length) > 0 then "warn" else "ok" end),
          resolvConf:{path:$resolvTarget, nameservers:$resolvNameservers, expectedFirst:"127.0.0.53"}, resolvedUpstreams:$resolvedUpstreams,
          ping:{mode:$pingMode, capabilities:$pingCapabilities, runnerRc:$pingRunnerRc},
          hostsBakeHostLines:$hostsBakeHostLines, docker:{info:$dockerInfo, daemonJson:$dockerDaemonJson}, notes:$notes}')"
    case "$label" in
        base) PARITY_RESERVOIR_BASE="$record" ;;
        candidate) PARITY_RESERVOIR_CANDIDATE="$record" ;;
        *) fail "internal: unknown parity label: $label" ;;
    esac
    local note
    for note in "${notes[@]}"; do
        log "warning: guest $label clone parity: $note"
    done
    log "guest $label clone: parity reservoir recorded ($(jq -r '.verdict' <<<"$record"))"
}

seed_ci_runtime() {
    # Copy the pinned CI runtime into the golden so the nested AgentENV jobs
    # install it from the image instead of downloading it. The layout mirrors
    # the guest deps path:
    #   <dir>/kernel/<kver>/vmlinux.bin
    #   <dir>/firecracker/<fcver>/{firecracker,cpu-template-helper}
    # <fcver> is the version directory name beside the Firecracker binary.
    local sandbox="$1" fc_dir fc_version helper kernel_dir fc_guest_dir
    fc_dir="$(dirname "$FIRECRACKER_BINARY")"
    fc_version="$(basename "$fc_dir")"
    helper="$fc_dir/cpu-template-helper"
    kernel_dir="$CI_RUNTIME_DIR/kernel/$EXPECTED_KERNEL"
    fc_guest_dir="$CI_RUNTIME_DIR/firecracker/$fc_version"
    guest_exec "$sandbox" sudo -n mkdir -p "$kernel_dir" "$fc_guest_dir" >/dev/null \
        || fail "could not create $CI_RUNTIME_DIR in the guest"
    "$AENV_CLI" upload "$sandbox" "$KERNEL_IMAGE" "$kernel_dir/vmlinux.bin" >/dev/null \
        || fail 'could not upload the pinned kernel into the golden'
    "$AENV_CLI" upload "$sandbox" "$FIRECRACKER_BINARY" "$fc_guest_dir/firecracker" >/dev/null \
        || fail 'could not upload the pinned Firecracker into the golden'
    if [[ -x "$helper" ]]; then
        "$AENV_CLI" upload "$sandbox" "$helper" "$fc_guest_dir/cpu-template-helper" >/dev/null \
            || fail 'could not upload cpu-template-helper into the golden'
    fi
    guest_exec "$sandbox" sudo -n /bin/bash -lc \
        "chmod 0755 $(shell_quote "$fc_guest_dir")/firecracker && chown -R runner:runner $(shell_quote "$CI_RUNTIME_DIR")" >/dev/null \
        || fail 'could not finalize the seeded CI runtime permissions'
    CI_RUNTIME_SEEDED="$CI_RUNTIME_DIR kernel=$EXPECTED_KERNEL firecracker=$fc_version"
    log "seeded CI runtime into the golden: $CI_RUNTIME_SEEDED"
}

# Guest systemd boot. The golden is captured while systemd is still booting, and on
# this image that boot never completes: the root fstab UUID and the absent /boot,
# /boot/efi and /mnt devices fail local-fs.target after their 90s device timeouts,
# which queues OnFailure=emergency.target; cloud-init-local then waits forever for
# Azure DHCP on eth0, so sysinit never starts and start jobs are refused as
# destructive. The guest script below is POSIX sh, runs as root in the base clone
# before capture, is idempotent, and prints one SYSTEMD_BOOT_JSON= evidence line.
# See docs "Guest systemd boot" for the unit-by-unit justification.
guest_systemd_settle_script() {
    cat <<'GUEST_SYSTEMD'
set -u
LOG=/var/log/agentenv-systemd-finalize.log
T0=$(date +%s)
say() {
    line="$(date -u +%T) +$(( $(date +%s) - T0 ))s $*"
    echo "$line"
    echo "$line" >>"$LOG" 2>/dev/null || true
}
state() { systemctl is-system-running 2>/dev/null || true; }
jobs_n() { systemctl list-jobs --no-legend 2>/dev/null | wc -l; }
failed_units() { systemctl --failed --plain --no-legend --no-pager 2>/dev/null | awk 'NF { print $1 }' | tr '\n' ' ' | sed 's/ *$//'; }
[ "$(id -u)" = 0 ] || { say "FAIL: must run as root"; exit 1; }
FSTAB_SHA_BEFORE=$(sha256sum /etc/fstab | awk '{print $1}')
B_STATE=$(state); B_JOBS=$(jobs_n); B_FAILED=$(failed_units)
say "before: state=$B_STATE jobs=$B_JOBS failed=[$B_FAILED]"
B_EMERGENCY=false
if systemctl is-active --quiet emergency.target || systemctl is-active --quiet rescue.target; then
    B_EMERGENCY=true
    say "emergency or rescue target is active; it is left by isolating to default.target"
fi
# Cancel queued emergency/rescue jobs before anything can unblock sysinit.
CANCELED=0
for id in $(systemctl list-jobs --no-legend 2>/dev/null | awk '$2 ~ /^(emergency|rescue)\.(target|service)$/ { print $1 }'); do
    systemctl cancel "$id" || { say "FAIL: could not cancel queued job $id"; exit 1; }
    CANCELED=$((CANCELED + 1))
    say "canceled queued job $id"
done
# Root is set up by AgentENV pivot-init (vdb), not by the fstab UUID; no other
# device exists in this VM, so the image fstab keeps only its header.
printf '%s\n' '# GitHub x86 golden (AgentENV): root is mounted by pivot-init before systemd.' >/etc/fstab
install -d /etc/cloud
: >/etc/cloud/cloud-init.disabled
MASKS='cloud-init-local.service cloud-init.service cloud-config.service cloud-final.service cloud-init-hotplugd.socket cloud-init-hotplugd.service hv-kvp-daemon.service hv-fcopy-daemon.service hv-vss-daemon.service walinuxagent.service nvmf-autoconnect.service chrony.service docker.socket docker.service containerd.service ssh.service ssh.socket'
DISABLES='primer.service hosted-compute-agent.service'
for u in $MASKS; do systemctl mask "$u" >/dev/null 2>&1 || { say "FAIL: could not mask $u"; exit 1; }; done
for u in $DISABLES; do systemctl disable "$u" >/dev/null 2>&1 || { say "FAIL: could not disable $u"; exit 1; }; done
systemctl daemon-reload || { say "FAIL: daemon-reload"; exit 1; }
say "masked and disabled units; daemon-reload done"
systemctl stop $MASKS $DISABLES >/dev/null 2>&1 || true
STALE='dev-disk-by\x2dlabel-BOOT.device dev-disk-by\x2duuid-8973\x2d8468.device dev-disk-cloud-azure_resource\x2dpart1.device sys-devices-virtual-misc-vmbus\x21hv_kvp.device systemd-fsck@dev-disk-by\x2dlabel-BOOT.service systemd-fsck@dev-disk-by\x2duuid-8973\x2d8468.service systemd-fsck@dev-disk-cloud-azure_resource\x2dpart1.service mnt.mount boot.mount boot-efi.mount'
systemctl stop $STALE >/dev/null 2>&1 || true
systemctl reset-failed >/dev/null 2>&1 || true
if [ "$B_EMERGENCY" = true ]; then
    systemctl isolate default.target || { say "FAIL: could not isolate to default.target"; exit 1; }
    say "left emergency mode: isolated to default.target"
else
    systemctl start local-fs.target || { say "FAIL: local-fs.target did not start"; exit 1; }
fi
i=0
while [ "$i" -lt 150 ]; do
    st=$(state); n=$(jobs_n)
    if [ "$n" = 0 ]; then
        case "$st" in running|degraded|maintenance) break ;; esac
    fi
    i=$((i + 1))
    sleep 1
done
SETTINGS_OK=true
for u in $MASKS; do
    [ "$(systemctl is-enabled "$u" 2>/dev/null)" = masked ] || { SETTINGS_OK=false; say "not masked: $u"; }
done
for u in $DISABLES; do
    [ "$(systemctl is-enabled "$u" 2>/dev/null)" = disabled ] || { SETTINGS_OK=false; say "not disabled: $u"; }
done
A_STATE=$(state); A_JOBS=$(jobs_n); A_FAILED=$(failed_units)
LOCAL_FS=$(systemctl is-active local-fs.target 2>/dev/null || true)
EMERG=$(systemctl is-active emergency.target 2>/dev/null || true)
ETH0=$(ip -br addr show eth0 2>/dev/null | awk '{ print $3 }')
SETTLED=false
if [ "$A_STATE" = running ] && [ -z "$A_FAILED" ] && [ "$A_JOBS" = 0 ] && [ "$SETTINGS_OK" = true ] && [ "$LOCAL_FS" = active ] && [ "$EMERG" != active ]; then
    SETTLED=true
fi
ELAPSED=$(( $(date +%s) - T0 ))
JSON=$(printf '{"fstabSha256Before":"%s","before":{"state":"%s","jobs":%s,"failedUnits":"%s","emergencyActive":%s},"emergencyJobsCanceled":%s,"leftEmergencyByIsolate":%s,"maskedUnits":"%s","disabledUnits":"%s","after":{"state":"%s","jobs":%s,"failedUnits":"%s","localFsActive":%s,"emergencyActive":%s,"elapsedSeconds":%s,"eth0":"%s"},"settled":%s}' \
    "$FSTAB_SHA_BEFORE" "$B_STATE" "$B_JOBS" "$B_FAILED" "$B_EMERGENCY" "$CANCELED" "$B_EMERGENCY" "$MASKS" "$DISABLES" \
    "$A_STATE" "$A_JOBS" "$A_FAILED" "$([ "$LOCAL_FS" = active ] && echo true || echo false)" \
    "$([ "$EMERG" = active ] && echo true || echo false)" "$ELAPSED" "$ETH0" "$SETTLED")
say "after: state=$A_STATE jobs=$A_JOBS failed=[$A_FAILED] settled=$SETTLED elapsed=${ELAPSED}s"
echo "$JSON" >>"$LOG" 2>/dev/null || true
echo "SYSTEMD_BOOT_JSON=$JSON"
[ "$SETTLED" = true ] || { say "FAIL: systemd did not settle"; exit 1; }
GUEST_SYSTEMD
}

finalize_guest_systemd_boot() {
    local sandbox="$1" out json
    log 'settling guest systemd in the base clone before capture'
    out="$(guest_exec "$sandbox" sudo -n sh -c "$(guest_systemd_settle_script)" sh 2>&1)" \
        || fail "guest systemd did not settle in the base clone: $(tail -n 8 <<<"$out")"
    json="$(sed -n 's/^SYSTEMD_BOOT_JSON=//p' <<<"$out" | tail -n 1)"
    if [[ -z "$json" ]] || ! jq -e . <<<"$json" >/dev/null; then
        fail 'guest systemd settle returned no valid evidence'
    fi
    GUEST_SYSTEMD_BOOT_BASE="$json"
    log "guest systemd settled in the base clone: $(jq -c '.after' <<<"$json")"
}

# A restored candidate resumes the captured state, so it must already report
# running with no failed units. This verifies only; it never changes the guest.
verify_guest_systemd_boot() {
    local label="$1" sandbox="$2" state="" failed="" json
    for _ in $(seq 1 15); do
        state="$(guest_capture "$sandbox" sudo -n systemctl is-system-running | awk 'NF { v=$0 } END { print v }')" || true
        [[ "$state" == running ]] && break
        sleep 1
    done
    failed="$(guest_capture "$sandbox" sudo -n systemctl --failed --plain --no-legend --no-pager | awk 'NF { n++ } END { print n + 0 }')" || true
    [[ "$state" == running && "$failed" == 0 ]] \
        || fail "$label clone is not settled: systemd state '${state:-unknown}', failed units '${failed:-unknown}'"
    json="$(jq -cn --arg state "$state" --argjson failed "$failed" '{state:$state,failedUnits:$failed}')"
    if [[ "$label" == candidate ]]; then GUEST_SYSTEMD_BOOT_CANDIDATE="$json"; fi
    log "$label clone systemd: $json"
}

guest_systemd_boot_json() {
    jq -n --argjson base "$GUEST_SYSTEMD_BOOT_BASE" --argjson candidate "$GUEST_SYSTEMD_BOOT_CANDIDATE" \
        '{base:$base,candidate:$candidate}'
}

validate_clone() {
    local sandbox="$1" stage="${2:-}" label runner_out
    local ready=0
    if [[ "$stage" == finalize ]]; then label=base; else label=candidate; fi
    for _ in $(seq 1 120); do
        if guest_capture "$sandbox" /bin/true >/dev/null 2>&1; then ready=1; break; fi
        sleep 1
    done
    [[ "$ready" == 1 ]] || fail 'restored clone did not become exec-ready'
    # The restored candidate must report the bake's own resource tuple; the build
    # clone is only reported, because build-golden may answer with a floor.
    if [[ "$label" == candidate ]]; then
        verify_clone_shape "$label" "$sandbox" fail
    else
        verify_clone_shape "$label" "$sandbox" warn
    fi
    assert_kernel "$sandbox"
    if [[ "$stage" == finalize ]]; then
        finalize_guest_kvm_access "$sandbox"
        finalize_guest_module_metadata "$sandbox" "$GUEST_KERNEL_RELEASE"
        finalize_guest_systemd_boot "$sandbox"
    else
        verify_guest_module_metadata candidate "$sandbox" "$GUEST_KERNEL_RELEASE"
        verify_guest_systemd_boot candidate "$sandbox"
    fi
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
    verify_parity_reservoir "$label" "$sandbox"
    if [[ "$stage" == finalize && -n "$CI_RUNTIME_DIR" ]]; then
        seed_ci_runtime "$sandbox"
    fi
}

assert_ublk() {
    # Nested AgentENV means the CI guest becomes a host: it needs the ublk
    # block backend (CONFIG_BLK_DEV_UBLK) and /dev/ublk-control, not just KVM.
    local sandbox="$1" ublk_config modprobe_out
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
    # modprobe must succeed, not only leave a device behind: a built-in ublk_drv that
    # the module index omits still creates /dev/ublk-control at boot, so the device
    # alone does not show that the module resolves.
    modprobe_out="$(guest_exec "$sandbox" sudo -n modprobe ublk_drv 2>&1)" || fail \
        "guest 'sudo modprobe ublk_drv' failed: $modprobe_out"
    guest_exec "$sandbox" test -c /dev/ublk-control >/dev/null 2>&1 || fail \
        'guest has CONFIG_BLK_DEV_UBLK but /dev/ublk-control is missing; nested AgentENV sandboxes cannot start'
    # Functional gate: the CI guest must actually create a ublk device through
    # the ioctl-encoded control commands AgentENV's ublk daemon uses. The 6.1
    # series passed the config/device checks above and still answered ENODEV to
    # GET_FEATURES, so the bake must exercise the ABI, not only the symbols.
    local guest_ublk_probe=/tmp/agentenv-ublk-probe probe_out
    "$AENV_CLI" upload "$sandbox" "$UBLK_PROBE" "$guest_ublk_probe" >/dev/null \
        || fail 'could not upload the ublk ABI probe'
    probe_out="$(guest_exec "$sandbox" /bin/bash -lc "chmod 0755 $(shell_quote "$guest_ublk_probe") && sudo -n $(shell_quote "$guest_ublk_probe"); rc=\$?; rm -f $(shell_quote "$guest_ublk_probe"); exit \$rc" 2>&1)" \
        || fail "guest ublk ABI probe failed: $probe_out"
    grep -q 'UBLK_PROBE_OK' <<<"$probe_out" || fail "guest ublk ABI probe did not report success: $probe_out"
    UBLK_PROBE_CHECK="functional"
    NESTED_AGENTENV="ublk-capable"
    log "guest ublk check passed: CONFIG_BLK_DEV_UBLK set, modprobe ublk_drv ok, /dev/ublk-control present, device create/delete ok"
}

verify_server_metadata() {
    local snapshots record build_source
    # The candidate is a sandbox-sourced snapshot, which `template ls` never lists.
    # Snapshot listings carry the same kernel identity fields.
    snapshots="$("$AENV_CLI" snapshot ls --output json)" || fail 'could not read server snapshot metadata'
    record="$(jq -cer --arg alias "$CANDIDATE_ALIAS" '.[] | select((.names // []) | index($alias))' <<<"$snapshots")" \
        || fail 'candidate alias is not visible in server snapshot metadata'
    SERVER_KERNEL_VERSION="$(jq -r '.kernelVersion // empty' <<<"$record")"
    SERVER_KERNEL_DIGEST="$(jq -r '.kernelImageDigest // empty' <<<"$record")"
    build_source="$(jq -c '.buildSource // {}' <<<"$record")"
    SERVER_ROOTFS_DIGEST="$(jq -r '.imageDigest // empty' <<<"$build_source")"
    # The server records kernel identity only for template builds and for
    # sandboxes cold-booted from the kernel image. A snapshot captured from a
    # restored clone has none (its kernel lives in the memory snapshot), so an
    # empty value is "not recorded", never a match. A recorded value must match.
    if [[ -z "$SERVER_KERNEL_VERSION" && -z "$SERVER_KERNEL_DIGEST" ]]; then
        KERNEL_SERVER_VERIFIED=false
        KERNEL_SERVER_CHECK='not recorded: the server stores no kernel identity for a snapshot captured from a restored clone; the kernel is verified in the guest (uname -r on the base and the restored clone) and by the host kernel file sha256'
    else
        [[ "$SERVER_KERNEL_VERSION" == "$EXPECTED_KERNEL" ]] || fail \
            "server metadata kernel mismatch: got $SERVER_KERNEL_VERSION, expected $EXPECTED_KERNEL"
        [[ "$SERVER_KERNEL_DIGEST" == "sha256:$KERNEL_SHA256" || "$SERVER_KERNEL_DIGEST" == "$KERNEL_SHA256" ]] || fail \
            "server metadata kernel digest mismatch: got $SERVER_KERNEL_DIGEST, expected $KERNEL_SHA256"
        KERNEL_SERVER_VERIFIED=true
        KERNEL_SERVER_CHECK='verified'
    fi
    [[ -z "$SERVER_ROOTFS_DIGEST" || "$SERVER_ROOTFS_DIGEST" == "$ROOTFS_DIGEST" ]] || fail \
        "server metadata rootfs digest mismatch: got $SERVER_ROOTFS_DIGEST, expected $ROOTFS_DIGEST"
    if [[ -n "$SERVER_ROOTFS_DIGEST" && "$SERVER_ROOTFS_DIGEST" == "$ROOTFS_DIGEST" ]]; then
        ROOTFS_SERVER_CHECK='verified'
    else
        ROOTFS_SERVER_CHECK='skipped: snapshot records do not expose buildSource (SnapshotInfo); base rootfs digest was enforced before the build'
    fi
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

guest_module_metadata_json() {
    jq -n --arg kernel "$GUEST_KERNEL_RELEASE" --arg dir "/lib/modules/$GUEST_KERNEL_RELEASE" \
        --arg builtin_sha256 "$MODULES_BUILTIN_SHA256" --arg modinfo_sha256 "$MODULES_BUILTIN_MODINFO_SHA256" \
        --arg archive_sha256 "$MODULES_ARCHIVE_SHA256" --argjson file_count "$MODULES_FILE_COUNT" \
        --argjson depmod_rc "${GUEST_MODULES_DEPMOD_RC:-null}" \
        --argjson base "$GUEST_MODULE_PROBES_BASE" --argjson candidate "$GUEST_MODULE_PROBES_CANDIDATE" \
        '{kernelVersion:$kernel, installDir:$dir, loadableModuleCount:$file_count,
          archiveSha256:(if $archive_sha256 == "" then null else $archive_sha256 end),
          files:([{name:"modules.builtin", sha256:$builtin_sha256}]
            + (if $modinfo_sha256 == "" then [] else [{name:"modules.builtin.modinfo", sha256:$modinfo_sha256}] end)),
          depmodRc:$depmod_rc, probes:{baseClone:$base, candidateRestore:$candidate}}'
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
      --argjson deleted "$deleted" --argjson skipped "$skipped" --arg nested "$NESTED_AGENTENV" --arg kvm_access "$GUEST_KVM_ACCESS" --argjson kernel_server_verified "$KERNEL_SERVER_VERIFIED" --arg kernel_server_check "$KERNEL_SERVER_CHECK" \
      --arg rootfs_server_check "$ROOTFS_SERVER_CHECK" \
      --argjson guest_modules "$(guest_module_metadata_json)" \
      --arg ublk_probe "$UBLK_PROBE_CHECK" --arg ci_runtime "$CI_RUNTIME_SEEDED" \
      --argjson cpus "$CPUS" --argjson memory_mib "$MEMORY_MIB" --argjson storage_gb "$STORAGE_GB" \
      --argjson shape_base "$SHAPE_BASE" --argjson shape_candidate "$SHAPE_CANDIDATE" \
      --argjson parity_base "$PARITY_RESERVOIR_BASE" --argjson parity_candidate "$PARITY_RESERVOIR_CANDIDATE" \
      --argjson guest_systemd_boot "$(guest_systemd_boot_json)" \
      '{schemaVersion:1,generatedAt:$generated_at,candidate:{alias:$alias,snapshotID:$id},rootfs:{image:$rootfs,digest:$digest,officialAmd64Pin:$pin,officialImageToml:$toml,officialImageTomlSha256:$toml_sha256,sourceLabel:$rootfs_source_label,versionLabel:$rootfs_version_label,serverRootfsDigestVerified:($rootfs_server_check == "verified"),serverRootfsDigestCheck:$rootfs_server_check},kernel:{image:$kernel,sha256:$kernel_sha256,expectedUnameRelease:$expected_kernel,serverKernelVersion:$server_kernel,serverKernelDigest:$server_kernel_digest,serverRootfsDigest:$server_rootfs_digest},firecracker:{binary:$firecracker,sha256:$firecracker_sha256,version:$firecracker_version},snapshotRepository:{backendDeclared:$backend,endpoint:$endpoint,bucket:$bucket,config:$config,configSha256:$config_sha256,backendEvidence:"operator-supplied active-config path; AgentENV API does not expose backend identity"},resources:{cpuCount:$cpus,memoryMiB:$memory_mib,storageGiB:$storage_gb,baseClone:$shape_base,candidateRestore:$shape_candidate,snapshotShapeEnforced:true},retention:{familyPrefix:$family,deletedSnapshotIDs:$deleted,skippedSnapshotIDs:$skipped,managedLayersGarbageCollected:false},validation:{coldBoot:true,restoredClone:true,serverKernelMetadataVerified:$kernel_server_verified,serverKernelMetadataCheck:$kernel_server_check,productionPoolSwitched:false,nestedAgentENV:$nested,guestKvmAccess:$kvm_access,guestModuleMetadata:$guest_modules,ublkAbiProbe:$ublk_probe,ciRuntimeSeeded:$ci_runtime,parityReservoir:{baseClone:$parity_base,candidateRestore:$parity_candidate},guestSystemdBoot:$guest_systemd_boot}}' > "$PROVENANCE_OUTPUT"

}

main() {
    trap cleanup EXIT
    parse_args "$@"
    require_cmd python3; require_cmd jq; require_cmd sha256sum; require_cmd awk; require_cmd sleep; require_cmd tar
    WORK_DIR="$(mktemp -d "${TMPDIR:-/tmp}/agentenv-github-x86.XXXXXX")"
    acquire_lock; prepare_credentials; read_official_pin; verify_rootfs_manifest; verify_host_and_r2; new_alias
    build_base_snapshot
    BASE_CLONE="$("$AENV_CLI" start "$BASE_SNAPSHOT" --timeout "$TIMEOUT_SECS" -d | awk 'NF { v=$NF } END { print v }')"
    [[ -n "$BASE_CLONE" ]] || fail 'could not start build-golden snapshot clone'
    validate_clone "$BASE_CLONE" finalize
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

# Sourcing loads the functions without running the bake (live drivers call them).
if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
    main "$@"
fi
