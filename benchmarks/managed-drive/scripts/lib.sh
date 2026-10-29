#!/usr/bin/env bash
# Benchmark helpers. Sourced by run.sh inside the managed-drive E2E harness
# container *after* the harness lib.sh, so every harness function (http_*,
# wait_*, own/unown, pool_*, aenv_cli, ...) is available.
#
# lib.sh sets IFS=$'\n\t': always quote expansions and split strings
# explicitly with `IFS=' ' read -r -a`.

BENCH_SRC="${BENCH_SRC:-/bench-src}"
BENCH_DATA="${BENCH_DATA:-/bench-data}"
BENCH_RESULTS_ROOT="${BENCH_RESULTS_ROOT:-/bench-results}"

BENCH_REG="127.0.0.1:${REGISTRY_PORT}"
BENCH_BASE_IMAGE="$BENCH_REG/bench/base:1"
BENCH_MIRRORS_IMAGE="$BENCH_REG/bench/mirrors:1"
BENCH_SCRATCH_IMAGE="$BENCH_REG/bench/scratch:1"

BENCH_VCPUS="${BENCH_VCPUS:-4}"
BENCH_MEM_MB="${BENCH_MEM_MB:-8192}"
# 64 GiB: a fresh OverlayBD rootfs cannot be shrunk below the converted image's
# 64 GiB virtual size, so every arm gets the same size.
BENCH_DISK_MB="${BENCH_DISK_MB:-65536}"
BENCH_TASK_TIMEOUT="${BENCH_TASK_TIMEOUT:-3600}"
BENCH_SANDBOX_TTL="${BENCH_SANDBOX_TTL:-21600}"
BENCH_QUIESCE_S="${BENCH_QUIESCE_S:-5}"

BENCH_FIO_PROFILES_DEFAULT="layout-seq-write-1m seq-read-1m-qd16 seq-write-1m-qd16 rand-read-4k-qd1 rand-read-4k-qd32 rand-write-4k-qd1 rand-write-4k-qd32 rand-rw-4k-qd16 sync-write-4k-qd1"
BENCH_META_PHASES_DEFAULT="create stat read-cold unlink create-fsync"

# shellcheck source=host-metrics.sh
. "$BENCH_SRC/scripts/host-metrics.sh"

# Cell context, set by bench_cell_begin.
B_ARM="" B_REP=0 B_CELL="" B_ORDER=0 B_JSONL="" B_SANDBOX="" B_DRIVE="" B_LAST_STATUS=""
B_RESULT_DIR="" B_SUBDIR="raw"

bench_split() { IFS=' ' read -r -a "$2" <<< "$1"; }

bench_secs() { awk -v a="$1" -v b="$2" 'BEGIN { printf "%.3f", b - a }'; }

# ----------------------------------------------------------------- records

bench_common_fields() {
  jq -cn --arg run "$RUN_ID" --arg arm "$B_ARM" --argjson rep "$B_REP" \
    --arg cell "$B_CELL" --argjson order "$B_ORDER" \
    '{run_id:$run, arm:$arm, rep:$rep, cell:$cell, order:$order}'
}

# bench_lifecycle TASK WALL_S [STATUS] [REASON]
bench_lifecycle() {
  local task=$1 wall=$2 status=${3:-ok} reason=${4:-}
  jq -cn --argjson c "$(bench_common_fields)" --arg task "$task" --argjson wall "$wall" \
    --arg status "$status" --arg reason "$reason" \
    '$c + {suite:"lifecycle", task:$task, status:$status, reason:$reason, wall_s:$wall}' >> "$B_JSONL"
}

# bench_skip SUITE EXTRA_JSON REASON
bench_skip() {
  local suite=$1 extra=$2 reason=$3
  jq -cn --argjson c "$(bench_common_fields)" --argjson x "$extra" --arg suite "$suite" --arg r "$reason" \
    '$c + $x + {suite:$suite, status:"skipped", reason:$r}' >> "$B_JSONL"
}

# ------------------------------------------------------------------- guest

