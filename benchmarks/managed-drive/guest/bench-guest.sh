#!/usr/bin/env bash
# Guest-side measurements for the managed-drive benchmark.
# Interface contract: benchmarks/managed-drive/README.md, "Guest interface".
#
# Every command prints diagnostics on stderr and exactly one JSON object as the
# last line of stdout. A failed measurement prints {"status":"failed",...} and
# exits non-zero; it never prints partial numbers as "ok".
set -Eeuo pipefail

export LC_ALL=C
export GIT_TERMINAL_PROMPT=0

if [[ -z ${EPOCHREALTIME:-} ]]; then
  printf 'bench-guest: bash 5.0+ (EPOCHREALTIME) is required\n' >&2
  exit 1
fi

readonly OPT_DIR=${BENCH_OPT_DIR:-/opt/bench}
readonly STATE_ENV=$OPT_DIR/state.env
readonly REPOS_JSON=${BENCH_REPOS_JSON:-$OPT_DIR/repos.json}
readonly FIO_OUT_DIR=$OPT_DIR/out
readonly GIB=$((1024 * 1024 * 1024))
readonly MIB=$((1024 * 1024))
# The arm disk is provisioned at this size (see lib.sh BENCH_DISK_MB); a fresh
# OverlayBD rootfs cannot be shrunk below the image's 64 GiB virtual size.
readonly WANT_DISK=$((${BENCH_DISK_GIB:-64} * GIB))

# -c options are propagated to every git child (upload-pack, index-pack, ...).
# core.fsync and the other durability defaults stay untouched on purpose.
GIT_OPTS=(
  -c gc.auto=0
  -c maintenance.auto=false
  -c advice.detachedHead=false
  -c protocol.file.allow=always
  -c safe.directory='*'
)

EMITTED=0
CMD=""
CTX_TASK=""
CTX_REPO=""
CTX_LAYER=""
CTX_PROFILE=""
CTX_PHASE=""
REPO_NEW=""
REPO_OLD=""
TIMED=0
WALL_US=0
SYNC_US=-1
RC=0
USER_S=""
SYS_S=""
MAXRSS_KB=""
DEV_JSON=""
EXTRA_JSON="null"
UNMOUNTED_MPS=()
DISKS="[]"
ROOT_DISK=""

log() { printf 'bench-guest: %s\n' "$*" >&2; }

usage() {
  cat >&2 <<'EOF'
usage: bench-guest.sh <command> [args]

commands:
  info
  find-dev <managed|overlaybd|rootfs|tmpfs>
  mount-mirrors
  mkfs-mount
  dropcaches
  mirror <repo>
  fetch-old <repo>
  drop-mirror <repo>
  cleanup <repo>
  repo <task> <repo>
  fio <raw|fs> <profile>
  meta <create|stat|read-cold|unlink|create-fsync>
EOF
}

emit_json() {
  printf '%s\n' "$1"
  EMITTED=1
}

# Identifying keys every object carries, so the orchestrator can log it.
json_ctx() {
  jq -cn \
    --arg command "${CMD:-}" \
    --arg arm "${BENCH_ARM:-}" \
    --arg task "${CTX_TASK:-}" \
    --arg repo "${CTX_REPO:-}" \
    --arg layer "${CTX_LAYER:-}" \
    --arg profile "${CTX_PROFILE:-}" \
    --arg phase "${CTX_PHASE:-}" \
    '{command: $command}
     + (if $arm == "" then {} else {arm: $arm} end)
     + (if $task == "" then {} else {task: $task} end)
     + (if $repo == "" then {} else {repo: $repo} end)
     + (if $layer == "" then {} else {layer: $layer} end)
     + (if $profile == "" then {} else {profile: $profile} end)
     + (if $phase == "" then {} else {phase: $phase} end)'
}

us_to_s() {
  printf '%d.%06d' $(($1 / 1000000)) $(($1 % 1000000))
}

timed_json() {
  local sync_json="null" user_json="null" sys_json="null" maxrss_json="null"
  if ((TIMED == 0)); then
    printf 'null'
    return 0
  fi
  if ((SYNC_US >= 0)); then
    sync_json=$(us_to_s "$SYNC_US")
  fi
  if [[ -n $USER_S && -n $SYS_S && -n $MAXRSS_KB ]]; then
    user_json=$USER_S
    sys_json=$SYS_S
    maxrss_json=$MAXRSS_KB
  fi
  jq -cn \
    --argjson wall_s "$(us_to_s "$WALL_US")" \
    --argjson sync_s "$sync_json" \
    --argjson user_s "$user_json" \
    --argjson sys_s "$sys_json" \
    --argjson maxrss_kb "$maxrss_json" \
    --argjson dev "${DEV_JSON:-null}" \
    '{wall_s: $wall_s}
     + (if $sync_s == null then {} else {sync_s: $sync_s} end)
     + (if $user_s == null then {} else {user_s: $user_s, sys_s: $sys_s, maxrss_kb: $maxrss_kb} end)
     + (if $dev == null then {} else {dev: $dev} end)'
}

emit_ok() {
  local obj
  obj=$(jq -cn \
    --argjson ctx "$(json_ctx)" \
    --argjson timed "$(timed_json)" \
    --argjson extra "${EXTRA_JSON:-null}" \
    '$ctx + {status: "ok"}
     + (if $timed == null then {} else $timed end)
     + (if $extra == null then {} else $extra end)')
  emit_json "$obj"
}

fail() {
  local reason=$1 rc=${2:-1}
  if ((EMITTED == 0)); then
    local obj
    obj=$(jq -cn --argjson ctx "$(json_ctx)" --arg reason "$reason" --argjson disks "${DISKS:-null}" \
      '$ctx + {status: "failed", reason: $reason} + (if $disks == null then {} else {disks: $disks} end)')
    emit_json "$obj"
  fi
  exit "$rc"
}

usage_fail() {
  usage
  fail "$1" 2
}

check_arm() {
  case ${BENCH_ARM:-} in
    managed | overlaybd | rootfs | tmpfs) ;;
    "") fail "no arm in state; run find-dev <arm> first" ;;
    *) fail "unknown arm in state: $BENCH_ARM" ;;
  esac
}

require_target_mounts() {
  if ! mountpoint -q "$BENCH_RAM"; then
    fail "$BENCH_RAM is not a mountpoint (run mkfs-mount first)"
  fi
  if [[ ${BENCH_ARM:-} == managed || ${BENCH_ARM:-} == overlaybd ]]; then
    if ! mountpoint -q "$BENCH_ROOT"; then
      fail "$BENCH_ROOT is not a mountpoint (run mkfs-mount first)"
    fi
  fi
}

normalize_dir() {
  local d=$1
  while [[ $d == */ && $d != / ]]; do
    d=${d%/}
  done
  printf '%s' "$d"
}

json_str_or_null() {
  if [[ -n ${1:-} ]]; then
    jq -cn --arg v "$1" '$v'
  else
    printf 'null'
  fi
}

parse_size_bytes() {
  local s=$1 digits unit mult
  if [[ ! $s =~ ^([0-9]+)([KkMmGgTt])?([Ii]?[Bb]?)$ ]]; then
    return 1
  fi
  digits=$((10#${BASH_REMATCH[1]}))
  unit=${BASH_REMATCH[2]}
  case ${unit:-} in
    "") mult=1 ;;
    [Kk]) mult=1024 ;;
    [Mm]) mult=$((1024 * 1024)) ;;
    [Gg]) mult=$((1024 * 1024 * 1024)) ;;
    [Tt]) mult=$((1024 * 1024 * 1024 * 1024)) ;;
  esac
  printf '%d' $((digits * mult))
}

