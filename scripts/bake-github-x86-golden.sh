#!/usr/bin/env bash
# Bake a private AgentENV GitHub-hosted Ubuntu 24.04 x86_64 candidate by
# reusing Preloop's existing build-golden/provisioning path with AgentENV as
# the VM backend. The command never selects a production pool or overwrites an
# alias.
set -Eeuo pipefail
IFS=$'\n\t'
SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"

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
PREFLIGHT_SCRIPT="${AENV_GITHUB_X86_PREFLIGHT_SCRIPT:-$SCRIPT_DIR/bake-cpane/preflight/run-preflight.sh}"
PREFLIGHT_VALIDATOR="${AENV_GITHUB_X86_PREFLIGHT_VALIDATOR:-$(dirname "$PREFLIGHT_SCRIPT")/validate-preflight.py}"
PREFLIGHT_OUTPUT="${AENV_GITHUB_X86_PREFLIGHT_OUTPUT:-}"
# Waivers and the skip escape hatch are deliberately CLI-only; environment
# variables could silently weaken the gate.
PREFLIGHT_WAIVE=''
PREFLIGHT_WAIVE_REASON=
PREFLIGHT_REQUIRE_VMGENID="${AENV_GITHUB_X86_PREFLIGHT_REQUIRE_VMGENID:-0}"
PREFLIGHT_LATENCY="${AENV_GITHUB_X86_PREFLIGHT_LATENCY:-0}"
PREFLIGHT_SIBLINGS="${AENV_GITHUB_X86_PREFLIGHT_SIBLINGS:-3}"
PREFLIGHT_WORK_DIR="${AENV_GITHUB_X86_PREFLIGHT_WORK_DIR:-}"
SKIP_PREFLIGHT=0
I_KNOW_UNCHECKED=0
IMAGE_SCAN_SCRIPT="${AENV_GITHUB_X86_IMAGE_SCAN_SCRIPT:-}"
IMAGE_SCAN_STATUS='not-run'
IMAGE_SCAN_SHA256=''
EVIDENCE_PUBLISH_SCRIPT="${AENV_GITHUB_X86_EVIDENCE_PUBLISH_SCRIPT:-}"
EVIDENCE_PUBLISH_STATUS='not-run'
EVIDENCE_PUBLISH_SHA256=''
EVIDENCE_RETRY_FILE="${AENV_GITHUB_X86_EVIDENCE_RETRY_FILE:-$HOME/aenv-bake/evidence-retry.jsonl}"
PREFLIGHT_RESULT='null'
PREFLIGHT_STATUS='not-run'
SERIES_NUMBER=''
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
GUEST_CONTRACT_MANIFEST="not-applied"
# The preloop golden contract this bake attests (kept in step with
# preloop's GOLDEN_CONTRACT_VERSION); BAKE_COMMIT pins provenance.
CONTRACT_VERSION="${CONTRACT_VERSION:-1}"
BAKE_COMMIT="$(git rev-parse --short HEAD 2>/dev/null || echo unknown)"
KERNEL_SERVER_VERIFIED=false
KERNEL_SERVER_CHECK="not run"
ROOTFS_SOURCE_LABEL=""
ROOTFS_VERSION_LABEL=""
R2_ENDPOINT=""
R2_BUCKET=""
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
  --preflight-waive ITEM[,ITEM]  Waive named checklist items for this bake; requires
                                 --preflight-waive-reason; logged and recorded
  --preflight-waive-reason TEXT  Reason recorded for --preflight-waive
  --require-vmgenid              Make checklist items 8/9 blocking (default: WARN until
                                 the preloop3 ACPI kernel is baselined)
  --image-scan-script PATH       Layer/secret scan run as PATH <image@digest> before
                                 any VM starts; failure aborts the bake early
  --evidence-publish-script PATH Optional post-publication evidence hook; failure is
                                 a loud WARN and appends a retry record, not a bake failure
  --measure-latency N            Preflight resumes for item 23 (default: 0 = skip;
                                 standalone run-preflight.sh defaults to 30)
  --preflight-siblings N         Preflight sibling clones (default: 3)
  --preflight-output PATH        Preflight JSON (default: beside the provenance file)
  --retire-keep N                Keep the published alias plus N-1 older family aliases
                                 (default: 1; use 2 for a rollback slot)
  --retirement-output PATH       Retirement manifest (default: beside provenance)
  --skip-preflight               Skip the gate; requires --i-know-this-publishes-an-unchecked-golden
  --i-know-this-publishes-an-unchecked-golden
                                 Explicit acknowledgement for --skip-preflight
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