# Tuning knobs the guest script reads; `aenv exec` does not forward the
# orchestrator's environment, so they are passed as `env NAME=value` words.
bench_guest_env() {
  local v
  for v in BENCH_FIO_SIZE BENCH_FIO_RUNTIME BENCH_FIO_RAMP BENCH_META_FILES BENCH_META_DIRS; do
    if [[ -n "${!v:-}" ]]; then printf '%s=%s\n' "$v" "${!v}"; fi
  done
  printf 'BENCH_DISK_GIB=%s\n' "$((BENCH_DISK_MB / 1024))"
}

# Run one guest-script command; stdout/stderr land in the cell evidence.
bench_guest() {
  local name=$1
  shift
  local out="$SCENARIO_EVIDENCE/guest/$name.out" err="$SCENARIO_EVIDENCE/guest/$name.err"
  local rc errexit=0
  case $- in *e*) errexit=1 ;; esac
  set +e
  (
    if [[ "${B_EXEC:-guest}" == host ]]; then
      # Host reference: the same script, run in this container against a host device.
      # shellcheck disable=SC2046
      timeout "$BENCH_TASK_TIMEOUT" env $(bench_guest_env) "BENCH_OPT_DIR=$B_HOST_OPT" "BENCH_DEV=$B_HOST_DEV" "BENCH_SYNC_TARGET=$STATE_ROOT" \
        bash "$BENCH_SRC/guest/bench-guest.sh" "$@"
    else
      export XDG_CONFIG_HOME="$STATE/cli"
      export HOME="$STATE/cli-home"
      # shellcheck disable=SC2046
      timeout "$BENCH_TASK_TIMEOUT" "$AENV_BIN" exec "$B_SANDBOX" -- env $(bench_guest_env) bash /opt/bench/bench-guest.sh "$@"
    fi
  ) > "$out" 2> "$err"
  rc=$?
  if (( errexit == 1 )); then set -e; fi
  printf '%s\n' "$rc" > "$SCENARIO_EVIDENCE/guest/$name.rc"
  return "$rc"
}

# The guest contract: the last stdout line is one JSON object.
bench_last_json() {
  local out="$SCENARIO_EVIDENCE/guest/$1.out"
  [[ -s "$out" ]] || return 0
  tail -n 1 "$out" | jq -c 'select(type == "object")' 2>/dev/null || true
}

# bench_measure SUITE NAME EXTRA_JSON GUEST_ARGS...
# Runs one guest command, brackets it with host counters, appends one record.
bench_measure() {
  local suite=$1 name=$2 extra=$3
  shift 3
  local before after t0 t1 rc=0 line rec host
  before=$(host_snapshot)
  t0=$(date +%s.%N)
  bench_guest "$name" "$@" || rc=$?
  t1=$(date +%s.%N)
  after=$(host_snapshot)
  line=$(bench_last_json "$name")
  if [[ -z "$line" ]]; then
    line=$(jq -cn --arg r "no JSON from guest (rc=$rc): $(tail -c 300 "$SCENARIO_EVIDENCE/guest/$name.err" 2>/dev/null | tr '\n' ' ')" \
      '{status:"failed", reason:$r}')
  elif (( rc != 0 )) && [[ "$(jq -r '.status // ""' <<<"$line")" == "ok" ]]; then
    line=$(jq -c '.status = "failed" | .reason = "guest exited non-zero but reported ok"' <<<"$line")
  fi
  host=$(host_delta "$before" "$after")
  rec=$(jq -cn --argjson g "$line" --argjson x "$extra" --argjson h "$host" \
    --argjson c "$(bench_common_fields)" --arg suite "$suite" --argjson t0 "$t0" --argjson t1 "$t1" \
    '$g + $x + $c + {suite:$suite, ts_start:$t0, ts_end:$t1, host:$h}')
  printf '%s\n' "$rec" >> "$B_JSONL"
  B_LAST_STATUS=$(jq -r '.status' <<<"$rec")
  if [[ "$B_LAST_STATUS" != "ok" ]]; then
    log "WARN $suite/$name status=$B_LAST_STATUS: $(jq -r '.reason // ""' <<<"$rec")"
  fi
}

# A cold read: drop the guest caches, then the host caches under the pool/uppers.
bench_cold_prep() {
  bench_guest "dropcaches-$((++BENCH_COLD_N))" dropcaches || log "WARN guest dropcaches failed"
  if [[ "${BENCH_HOST_DROP:-1}" == "1" ]]; then host_drop_caches || true; fi
  sleep 1
}
BENCH_COLD_N=0

