#!/usr/bin/env bash
# Host-side counters for per-task cost attribution. Sourced by lib.sh inside the
# harness container, which shares the host PID namespace and /proc/{stat,diskstats}.
#
# Reading /proc/<pid>/task/*/stat splits Firecracker's CPU into vCPU threads
# (guest compute) and everything else (virtio-blk emulation, API); the ublk
# daemon is read from its own /proc/<pid>/stat; the NVMe counters are the
# physical device below the host filesystem that holds the pool and the uppers.
# Whatever remains of the system-wide busy time is the kernel storage stack
# (dm-crypt workers, loop, jbd2, ...).

BENCH_FC_PID=""
BENCH_UBLK_PID=""
BENCH_HOST_DISK="${BENCH_HOST_DISK:-}"

# Scanning every cmdline in /proc costs about a second, so resolve the two pids
# once per cell instead of once per snapshot.
bench_refresh_pids() {
  local pid comm
  BENCH_FC_PID=""
  BENCH_UBLK_PID=""
  while IFS= read -r pid; do
    [[ -n "$pid" ]] || continue
    comm=$(cat "/proc/$pid/comm" 2>/dev/null) || continue
    case "$comm" in
      firecracker) BENCH_FC_PID=$pid ;;
      uvm-ublk-daemon) BENCH_UBLK_PID=$pid ;;
    esac
  done < <(pgrep -f -- "$STATE" || true)
}

# Physical disk under $STATE_ROOT (e.g. nvme0n1), so write amplification is
# measured against the device that really takes the writes.
bench_detect_host_disk() {
  [[ -n "$BENCH_HOST_DISK" ]] && return 0
  local majmin pk
  # `findmnt -o SOURCE` prints "dev[/subdir]" for bind mounts, so go by MAJ:MIN.
  majmin=$(findmnt -n -o MAJ:MIN --target "$STATE_ROOT" 2> /dev/null | tr -d ' ' || true)
  [[ -n "$majmin" && -e "/dev/block/$majmin" ]] || return 0
  # Walk down device-mapper/partition parents to the whole disk.
  pk=$(lsblk -nsro NAME,TYPE "/dev/block/$majmin" 2> /dev/null | awk '$2=="disk" {print $1; exit}')
  BENCH_HOST_DISK=${pk:-}
}

# One JSON object of cumulative counters (jiffies, 512-byte sectors).
host_snapshot() {
  local now cpu fc="0 0" ub=0 nv="0 0 0 0"
  now=$(date +%s.%N)
  cpu=$(awk '/^cpu /{printf "%d,%d,%d,%d,%d,%d,%d,%d", $2,$3,$4,$5,$6,$7,$8,$9}' /proc/stat)
  if [[ -n "$BENCH_FC_PID" && -d "/proc/$BENCH_FC_PID" ]]; then
    # vCPU threads are long-lived, so their per-thread times are stable. The
    # process total (which keeps the time of exited threads, such as io_uring
    # workers) minus the vCPU time is everything else Firecracker does.
    local fcv fct
    fcv=$(awk '{
        line=$0; name=line
        sub(/^[0-9]+ \(/, "", name); sub(/\).*$/, "", name)
        if (name ~ /^fc_vcpu/) { sub(/^.*\) /, "", line); split(line, f, " "); v += f[12] + f[13] }
      } END { printf "%d", v }' "/proc/$BENCH_FC_PID"/task/*/stat 2>/dev/null || true)
    fct=$(awk '{ line=$0; sub(/^.*\) /, "", line); split(line, f, " "); printf "%d", f[12] + f[13] }' \
      "/proc/$BENCH_FC_PID/stat" 2>/dev/null || true)
    fc="${fcv:-0} ${fct:-0}"
  fi
  if [[ -n "$BENCH_UBLK_PID" && -r "/proc/$BENCH_UBLK_PID/stat" ]]; then
    ub=$(awk '{ line=$0; sub(/^.*\) /, "", line); split(line, f, " "); printf "%d", f[12] + f[13] }' \
      "/proc/$BENCH_UBLK_PID/stat" 2>/dev/null || true)
    [[ -n "$ub" ]] || ub=0
  fi
  if [[ -n "$BENCH_HOST_DISK" ]]; then
    nv=$(awk -v d="$BENCH_HOST_DISK" '$3==d {printf "%d %d %d %d", $4, $6, $8, $10}' /proc/diskstats)
    [[ -n "$nv" ]] || nv="0 0 0 0"
  fi
  local mhz
  # Mean current frequency over all CPUs at snapshot time: a throttling or
  # power-state signal next to the CPU-second counters, not a cumulative value.
  mhz=$(awk '{ s += $1; n++ } END { if (n) printf "%d", s / n / 1000; else printf 0 }' \
    /sys/devices/system/cpu/cpu[0-9]*/cpufreq/scaling_cur_freq 2>/dev/null || true)
  printf '{"t":%s,"cpu":[%s],"fc":[%s],"ub":%s,"nv":[%s],"mhz":%s}' \
    "$now" "$cpu" "${fc// /,}" "$ub" "${nv// /,}" "${mhz:-0}"
}

