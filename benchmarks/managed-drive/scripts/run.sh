#!/usr/bin/env bash
# In-container orchestrator. bench.sh starts it inside the managed-drive E2E
# harness container (privileged, host PID namespace), which provides the private
# dm-thin pool, loopback registry, isolated server and ublk daemon this run uses.
#
# For every replicate, in a rotated arm order, and every cell it creates a fresh
# drive + sandbox, runs the guest script, brackets each command with host
# counters, and writes one JSON record per measurement (README, "Result record").
set -Eeuo pipefail

BENCH_SRC="${BENCH_SRC:-/bench-src}"
export E2E_ROOT="${E2E_ROOT:-/e2e}"
: "${RUN_ID:?RUN_ID is required}"
export RUN_ID

# shellcheck disable=SC1091
. "$E2E_ROOT/scripts/lib.sh"
# shellcheck source=lib.sh
. "$BENCH_SRC/scripts/lib.sh"

B_RESULT_DIR="$BENCH_RESULTS_ROOT/$RUN_ID"
mkdir -p "$B_RESULT_DIR"/{raw,warmup,logs}
SCENARIO=setup
SCENARIO_EVIDENCE="$EVIDENCE_DIR/setup"
mkdir -p "$SCENARIO_EVIDENCE"/{api,guest,host}

BENCH_ARMS="${BENCH_ARMS:-managed overlaybd rootfs tmpfs}"
BENCH_CELLS="${BENCH_CELLS:-fio kubernetes node rust linux}"
BENCH_REPS="${BENCH_REPS:-3}"
bench_split "$BENCH_ARMS" ARMS
bench_split "$BENCH_CELLS" CELLS

STARTED_AT=$(date -u +%FT%TZ)