# ----------------------------------------------------------------- inputs

bench_import_images() {
  local name oci="$STATE/oci-import"
  mkdir -p "$oci"
  for name in base mirrors scratch; do
    local tar="$BENCH_DATA/oci/$name.tar" ref="$BENCH_REG/bench/$name:1"
    [[ -s "$tar" ]] || die "missing staged image: $tar (run scripts/stage-inputs.sh on the host)"
    if REGCTL_CONFIG="$REGCTL_CONFIG" "$REGCTL" manifest get "$ref" > /dev/null 2>&1; then
      log "image already in the local registry: $ref"
      continue
    fi
    log "importing $tar -> $ref"
    REGCTL_CONFIG="$REGCTL_CONFIG" "$REGCTL" image import "ocidir://$oci:$name" "$tar" --name "bench/$name:1"
    REGCTL_CONFIG="$REGCTL_CONFIG" "$REGCTL" image copy "ocidir://$oci:$name" "$ref"
    REGCTL_CONFIG="$REGCTL_CONFIG" "$REGCTL" manifest get "$ref" > /dev/null || die "image verification failed: $ref"
  done
}

# Extra server settings for this benchmark, appended after the harness config.
# `write_config` is redefined so start_server picks it up on every (re)start.
bench_wrap_write_config() {
  eval "bench_orig_$(declare -f write_config)"
  write_config() {
    bench_orig_write_config
    if [[ -n "${BENCH_UPPER_MODE:-}" ]]; then
      printf '\n[ublk.overlaybd]\nruntime_upper_mode = "%s"\n' "$BENCH_UPPER_MODE" >> "$STATE/config.toml"
    fi
  }
}

# ------------------------------------------------------------------- cells

bench_cell_begin() {
  B_ARM=$1 B_REP=$2 B_CELL=$3 B_ORDER=$4
  B_SANDBOX="" B_DRIVE="" B_LAST_STATUS=""
  mkdir -p "$B_RESULT_DIR/$B_SUBDIR/${B_ARM}-r${B_REP}-${B_CELL}/fio"
  B_JSONL="$B_RESULT_DIR/$B_SUBDIR/${B_ARM}-r${B_REP}-${B_CELL}.jsonl"
  : > "$B_JSONL"
  SCENARIO="${B_ARM}-r${B_REP}-${B_CELL}"
  SCENARIO_EVIDENCE="$EVIDENCE_DIR/cells/$SCENARIO"
  mkdir -p "$SCENARIO_EVIDENCE"/{api,guest,host}
  : > "$SCENARIO_EVIDENCE/commands.log"
  # shellcheck disable=SC2034  # read by the harness http_request helper
  API_COUNTER=0
  log "cell begin arm=$B_ARM rep=$B_REP cell=$B_CELL order=$B_ORDER"
}