# Deltas between two snapshots as the contract's `host` object.
host_delta() {
  jq -cn --argjson b "$1" --argjson a "$2" '
    def j(i): (($a.cpu[i]) - ($b.cpu[i])) / 100;
    {
      wall_s: (($a.t - $b.t) * 1000 | round / 1000),
      cpu_busy_s: (j(0) + j(1) + j(2) + j(5) + j(6) + j(7)),
      cpu_iowait_s: j(4),
      fc_vcpu_s: (($a.fc[0] - $b.fc[0]) / 100),
      fc_other_s: ((($a.fc[1] - $b.fc[1]) - ($a.fc[0] - $b.fc[0])) / 100),
      ublk_s: (($a.ub - $b.ub) / 100),
      nvme_read_bytes: (($a.nv[1] - $b.nv[1]) * 512),
      nvme_write_bytes: (($a.nv[3] - $b.nv[3]) * 512),
      nvme_ios: (($a.nv[0] - $b.nv[0]) + ($a.nv[2] - $b.nv[2])),
      cpu_mhz: $a.mhz
    }'
}

# Make a "cold" read really cold on the host as well: the guest drops its own
# caches first, then this drops the host page cache under the pool/uppers.
# A bare `sync` flushes every block device on the host and blocks forever behind
# any wedged one (an exhausted dm-thin pool from an earlier run, a hung ublk
# device), so flush only the filesystem that holds the pool and the uppers.
bench_host_sync() { timeout 300 sync -f "$STATE_ROOT" || log "WARN host syncfs of $STATE_ROOT did not finish"; }

host_drop_caches() {
  bench_host_sync
  if [[ -w /proc/sys/vm/drop_caches ]]; then
    echo 3 > /proc/sys/vm/drop_caches
  else
    log "WARN: cannot drop host caches (/proc/sys/vm/drop_caches not writable)"
    return 1
  fi
}

# Opt-in: pin every CPU to one cpufreq governor for the run and put the original
# governors back on exit. The default `powersave`/HWP policy lets the clock move
# between about 0.8 and 5.6 GHz with load and temperature, which shows up as
# run-to-run noise; the original setting is recorded in run.json either way.
BENCH_GOV_SAVED=""
bench_set_governor() {
  local want=$1 f
  BENCH_GOV_SAVED=$(mktemp)
  for f in /sys/devices/system/cpu/cpu[0-9]*/cpufreq/scaling_governor; do
    if [[ ! -w "$f" ]]; then
      log "WARN cannot set the CPU governor ($f is not writable); leaving it as is"
      rm -f "$BENCH_GOV_SAVED"
      BENCH_GOV_SAVED=""
      return 1
    fi
    printf '%s %s\n' "$f" "$(cat "$f")" >> "$BENCH_GOV_SAVED"
    echo "$want" > "$f"
  done
  log "CPU governor set to $want for the run (restored on exit)"
}

bench_restore_governor() {
  [[ -n "$BENCH_GOV_SAVED" && -f "$BENCH_GOV_SAVED" ]] || return 0
  local f g
  # The harness sets IFS to newline/tab, so name the separator explicitly.
  while IFS=' ' read -r f g; do
    echo "$g" > "$f" 2> /dev/null || log "WARN could not restore $f to $g"
  done < "$BENCH_GOV_SAVED"
  rm -f "$BENCH_GOV_SAVED"
}

# Share of all CPU time that was not idle over the next $1 seconds (percent).
bench_cpu_busy_pct() {
  local secs=${1:-5} a b
  a=$(awk '/^cpu /{ print $2+$3+$4+$6+$7+$8+$9, $2+$3+$4+$5+$6+$7+$8+$9 }' /proc/stat)
  sleep "$secs"
  b=$(awk '/^cpu /{ print $2+$3+$4+$6+$7+$8+$9, $2+$3+$4+$5+$6+$7+$8+$9 }' /proc/stat)
  awk -v a="$a" -v b="$b" 'BEGIN {
    split(a, x, " "); split(b, y, " ")
    t = y[2] - x[2]
    printf "%.2f", (t > 0) ? 100 * (y[1] - x[1]) / t : 0
  }'
}

# Other CI jobs or VMs would contaminate every number, so wait for a quiet host.
# Gives up after BENCH_IDLE_WAIT_S and records the busy share instead of hanging.
BENCH_IDLE_PCT=""
bench_wait_idle() {
  local limit=${BENCH_IDLE_WAIT_S:-900} max=${BENCH_IDLE_MAX_PCT:-3} waited=0
  while :; do
    BENCH_IDLE_PCT=$(bench_cpu_busy_pct 5)
    if awk -v p="$BENCH_IDLE_PCT" -v m="$max" 'BEGIN { exit !(p < m) }'; then
      log "host is idle (${BENCH_IDLE_PCT}% CPU busy)"
      return 0
    fi
    if ((waited >= limit)); then
      log "WARN host still busy (${BENCH_IDLE_PCT}% CPU) after ${waited}s; measuring anyway"
      return 1
    fi
    log "waiting for an idle host (${BENCH_IDLE_PCT}% CPU busy)"
    waited=$((waited + 5))
  done
}