tool_first_line() {
  local out
  if ! command -v "$1" >/dev/null 2>&1; then
    printf ''
    return 0
  fi
  out=$("$@" 2>&1 | head -n 1) || true
  printf '%s' "$out"
}

load_state() {
  local key val
  [[ -r $STATE_ENV ]] || return 0
  while IFS='=' read -r key val; do
    if [[ ! $key =~ ^BENCH_[A-Z_]+$ ]]; then
      continue
    fi
    # An explicit environment variable always wins over persisted state.
    if [[ -v $key ]]; then
      continue
    fi
    printf -v "$key" '%s' "$val"
  done <"$STATE_ENV"
}

write_state() {
  mkdir -p "$OPT_DIR"
  local tmp=$STATE_ENV.tmp.$$
  {
    printf 'BENCH_ARM=%s\n' "${BENCH_ARM:-}"
    printf 'BENCH_DEV=%s\n' "${BENCH_DEV:-}"
    printf 'BENCH_DEV_NAME=%s\n' "${BENCH_DEV_NAME:-}"
    printf 'BENCH_ROOT=%s\n' "$BENCH_ROOT"
    printf 'BENCH_RAM=%s\n' "$BENCH_RAM"
  } >"$tmp"
  chmod 0644 "$tmp"
  mv -f -- "$tmp" "$STATE_ENV"
}

mount_majmin() {
  awk -v mp="$1" '$5 == mp { print $3; exit }' /proc/self/mountinfo
}

dev_basename_from_majmin() {
  local link
  link=$(readlink -f "/sys/dev/block/$1" 2>/dev/null) || return 1
  printf '%s\n' "${link##*/}"
}