bench_write_run_json() {
  local finished=${1:-} rc=${2:-}
  local inputs='null' guest='null' skipped='[]' cfg
  [[ -s "$BENCH_DATA/inputs.json" ]] && inputs=$(jq -c . "$BENCH_DATA/inputs.json")
  if compgen -G "$B_RESULT_DIR/raw/*.jsonl" > /dev/null; then
    guest=$(cat "$B_RESULT_DIR"/raw/*.jsonl | jq -cs '[.[] | select(.command == "info" and .status == "ok")] | (.[0] // null)')
    skipped=$(cat "$B_RESULT_DIR"/raw/*.jsonl | jq -cs '[.[] | select(.status == "skipped" and .task == "cell") | {arm, cell, rep, reason}]')
  fi
  cfg=$(jq -cn \
    --argjson vcpus "$BENCH_VCPUS" --argjson mem_mb "$BENCH_MEM_MB" --argjson disk_mb "$BENCH_DISK_MB" \
    --arg fio_size "${BENCH_FIO_SIZE:-8G}" --argjson fio_runtime "${BENCH_FIO_RUNTIME:-20}" \
    --argjson fio_ramp "${BENCH_FIO_RAMP:-3}" --argjson meta_files "${BENCH_META_FILES:-50000}" \
    --arg upper "${BENCH_UPPER_MODE:-hybridLogStructured (server default)}" \
    --argjson luks "$LUKS_ITER_TIME_MS" --argjson drop "${BENCH_HOST_DROP:-1}" \
    --argjson pool_data "$POOL_DATA_MB" --argjson pool_meta "$POOL_META_MB" --arg idle "${BENCH_IDLE_PCT:-}" \
    '{vcpus:$vcpus, mem_mb:$mem_mb, disk_mb:$disk_mb, fio_size:$fio_size, fio_runtime_s:$fio_runtime,
      fio_ramp_s:$fio_ramp, meta_files:$meta_files, overlaybd_upper_mode:$upper,
      luks_iter_time_ms:$luks, host_cache_drop:($drop == 1), vcpu_pinning:"none",
      idle_cpu_busy_pct_at_start:(if $idle == "" then null else ($idle | tonumber) end),
      pool:{data_mb:$pool_data, meta_mb:$pool_meta, chunk_sectors:128, backing:"loop files (buffered) on the host filesystem"},
      mkfs:"mkfs.ext4 -F -q -m 0 -E lazy_itable_init=0,lazy_journal_init=0,nodiscard",
      mount:"noatime,nodiratime"}')
  jq -n \
    --arg run "$RUN_ID" --arg started "$STARTED_AT" --arg finished "$finished" --arg rc "$rc" \
    --arg hostname "${BENCH_HOSTNAME:-$(hostname)}" --arg kernel "$(uname -r)" \
    --arg cpu "$(lscpu 2> /dev/null | sed -n 's/^Model name:[[:space:]]*//p' | head -n 1)" \
    --argjson cpus "$(nproc)" --argjson mem_kb "$(awk '/^MemTotal:/ {print $2}' /proc/meminfo)" \
    --arg governor "$(cat /sys/devices/system/cpu/cpu0/cpufreq/scaling_governor 2> /dev/null || echo unknown)" \
    --arg governor_original "${BENCH_GOV_ORIGINAL:-unchanged}" \
    --arg git "${BENCH_GIT_SHA:-unknown}" --arg deps "$(basename "$DEPS_PATH")" \
    --arg server "$("$SERVER_BIN" --version 2> /dev/null | head -n 1 || true)" \
    --arg fc "$(ls "$DEPS_PATH/firecracker" 2> /dev/null | head -n 1)" \
    --arg gk "$(ls "$DEPS_PATH/kernel" 2> /dev/null | head -n 1)" \
    --argjson arms "$(printf '%s\n' "${ARMS[@]}" | jq -R . | jq -cs .)" \
    --argjson cells "$(printf '%s\n' "${CELLS[@]}" | jq -R . | jq -cs .)" \
    --argjson reps "$BENCH_REPS" --argjson config "$cfg" --argjson inputs "$inputs" \
    --argjson rep_start "${BENCH_REP_START:-1}" \
    --argjson reps_total "$(( ${BENCH_REP_START:-1} + BENCH_REPS - 1 ))" \
    --argjson guest "$guest" --argjson skipped "$skipped" \
    --arg config_toml "$(cat "$STATE/config.toml" 2> /dev/null || true)" \
    '{schema:1, run_id:$run, started_at:$started, finished_at:(if $finished == "" then null else $finished end),
      exit_code:(if $rc == "" then null else ($rc | tonumber) end),
      host:{name:$hostname, kernel:$kernel, cpu_model:$cpu, cpus:$cpus, mem_kb:$mem_kb, governor:$governor,
            governor_original:$governor_original},
      software:{benchmark_commit:$git, server:$server, firecracker:$fc, guest_kernel:$gk, deps:$deps},
      arms:$arms, cells:$cells, reps:$reps, rep_start:$rep_start, reps_total:$reps_total,
      config:$config, guest:$guest, inputs:$inputs,
      skipped:$skipped, server_config_toml:$config_toml}' > "$B_RESULT_DIR/run.json"
}

CLEANUP_DONE=0
on_exit() {
  local rc=$?
  set +e
  if (( CLEANUP_DONE == 0 )); then
    CLEANUP_DONE=1
    bench_write_run_json "$(date -u +%FT%TZ)" "$rc"
    cp "$STATE/config.toml" "$B_RESULT_DIR/logs/server-config.toml" 2> /dev/null
    tail -n 3000 "$SERVER_LOG" > "$B_RESULT_DIR/logs/server.log.tail" 2> /dev/null
    tail -n 3000 "$STATE/home/logs/ublk-daemon.log" > "$B_RESULT_DIR/logs/ublk-daemon.log.tail" 2> /dev/null
    # Guest consoles explain a sandbox that never became ready; keep the tail of
    # the 20 most recent ones (the state directory is removed by cleanup.sh).
    mkdir -p "$B_RESULT_DIR/logs/serial"
    while IFS= read -r f; do
      tail -c 60000 "$f" > "$B_RESULT_DIR/logs/serial/$(basename "$(dirname "$f")").log" 2> /dev/null
    done < <(ls -t "$STATE"/home/logs/serial/*/firecracker-stdout.log 2> /dev/null | head -n 20)
    bench_restore_governor
    "$E2E_ROOT/scripts/cleanup.sh"
  fi
  exit "$rc"
}
trap on_exit EXIT

"$E2E_ROOT/scripts/preflight.sh"
bench_detect_host_disk
if [[ -n "${BENCH_CPU_GOVERNOR:-}" ]]; then
  BENCH_GOV_ORIGINAL=$(cat /sys/devices/system/cpu/cpu0/cpufreq/scaling_governor 2> /dev/null || echo unknown)
  bench_set_governor "$BENCH_CPU_GOVERNOR" || BENCH_GOV_ORIGINAL=unchanged
fi
log "host disk for write accounting: ${BENCH_HOST_DISK:-unknown}"
if [[ ! -w /proc/sys/vm/drop_caches ]]; then
  log "WARN host cache drop unavailable; cold reads stay host-warm"
  BENCH_HOST_DROP=0
fi
bench_wrap_write_config
registry_start
bench_import_images
pool_prepare
start_server initial
bench_write_run_json "" ""
# Everything above is setup that the measurements do not depend on; from here a
# busy host would show up in every number, so wait for it to go quiet.
bench_wait_idle || true

if [[ "${BENCH_WARMUP:-1}" == 1 ]]; then
  # Fault the base and mirrors images into the OverlayBD cache once so the first
  # measured cell does not pay for it. Results are kept under warmup/, not raw/.
  B_SUBDIR=warmup
  bench_cell_isolated tmpfs 0 kubernetes 0
  B_SUBDIR=raw
fi

n_arms=${#ARMS[@]}
rep_start="${BENCH_REP_START:-1}"
for ((rep = rep_start; rep < rep_start + BENCH_REPS; rep++)); do
  # dm-thin frees blocks inside the pool, but the pool's data file is a sparse
  # file whose blocks are not returned to the host filesystem, so one pool only
  # survives a bounded amount of writes. Start every replicate from an empty
  # pool; no drive outlives its cell, so nothing is lost.
  if ((rep > rep_start)); then bench_recycle_pool; fi
  k=$(((rep - 1) % n_arms))
  rotated=("${ARMS[@]:k}" "${ARMS[@]:0:k}")
  order=0
  for arm in "${rotated[@]}"; do
    order=$((order + 1))
    for cell in "${CELLS[@]}"; do
      bench_cell_isolated "$arm" "$rep" "$cell" "$order"
      if [[ -f "$STATE/abort-run" ]]; then
        die "stopping: host free space fell below the ${BENCH_MIN_FREE_GIB:-25} GiB floor (see $B_RESULT_DIR)"
      fi
    done
  done
  if [[ "${BENCH_HOSTREF:-1}" == 1 ]] && command -v fio > /dev/null 2>&1; then
    (bench_hostref_cell "$rep") || log "WARN host reference failed for replicate $rep"
  fi
  bench_write_run_json "" ""
done
log "benchmark finished: results in $B_RESULT_DIR"