# The guest kernel runs on the host's KVM, so a host kernel change can alter
# guest behaviour (KVM, ublk, io_uring, nested virt) without touching anything
# in this repo. `.github/kernel-baselines.json` records the host kernels that
# have actually been validated. `kernel-rebuild.yml` has always enforced it;
# this path did not, which meant a routine golden refresh could ship a golden
# baked on an unvalidated host (see issue #85).
#
# Deliberately reuses the existing `--i-know-this-publishes-an-unchecked-golden`
# acknowledgement instead of adding a second escape hatch: waivers here are
# CLI-only so an environment variable cannot silently weaken the gate.
verify_host_kernel_validated() {
    local host baseline validated
    host="$(uname -r)"
    baseline="${AENV_GITHUB_X86_KERNEL_BASELINES:-$SCRIPT_DIR/../.github/kernel-baselines.json}"
    [[ -f "$baseline" ]] || fail "host kernel baseline not found: $baseline"
    validated="$(python3 - "$baseline" <<'PY'
import json, sys
baseline = json.load(open(sys.argv[1], encoding="utf-8"))
print("\n".join(baseline["host"]["validated"]))
PY
)" || fail "could not read host.validated from $baseline"
    while IFS= read -r candidate; do
        [[ -n "$candidate" ]] || continue
        if [[ "$candidate" == "$host" ]]; then
            log "host kernel $host is validated"
            return 0
        fi
    done <<< "$validated"
    if (( I_KNOW_UNCHECKED )); then
        log "WARNING: host kernel $host is NOT in host.validated; baking an unchecked golden because --i-know-this-publishes-an-unchecked-golden was given"
        return 0
    fi
    fail "host kernel '$host' is not in host.validated in $baseline (validated: $(echo "$validated" | tr '\n' ' ')); dispatch kernel-rebuild.yml to validate it (guest smoke test, lifecycle, golden bake) and add it to the list, or pass --i-know-this-publishes-an-unchecked-golden to bake anyway"
}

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
            --preflight-waive) PREFLIGHT_WAIVE="$2"; shift 2 ;;
            --preflight-waive-reason) PREFLIGHT_WAIVE_REASON="$2"; shift 2 ;;
            --require-vmgenid) PREFLIGHT_REQUIRE_VMGENID=1; shift ;;
            --image-scan-script) IMAGE_SCAN_SCRIPT="$2"; shift 2 ;;
            --evidence-publish-script) EVIDENCE_PUBLISH_SCRIPT="$2"; shift 2 ;;
            --measure-latency) PREFLIGHT_LATENCY="$2"; shift 2 ;;
            --preflight-siblings) PREFLIGHT_SIBLINGS="$2"; shift 2 ;;
            --preflight-output) PREFLIGHT_OUTPUT="$2"; shift 2 ;;
            --retire-keep) RETIRE_KEEP="$2"; shift 2 ;;
            --retirement-output) RETIREMENT_OUTPUT="$2"; shift 2 ;;
            --skip-preflight) SKIP_PREFLIGHT=1; shift ;;
            --i-know-this-publishes-an-unchecked-golden) I_KNOW_UNCHECKED=1; shift ;;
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
    if [[ "$status" -ne 0 ]]; then
        printf 'error: bake failed; no production pool or alias was switched\n' >&2
        if [[ -n "$CANDIDATE_SNAPSHOT_ID" && "${AENV_BAKE_KEEP_FAILED:-0}" == 1 ]]; then
            printf 'kept failed candidate snapshot for iteration: %s\n' "$CANDIDATE_SNAPSHOT_ID" >&2
            CANDIDATE_SNAPSHOT_ID=""
        elif [[ -n "$CANDIDATE_SNAPSHOT_ID" ]]; then
            if "$AENV_CLI" template delete "$CANDIDATE_SNAPSHOT_ID" >/dev/null 2>&1; then
                printf 'deleted failed candidate snapshot: %s\n' "$CANDIDATE_SNAPSHOT_ID" >&2
                CANDIDATE_SNAPSHOT_ID=""
            else
                printf 'candidate snapshot remains resolvable as alias %s: %s (remove manually)\n' "$CANDIDATE_ALIAS" "$CANDIDATE_SNAPSHOT_ID" >&2
            fi
        fi
        if [[ -n "$BASE_SNAPSHOT" ]]; then
            if "$AENV_CLI" template delete "$BASE_SNAPSHOT" >/dev/null 2>&1; then
                printf 'deleted builder snapshot: %s\n' "$BASE_SNAPSHOT" >&2
                BASE_SNAPSHOT=""
            else
                printf 'builder snapshot remains: %s\n' "$BASE_SNAPSHOT" >&2
            fi
        fi
    fi
    [[ -n "$CREDENTIALS_DIR" ]] && rm -rf "$CREDENTIALS_DIR"
    [[ -n "$LOCK_DIR" ]] && { rm -f "$LOCK_DIR/pid"; rmdir "$LOCK_DIR" >/dev/null 2>&1 || true; }
    [[ -n "$WORK_DIR" ]] && rm -rf "$WORK_DIR"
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
        ubuntu22*) SERIES_GLIBC=2.35; SERIES_NUMBER=22 ;;
        ubuntu24*) SERIES_GLIBC=2.39; SERIES_NUMBER=24 ;;
        ubuntu26*) SERIES_GLIBC=2.41; SERIES_NUMBER=26 ;;
        *) SERIES_GLIBC=2.39; SERIES_NUMBER="${version#ubuntu}"; SERIES_NUMBER="${SERIES_NUMBER%%[!0-9]*}" ;;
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
        # Atomic and stale-safe: the kernel releases the lock when the holder
        # exits, so a leftover file never blocks the next bake and unlinking it
        # is never needed (and must never happen while a hold is live).
        exec 9>"$LOCK_FILE"
        flock -n 9 || fail "another bake holds $LOCK_FILE"
    else
        # Atomic mkdir fallback. Record the owner so a stale directory can be
        # told apart from a running bake instead of blocking forever silently.
        LOCK_DIR="${LOCK_FILE}.d"
        if ! mkdir "$LOCK_DIR" 2>/dev/null; then
            local holder=''
            if [[ -r "$LOCK_DIR/pid" ]]; then
                holder="$(cat "$LOCK_DIR/pid" 2>/dev/null || true)"
            fi
            if [[ "$holder" =~ ^[0-9]+$ ]] && kill -0 "$holder" 2>/dev/null; then
                fail "another bake (pid $holder) holds $LOCK_DIR"
            fi
            fail "stale bake lock $LOCK_DIR exists; confirm no bake is running, then remove it"
        fi
        printf '%s\n' "$$" >"$LOCK_DIR/pid"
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

# Validate the gate's own options before any VM exists. --skip-preflight is a
# deliberate escape hatch and must be paired with an explicit acknowledgement;
# it is still recorded in provenance.
validate_preflight_options() {
    [[ "$SKIP_PREFLIGHT" =~ ^[01]$ ]] || fail '--skip-preflight must be 0 or 1'
    [[ "$I_KNOW_UNCHECKED" =~ ^[01]$ ]] || fail '--i-know-this-publishes-an-unchecked-golden must be 0 or 1'
    [[ "$PREFLIGHT_REQUIRE_VMGENID" =~ ^[01]$ ]] || fail '--require-vmgenid must be 0 or 1'
    if (( SKIP_PREFLIGHT )); then
        (( I_KNOW_UNCHECKED )) || fail \
            '--skip-preflight requires --i-know-this-publishes-an-unchecked-golden'
    else
        [[ -x "$PREFLIGHT_SCRIPT" ]] || fail "preflight entrypoint is not executable: $PREFLIGHT_SCRIPT"
        [[ -f "$PREFLIGHT_VALIDATOR" ]] || fail "preflight validator not found: $PREFLIGHT_VALIDATOR"
    fi
    if [[ -n "$PREFLIGHT_WAIVE" ]]; then
        [[ -n "$PREFLIGHT_WAIVE_REASON" ]] || fail \
            '--preflight-waive requires --preflight-waive-reason (recorded in provenance)'
        [[ "$PREFLIGHT_WAIVE" =~ ^([1-9]|1[0-9]|2[0-5])(,([1-9]|1[0-9]|2[0-5]))*$ ]] || fail \
            '--preflight-waive takes comma-separated checklist item numbers 1-25'
        _protected=' 1 2 3 4 5 16 19 20 '
        for _item in ${PREFLIGHT_WAIVE//,/ }; do
            case "$_protected" in
                *" $_item "*) fail "--preflight-waive $_item is not permitted: protected items 1,2,3,4,5,16,19,20 are non-waivable" ;;
            esac
        done
    fi
    [[ "$PREFLIGHT_LATENCY" =~ ^[0-9]+$ ]] || fail '--measure-latency must be a non-negative integer'
    [[ "$PREFLIGHT_SIBLINGS" =~ ^[0-9]+$ ]] && (( PREFLIGHT_SIBLINGS >= 2 )) \
        || fail '--preflight-siblings must be at least 2'
    if [[ -n "$IMAGE_SCAN_SCRIPT" && ! -x "$IMAGE_SCAN_SCRIPT" ]]; then
        fail "image scan script is not executable: $IMAGE_SCAN_SCRIPT"
    fi
    if [[ -n "$EVIDENCE_PUBLISH_SCRIPT" && ! -x "$EVIDENCE_PUBLISH_SCRIPT" ]]; then
        fail "evidence publish script is not executable: $EVIDENCE_PUBLISH_SCRIPT"
    fi
}