# Create the arm's drive (managed only), then a cold sandbox with the right
# attachments. Records drive-create and sandbox-boot.
bench_provision() {
  local drives='[]' t0 t1 body
  if [[ "$B_ARM" == managed ]]; then
    t0=$(date +%s.%N)
    body=$(jq -cn --argjson s "$BENCH_DISK_MB" '{sizeMB:$s, encrypted:true, filesystem:"none", ephemeral:false}')
    http_post /drives "$body"
    if [[ "$LAST_HTTP_CODE" != 201 ]]; then
      bench_lifecycle drive-create 0 failed "HTTP $LAST_HTTP_CODE: $(head -c 300 <<<"$LAST_HTTP_BODY")"
      return 1
    fi
    B_DRIVE=$(json_get '.driveID')
    own drive "$B_DRIVE"
    if ! wait_drive_state "$B_DRIVE" ready 600; then
      bench_lifecycle drive-create 0 failed "drive $B_DRIVE never became ready"
      return 1
    fi
    t1=$(date +%s.%N)
    bench_lifecycle drive-create "$(bench_secs "$t0" "$t1")"
    drives=$(jq -cn --arg id "$B_DRIVE" \
      '[{driveID:$id, readOnly:false, mountPath:"/mnt/bench-managed", source:{driveID:$id}}]')
  elif [[ "$B_ARM" == overlaybd ]]; then
    drives=$(jq -cn --arg img "$BENCH_SCRATCH_IMAGE" --argjson s "$BENCH_DISK_MB" \
      '[{driveID:"bench_ovl", readOnly:false, mountPath:"/mnt/bench-ovl", diskSizeMB:$s, source:{image:$img}}]')
  fi
  if [[ "$B_CELL" != fio ]]; then
    drives=$(jq -c --arg img "$BENCH_MIRRORS_IMAGE" \
      '. + [{driveID:"bench_mirrors", readOnly:true, mountPath:"/mnt/mirrors", subPath:"mirrors", source:{image:$img}}]' <<<"$drives")
  fi
  local image=$BENCH_BASE_IMAGE
  body=$(jq -cn --arg image "$image" --argjson ttl "$BENCH_SANDBOX_TTL" \
    --argjson cpu "$BENCH_VCPUS" --argjson mem "$BENCH_MEM_MB" --argjson disk "$BENCH_DISK_MB" \
    --argjson drives "$drives" \
    '{image:$image, timeout:$ttl, secure:true, autoPause:false, cpuCount:$cpu, memoryMB:$mem, diskSizeMB:$disk}
     + (if ($drives | length) > 0 then {attachedDrives:$drives} else {} end)')
  t0=$(date +%s.%N)
  http_post /sandboxes-cold "$body"
  if [[ "$LAST_HTTP_CODE" != 201 ]]; then
    bench_lifecycle sandbox-boot 0 failed "HTTP $LAST_HTTP_CODE: $(head -c 300 <<<"$LAST_HTTP_BODY")"
    return 1
  fi
  B_SANDBOX=$(json_get '.sandboxID')
  own sandbox "$B_SANDBOX"
  if ! wait_sandbox_ready "$B_SANDBOX" 600; then
    bench_lifecycle sandbox-boot 0 failed "sandbox $B_SANDBOX never became ready"
    return 1
  fi
  t1=$(date +%s.%N)
  bench_lifecycle sandbox-boot "$(bench_secs "$t0" "$t1")"
  bench_refresh_pids
  if ! aenv_cli upload "$B_SANDBOX" "$BENCH_SRC/guest/bench-guest.sh" /opt/bench/bench-guest.sh > /dev/null ||
     ! aenv_cli upload "$B_SANDBOX" "$BENCH_SRC/repos.json" /opt/bench/repos.json > /dev/null; then
    bench_lifecycle sandbox-boot 0 failed "uploading the guest script failed"
    return 1
  fi
}

# Delete sandbox then drive; record how long each took and make sure the
# device-mapper state for the drive is gone before the next cell starts.
bench_teardown() {
  local t0 t1
  if [[ -n "$B_SANDBOX" ]]; then
    t0=$(date +%s.%N)
    http_delete "/sandboxes/$B_SANDBOX"
    if wait_sandbox_gone "$B_SANDBOX" 300; then
      unown sandbox "$B_SANDBOX"
      t1=$(date +%s.%N)
      bench_lifecycle sandbox-delete "$(bench_secs "$t0" "$t1")"
    else
      bench_lifecycle sandbox-delete 0 failed "sandbox $B_SANDBOX still present after delete"
    fi
  fi
  if [[ -n "$B_DRIVE" ]]; then
    t0=$(date +%s.%N)
    http_delete "/drives/$B_DRIVE"
    if wait_drive_gone "$B_DRIVE" 300; then
      unown drive "$B_DRIVE"
      t1=$(date +%s.%N)
      bench_lifecycle drive-delete "$(bench_secs "$t0" "$t1")"
    else
      bench_lifecycle drive-delete 0 failed "drive $B_DRIVE still present after delete"
    fi
  fi
  pool_usage || true
  log "pool after cell: data ${POOL_DATA_USED:-?}/${POOL_DATA_TOTAL:-?} meta ${POOL_META_USED:-?}/${POOL_META_TOTAL:-?}"
  bench_host_sync
  sleep "$BENCH_QUIESCE_S"
}

# Shared opening of every cell: identity, device, filesystem, tools.
bench_guest_prepare() {
  local attempt
  bench_measure setup info '{"task":"info"}' info
  # A guest that has just answered on envd may still be enumerating its block
  # devices; only the discovery step is retried, and every attempt is recorded.
  for attempt in 1 2 3 4 5; do
    bench_measure setup find-dev "$(jq -cn --argjson n "$attempt" '{task:"find-dev", attempt:$n}')" find-dev "$B_ARM"
    [[ "$B_LAST_STATUS" == ok ]] && return 0
    sleep 3
  done
  return 1
}

bench_mkfs_mount() {
  local mkfs_s
  bench_measure setup mkfs-mount '{"task":"mkfs-mount"}' mkfs-mount
  [[ "$B_LAST_STATUS" == ok ]] || return 1
  mkfs_s=$(tail -n 1 "$SCENARIO_EVIDENCE/guest/mkfs-mount.out" | jq -r '.mkfs_s // empty' 2>/dev/null || true)
  if [[ -n "$mkfs_s" ]]; then bench_lifecycle mkfs "$mkfs_s"; fi
}

# fio over one layer; keeps every raw fio JSON next to the records.
bench_fio_layer() {
  local layer=$1 p profiles
  bench_split "${BENCH_FIO_PROFILES:-$BENCH_FIO_PROFILES_DEFAULT}" profiles
  for p in "${profiles[@]}"; do
    # Read profiles read the region the layout job wrote, so by default they are
    # host-cache-warm for every arm. BENCH_FIO_COLD_READS=1 drops the guest and
    # host caches first, which is what a fresh CI job's reads look like.
    if [[ "${BENCH_FIO_COLD_READS:-0}" == 1 && "$p" == *read* ]]; then bench_cold_prep; fi
    bench_measure fio "fio-$layer-$p" "$(jq -cn --arg l "$layer" --arg p "$p" '{layer:$l, profile:$p}')" fio "$layer" "$p"
    local evidence="$B_RESULT_DIR/$B_SUBDIR/${B_ARM}-r${B_REP}-${B_CELL}/fio/$layer-$p.json"
    if [[ "${B_EXEC:-guest}" == host ]]; then
      cp "$B_HOST_OPT/out/fio-$layer-$p.json" "$evidence" 2> /dev/null || true
    else
      aenv_cli download "$B_SANDBOX" "/opt/bench/out/fio-$layer-$p.json" "$evidence" --force > /dev/null 2>&1 || true
    fi
  done
}

bench_meta_phases() {
  local ph phases
  bench_split "${BENCH_META_PHASES:-$BENCH_META_PHASES_DEFAULT}" phases
  for ph in "${phases[@]}"; do
    if [[ "$ph" == read-cold ]]; then bench_cold_prep; fi
    bench_measure meta "meta-$ph" "$(jq -cn --arg p "$ph" '{phase:$p}')" meta "$ph"
  done
}

bench_run_fio_cell() {
  bench_guest_prepare || { bench_skip fio '{"task":"cell"}' "find-dev failed"; return 1; }
  if [[ "$B_ARM" == managed || "$B_ARM" == overlaybd ]]; then
    bench_fio_layer raw
  else
    bench_skip fio '{"layer":"raw"}' "arm $B_ARM has no raw layer"
  fi
  bench_mkfs_mount || { bench_skip fio '{"layer":"fs"}' "mkfs-mount failed"; return 1; }
  bench_meta_phases
  if [[ "$B_ARM" == tmpfs ]]; then
    bench_skip fio '{"layer":"fs"}' "O_DIRECT fio is not defined on tmpfs"
  else
    bench_fio_layer fs
  fi
}

# One repository pipeline (README "Repo pipeline tasks").
bench_run_repo_cell() {
  local repo=$B_CELL t
  bench_guest_prepare || { bench_skip repo '{"task":"cell"}' "find-dev failed"; return 1; }
  bench_mkfs_mount || { bench_skip repo '{"task":"cell"}' "mkfs-mount failed"; return 1; }
  bench_measure setup mount-mirrors '{"task":"mount-mirrors"}' mount-mirrors
  [[ "$B_LAST_STATUS" == ok ]] || { bench_skip repo '{"task":"cell"}' "mount-mirrors failed"; return 1; }
  bench_measure setup mirror "$(jq -cn --arg r "$repo" '{task:"mirror", repo:$r}')" mirror "$repo"
  [[ "$B_LAST_STATUS" == ok ]] || { bench_skip repo '{"task":"cell"}' "mirror failed"; return 1; }

  bench_measure repo clone "$(jq -cn --arg r "$repo" '{task:"clone", repo:$r}')" repo clone "$repo"
  if [[ "$B_LAST_STATUS" != ok ]]; then
    for t in status-cold status-warm grep-cold checkout tar-create rm-tree tar-extract; do
      bench_skip repo "$(jq -cn --arg t "$t" --arg r "$repo" '{task:$t, repo:$r}')" "clone failed"
    done
    return 1
  fi
  bench_measure setup fetch-old "$(jq -cn --arg r "$repo" '{task:"fetch-old", repo:$r}')" fetch-old "$repo"
  bench_measure setup drop-mirror "$(jq -cn --arg r "$repo" '{task:"drop-mirror", repo:$r}')" drop-mirror "$repo"

  bench_cold_prep
  bench_repo_task status-cold "$repo"
  bench_repo_task status-warm "$repo"
  bench_cold_prep
  bench_repo_task grep-cold "$repo"
  bench_repo_task checkout "$repo"
  bench_cold_prep
  bench_repo_task tar-create "$repo"
  bench_repo_task rm-tree "$repo"
  bench_repo_task tar-extract "$repo"
  bench_measure setup cleanup "$(jq -cn --arg r "$repo" '{task:"cleanup", repo:$r}')" cleanup "$repo"
}

bench_repo_task() {
  local task=$1 repo=$2
  bench_measure repo "$task" "$(jq -cn --arg t "$task" --arg r "$repo" '{task:$t, repo:$r}')" repo "$task" "$repo"
}

# bench_cell ARM REP CELL ORDER: fresh resources, one workload, full teardown.
# Runs in a subshell so a failure cannot take the whole run down.
bench_cell() {
  bench_cell_begin "$@"
  if ! bench_check_space; then
    bench_skip setup '{"task":"cell"}' "host free space below the safety floor"
    return 1
  fi
  bench_host_sync
  sleep "$BENCH_QUIESCE_S"
  # Record what else the host is doing before this cell's own processes start,
  # so a contaminated measurement is visible next to its numbers.
  jq -cn --argjson c "$(bench_common_fields)" --argjson pct "$(bench_cpu_busy_pct 5)" \
    '$c + {suite:"setup", task:"background-cpu", status:"ok", host:{cpu_busy_pct:$pct}}' >> "$B_JSONL"
  if bench_provision; then
    case "$B_CELL" in
      fio) bench_run_fio_cell || true ;;
      *) bench_run_repo_cell || true ;;
    esac
  else
    bench_skip setup '{"task":"cell"}' "provisioning failed"
  fi
  bench_teardown
  log "cell end arm=$B_ARM rep=$B_REP cell=$B_CELL"
}