whole_disk_from_majmin() {
  local mm=$1 link base
  link=$(readlink -f "/sys/dev/block/$mm" 2>/dev/null) || return 1
  base=${link##*/}
  if [[ -e /sys/block/$base/partition ]]; then
    link=${link%/*}
    base=${link##*/}
  fi
  if [[ ! -d /sys/block/$base ]]; then
    return 1
  fi
  printf '%s\n' "$base"
}

mount_source() {
  awk -v mp="$1" '
    $5 == mp { for (i = 1; i <= NF; i++) if ($i == "-") { print $(i + 2); exit } }' \
    /proc/self/mountinfo
}

mount_fstype() {
  awk -v mp="$1" '
    $5 == mp { for (i = 1; i <= NF; i++) if ($i == "-") { print $(i + 1); exit } }' \
    /proc/self/mountinfo
}

mount_details() {
  awk -v mp="$1" '
    $5 == mp {
      opts = $6
      for (i = 1; i <= NF; i++) if ($i == "-") { print $(i + 1), $(i + 2), opts; exit }
    }' /proc/self/mountinfo
}

# Mounts whose backing block device is $1, a partition of it, or the device
# itself when $1 names a partition.
disk_mountpoints() {
  local name=$1 mm mp base
  while IFS=$'\t' read -r mm mp; do
    [[ -n $mm && -n $mp ]] || continue
    base=$(dev_basename_from_majmin "$mm" || true)
    if [[ $base == "$name" ]]; then
      printf '%s\n' "$mp"
      continue
    fi
    if [[ $(whole_disk_from_majmin "$mm" 2>/dev/null || true) == "$name" ]]; then
      printf '%s\n' "$mp"
    fi
  done < <(awk '{ print $3 "\t" $5 }' /proc/self/mountinfo)
}

# Unmount every mount backed by the arm device except / and the mirrors mount.
# Populates UNMOUNTED_MPS. Must run in the main shell (it can fail).
unmount_arm_mounts() {
  local name=$1 mp
  local -a mps=() ordered=()
  UNMOUNTED_MPS=()
  while IFS= read -r mp; do
    mps+=("$mp")
  done < <(disk_mountpoints "$name")
  if ((${#mps[@]} == 0)); then
    return 0
  fi
  # Deepest mount point first so nested mounts come off in order.
  mapfile -t ordered < <(printf '%s\n' "${mps[@]}" | awk '{ print length($0) "\t" $0 }' | sort -rn | cut -f2-)
  for mp in "${ordered[@]}"; do
    if [[ $mp == "/" ]]; then
      fail "refusing to unmount / backed by /dev/$name"
    fi
    if [[ ${mp%/} == "${BENCH_MIRRORS_DIR%/}" ]]; then
      fail "refusing to unmount $mp (mirrors mount) backed by /dev/$name"
    fi
    log "unmounting $mp (backed by /dev/$name)"
    if ! umount "$mp"; then
      fail "failed to unmount $mp backed by /dev/$name"
    fi
    UNMOUNTED_MPS+=("$mp")
  done
  return 0
}

# All mount points of a device and its children (via lsblk), one per line.
device_mounts() {
  local dev=$1
  lsblk -b -J -o NAME,MOUNTPOINT "$dev" 2>/dev/null |
    jq -r '[ .blockdevices | .. | objects | .mountpoint? // empty ] | unique | .[]'
}

load_disks() {
  local raw
  if ! raw=$(lsblk -b -J -o NAME,SIZE,FSTYPE,MOUNTPOINT,SERIAL); then
    fail "lsblk failed; cannot enumerate block devices"
  fi
  if ! DISKS=$(jq -c '
      [ .blockdevices[]?
        | {name: (.name // ""), bytes: ((.size // 0) | tonumber),
           fstype: (.fstype // ""), mountpoint: (.mountpoint // "")} ]' <<<"$raw"); then
    fail "failed to parse lsblk JSON"
  fi
  # lsblk takes FSTYPE from udev, which may be absent in minimal guests or
  # containers; probe the empty ones directly (read-only) so the arm rules and
  # mount-mirrors see the real filesystem type.
  if command -v blkid >/dev/null 2>&1; then
    local name fst
    while IFS= read -r name; do
      fst=$(blkid -p -o value -s TYPE "/dev/$name" 2>/dev/null | head -n 1) || true
      if [[ -n $fst ]]; then
        DISKS=$(jq -c --arg n "$name" --arg f "$fst" \
          'map(if .name == $n then .fstype = $f else . end)' <<<"$DISKS")
      fi
    done < <(jq -r '.[] | select(.fstype == "") | .name' <<<"$DISKS")
  fi
  ROOT_DISK=""
  local mm
  mm=$(mount_majmin "/")
  if [[ -n $mm ]]; then
    ROOT_DISK=$(whole_disk_from_majmin "$mm" || true)
  fi
}

mount_disk() {
  local mm
  mm=$(mount_majmin "$1")
  if [[ -z $mm ]]; then
    return 0
  fi
  whole_disk_from_majmin "$mm" || true
}

git_init() {
  export HOME=${HOME:-/root}
  # safe.directory is only honoured from protected (system/global) config.
  if ! git config --global --replace-all safe.directory '*' 2>/dev/null; then
    log "warning: could not set global safe.directory"
  fi
}
diskdev_stats() {
  local name=$1
  awk -v n="$name" '$3 == n { print $4, $6, $8, $10; found = 1; exit }
                     END { exit(found ? 0 : 1) }' /proc/diskstats
}

# Run the measured command under GNU time, then snapshot the device counters
# before any sync (so wall_s and dev deltas describe the command only).
measure() {
  local tf=$TMP_DIR/time
  local -a argv=("$@")
  local before="" after="" t0 t1
  : >"$tf"
  if [[ -n ${BENCH_DEV_NAME:-} ]]; then
    if ! before=$(diskdev_stats "$BENCH_DEV_NAME"); then
      fail "device ${BENCH_DEV_NAME} not found in /proc/diskstats"
    fi
  fi
  t0=${EPOCHREALTIME/./}
  if /usr/bin/time -q -f '%U %S %M' -o "$tf" "${argv[@]}" >&2; then
    RC=0
  else
    RC=$?
  fi
  t1=${EPOCHREALTIME/./}
  WALL_US=$((t1 - t0))
  DEV_JSON=""
  if [[ -n $before ]]; then
    if ! after=$(diskdev_stats "$BENCH_DEV_NAME"); then
      fail "device ${BENCH_DEV_NAME} disappeared from /proc/diskstats"
    fi
    local -a b=() a=()
    read -ra b <<<"$before"
    read -ra a <<<"$after"
    local dr=$((a[0] - b[0])) ds=$((a[1] - b[1]))
    local dw=$((a[2] - b[2])) dt=$((a[3] - b[3]))
    if ((dr < 0 || ds < 0 || dw < 0 || dt < 0)); then
      fail "diskstats counters went backwards for ${BENCH_DEV_NAME}"
    fi
    DEV_JSON=$(jq -cn --arg name "$BENCH_DEV_NAME" \
      --argjson rb $((ds * 512)) --argjson wb $((dt * 512)) \
      --argjson ri "$dr" --argjson wi "$dw" \
      '{name: $name, read_bytes: $rb, write_bytes: $wb, read_ios: $ri, write_ios: $wi}')
  fi
  USER_S="" SYS_S="" MAXRSS_KB=""
  if [[ -s $tf ]]; then
    local u s m
    # GNU time writes "%U %S %M"; skip any status line defensively.
    while read -r u s m; do
      if [[ $u =~ ^[0-9]+\.[0-9]+$ && $s =~ ^[0-9]+\.[0-9]+$ && $m =~ ^[0-9]+$ ]]; then
        USER_S=$u
        SYS_S=$s
        MAXRSS_KB=$m
        break
      fi
    done <"$tf"
  fi
  TIMED=1
}

# A bare sync flushes every block device; when this script runs on a host (the
# host-reference cell) one wedged device elsewhere blocks it forever, so the
# caller can scope it to the filesystem it cares about.
flush_all() {
  if [[ -n ${BENCH_SYNC_TARGET:-} ]]; then
    timeout 300 sync -f "$BENCH_SYNC_TARGET"
  else
    sync
  fi
}

sync_after() {
  local s0=${EPOCHREALTIME/./} s1
  if ! flush_all; then
    fail "sync failed"
  fi
  s1=${EPOCHREALTIME/./}
  SYNC_US=$((s1 - s0))
}

gen_token() {
  local token
  token=$(od -An -N16 -tx1 /dev/urandom | tr -d ' \n') || return 1
  [[ $token =~ ^[0-9a-f]{32}$ ]] || return 1
  printf '%s' "$token"
}

validate_repo_name() {
  local repo=$1
  if [[ ! $repo =~ ^[A-Za-z0-9][A-Za-z0-9._-]*$ || $repo == *..* ]]; then
    usage_fail "invalid repo name: $repo"
  fi
}

repo_pins() {
  local repo=$1 vals
  vals=$(jq -er --arg n "$repo" \
    '.repos[] | select(.name == $n) | "\(.new.commit)\t\(.old.commit)"' \
    "$REPOS_JSON") || return 1
  IFS=$'\t' read -r REPO_NEW REPO_OLD <<<"$vals" || return 1
  if [[ -z $REPO_NEW || -z $REPO_OLD ]]; then
    return 1
  fi
  return 0
}

require_repo() {
  local repo=$1
  if [[ ! -r $REPOS_JSON ]]; then
    fail "repos.json is not readable: $REPOS_JSON"
  fi
  if ! repo_pins "$repo"; then
    fail "unknown repo: $repo (not in $REPOS_JSON)"
  fi
}

verify_mirrors_present() {
  local -a names=()
  mapfile -t names < <(jq -r '.repos[].name' "$REPOS_JSON" 2>/dev/null || true)
  if ((${#names[@]} == 0)); then
    return 1
  fi
  local n
  for n in "${names[@]}"; do
    [[ -d $BENCH_MIRRORS_DIR/$n.git ]] || return 1
  done
  return 0
}

cmd_info() {
  CMD=info
  TIMED=0
  if (($# != 0)); then
    usage_fail "info takes no arguments"
  fi
  local kernel cpu_model vcpus mem_kb details fstype source opts versions
  kernel=$(uname -r)
  cpu_model=$(awk -F: '/^model name/ { sub(/^[ \t]+/, "", $2); print $2; exit }' \
    /proc/cpuinfo 2>/dev/null || true)
  if [[ -z $cpu_model && -r /proc/device-tree/model ]]; then
    cpu_model=$(tr -d '\0' </proc/device-tree/model)
  fi
  if [[ -z $cpu_model ]]; then
    cpu_model=$(lscpu 2>/dev/null | awk -F': +' '/^Model name:/ { print $2; exit }' || true)
  fi
  if [[ -z $cpu_model ]]; then
    cpu_model=unknown
  fi
  vcpus=$(nproc 2>/dev/null || true)
  if [[ ! ${vcpus:-} =~ ^[0-9]+$ ]]; then
    vcpus=$(getconf _NPROCESSORS_ONLN 2>/dev/null || printf '0')
  fi
  if [[ ! $vcpus =~ ^[0-9]+$ ]]; then
    vcpus=0
  fi
  mem_kb=$(awk '/^MemTotal:/ { print $2; exit }' /proc/meminfo 2>/dev/null || true)
  if [[ ! ${mem_kb:-} =~ ^[0-9]+$ ]]; then
    mem_kb=0
  fi
  versions=$(jq -cn \
    --arg fio "$(tool_first_line fio --version)" \
    --arg git "$(tool_first_line git --version)" \
    --arg python "$(tool_first_line python3 --version)" \
    --arg e2fsprogs "$(tool_first_line mke2fs -V)" \
    --arg jqbin "$(tool_first_line jq --version)" \
    --arg tar "$(tool_first_line tar --version)" \
    --arg zstd "$(tool_first_line zstd --version)" \
    --arg util_linux "$(tool_first_line lsblk --version)" \
    --arg bash "$BASH_VERSION" \
    '{fio: $fio, git: $git, python: $python, e2fsprogs: $e2fsprogs,
      jq: $jqbin, tar: $tar, zstd: $zstd, util_linux: $util_linux, bash: $bash}
     | with_entries(.value |= (if . == "" then null else . end))')
  details=$(mount_details "$BENCH_ROOT")
  fstype="" source="" opts=""
  if [[ -n $details ]]; then
    read -r fstype source opts <<<"$details"
  fi
  local dev_json
  dev_json=$(json_str_or_null "${BENCH_DEV:-}")
  EXTRA_JSON=$(jq -cn \
    --arg kernel "$kernel" --arg cpu_model "$cpu_model" \
    --argjson vcpus "$vcpus" --argjson mem_kb "$mem_kb" \
    --argjson versions "$versions" \
    --arg root "$BENCH_ROOT" --arg ram "$BENCH_RAM" --arg mirrors "$BENCH_MIRRORS_DIR" \
    --argjson dev "$dev_json" --arg dev_name "${BENCH_DEV_NAME:-}" \
    --arg mfstype "$fstype" --arg msource "$source" --arg mopts "$opts" \
    '{kernel: $kernel, cpu_model: $cpu_model, vcpus: $vcpus, mem_kb: $mem_kb,
      versions: $versions, root: $root, ram: $ram, mirrors_dir: $mirrors,
      dev: $dev,
      dev_name: (if $dev_name == "" then null else $dev_name end)}
     + (if $msource == "" then {}
        else {bench_mount: {fstype: $mfstype, source: $msource, options: $mopts}} end)')
  emit_ok
}

cmd_find_dev() {
  CMD=find-dev
  TIMED=0
  if (($# != 1)); then
    usage_fail "find-dev requires exactly one arm"
  fi
  local arm=$1
  case $arm in
    managed | overlaybd | rootfs | tmpfs) ;;
    *) usage_fail "unknown arm: $arm" ;;
  esac
  BENCH_ARM=$arm
  load_disks
  local mirrors_disk=""
  mirrors_disk=$(mount_disk "$BENCH_MIRRORS_DIR")
  local dev="" name="" source=none size_bytes=""
  local ovl_mp=/mnt/bench-ovl

  if [[ $arm != tmpfs && $ENV_BENCH_DEV_SET -eq 1 && -n $ENV_BENCH_DEV ]]; then
    local rdev
    if ! rdev=$(readlink -f -- "$ENV_BENCH_DEV"); then
      fail "cannot resolve BENCH_DEV=$ENV_BENCH_DEV"
    fi
    if [[ ! -b $rdev ]]; then
      fail "BENCH_DEV=$ENV_BENCH_DEV is not a block device"
    fi
    dev=$rdev
    # /proc/diskstats and /sys/block use the kernel name (dm-7), which differs
    # from the node name of a /dev/mapper device without udev.
    name=$(dev_basename_from_majmin "$((0x$(stat -c %t "$dev"))):$((0x$(stat -c %T "$dev")))" 2>/dev/null || true)
    [[ -n $name ]] || name=${dev##*/}
    source=override
    size_bytes=$(blockdev --getsize64 "$dev" 2>/dev/null || true)
  else
    case $arm in
      managed)
        local cand n nofs nn names
        cand=$(jq -c --arg root "$ROOT_DISK" --arg mirrors "$mirrors_disk" \
          --argjson want "$WANT_DISK" '
          # A managed drive is smaller than its requested size by the LUKS2 header.
          [ .[] | select(.bytes <= $want and .bytes > ($want - 67108864)) | select(.name != $root)
            | select($mirrors == "" or .name != $mirrors) ]' <<<"$DISKS")
        n=$(jq 'length' <<<"$cand")
        if ((n == 0)); then
          fail "managed: no ${BENCH_DISK_GIB:-64} GiB non-root disk found (root=${ROOT_DISK:-unknown}, mirrors=${mirrors_disk:-none})"
        fi
        if ((n > 1)); then
          # The managed drive is raw (no filesystem); prefer the only such disk.
          nofs=$(jq -c '[ .[] | select(.fstype == "") ]' <<<"$cand")
          nn=$(jq 'length' <<<"$nofs")
          if ((nn == 1)); then
            cand=$nofs
          else
            names=$(jq -r '[ .[].name ] | join(", ")' <<<"$cand")
            fail "managed: multiple ${BENCH_DISK_GIB:-64} GiB candidates ($names); refusing to guess"
          fi
        fi
        name=$(jq -r '.[0].name' <<<"$cand")
        size_bytes=$(jq -r '.[0].bytes' <<<"$cand")
        dev=/dev/$name
        if [[ ! -b $dev ]]; then
          fail "managed: /dev/$name is not a block device"
        fi
        source=scan
        ;;
      overlaybd)
        local mm cand n names
        mm=$(mount_majmin "$ovl_mp")
        if [[ -n $mm ]]; then
          name=$(whole_disk_from_majmin "$mm" || true)
          if [[ -z $name ]]; then
            fail "overlaybd: $ovl_mp is not backed by a whole block disk"
          fi
          dev=/dev/$name
          [[ -b $dev ]] || fail "overlaybd: /dev/$name is not a block device"
          size_bytes=$(blockdev --getsize64 "$dev" 2>/dev/null || true)
          source=mountinfo
        else
          cand=$(jq -c --arg root "$ROOT_DISK" --arg mirrors "$mirrors_disk" \
            --argjson want "$WANT_DISK" '
            [ .[] | select(.bytes <= $want and .bytes > ($want - 67108864)) | select(.name != $root)
              | select($mirrors == "" or .name != $mirrors)
              | select(.fstype == "" or .fstype == "ext4") ]' <<<"$DISKS")
          n=$(jq 'length' <<<"$cand")
          if ((n == 0)); then
            fail "overlaybd: no unmounted ${BENCH_DISK_GIB:-64} GiB disk with ext4 or no filesystem found"
          fi
          if ((n > 1)); then
            names=$(jq -r '[ .[].name ] | join(", ")' <<<"$cand")
            fail "overlaybd: multiple ${BENCH_DISK_GIB:-64} GiB candidates ($names); refusing to guess"
          fi
          name=$(jq -r '.[0].name' <<<"$cand")
          size_bytes=$(jq -r '.[0].bytes' <<<"$cand")
          dev=/dev/$name
          [[ -b $dev ]] || fail "overlaybd: /dev/$name is not a block device"
          source=scan
        fi
        ;;
      rootfs)
        if [[ -z $ROOT_DISK ]]; then
          fail "rootfs: / is not backed by a block disk"
        fi
        name=$ROOT_DISK
        dev=/dev/$name
        [[ -b $dev ]] || fail "rootfs: /dev/$name is not a block device"
        size_bytes=$(jq -r --arg n "$name" \
          '[ .[] | select(.name == $n) | .bytes ][0] // empty' <<<"$DISKS")
        source=rootfs
        ;;
      tmpfs)
        dev=""
        name=""
        size_bytes=""
        source=none
        ;;
    esac
  fi

  if [[ $arm == managed || $arm == overlaybd ]]; then
    unmount_arm_mounts "$name"
  fi

  BENCH_ARM=$arm
  BENCH_DEV=$dev
  BENCH_DEV_NAME=$name
  write_state

  local unmounted_json='[]'
  if ((${#UNMOUNTED_MPS[@]} > 0)); then
    if ! unmounted_json=$(printf '%s\n' "${UNMOUNTED_MPS[@]}" | jq -R . | jq -sc .); then
      fail "failed to encode unmounted mount points"
    fi
  fi
  local dev_json size_json=null
  dev_json=$(json_str_or_null "$dev")
  if [[ ${size_bytes:-} =~ ^[0-9]+$ ]]; then
    size_json=$size_bytes
  fi
  EXTRA_JSON=$(jq -cn --arg arm "$arm" --argjson dev "$dev_json" \
    --arg dev_name "$name" --argjson size_bytes "$size_json" \
    --arg source "$source" --argjson unmounted "$unmounted_json" \
    --argjson disks "$DISKS" --arg root_disk "$ROOT_DISK" \
    --arg mirrors_disk "$mirrors_disk" \
    '{arm: $arm, dev: $dev,
      dev_name: (if $dev_name == "" then null else $dev_name end),
      size_bytes: $size_bytes, source: $source, unmounted: $unmounted,
      disks: $disks,
      root_disk: (if $root_disk == "" then null else $root_disk end),
      mirrors_disk: (if $mirrors_disk == "" then null else $mirrors_disk end)}')
  emit_ok
}

cmd_mount_mirrors() {
  CMD=mount-mirrors
  TIMED=0
  if (($# != 0)); then
    usage_fail "mount-mirrors takes no arguments"
  fi
  local first src
  if ! first=$(jq -er '.repos[0].name' "$REPOS_JSON" 2>/dev/null); then
    fail "cannot read repos.json: $REPOS_JSON"
  fi
  mkdir -p "$BENCH_MIRRORS_DIR"
  if mountpoint -q "$BENCH_MIRRORS_DIR"; then
    if ! verify_mirrors_present; then
      fail "$BENCH_MIRRORS_DIR is mounted but does not contain the pinned repos"
    fi
    src=$(mount_source "$BENCH_MIRRORS_DIR")
    EXTRA_JSON=$(jq -cn --arg mp "$BENCH_MIRRORS_DIR" --arg src "$src" \
      '{mountpoint: $mp, source: (if $src == "" then null else $src end),
        already_mounted: true}')
    emit_ok
    return 0
  fi
  load_disks
  local armdev=${BENCH_DEV_NAME:-}
  local cand
  cand=$(jq -c --arg root "$ROOT_DISK" --arg armdev "$armdev" '
    [ .[] | select(.fstype == "ext4") | select(.name != $root)
      | select($armdev == "" or .name != $armdev) ]' <<<"$DISKS")
  local -a names=()
  mapfile -t names < <(jq -r '.[].name' <<<"$cand")
  local name dev
  for name in "${names[@]}"; do
    dev=/dev/$name
    if [[ ! -b $dev ]]; then
      continue
    fi
    if ! mount -o ro "$dev" "$BENCH_MIRRORS_DIR" 2>/dev/null; then
      log "mount-mirrors: /dev/$name did not mount read-only; skipping"
      continue
    fi
    if verify_mirrors_present; then
      EXTRA_JSON=$(jq -cn --arg mp "$BENCH_MIRRORS_DIR" --arg src "$dev" \
        '{mountpoint: $mp, source: $src, already_mounted: false}')
      emit_ok
      return 0
    fi
    log "mount-mirrors: /dev/$name has no pinned repos; unmounting"
    if ! umount "$BENCH_MIRRORS_DIR"; then
      fail "failed to unmount the probe of /dev/$name"
    fi
  done
  fail "mount-mirrors: no ext4 disk containing the pinned repos was found (first repo: $first)"
}
cmd_mkfs_mount() {
  CMD=mkfs-mount
  if (($# != 0)); then
    usage_fail "mkfs-mount takes no arguments"
  fi
  check_arm
  if [[ ${BENCH_ROOT%/} == "${BENCH_RAM%/}" ]]; then
    fail "BENCH_ROOT and BENCH_RAM are the same directory"
  fi
  mkdir -p "$BENCH_ROOT" "$BENCH_RAM"
  local start=${EPOCHREALTIME/./} t mkfs_us=0 mount_us=0 fstype="" had_mkfs=0
  case $BENCH_ARM in
    managed | overlaybd)
      if [[ -z ${BENCH_DEV:-} || ! -b ${BENCH_DEV:-} ]]; then
        fail "arm $BENCH_ARM has no block device in state (run find-dev $BENCH_ARM first)"
      fi
      if [[ -z ${BENCH_DEV_NAME:-} ]]; then
        fail "BENCH_DEV_NAME is not set in state (run find-dev $BENCH_ARM first)"
      fi
      unmount_arm_mounts "$BENCH_DEV_NAME"
      if mountpoint -q "$BENCH_ROOT"; then
        if ! umount "$BENCH_ROOT"; then
          fail "failed to unmount $BENCH_ROOT"
        fi
      fi
      if [[ $BENCH_ARM == overlaybd ]] && mountpoint -q /mnt/bench-ovl; then
        if ! umount /mnt/bench-ovl; then
          fail "failed to unmount /mnt/bench-ovl"
        fi
      fi
      local still
      still=$(device_mounts "$BENCH_DEV")
      if [[ -n $still ]]; then
        fail "device $BENCH_DEV is still mounted at: $still"
      fi
      t=${EPOCHREALTIME/./}
      if ! mkfs.ext4 -F -q -m 0 -E lazy_itable_init=0,lazy_journal_init=0,nodiscard "$BENCH_DEV"; then
        fail "mkfs.ext4 failed on $BENCH_DEV"
      fi
      mkfs_us=$((${EPOCHREALTIME/./} - t))
      t=${EPOCHREALTIME/./}
      if ! mount -t ext4 -o noatime,nodiratime "$BENCH_DEV" "$BENCH_ROOT"; then
        fail "failed to mount $BENCH_DEV at $BENCH_ROOT"
      fi
      mount_us=$((${EPOCHREALTIME/./} - t))
      fstype=ext4
      had_mkfs=1
      ;;
    rootfs)
      if mountpoint -q "$BENCH_ROOT"; then
        if ! umount "$BENCH_ROOT"; then
          fail "failed to unmount $BENCH_ROOT"
        fi
      fi
      t=${EPOCHREALTIME/./}
      if ! mount -o remount,noatime,nodiratime /; then
        fail "failed to remount / with noatime,nodiratime"
      fi
      mount_us=$((${EPOCHREALTIME/./} - t))
      fstype=$(mount_fstype /)
      [[ -n $fstype ]] || fstype=unknown
      ;;
    tmpfs)
      if mountpoint -q "$BENCH_ROOT"; then
        if ! umount "$BENCH_ROOT"; then
          fail "failed to unmount $BENCH_ROOT"
        fi
      fi
      t=${EPOCHREALTIME/./}
      if ! mount -t tmpfs -o noatime,nodiratime tmpfs "$BENCH_ROOT"; then
        fail "failed to mount tmpfs at $BENCH_ROOT"
      fi
      mount_us=$((${EPOCHREALTIME/./} - t))
      fstype=tmpfs
      ;;
  esac

  if mountpoint -q "$BENCH_RAM"; then
    if ! umount "$BENCH_RAM"; then
      fail "failed to unmount $BENCH_RAM"
    fi
  fi
  if ! mount -t tmpfs -o size=5G,noatime,nodiratime tmpfs "$BENCH_RAM"; then
    fail "failed to mount the 5 GiB tmpfs at $BENCH_RAM"
  fi
  mkdir -p "$BENCH_RAM/mirror" "$BENCH_RAM/out"

  WALL_US=$((${EPOCHREALTIME/./} - start))
  TIMED=1
  EXTRA_JSON=$(jq -cn \
    --argjson mkfs_s "$(us_to_s "$mkfs_us")" \
    --argjson mount_s "$(us_to_s "$mount_us")" \
    --arg fstype "$fstype" --arg dev "${BENCH_DEV:-}" \
    --argjson had_mkfs "$had_mkfs" \
    '{mount_s: $mount_s, fstype: $fstype,
      dev: (if $dev == "" then null else $dev end)}
     + (if $had_mkfs == 1 then {mkfs: true, mkfs_s: $mkfs_s}
        else {mkfs: false} end)')
  emit_ok
}

cmd_dropcaches() {
  CMD=dropcaches
  if (($# != 0)); then
    usage_fail "dropcaches takes no arguments"
  fi
  local t0=${EPOCHREALTIME/./} t1
  if ! flush_all; then
    fail "sync failed"
  fi
  t1=${EPOCHREALTIME/./}
  SYNC_US=$((t1 - t0))
  if ! printf '3\n' >/proc/sys/vm/drop_caches; then
    fail "failed to write /proc/sys/vm/drop_caches (needs root and a writable procfs)"
  fi
  WALL_US=$((${EPOCHREALTIME/./} - t0))
  TIMED=1
  emit_ok
}

cmd_mirror() {
  CMD=mirror
  if (($# != 1)); then
    usage_fail "mirror requires exactly one repo"
  fi
  local repo=$1
  CTX_REPO=$repo
  validate_repo_name "$repo"
  require_repo "$repo"
  git_init
  if ! mountpoint -q "$BENCH_RAM"; then
    fail "$BENCH_RAM is not a mountpoint (run mkfs-mount first)"
  fi
  local src=$BENCH_MIRRORS_DIR/$repo.git
  local dst=$BENCH_RAM/mirror/$repo.git
  if [[ ! -d $src ]]; then
    fail "mirror not found: $src (run mount-mirrors first?)"
  fi
  mkdir -p "$BENCH_RAM/mirror"
  rm -rf -- "$dst"
  measure cp -a -- "$src" "$dst"
  if ((RC != 0)); then
    fail "failed to copy $src to $dst (rc $RC)"
  fi
  local bytes
  if ! bytes=$(du -sb -- "$dst" | cut -f1); then
    fail "failed to measure the copied mirror at $dst"
  fi
  local ref got want
  for ref in new old; do
    if ! got=$(git "${GIT_OPTS[@]}" -C "$dst" rev-parse --verify --quiet \
      "refs/tags/bench-$ref^{commit}"); then
      fail "mirror $dst has no refs/tags/bench-$ref"
    fi
    if [[ $ref == new ]]; then
      want=$REPO_NEW
    else
      want=$REPO_OLD
    fi
    if [[ ${got,,} != "${want,,}" ]]; then
      fail "mirror $dst refs/tags/bench-$ref is $got, expected $want"
    fi
  done
  EXTRA_JSON=$(jq -cn --argjson bytes "$bytes" '{extra: {bytes: $bytes}}')
  emit_ok
}

cmd_drop_mirror() {
  CMD=drop-mirror
  TIMED=0
  if (($# != 1)); then
    usage_fail "drop-mirror requires exactly one repo"
  fi
  local repo=$1
  CTX_REPO=$repo
  validate_repo_name "$repo"
  local dst=$BENCH_RAM/mirror/$repo.git removed=false
  if [[ -e $dst ]]; then
    if ! rm -rf -- "$dst"; then
      fail "failed to remove $dst"
    fi
    removed=true
  fi
  EXTRA_JSON=$(jq -cn --arg path "$dst" --argjson removed "$removed" \
    '{path: $path, removed: $removed}')
  emit_ok
}

cmd_cleanup() {
  CMD=cleanup
  TIMED=0
  if (($# != 1)); then
    usage_fail "cleanup requires exactly one repo"
  fi
  local repo=$1
  CTX_REPO=$repo
  validate_repo_name "$repo"
  local dir=$BENCH_ROOT/$repo removed=false
  if [[ -e $dir ]]; then
    if ! rm -rf -- "$dir"; then
      fail "failed to remove $dir"
    fi
    removed=true
  fi
  EXTRA_JSON=$(jq -cn --arg path "$dir" --argjson removed "$removed" \
    '{path: $path, removed: $removed}')
  emit_ok
}
task_fetch_old() {
  local repo=$1
  local dir=$BENCH_ROOT/$repo
  local mirror_path=$BENCH_RAM/mirror/$repo.git
  if [[ ! -d $dir ]]; then
    fail "$dir does not exist"
  fi
  if [[ ! -d $mirror_path ]]; then
    fail "mirror not found: $mirror_path (run mirror $repo first)"
  fi
  measure git "${GIT_OPTS[@]}" -C "$dir" fetch --depth 1 "$mirror_path" \
    refs/tags/bench-old:refs/tags/bench-old
  if ((RC != 0)); then
    fail "fetch-old failed (rc $RC)"
  fi
}

cmd_fetch_old() {
  CMD=fetch-old
  TIMED=0
  if (($# != 1)); then
    usage_fail "fetch-old requires exactly one repo"
  fi
  local repo=$1
  CTX_REPO=$repo
  validate_repo_name "$repo"
  check_arm
  require_target_mounts
  require_repo "$repo"
  git_init
  task_fetch_old "$repo"
  emit_ok
}

cmd_repo() {
  CMD=repo
  TIMED=0
  if (($# != 2)); then
    usage_fail "repo requires <task> <repo>"
  fi
  local task=$1 repo=$2
  CTX_TASK=$task
  CTX_REPO=$repo
  case $task in
    clone | fetch-old | status-cold | status-warm | grep-cold | checkout | \
      tar-create | rm-tree | tar-extract) ;;
    *) usage_fail "unknown repo task: $task" ;;
  esac
  validate_repo_name "$repo"
  check_arm
  require_target_mounts
  require_repo "$repo"
  git_init
  local dir=$BENCH_ROOT/$repo
  local tar_path=$BENCH_RAM/out/$repo.tar

  case $task in
    clone)
      local mirror_path=$BENCH_RAM/mirror/$repo.git
      if [[ ! -d $mirror_path ]]; then
        fail "mirror not found: $mirror_path (run mirror $repo first)"
      fi
      measure git "${GIT_OPTS[@]}" clone --depth 1 --no-tags --single-branch \
        --branch bench-new "file://$mirror_path" "$dir"
      if ((RC != 0)); then
        fail "clone failed (rc $RC)"
      fi
      sync_after
      local files
      if ! files=$(git "${GIT_OPTS[@]}" -C "$dir" ls-files | wc -l); then
        fail "git ls-files failed in $dir"
      fi
      files=${files//[[:space:]]/}
      EXTRA_JSON=$(jq -cn --argjson files "$files" '{extra: {files: $files}}')
      ;;
    status-cold | status-warm)
      if [[ ! -d $dir ]]; then
        fail "$dir does not exist"
      fi
      measure git "${GIT_OPTS[@]}" -C "$dir" status --porcelain
      if ((RC != 0)); then
        fail "git status failed (rc $RC)"
      fi
      ;;
    grep-cold)
      if [[ ! -d $dir ]]; then
        fail "$dir does not exist"
      fi
      local token attempt
      for attempt in 1 2; do
        if ! token=$(gen_token); then
          fail "failed to generate a grep token"
        fi
        measure grep -rIlsF --exclude-dir=.git -e "$token" -- "$dir"
        if ((RC == 1)); then
          break
        fi
        if ((RC == 0)); then
          log "grep token matched in $dir (attempt $attempt); retrying with a new token"
          continue
        fi
        fail "grep failed (rc $RC)"
      done
      if ((RC != 1)); then
        fail "grep did not confirm a non-matching token"
      fi
      ;;
    checkout)
      if [[ ! -d $dir ]]; then
        fail "$dir does not exist"
      fi
      measure git "${GIT_OPTS[@]}" -C "$dir" checkout -q --detach bench-old
      if ((RC != 0)); then
        fail "checkout failed (rc $RC)"
      fi
      sync_after
      ;;
    tar-create)
      if [[ ! -d $dir ]]; then
        fail "$dir does not exist"
      fi
      measure tar -cf "$tar_path" -C "$BENCH_ROOT" "$repo"
      if ((RC != 0)); then
        fail "tar -cf failed (rc $RC)"
      fi
      local bytes
      if ! bytes=$(stat -c %s -- "$tar_path"); then
        fail "failed to stat $tar_path"
      fi
      EXTRA_JSON=$(jq -cn --argjson bytes "$bytes" '{extra: {bytes: $bytes}}')
      ;;
    rm-tree)
      measure rm -rf -- "$dir"
      if ((RC != 0)); then
        fail "rm -rf failed (rc $RC)"
      fi
      sync_after
      ;;
    tar-extract)
      if [[ ! -f $tar_path ]]; then
        fail "archive not found: $tar_path (run repo tar-create $repo first)"
      fi
      measure tar -xf "$tar_path" -C "$BENCH_ROOT"
      if ((RC != 0)); then
        fail "tar -xf failed (rc $RC)"
      fi
      sync_after
      ;;
    fetch-old)
      task_fetch_old "$repo"
      ;;
  esac
  emit_ok
}
cmd_fio() {
  CMD=fio
  TIMED=0
  if (($# != 2)); then
    usage_fail "fio requires <raw|fs> <profile>"
  fi
  local layer=$1 profile=$2
  CTX_LAYER=$layer
  CTX_PROFILE=$profile
  case $layer in
    raw | fs) ;;
    *) usage_fail "fio layer must be raw or fs" ;;
  esac
  case $profile in
    layout-seq-write-1m | seq-read-1m-qd16 | seq-write-1m-qd16 | \
      rand-read-4k-qd1 | rand-read-4k-qd32 | rand-write-4k-qd1 | \
      rand-write-4k-qd32 | rand-rw-4k-qd16 | sync-write-4k-qd1) ;;
    *) usage_fail "unknown fio profile: $profile" ;;
  esac
  check_arm
  if [[ ! $BENCH_FIO_RUNTIME =~ ^[0-9]+$ || ! $BENCH_FIO_RAMP =~ ^[0-9]+$ ]]; then
    fail "BENCH_FIO_RUNTIME and BENCH_FIO_RAMP must be integers"
  fi
  local size_s=$BENCH_FIO_SIZE size_bytes offset=0 dev_bytes=0
  if ! size_bytes=$(parse_size_bytes "$size_s"); then
    fail "invalid BENCH_FIO_SIZE: $size_s"
  fi
  local -a args=(
    --name="$profile"
    --ioengine=libaio
    --numjobs=1
    --randrepeat=1
    --size="$size_s"
    --output-format=json
    --percentile_list=50:90:99:99.9:99.99
  )
  local timebased=1
  case $profile in
    layout-seq-write-1m)
      timebased=0
      args+=(--rw=write --bs=1M --iodepth=16 --direct=1 --end_fsync=1)
      ;;
    seq-read-1m-qd16)
      args+=(--rw=read --bs=1M --iodepth=16 --direct=1)
      ;;
    seq-write-1m-qd16)
      args+=(--rw=write --bs=1M --iodepth=16 --direct=1)
      ;;
    rand-read-4k-qd1)
      args+=(--rw=randread --bs=4k --iodepth=1 --direct=1)
      ;;
    rand-read-4k-qd32)
      args+=(--rw=randread --bs=4k --iodepth=32 --direct=1)
      ;;
    rand-write-4k-qd1)
      args+=(--rw=randwrite --bs=4k --iodepth=1 --direct=1)
      ;;
    rand-write-4k-qd32)
      args+=(--rw=randwrite --bs=4k --iodepth=32 --direct=1)
      ;;
    rand-rw-4k-qd16)
      args+=(--rw=randrw --rwmixread=70 --bs=4k --iodepth=16 --direct=1)
      ;;
    sync-write-4k-qd1)
      args+=(--rw=randwrite --bs=4k --iodepth=1 --direct=0 --fdatasync=1)
      ;;
  esac
  if ((timebased == 1)); then
    args+=(--time_based --runtime="$BENCH_FIO_RUNTIME" --ramp_time="$BENCH_FIO_RAMP")
  fi

  if [[ $layer == raw ]]; then
    case $BENCH_ARM in
      managed | overlaybd) ;;
      *) fail "raw layer is not available for arm $BENCH_ARM" ;;
    esac
    if [[ -z ${BENCH_DEV:-} ]]; then
      fail "raw layer requires BENCH_DEV in state (run find-dev first)"
    fi
    if [[ ! -b $BENCH_DEV ]]; then
      fail "raw layer: $BENCH_DEV is not a block device"
    fi
    local mps
    if ! mps=$(device_mounts "$BENCH_DEV"); then
      fail "failed to query mounts of $BENCH_DEV"
    fi
    if [[ -n $mps ]]; then
      fail "raw layer: $BENCH_DEV is mounted at: $mps"
    fi
    if ! dev_bytes=$(blockdev --getsize64 "$BENCH_DEV"); then
      fail "blockdev --getsize64 failed on $BENCH_DEV"
    fi
    local reserve=$GIB
    if ((dev_bytes <= size_bytes + reserve)); then
      fail "device $BENCH_DEV has $dev_bytes bytes, need more than $size_bytes plus a 1 GiB reserve"
    fi
    # Keep raw I/O away from offset 0 so the later ext4 file layout lands on
    # never-written space; align down to 1 MiB.
    offset=$(((dev_bytes - size_bytes - reserve) / MIB * MIB))
    args+=(--filename="$BENCH_DEV" --offset="$offset")
  else
    require_target_mounts
    args+=(--filename="$BENCH_ROOT/fio.dat")
  fi

  mkdir -p "$FIO_OUT_DIR"
  local out=$FIO_OUT_DIR/fio-$layer-$profile.json
  rm -f -- "$out"
  args+=(--output="$out")
  measure fio "${args[@]}"
  if ((RC != 0)); then
    fail "fio failed (rc $RC, layer $layer, profile $profile)"
  fi
  if [[ $profile == layout-seq-write-1m ]]; then
    sync_after
  fi
  if [[ ! -s $out ]]; then
    fail "fio did not write JSON to $out"
  fi
  local job_err jobs
  if ! job_err=$(jq -r '.jobs[0].error // 0' "$out"); then
    fail "failed to read fio JSON $out"
  fi
  jobs=$(jq -r '.jobs | length' "$out")
  if [[ $jobs != 1 ]]; then
    fail "fio produced $jobs jobs, expected 1"
  fi
  if [[ $job_err != 0 ]]; then
    fail "fio reported job error $job_err"
  fi
  local want_sync=0
  if [[ $profile == sync-write-4k-qd1 ]]; then
    want_sync=1
  fi
  local fio_obj
  if ! fio_obj=$(jq -c --argjson want_sync "$want_sync" '
      def pct($m; $v):
        if ($m | type) == "object" then
          ([ $m | to_entries[]
             | select(((.key | tonumber?) // -1) == $v) | .value ][0])
        else null end;
      def dir($d):
        if ($d == null) or ((($d.io_bytes // 0)) == 0) then null
        else {
          iops: ($d.iops // 0),
          bw_bytes: ($d.bw_bytes // 0),
          io_bytes: ($d.io_bytes // 0),
          clat_ns: {
            mean: (($d.clat_ns // {}).mean // null),
            p50: pct(($d.clat_ns // {}).percentile; 50),
            p90: pct(($d.clat_ns // {}).percentile; 90),
            p99: pct(($d.clat_ns // {}).percentile; 99),
            "p99.9": pct(($d.clat_ns // {}).percentile; 99.9),
            "p99.99": pct(($d.clat_ns // {}).percentile; 99.99)
          }
        } end;
      .jobs[0] as $j |
      {
        read: dir($j.read),
        write: dir($j.write),
        cpu: {usr: ($j.usr_cpu // null), sys: ($j.sys_cpu // null)}
      }
      + (if $want_sync == 1 and (($j.sync // null) | type) == "object"
           and ($j.sync.lat_ns? // null) != null
         then {
           sync: {
             ios: ($j.sync.lat_ns.N // null),
             lat_ns: {
               mean: ($j.sync.lat_ns.mean // null),
               p50: pct($j.sync.lat_ns.percentile; 50),
               p90: pct($j.sync.lat_ns.percentile; 90),
               p99: pct($j.sync.lat_ns.percentile; 99),
               "p99.9": pct($j.sync.lat_ns.percentile; 99.9),
               "p99.99": pct($j.sync.lat_ns.percentile; 99.99)
             }
           }
         } else {} end)' "$out"); then
    fail "failed to parse fio results from $out"
  fi
  EXTRA_JSON=$(jq -cn --argjson fio "$fio_obj" --arg raw "$out" \
    --argjson offset "$offset" \
    '{fio: $fio, raw_json: $raw}
     + (if $offset > 0 then {offset_bytes: $offset} else {} end)')
  emit_ok
}
cmd_meta() {
  CMD=meta
  TIMED=0
  if (($# != 1)); then
    usage_fail "meta requires exactly one phase"
  fi
  local phase=$1
  CTX_PHASE=$phase
  case $phase in
    create | stat | read-cold | unlink | create-fsync) ;;
    *) usage_fail "unknown meta phase: $phase" ;;
  esac
  check_arm
  require_target_mounts
  if [[ ! $BENCH_META_FILES =~ ^[0-9]+$ || $BENCH_META_FILES -eq 0 ]]; then
    fail "BENCH_META_FILES must be a positive integer"
  fi
  if [[ ! $BENCH_META_DIRS =~ ^[0-9]+$ || $BENCH_META_DIRS -eq 0 ]]; then
    fail "BENCH_META_DIRS must be a positive integer"
  fi
  local result=$TMP_DIR/meta.json
  rm -f -- "$result"
  measure python3 - "$phase" "$BENCH_ROOT/meta" "$BENCH_META_FILES" \
    "$BENCH_META_DIRS" "$result" <<'PY'
import json
import os
import sys

phase, root, files_s, dirs_s, result_path = sys.argv[1:6]
files = int(files_s)
dirs = max(1, int(dirs_s))
if phase == "create-fsync":
    files = 5000


def write_all(fd, data):
    view = memoryview(data)
    while view:
        n = os.write(fd, view)
        view = view[n:]


def paths(count, ndirs):
    for i in range(count):
        yield os.path.join(root, "d%d" % (i % ndirs), "f%d" % (i // ndirs))


count = 0
extra_bytes = None
block = b"\0" * 4096

if phase in ("create", "create-fsync"):
    for d in range(min(dirs, files)):
        os.makedirs(os.path.join(root, "d%d" % d), exist_ok=True)
    for p in paths(files, dirs):
        fd = os.open(p, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o644)
        try:
            write_all(fd, block)
            if phase == "create-fsync":
                os.fsync(fd)
        finally:
            os.close(fd)
        count += 1
    extra_bytes = count * len(block)
elif phase == "stat":
    for p in paths(files, dirs):
        os.stat(p)
        count += 1
elif phase == "read-cold":
    total = 0
    for p in paths(files, dirs):
        fd = os.open(p, os.O_RDONLY)
        try:
            while True:
                chunk = os.read(fd, 65536)
                if not chunk:
                    break
                total += len(chunk)
        finally:
            os.close(fd)
        count += 1
    extra_bytes = total
elif phase == "unlink":
    for p in paths(files, dirs):
        os.unlink(p)
        count += 1
else:
    sys.stderr.write("unknown meta phase: %s\n" % phase)
    sys.exit(2)

with open(result_path, "w", encoding="utf-8") as fh:
    json.dump({"count": count, "bytes": extra_bytes}, fh)
PY
  if ((RC != 0)); then
    fail "meta $phase failed (rc $RC)"
  fi
  if [[ $phase == create || $phase == unlink || $phase == create-fsync ]]; then
    sync_after
  fi
  if [[ ! -s $result ]]; then
    fail "meta $phase produced no result"
  fi
  local count bytes
  if ! count=$(jq -er '.count | numbers' "$result"); then
    fail "meta $phase result has no operation count"
  fi
  bytes=$(jq -r '.bytes // empty' "$result")
  EXTRA_JSON=$(jq -cn --argjson count "$count" --argjson wall_us "$WALL_US" \
    --argjson bytes "${bytes:-null}" \
    '{ops: {count: $count,
            per_s: (if $wall_us > 0
                    then ((($count * 1000000 / $wall_us) * 1000) | round) / 1000
                    else 0 end)}}
     + (if $bytes == null then {} else {extra: {bytes: $bytes}} end)')
  emit_ok
}

main() {
  # Remember whether BENCH_DEV came from the environment before state is
  # loaded; only an explicit environment value is an override.
  ENV_BENCH_DEV_SET=0
  ENV_BENCH_DEV=""
  if [[ -v BENCH_DEV ]]; then
    ENV_BENCH_DEV_SET=1
    ENV_BENCH_DEV=$BENCH_DEV
  fi

  load_state
  BENCH_ARM=${BENCH_ARM:-}
  BENCH_DEV=${BENCH_DEV:-}
  BENCH_DEV_NAME=${BENCH_DEV_NAME:-}
  BENCH_ROOT=$(normalize_dir "${BENCH_ROOT:-/bench}")
  BENCH_RAM=$(normalize_dir "${BENCH_RAM:-/mnt/ram}")
  BENCH_MIRRORS_DIR=$(normalize_dir "${BENCH_MIRRORS_DIR:-/mnt/mirrors}")
  BENCH_FIO_SIZE=${BENCH_FIO_SIZE:-8G}
  BENCH_FIO_RUNTIME=${BENCH_FIO_RUNTIME:-20}
  BENCH_FIO_RAMP=${BENCH_FIO_RAMP:-3}
  BENCH_META_FILES=${BENCH_META_FILES:-50000}
  BENCH_META_DIRS=${BENCH_META_DIRS:-500}

  if (($# == 0)); then
    CMD=none
    usage
    fail "no command given" 2
  fi
  local cmd=$1
  shift
  CMD=$cmd
  case $cmd in
    info) cmd_info "$@" ;;
    find-dev) cmd_find_dev "$@" ;;
    mount-mirrors) cmd_mount_mirrors "$@" ;;
    mkfs-mount) cmd_mkfs_mount "$@" ;;
    dropcaches) cmd_dropcaches "$@" ;;
    mirror) cmd_mirror "$@" ;;
    fetch-old) cmd_fetch_old "$@" ;;
    drop-mirror) cmd_drop_mirror "$@" ;;
    cleanup) cmd_cleanup "$@" ;;
    repo) cmd_repo "$@" ;;
    fio) cmd_fio "$@" ;;
    meta) cmd_meta "$@" ;;
    *)
      usage
      fail "unknown command: $cmd" 2
      ;;
  esac
}

TMP_DIR=$(mktemp -d "${TMPDIR:-/tmp}/bench-guest.XXXXXX")
trap 'rm -rf -- "$TMP_DIR"' EXIT
main "$@"