# The image-layer secret scan is cheaper than a bake, so it runs before any VM
# starts. It is optional until gh-runner-images ships scripts/scan-image.sh,
# but its absence is a recorded WARN, not a silent pass.
run_image_scan() {
    if [[ -z "$IMAGE_SCAN_SCRIPT" ]]; then
        IMAGE_SCAN_STATUS='warn: --image-scan-script not provided (recommended: gh-runner-images scripts/scan-image.sh once merged)'
        log "WARNING: no --image-scan-script; image layers are not scanned for secrets"
        return 0
    fi
    local log_file="$WORK_DIR/image-scan.log"
    log "scanning image layers for secrets before starting a VM: $ROOTFS_IMAGE"
    IMAGE_SCAN_SHA256="$(sha256_file "$IMAGE_SCAN_SCRIPT")"
    if "$IMAGE_SCAN_SCRIPT" "$ROOTFS_IMAGE" >"$log_file" 2>&1; then
        IMAGE_SCAN_STATUS='pass'
        log "image layer scan passed"
    else
        IMAGE_SCAN_STATUS='fail'
        log "image layer scan FAILED for $ROOTFS_IMAGE (log: $log_file)"
        write_provenance || log 'WARNING: could not write provenance for the failed image scan'
        fail "image layer scan found secrets or failed for $ROOTFS_IMAGE; refusing to bake"
    fi
}

# Run the 25-item checklist against the freshly captured candidate alias. The
# preflight starts and deletes its own siblings; it never writes to the alias.
run_candidate_preflight() {
    if [[ -z "$PREFLIGHT_OUTPUT" ]]; then
        if [[ -n "$PROVENANCE_OUTPUT" ]]; then
            PREFLIGHT_OUTPUT="${PROVENANCE_OUTPUT%.json}.preflight.json"
        else
            PREFLIGHT_OUTPUT="$PWD/agentenv-github-x86-${CANDIDATE_ALIAS}.preflight.json"
        fi
    fi
    rm -f "$PREFLIGHT_OUTPUT"
    local -a args=(
        "${CANDIDATE_SNAPSHOT_ID:-$CANDIDATE_ALIAS}"
        --alias "$CANDIDATE_ALIAS"
        --series "$SERIES_NUMBER"
        --out "$PREFLIGHT_OUTPUT"
        --siblings "$PREFLIGHT_SIBLINGS"
        --measure-latency "$PREFLIGHT_LATENCY"
        --single-capture
        --image "$ROOTFS_IMAGE"
        --server-config "$REPOSITORY_CONFIG"
        --firecracker "$FIRECRACKER_BINARY"
        --aenv "$AENV_CLI"
    )
    [[ -n "$PREFLIGHT_WAIVE" ]] && args+=(--waive "$PREFLIGHT_WAIVE" --waive-reason "$PREFLIGHT_WAIVE_REASON")
    if [[ -n "$PREFLIGHT_WAIVE" ]]; then
        log "preflight waivers (CLI): $PREFLIGHT_WAIVE; reason: $PREFLIGHT_WAIVE_REASON"
    fi
    (( PREFLIGHT_REQUIRE_VMGENID )) && args+=(--require-vmgenid)
    [[ -n "$PREFLIGHT_WORK_DIR" ]] && args+=(--work-dir "$PREFLIGHT_WORK_DIR")
    log "running golden preflight on $CANDIDATE_ALIAS (series github$SERIES_NUMBER, output $PREFLIGHT_OUTPUT)"
    local rc=0
    "$PREFLIGHT_SCRIPT" "${args[@]}" || rc=$?
    return "$rc"
}

# The gate sits between capture and the first use of the candidate alias. A
# FAIL (not waived) refuses publication: the freshly captured candidate is
# deleted so no resolvable alias survives, and the provenance records why.
enforce_preflight_gate() {
    if (( SKIP_PREFLIGHT )); then
        PREFLIGHT_STATUS='skipped'
        PREFLIGHT_RESULT="$(jq -n --arg reason "$PREFLIGHT_WAIVE_REASON" \
            '{gate:{status:"skipped",unwaivedFailures:[],waivedFailures:[],warnings:[]},status:"skipped",reason:"--skip-preflight with --i-know-this-publishes-an-unchecked-golden",waiverReason:$reason}')"
        log "WARNING: preflight skipped by explicit acknowledgement; $CANDIDATE_ALIAS is unchecked"
        return 0
    fi
    local rc=0 failed=''
    run_candidate_preflight || rc=$?
    if [[ -s "$PREFLIGHT_OUTPUT" ]] && jq -e . "$PREFLIGHT_OUTPUT" >/dev/null 2>&1; then
        PREFLIGHT_RESULT="$(cat "$PREFLIGHT_OUTPUT")"
        PREFLIGHT_STATUS="$(jq -r '.gate.status // "unknown"' "$PREFLIGHT_OUTPUT")"
        if [[ ! -f "$PREFLIGHT_VALIDATOR" ]] || ! python3 "$PREFLIGHT_VALIDATOR" "$PREFLIGHT_OUTPUT" >/dev/null 2>&1; then
            log "PREFLIGHT JSON FAILED SCHEMA VALIDATION: $PREFLIGHT_OUTPUT"
            PREFLIGHT_STATUS='invalid'
            rc=1
        fi
    else
        PREFLIGHT_RESULT='{"error":"preflight did not write valid JSON","gate":{"status":"fail","unwaivedFailures":[]}}'
        PREFLIGHT_STATUS='invalid'
    fi
    if (( rc != 0 )) || [[ "$PREFLIGHT_STATUS" != pass ]]; then
        failed="$(jq -r '(.gate.unwaivedFailures // []) | map(tostring) | join(",")' <<<"$PREFLIGHT_RESULT" 2>/dev/null || true)"
        log "PREFLIGHT GATE FAILED: rc=$rc status=$PREFLIGHT_STATUS failed items=${failed:-unknown}"
        log "refusing to publish alias $CANDIDATE_ALIAS"
        write_provenance || log 'WARNING: could not write failure provenance'
        local delete_note='candidate deletion was not attempted'
        if [[ "${AENV_BAKE_KEEP_FAILED:-0}" == 1 && -n "$CANDIDATE_SNAPSHOT_ID" ]]; then
            # Operator opt-in: keep the rejected candidate so the gate can be
            # iterated with a standalone preflight instead of a full re-bake.
            log "keeping rejected candidate $CANDIDATE_SNAPSHOT_ID (AENV_BAKE_KEEP_FAILED=1); alias $CANDIDATE_ALIAS was not published"
            delete_note="candidate kept as snapshot $CANDIDATE_SNAPSHOT_ID for iteration; alias not published"
        elif [[ -n "$CANDIDATE_SNAPSHOT_ID" ]]; then
            if "$AENV_CLI" template delete "$CANDIDATE_SNAPSHOT_ID" >/dev/null 2>&1; then
                log "deleted unvalidated candidate snapshot $CANDIDATE_SNAPSHOT_ID; no alias remains"
                CANDIDATE_SNAPSHOT_ID=""
                delete_note='candidate deleted; no alias remains'
            else
                log "WARNING: could not delete $CANDIDATE_SNAPSHOT_ID; it remains resolvable as $CANDIDATE_ALIAS"
                delete_note="candidate remains resolvable as alias $CANDIDATE_ALIAS; remove it manually"
            fi
        fi
        fail "preflight refused publication of $CANDIDATE_ALIAS (failed items: ${failed:-unknown}); $delete_note"
    fi
    log "preflight gate passed for $CANDIDATE_ALIAS"
}