# Run bench_cell isolated; on a hard failure remove whatever it left behind.
bench_cell_isolated() {
  if ! ( bench_cell "$@" ); then
    log "WARN cell failed hard: $*; removing its resources"
    cleanup_scope "$STATE/ownership.jsonl" || true
  fi
}

# ----------------------------------------------------------- host reference

# The raw fio profiles against a bare dm-thin volume and a dm-thin + LUKS2
# volume (AgentENV's cipher and key size) on the private pool, run from the
# harness container with no VM in between. Together with the guest numbers this
# separates what dm-thin and dm-crypt cost from what virtio and Firecracker add.
bench_hostref_setup() {
  local majmin sectors=$((BENCH_DISK_MB * 2048)) key="$STATE/tmp/hostref.key"
  majmin=$(dmsetup info -c --noheadings -o major,minor "$POOL" | tr -d ' ')
  [[ -n "$majmin" ]] || { log "hostref: cannot resolve $POOL"; return 1; }
  dmsetup message "$POOL" 0 "create_thin 8000" || return 1
  dmsetup create bench-ref-thin --table "0 $sectors thin $majmin 8000" || return 1
  dmsetup message "$POOL" 0 "create_thin 8001" || return 1
  dmsetup create bench-ref-crypt-raw --table "0 $sectors thin $majmin 8001" || return 1
  dmsetup mknodes > /dev/null 2>&1 || true
  head -c 64 /dev/urandom > "$key"
  cryptsetup luksFormat --type luks2 --batch-mode --key-file "$key" --keyfile-size 64 \
    --cipher aes-xts-plain64 --key-size 512 --pbkdf argon2id --iter-time 50 /dev/mapper/bench-ref-crypt-raw || return 1
  cryptsetup luksOpen --key-file "$key" --keyfile-size 64 /dev/mapper/bench-ref-crypt-raw bench-ref-crypt || return 1
  dmsetup mknodes > /dev/null 2>&1 || true
}