# Optional post-publication evidence hook. The contract is intentionally
# explicit and easy to adapt while the image/runner evidence API is being
# built. A failure is a loud warning, never a bake failure; the digest and the
# exact argument vector are appended to a retry file with no secret material.
run_evidence_publish() {
    if [[ -z "$EVIDENCE_PUBLISH_SCRIPT" ]]; then
        EVIDENCE_PUBLISH_STATUS='skipped: --evidence-publish-script not provided'
        return 0
    fi
    if (( SKIP_PREFLIGHT )); then
        EVIDENCE_PUBLISH_STATUS='skipped: preflight was skipped'
        return 0
    fi
    [[ -n "$PROVENANCE_OUTPUT" ]] || fail 'evidence publish needs the provenance path'
    EVIDENCE_PUBLISH_SHA256="$(sha256_file "$EVIDENCE_PUBLISH_SCRIPT")"
    local log_file="$WORK_DIR/evidence-publish.log" rc=0
    local -a args=(
        --digest "$ROOTFS_IMAGE"
        --provenance "$PROVENANCE_OUTPUT"
        --preflight "$PREFLIGHT_OUTPUT"
        --alias "$CANDIDATE_ALIAS"
        --snapshot-id "$CANDIDATE_SNAPSHOT_ID"
        --kernel "$EXPECTED_KERNEL"
        --firecracker "$FIRECRACKER_VERSION"
    )
    log "publishing evidence: $EVIDENCE_PUBLISH_SCRIPT ${args[*]}"
    set +e
    "$EVIDENCE_PUBLISH_SCRIPT" "${args[@]}" >"$log_file" 2>&1
    rc=$?
    set -e
    if (( rc == 0 )); then
        EVIDENCE_PUBLISH_STATUS='pass'
        log 'evidence publish passed'
        return 0
    fi
    EVIDENCE_PUBLISH_STATUS='warn'
    log "WARNING: evidence publish FAILED (rc=$rc); bake still succeeds. Retry record: $EVIDENCE_RETRY_FILE"
    log "WARNING: evidence output: $(tail -n 3 "$log_file" 2>/dev/null | tr '\n' ' ')"
    if mkdir -p "$(dirname "$EVIDENCE_RETRY_FILE")" 2>/dev/null; then
        if ! jq -cn --arg at "$(date -u +%Y-%m-%dT%H:%M:%SZ)" --arg digest "$ROOTFS_IMAGE"             --arg provenance "$PROVENANCE_OUTPUT" --arg preflight "$PREFLIGHT_OUTPUT"             --arg alias "$CANDIDATE_ALIAS" --arg snapshot "$CANDIDATE_SNAPSHOT_ID"             --arg kernel "$EXPECTED_KERNEL" --arg firecracker "$FIRECRACKER_VERSION"             --argjson rc "$rc"             '{at:$at,digest:$digest,args:["--digest",$digest,"--provenance",$provenance,"--preflight",$preflight,"--alias",$alias,"--snapshot-id",$snapshot,"--kernel",$kernel,"--firecracker",$firecracker],rc:$rc}'             >>"$EVIDENCE_RETRY_FILE"; then
            log "WARNING: could not append the evidence retry record"
        fi
    else
        log "WARNING: could not create the evidence retry directory"
    fi
    return 0
}

# Retire older family goldens and this bake's builder pack. The script is
# dry-run by default; the bake passes --apply only after the preflight gate and
# candidate validation succeeded. A failure is a loud warning, never a bake
# failure.
run_retirement() {
    if [[ -z "$RETIREMENT_OUTPUT" ]]; then
        if [[ -n "$PROVENANCE_OUTPUT" ]]; then
            RETIREMENT_OUTPUT="${PROVENANCE_OUTPUT%.json}.retirement.json"
        else
            RETIREMENT_OUTPUT="$PWD/agentenv-github-x86-${CANDIDATE_ALIAS}.retirement.json"
        fi
    fi
    if [[ ! -x "$RETIRE_SCRIPT" ]]; then
        RETIREMENT_STATUS='skipped: retirement script not executable'
        RETIREMENT_MANIFEST='{"status":"skipped","reason":"retirement script not executable"}'
        log "WARNING: $RETIREMENT_STATUS ($RETIRE_SCRIPT)"
        return 0
    fi
    local -a args=(
        --series "$SERIES_NUMBER"
        --published "$CANDIDATE_ALIAS"
        --config "$REPOSITORY_CONFIG"
        --aenv "$AENV_CLI"
        --keep "$RETIRE_KEEP"
        --apply
        --i-understand
        --manifest-out "$RETIREMENT_OUTPUT"
    )
    [[ -n "$PROTECTED_ALIASES" ]] && args+=(--protected-aliases "$PROTECTED_ALIASES")
    [[ -n "$BUILDER_PACK_ALIAS" ]] && args+=(--builder-pack "$BUILDER_PACK_ALIAS")
    log "retiring older goldens (keep=$RETIRE_KEEP, apply)"
    local rc=0
    set +e
    "$RETIRE_SCRIPT" "${args[@]}" >"$WORK_DIR/retirement.log" 2>&1
    rc=$?
    set -e
    if [[ -s "$RETIREMENT_OUTPUT" ]] && jq -e . "$RETIREMENT_OUTPUT" >/dev/null 2>&1; then
        RETIREMENT_MANIFEST="$(cat "$RETIREMENT_OUTPUT")"
        RETIREMENT_STATUS="$(jq -r '.status // "unknown"' "$RETIREMENT_OUTPUT")"
    else
        RETIREMENT_MANIFEST="$(jq -n --arg rc "$rc" '{status:"warn",reason:"retirement manifest missing",rc:($rc|tonumber)}')"
        RETIREMENT_STATUS='warn'
    fi
    if (( rc != 0 )); then
        log "WARNING: retirement step failed (rc=$rc); bake still succeeds: $(tail -n 3 "$WORK_DIR/retirement.log" 2>/dev/null | tr '\n' ' ')"
        RETIREMENT_STATUS='warn'
    fi
    log "retirement status: $RETIREMENT_STATUS"
    return 0
}

build_base_snapshot() {
    local output="$WORK_DIR/golden.json"
    local home="$WORK_DIR/preloop-home"
    mkdir -p "$home"
    BUILDER_PACK_PREFIX="agentenv-github-x86-$(date +%s)-$$"
    log "running existing Preloop build-golden with AgentENV backend"
    PRELOOP_VM_BACKEND=agentenv \
    PRELOOP_AENV_BINARY="$AENV_CLI" \
    PRELOOP_HOME="$home" \
    PRELOOP_REQUIRE_BASE_DIGEST=1 \
    PRELOOP_RUNNER_BASE_IMAGE="$ROOTFS_IMAGE" \
    PRELOOP_GOLDEN_NAME_PREFIX="$BUILDER_PACK_PREFIX" \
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
    local snapshots
    snapshots="$("$AENV_CLI" snapshot ls --output json 2>/dev/null || true)"
    BUILDER_PACK_ALIAS="$(jq -r --arg p "$BUILDER_PACK_PREFIX" '.[] | (.names // [])[] | select(startswith($p))' <<<"$snapshots" 2>/dev/null | head -1 || true)"
    if [[ -n "$BUILDER_PACK_ALIAS" ]]; then
        log "builder pack alias: $BUILDER_PACK_ALIAS"
    else
        log "WARNING: no builder-pack alias matched $BUILDER_PACK_PREFIX; retirement will skip it"
    fi
}

# Runs a command in a sandbox, retrying transient agent-connection failures.
# A freshly restored clone intermittently answers 502 / connection errors while
# its network namespace settles; the commands this bake runs there (install,
# depmod, tar, read-only probes) are safe to repeat.
guest_exec() {
    local sandbox="$1"; shift
    local attempt=1 out rc=0
    while :; do
        out="$("$AENV_CLI" exec "$sandbox" -- "$@" 2>&1)" && { printf '%s\n' "$out"; return 0; }
        rc=$?
        case "$out" in
            *"502 Bad Gateway"*|*"connection"*|*"Connection"*|*"timed out"*|*"timeout"*)
                if ((attempt >= 6)); then printf '%s\n' "$out" >&2; return "$rc"; fi
                sleep "$((attempt * 2))"; attempt=$((attempt + 1)) ;;
            *) printf '%s\n' "$out" >&2; return "$rc" ;;
        esac
    done
}