bench_hostref_teardown() {
  cryptsetup luksClose bench-ref-crypt > /dev/null 2>&1 || true
  dmsetup remove --retry bench-ref-crypt-raw > /dev/null 2>&1 || true
  dmsetup remove --retry bench-ref-thin > /dev/null 2>&1 || true
  dmsetup message "$POOL" 0 "delete 8000" > /dev/null 2>&1 || true
  dmsetup message "$POOL" 0 "delete 8001" > /dev/null 2>&1 || true
  rm -f "$STATE/tmp/hostref.key"
}

bench_hostref_cell() {
  local rep=$1 arm dev
  B_REP=$rep B_CELL=hostref B_ORDER=0 B_SANDBOX="" B_DRIVE="" B_EXEC=host
  SCENARIO="host-r${rep}-hostref"
  SCENARIO_EVIDENCE="$EVIDENCE_DIR/cells/$SCENARIO"
  mkdir -p "$SCENARIO_EVIDENCE"/{api,guest,host}
  B_HOST_OPT="$STATE/hostref-opt"
  mkdir -p "$B_HOST_OPT"
  bench_refresh_pids
  bench_host_sync
  if ! bench_hostref_setup; then
    log "WARN host reference setup failed; skipping"
    bench_hostref_teardown
    return 0
  fi
  for arm in host-thin host-crypt; do
    B_ARM=$arm
    case $arm in
      host-thin) dev=/dev/mapper/bench-ref-thin ;;
      host-crypt) dev=/dev/mapper/bench-ref-crypt ;;
    esac
    B_HOST_DEV=$dev
    mkdir -p "$B_RESULT_DIR/$B_SUBDIR/${arm}-r${rep}-hostref/fio"
    B_JSONL="$B_RESULT_DIR/$B_SUBDIR/${arm}-r${rep}-hostref.jsonl"
    : > "$B_JSONL"
    bench_measure setup find-dev '{"task":"find-dev"}' find-dev managed
    [[ "$B_LAST_STATUS" == ok ]] || continue
    bench_fio_layer raw
  done
  bench_hostref_teardown
  B_EXEC=guest
}