# Uploads a small file into a running sandbox, retrying transient envd
# connection failures. A freshly restored clone occasionally refuses the first
# connection while its network namespace settles; the upload is idempotent.
guest_upload() {
    local sandbox="$1" source="$2" target="$3" attempt rc=1
    for attempt in 1 2 3 4 5; do
        if "$AENV_CLI" upload "$sandbox" "$source" "$target" >/dev/null 2>&1; then
            return 0
        fi
        rc=$?
        sleep "$((attempt * 2))"
    done
    return "$rc"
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

# Preloop's claim path gates per-machine init on the in-guest contract stamp:
# `/etc/preloop-bake.json` carries `contract_version`, and a member whose
# manifest is absent or below the required version refuses the privileged
# init (hostname repair, sysctls, resolver stub, CA distrust) rather than
# writing into an unverified guest. The aenv bake never wrote the manifest —
# SmolVM's builder did — so stamp it on the base clone before capture, the
# same root-only hop the other finalize steps take. Provenance fields name
# this script and its commit; `contract_version` is the contract the image
# satisfies, kept in step with preloop's `GOLDEN_CONTRACT_VERSION`.
finalize_guest_contract_manifest() {
    local sandbox="$1"
    log 'writing the golden-contract manifest on the base clone before capture'
    guest_exec "$sandbox" sudo -n sh -c "
        set -eu
        printf '%s\n' '{
          \"contract_version\": $CONTRACT_VERSION,
          \"bake\": \"agentenv-bake-github-x86-golden\",
          \"bake_ref\": \"$BAKE_COMMIT\"
        }' > /etc/preloop-bake.json
        chown root:root /etc/preloop-bake.json
        chmod 0644 /etc/preloop-bake.json
        grep -q '\"contract_version\"' /etc/preloop-bake.json
    " || fail 'could not write the golden-contract manifest in the base clone'
    GUEST_CONTRACT_MANIFEST="contract_version=$CONTRACT_VERSION (written by bake finalize step)"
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
    local guest_index=/tmp/agentenv-modules-index.tar.gz
    if [[ -n "$MODULES_DIR" ]]; then
        log "installing full kernel module tree for $kver ($MODULES_FILE_COUNT modules) in the base clone before capture"
        MODULES_ARCHIVE="$WORK_DIR/modules-$kver.tar.gz"
        tar -C "$(dirname "$MODULES_DIR")" -czf "$MODULES_ARCHIVE" "$(basename "$MODULES_DIR")"
        MODULES_ARCHIVE_SHA256="$(sha256_file "$MODULES_ARCHIVE")"
        guest_upload "$sandbox" "$MODULES_ARCHIVE" "$guest_archive" \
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
        guest_upload "$sandbox" "$MODULES_BUILTIN_FILE" "$guest_builtin" \
            || fail 'could not upload modules.builtin to the base clone'
        if [[ -n "$MODULES_BUILTIN_MODINFO_FILE" ]]; then
            guest_upload "$sandbox" "$MODULES_BUILTIN_MODINFO_FILE" "$guest_modinfo" \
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
        # Ship the depmod index alongside the list when the metadata directory
        # carries one. The guest's own depmod has produced no index for this
        # kernel on some hosts, and the index is what modprobe resolves
        # built-ins through, so a prebuilt one is deterministic.
        local index_files=()
        while IFS= read -r -d '' f; do index_files+=("$(basename "$f")"); done < <(
            find "$MODULES_METADATA_DIR" -maxdepth 1 -type f \( -name 'modules.*' ! -name 'modules.builtin' ! -name 'modules.builtin.modinfo' \) -print0 2>/dev/null
        )
        if ((${#index_files[@]})); then
            log "installing prebuilt module index (${#index_files[@]} files) in the base clone"
            tar -C "$MODULES_METADATA_DIR" -czf "$WORK_DIR/modules-index-$kver.tar.gz" "${index_files[@]}"
            guest_upload "$sandbox" "$WORK_DIR/modules-index-$kver.tar.gz" "$guest_index" \
                || fail 'could not upload the module index to the base clone'
            # shellcheck disable=SC2016
            guest_exec "$sandbox" sudo -n sh -c '
                set -eu
                dir="/lib/modules/$1"
                install -d -m 0755 -o root -g root "$dir"
                tar -xzf "$2" -C "$dir"
                rm -f "$2"
            ' sh "$kver" "$guest_index" || fail 'could not install the module index in the base clone'
        fi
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
# Keep the resolved stub first and provide a real upstream; AgentENV has no DHCP provider.
rm -f /etc/resolv.conf
printf '%s\n' 'nameserver 127.0.0.53' 'nameserver 1.1.1.1' >/etc/resolv.conf

# Docker/containerd run in the captured parent: starting dockerd in the
# snapshot removes ~1.2 s of docker-ready latency per fork, adds ~40 MB of
# memory and <1 MB of rootfs, and costs one extra ~17 s at bake. They are not
# masked. The checked-in bake's only docker/containerd mask was this script's
# old MASKS list; the image may also mask them (owned by gh-runner-images), so
# the settle unmask is unconditional and neutralizes either source.
# SSH is disabled and stopped, never masked: a workflow inside a clone must be
# able to `systemctl start ssh`. The image's own boot can create host keys
# before this runs (22.04 ssh.service, 24.04 ssh.socket, 26.04 sshd-keygen);
# the image fix removes those enablement symlinks, and this script fails below
# if any host key exists. On 26.04 sshd.service is a real unit; it is optional on
# other series.
MASKS='cloud-init-local.service cloud-init.service cloud-config.service cloud-final.service cloud-init-hotplugd.socket cloud-init-hotplugd.service hv-kvp-daemon.service hv-fcopy-daemon.service hv-vss-daemon.service walinuxagent.service nvmf-autoconnect.service chrony.service'
DISABLES='primer.service hosted-compute-agent.service ssh.service ssh.socket'
UNMASK='docker.socket docker.service containerd.service ssh.service ssh.socket'
if systemctl cat sshd.service >/dev/null 2>&1; then
    DISABLES="$DISABLES sshd.service"
    UNMASK="$UNMASK sshd.service"
fi
if systemctl cat sshd-keygen.service >/dev/null 2>&1; then
    DISABLES="$DISABLES sshd-keygen.service"
    UNMASK="$UNMASK sshd-keygen.service"
fi
for u in $MASKS; do systemctl mask "$u" >/dev/null 2>&1 || { say "FAIL: could not mask $u"; exit 1; }; done
for u in $UNMASK; do systemctl unmask "$u" >/dev/null 2>&1 || { say "FAIL: could not unmask $u"; exit 1; }; done
for u in $DISABLES; do systemctl disable "$u" >/dev/null 2>&1 || { say "FAIL: could not disable $u"; exit 1; }; done
systemctl daemon-reload || { say "FAIL: daemon-reload"; exit 1; }
say "masked, unmasked and disabled units; daemon-reload done"
systemctl stop $MASKS $DISABLES >/dev/null 2>&1 || true
SSH_HOST_KEYS=$(ls /etc/ssh/ssh_host_* 2>/dev/null | wc -l | tr -d ' ')
if [ "$SSH_HOST_KEYS" != 0 ]; then
    say "FAIL: /etc/ssh/ssh_host_* exists in the base clone at settle time ($SSH_HOST_KEYS files); the image still generates host keys at boot (22.04 ssh.service, 24.04 ssh.socket, 26.04 sshd-keygen). Do not publish this candidate."
    exit 1
fi
say "no ssh host keys at settle time"
rm -f /etc/ssl/private/ssl-cert-snakeoil.key /etc/ssl/certs/ssl-cert-snakeoil.pem
say 'removed any first-boot ssl-cert snakeoil material before capture'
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

# Start the container engine in the parent before capture. The benchmarked
# decision: a running dockerd removes ~1.2 s of docker-ready latency per fork,
# with no resume penalty and a ~40.6 MB (+3.8%) memory layer; the one-off cost
# is ~17 s at bake. The engine ID is baked in /var/lib/docker/engine-id and is
# shared by every clone; that is documented, not fixed here.
if ! systemctl start containerd.service docker.socket docker.service >/dev/null 2>&1; then
    say "WARN: start containerd/docker returned nonzero; checking docker info"
fi
DOCKER_READY=false
DOCKER_DRIVER=""
DOCKER_CONTAINERS=0
d=0
while [ "$d" -lt 90 ]; do
    if docker info >/dev/null 2>&1; then
        DOCKER_DRIVER=$(docker info --format '{{.Driver}}' 2>/dev/null || true)
        DOCKER_CONTAINERS=$(docker ps -a -q 2>/dev/null | wc -l | tr -d ' ')
        if [ "$DOCKER_DRIVER" = overlay2 ] && [ "$DOCKER_CONTAINERS" = 0 ]; then
            DOCKER_READY=true
            break
        fi
    fi
    d=$((d + 1))
    sleep 1
done
if [ "$DOCKER_READY" != true ]; then
    say "FAIL: docker did not become healthy with 0 containers on overlay2 (driver=${DOCKER_DRIVER:-none} containers=$DOCKER_CONTAINERS)"
fi
DOCKER_PULL_OK=false
for _pull_attempt in 1 2 3; do
    if docker pull -q alpine:3.20 >/dev/null 2>&1; then
        DOCKER_PULL_OK=true
        break
    fi
    sleep $((_pull_attempt * 3))
done
[ "$DOCKER_PULL_OK" = true ] || { say 'FAIL: could not preload alpine:3.20 into the captured Docker parent'; exit 1; }
docker image inspect alpine:3.20 >/dev/null 2>&1 || { say 'FAIL: preloaded Docker image is not inspectable'; exit 1; }
say 'preloaded alpine:3.20 into the captured Docker parent'
# Let the jobs docker queued drain before the final settle verdict.
j=0
while [ "$j" -lt 30 ]; do
    [ "$(jobs_n)" = 0 ] && break
    j=$((j + 1))
    sleep 1
done
# Restart the container engine as the last docker step before capture. The
# preload above leaves registry bearer tokens in dockerd's live heap, and a
# clone resumed from the candidate exposes them to any job through
# /proc/kcore. A fresh dockerd holds no auth cache; the pulled image and the
# engine-id live in /var/lib/docker, so the ~1.2 s fork benefit survives at
# the cost of one extra restart at bake.
if ! systemctl restart containerd.service docker.service >/dev/null 2>&1; then
    say "WARN: restart containerd/docker returned nonzero; checking docker info"
fi
DOCKER_READY=false
d=0
while [ "$d" -lt 90 ]; do
    if docker info >/dev/null 2>&1; then
        DOCKER_DRIVER=$(docker info --format '{{.Driver}}' 2>/dev/null || true)
        DOCKER_CONTAINERS=$(docker ps -a -q 2>/dev/null | wc -l | tr -d ' ')
        if [ "$DOCKER_DRIVER" = overlay2 ] && [ "$DOCKER_CONTAINERS" = 0 ]; then
            DOCKER_READY=true
            break
        fi
    fi
    d=$((d + 1))
    sleep 1
done
if [ "$DOCKER_READY" != true ]; then
    say "FAIL: docker did not come back healthy after the pre-capture restart (driver=${DOCKER_DRIVER:-none} containers=$DOCKER_CONTAINERS)"
fi
docker image inspect alpine:3.20 >/dev/null 2>&1 || { say 'FAIL: preloaded Docker image is not inspectable after the restart'; exit 1; }
say 'restarted containerd/docker; daemon holds no registry auth cache'
# Zero free memory. Pages freed by the old dockerd still carry its auth
# cache; the kernel only zeroes frames when they are handed out again, so
# allocating ~90% of MemAvailable rewrites every free frame before capture.
# Validated: restart + zero-fill leaves zero JWT-shaped strings in RAM.
python3 - <<'ZEROFILL' || { say 'FAIL: could not zero free memory before capture'; exit 1; }
import re
avail_kb = int(re.search(r"MemAvailable:\s+(\d+)", open("/proc/meminfo").read()).group(1))
n = int(avail_kb * 1024 * 0.9)
_buf = bytearray(n)
print("zeroed_MiB", n >> 20)
ZEROFILL
j=0
while [ "$j" -lt 30 ]; do
    [ "$(jobs_n)" = 0 ] && break
    j=$((j + 1))
    sleep 1
done


SETTINGS_OK=true
for u in $MASKS; do
    [ "$(systemctl is-enabled "$u" 2>/dev/null)" = masked ] || { SETTINGS_OK=false; say "not masked: $u"; }
done
for u in $DISABLES; do
    _en=$(systemctl is-enabled "$u" 2>/dev/null)
    case "$u:$_en" in
        sshd.service:alias|sshd.service:indirect) ;;
        sshd-keygen.service:static|sshd-keygen.service:indirect) ;;
        *:disabled) ;;
        *) SETTINGS_OK=false; say "not disabled: $u ($_en)" ;;
    esac