# ------------------------------------------------------------ pool lifecycle

# Stop everything that holds the pool, drop it with its sparse backing files so
# the host filesystem gets the space back, then start a clean server on a new
# pool. The image cache under $STATE/home/overlaybd is kept.
bench_recycle_pool() {
  log "recycling the private thin pool (data.img is $(du -sm "$STATE/pool" 2>/dev/null | cut -f1) MiB before)"
  stop_server KILL || true
  kill_our_processes --keep-registry || true
  pool_cleanup || log "WARN pool cleanup reported a problem; continuing"
  rm -f "$STATE"/pool/data.img "$STATE"/pool/meta.img "$STATE"/pool/pool.env
  rm -rf "$STATE"/home/drives
  pool_prepare || die "could not recreate the thin pool"
  start_server recycle || die "could not restart the server on the recycled pool"
  bench_refresh_pids
  bench_host_sync
  log "private thin pool recycled; host free $(df -Pk "$STATE_ROOT" | awk 'NR==2 {print int($4/1048576)}') GiB"
}

# Never let the host filesystem fill: a full root stalls the engine and every
# job on the node, which is far worse than an incomplete benchmark.
bench_check_space() {
  local free_gib
  free_gib=$(df -Pk "$STATE_ROOT" | awk 'NR==2 {print int($4/1048576)}')
  if ((free_gib < ${BENCH_MIN_FREE_GIB:-25})); then
    log "FATAL: host free space ${free_gib} GiB is below the ${BENCH_MIN_FREE_GIB:-25} GiB floor"
    printf '%s\n' "$free_gib" > "$STATE/abort-run"
    return 1
  fi
  return 0
}