done
SSH_ACTIVE=false
for u in ssh.service ssh.socket sshd.service; do
    [ "$(systemctl is-active "$u" 2>/dev/null)" = active ] && SSH_ACTIVE=true
done
[ "$SSH_ACTIVE" = true ] && say "FAIL: an ssh unit is active at capture"
A_STATE=$(state); A_JOBS=$(jobs_n); A_FAILED=$(failed_units)
LOCAL_FS=$(systemctl is-active local-fs.target 2>/dev/null || true)
EMERG=$(systemctl is-active emergency.target 2>/dev/null || true)
ETH0=$(ip -br addr show eth0 2>/dev/null | awk '{ print $3 }')
SETTLED=false
if [ "$A_STATE" = running ] && [ -z "$A_FAILED" ] && [ "$A_JOBS" = 0 ] && [ "$SETTINGS_OK" = true ] && [ "$LOCAL_FS" = active ] && [ "$EMERG" != active ] && [ "$DOCKER_READY" = true ] && [ "$SSH_ACTIVE" = false ]; then
    SETTLED=true
fi
ELAPSED=$(( $(date +%s) - T0 ))
JSON=$(printf '{"fstabSha256Before":"%s","before":{"state":"%s","jobs":%s,"failedUnits":"%s","emergencyActive":%s},"emergencyJobsCanceled":%s,"leftEmergencyByIsolate":%s,"maskedUnits":"%s","unmaskedUnits":"%s","disabledUnits":"%s","after":{"state":"%s","jobs":%s,"failedUnits":"%s","localFsActive":%s,"emergencyActive":%s,"elapsedSeconds":%s,"eth0":"%s"},"docker":{"ready":%s,"driver":"%s","containers":%s},"sshActive":%s,"sshHostKeys":%s,"settled":%s}' \
    "$FSTAB_SHA_BEFORE" "$B_STATE" "$B_JOBS" "$B_FAILED" "$B_EMERGENCY" "$CANCELED" "$B_EMERGENCY" "$MASKS" "$UNMASK" "$DISABLES" \
    "$A_STATE" "$A_JOBS" "$A_FAILED" "$([ "$LOCAL_FS" = active ] && echo true || echo false)" \
    "$([ "$EMERG" = active ] && echo true || echo false)" "$ELAPSED" "$ETH0" \
    "$DOCKER_READY" "$DOCKER_DRIVER" "$DOCKER_CONTAINERS" "$SSH_ACTIVE" "$SSH_HOST_KEYS" "$SETTLED")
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
        finalize_guest_contract_manifest "$sandbox"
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
    # Snapshot listings carry the same kernel identity and buildSource fields.
    snapshots="$("$AENV_CLI" snapshot ls --output json)" || fail 'could not read server snapshot metadata'
    record="$(jq -cer --arg alias "$CANDIDATE_ALIAS" '.[] | select((.names // []) | index($alias))' <<<"$snapshots")" \
        || fail 'candidate alias is not visible in server snapshot metadata'
    SERVER_KERNEL_VERSION="$(jq -r '.kernelVersion // empty' <<<"$record")"
    SERVER_KERNEL_DIGEST="$(jq -r '.kernelImageDigest // empty' <<<"$record")"
    build_source="$(jq -c '.buildSource // {}' <<<"$record")"
    SERVER_ROOTFS_DIGEST="$(jq -r '.imageDigest // empty' <<<"$build_source")"
    # Records written before kernel identity was recorded carry no kernel value,
    # and so does a record whose kernel could not be read. An empty value is "not
    # recorded", never a match; a recorded value must match.
    if [[ -z "$SERVER_KERNEL_VERSION" && -z "$SERVER_KERNEL_DIGEST" ]]; then
        KERNEL_SERVER_VERIFIED=false
        KERNEL_SERVER_CHECK='not recorded: the server has no kernel identity for this snapshot (a record written before kernel identity was recorded, or one whose kernel could not be read); the kernel is verified in the guest (uname -r on the base and the restored clone) and by the host kernel file sha256'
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
        ROOTFS_SERVER_CHECK='skipped: no buildSource is recorded for this snapshot (no template build in its lineage, or a record written before build sources were recorded); base rootfs digest was enforced before the build'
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
    # Provenance is diagnostic: record whatever the run produced, and never
    # let a variable that a failure path never set abort the run under `set -u`.
    set +u
    # The retirement step only runs after a passing gate; provenance is written
    # on failure paths too, so default these rather than tripping `set -u`.
    : "${EVIDENCE_PUBLISH_OUTPUT:=}"
    : "${EVIDENCE_PUBLISH_STATUS:=not-run}"
    : "${EVIDENCE_PUBLISH_SHA:=}"
    : "${RETIREMENT_MANIFEST:={\"status\":\"not-run\"}}"
    : "${RETIREMENT_STATUS:=not-run}"
    : "${RETIREMENT_OUTPUT:=}"
    [[ -n "$PROVENANCE_OUTPUT" ]] || PROVENANCE_OUTPUT="$PWD/agentenv-github-x86-${CANDIDATE_ALIAS}.provenance.json"
    local cfg_hash
    cfg_hash="$(sha256_file "$REPOSITORY_CONFIG")"
    mkdir -p "$(dirname "$PROVENANCE_OUTPUT")"
    jq -n --arg generated_at "$(date -u +%Y-%m-%dT%H:%M:%SZ)" --arg alias "$CANDIDATE_ALIAS" --arg id "$CANDIDATE_SNAPSHOT_ID" \
      --arg rootfs "$ROOTFS_IMAGE" --arg digest "$ROOTFS_DIGEST" --arg pin "$OFFICIAL_IMAGE_PIN" --arg toml "$OFFICIAL_IMAGE_TOML" \
      --arg toml_sha256 "$OFFICIAL_IMAGE_TOML_SHA256" --arg kernel "$KERNEL_IMAGE" --arg kernel_sha256 "$KERNEL_SHA256" \
      --arg expected_kernel "$EXPECTED_KERNEL" --arg firecracker "$FIRECRACKER_BINARY" --arg firecracker_sha256 "$FIRECRACKER_SHA256" \
      --arg firecracker_version "$FIRECRACKER_VERSION" --arg backend "oss" --arg endpoint "$R2_ENDPOINT" --arg bucket "$R2_BUCKET" \
      --arg config "$REPOSITORY_CONFIG" --arg config_sha256 "$cfg_hash" --arg family "$FAMILY_PREFIX" \
      --arg rootfs_source_label "$ROOTFS_SOURCE_LABEL" --arg rootfs_version_label "$ROOTFS_VERSION_LABEL" \
      --arg server_kernel "$SERVER_KERNEL_VERSION" --arg server_kernel_digest "$SERVER_KERNEL_DIGEST" --arg server_rootfs_digest "$SERVER_ROOTFS_DIGEST" \
      --arg nested "$NESTED_AGENTENV" --arg kvm_access "$GUEST_KVM_ACCESS" --arg contract_manifest "$GUEST_CONTRACT_MANIFEST" --argjson kernel_server_verified "$KERNEL_SERVER_VERIFIED" --arg kernel_server_check "$KERNEL_SERVER_CHECK" \
      --arg rootfs_server_check "$ROOTFS_SERVER_CHECK" \
      --argjson guest_modules "$(guest_module_metadata_json)" \
      --arg ublk_probe "$UBLK_PROBE_CHECK" --arg ci_runtime "$CI_RUNTIME_SEEDED" \
      --argjson cpus "$CPUS" --argjson memory_mib "$MEMORY_MIB" --argjson storage_gb "$STORAGE_GB" \
      --argjson shape_base "$SHAPE_BASE" --argjson shape_candidate "$SHAPE_CANDIDATE" \
      --argjson parity_base "$PARITY_RESERVOIR_BASE" --argjson parity_candidate "$PARITY_RESERVOIR_CANDIDATE" \
      --argjson guest_systemd_boot "$(guest_systemd_boot_json)" \
      --argjson preflight "$PREFLIGHT_RESULT" --arg preflight_status "$PREFLIGHT_STATUS" --arg preflight_output "$PREFLIGHT_OUTPUT" \
      --argjson retirement "$RETIREMENT_MANIFEST" --arg retirement_status "$RETIREMENT_STATUS" --arg retirement_output "$RETIREMENT_OUTPUT" \
      --arg preflight_script "$PREFLIGHT_SCRIPT" --argjson preflight_require_vmgenid "$PREFLIGHT_REQUIRE_VMGENID" \
      --argjson preflight_latency "$PREFLIGHT_LATENCY" --argjson preflight_siblings "$PREFLIGHT_SIBLINGS" \
      --arg preflight_waive "$PREFLIGHT_WAIVE" --arg preflight_waive_reason "$PREFLIGHT_WAIVE_REASON" \
      --arg image_scan_status "$IMAGE_SCAN_STATUS" --arg image_scan_script "$IMAGE_SCAN_SCRIPT" \
      --arg image_scan_sha256 "$IMAGE_SCAN_SHA256" \
      --arg evidence_status "$EVIDENCE_PUBLISH_STATUS" --arg evidence_script "$EVIDENCE_PUBLISH_SCRIPT" \
      --arg evidence_sha256 "$EVIDENCE_PUBLISH_SHA256" --arg evidence_output "$EVIDENCE_PUBLISH_OUTPUT" \
      --arg evidence_retry "$EVIDENCE_RETRY_FILE" \
      '{schemaVersion:1,generatedAt:$generated_at,candidate:{alias:$alias,snapshotID:$id},rootfs:{image:$rootfs,digest:$digest,officialAmd64Pin:$pin,officialImageToml:$toml,officialImageTomlSha256:$toml_sha256,sourceLabel:$rootfs_source_label,versionLabel:$rootfs_version_label,serverRootfsDigestVerified:($rootfs_server_check == "verified"),serverRootfsDigestCheck:$rootfs_server_check},kernel:{image:$kernel,sha256:$kernel_sha256,expectedUnameRelease:$expected_kernel,serverKernelVersion:$server_kernel,serverKernelDigest:$server_kernel_digest,serverRootfsDigest:$server_rootfs_digest},firecracker:{binary:$firecracker,sha256:$firecracker_sha256,version:$firecracker_version},snapshotRepository:{backendDeclared:$backend,endpoint:$endpoint,bucket:$bucket,config:$config,configSha256:$config_sha256,backendEvidence:"operator-supplied active-config path; AgentENV API does not expose backend identity"},resources:{cpuCount:$cpus,memoryMiB:$memory_mib,storageGiB:$storage_gb,baseClone:$shape_base,candidateRestore:$shape_candidate,snapshotShapeEnforced:true},retention:{familyPrefix:$family,manifest:$retirement,managedLayersGarbageCollected:false},validation:{coldBoot:true,restoredClone:true,serverKernelMetadataVerified:$kernel_server_verified,serverKernelMetadataCheck:$kernel_server_check,productionPoolSwitched:false,nestedAgentENV:$nested,guestKvmAccess:$kvm_access, guestContractManifest:$contract_manifest,guestModuleMetadata:$guest_modules,ublkAbiProbe:$ublk_probe,ciRuntimeSeeded:$ci_runtime,parityReservoir:{baseClone:$parity_base,candidateRestore:$parity_candidate},guestSystemdBoot:$guest_systemd_boot},preflight:{status:$preflight_status,entrypoint:$preflight_script,output:$preflight_output,requireVmgenid:$preflight_require_vmgenid,latencyResumes:$preflight_latency,siblings:$preflight_siblings,waivers:($preflight_waive|split(",")|map(select(length>0)|tonumber)),waiverReason:$preflight_waive_reason,result:$preflight},retirement:{status:$retirement_status,manifest:$retirement,output:$retirement_output} ,imageScan:{status:$image_scan_status,script:$image_scan_script,scriptSha256:$image_scan_sha256},evidencePublish:{status:$evidence_status,script:$evidence_script,scriptSha256:$evidence_sha256,retryFile:$evidence_retry}}' > "$PROVENANCE_OUTPUT"

    set -u
}

main() {
    trap 'exit 130' INT TERM
    trap cleanup EXIT
    parse_args "$@"
    validate_preflight_options
    verify_host_kernel_validated
    require_cmd python3; require_cmd jq; require_cmd sha256sum; require_cmd awk; require_cmd sleep; require_cmd tar
    WORK_DIR="$(mktemp -d "${TMPDIR:-/tmp}/agentenv-github-x86.XXXXXX")"
    acquire_lock; prepare_credentials; read_official_pin; verify_rootfs_manifest; verify_host_and_r2; new_alias
    run_image_scan
    build_base_snapshot
    BASE_CLONE="$("$AENV_CLI" start "$BASE_SNAPSHOT" --timeout "$TIMEOUT_SECS" -d | awk 'NF { v=$NF } END { print v }')"
    [[ -n "$BASE_CLONE" ]] || fail 'could not start build-golden snapshot clone'
    validate_clone "$BASE_CLONE" finalize
    capture_candidate
    enforce_preflight_gate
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
    run_retirement
    write_provenance
    run_evidence_publish
    write_provenance
    log "validated inactive candidate $CANDIDATE_ALIAS"
}

# Sourcing loads the functions without running the bake (live drivers call them).
if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
    main "$@"
fi
