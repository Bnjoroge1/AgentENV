#!/usr/bin/env bash
# Dual-source sandbox metrics E2E on an isolated AgentENV node (cpane).
#
# Starts a node on 100.112.225.59:18080 with its own state, network pools
# (10.21/10.22), API key and unit name, then proves the metrics contract with
# real guest workloads. Production `aenv`/`preloop` services are never touched.
#
# Requires ~/.aenv-e2e-sudo (mode 0600) because systemd-run needs the full sudo
# password. Everything else is prepared without it (`--prepare`).
set -euo pipefail

NODE_IP="${NODE_IP:-100.112.225.59}"
PORT="${PORT:-18080}"
API="http://${NODE_IP}:${PORT}"
SRC="${SRC:-$HOME/aenv-dsm-src}"
TARGET="${TARGET:-$HOME/aenv-pr-target}"
HOME_DIR="${HOME_DIR:-$HOME/aenv-e2e-home}"
RUN_DIR="${RUN_DIR:-$HOME/aenv-e2e-run}"
KEY_FILE="${KEY_FILE:-$HOME/.aenv-e2e-key}"
SUDO_FILE="${SUDO_FILE:-$HOME/.aenv-e2e-sudo}"
CLI_HOME="${CLI_HOME:-$HOME/aenv-e2e-cli-home}"
EVIDENCE="${EVIDENCE:-$HOME/aenv-dsm-e2e-evidence}"
UNIT="${UNIT:-aenv-e2e}"
IMAGE="${IMAGE:-docker.io/library/python@sha256:0f086103b026048cc50cb5da25ec435c023c5241a83fc44daea593377abc61c4}"
RUN_OOM="${RUN_OOM:-0}"
ONLY="${ONLY:-all}"
should_run() { [[ "$ONLY" == "all" || " $ONLY " == *" $1 "* ]]; }
PREPARE_ONLY=0
[[ "${1:-}" == "--prepare" ]] && PREPARE_ONLY=1

SERVER="$TARGET/debug/server"
CLI="$TARGET/debug/aenv"
API_KEY=""
SB=""

log() { printf '\n[e2e] %s\n' "$*"; }
die() { printf '\n[e2e] ERROR: %s\n' "$*" >&2; exit 1; }

api() { # api METHOD PATH [BODY]
  local method="$1" path="$2" body="${3:-}"
  if [[ -n "$body" ]]; then
    curl -sS --max-time 600 -X "$method" "${API}${path}" \
      -H "X-API-Key: ${API_KEY}" -H 'Content-Type: application/json' -d "$body"
  else
    curl -sS --max-time 60 -X "$method" "${API}${path}" -H "X-API-Key: ${API_KEY}"
  fi
}

wait_health() {
  for _ in $(seq 1 120); do
    if [[ "$(curl -s -o /dev/null -w '%{http_code}' --max-time 2 "${API}/health" || true)" == "204" ]]; then
      return 0
    fi
    sleep 1
  done
  return 1
}

prepare() {
  [[ -x "$SERVER" ]] || die "missing server binary at $SERVER (build first)"
  [[ -x "$CLI" ]] || die "missing aenv client at $CLI (build first)"

  mkdir -p "$HOME_DIR" "$RUN_DIR" "$CLI_HOME/.config/aenv" "$EVIDENCE"
  install -d -m 700 "$CLI_HOME/.config/aenv"

  if [[ ! -s "$KEY_FILE" ]]; then
    openssl rand -hex 24 > "$KEY_FILE"
    chmod 600 "$KEY_FILE"
  fi
  API_KEY="$(cat "$KEY_FILE")"

  python3 - "$SRC/config/default.toml" "$HOME_DIR/config.toml" <<'PY'
import sys
src, dst = sys.argv[1], sys.argv[2]
text = open(src).read()
text = text.replace('host_interaction_cidr = "10.11.0.0/16"',
                    'host_interaction_cidr = "10.21.0.0/16"')
text = text.replace('veth_cidr = "10.12.0.0/16"', 'veth_cidr = "10.22.0.0/16"')
text = text.replace('  "192.168.0.0/16",\n', '')
text = text.replace('daemon_metrics_listen_addr = "0.0.0.0:9103"',
                    'daemon_metrics_listen_addr = ""')
text = text.replace('[ublk]\n',
                    '[ublk]\ndaemon_binary_path = "/var/lib/aenv/ublk/uvm-ublk-daemon"\n')
text = text.replace('[pool.firecracker]\n# Enable pre-spawned Firecracker processes for snapshot resume.\nenabled = true',
                    '[pool.firecracker]\n# Enable pre-spawned Firecracker processes for snapshot resume.\nenabled = false')
text = text.replace('startup_prewarm = true', 'startup_prewarm = false')
text = text.replace('mode = "enforce"', 'mode = "observe"')
text = text.replace('metrics_interval_secs = 15', 'metrics_interval_secs = 10')
open(dst, 'w').write(text)
PY

  cat > "$CLI_HOME/.config/aenv/credentials" <<EOF
url = "${API}"
api_key = "${API_KEY}"
EOF
  chmod 600 "$CLI_HOME/.config/aenv/credentials"

  log "prepared $HOME_DIR/config.toml, $KEY_FILE, $CLI_HOME"
}

start_node() {
  [[ -r "$SUDO_FILE" ]] || die "E2E is blocked: $SUDO_FILE is missing; systemd-run needs the sudo password"
  log "starting isolated node unit $UNIT"
  sudo -S -p '' systemd-run --unit="$UNIT" --uid="$(id -un)" --gid="$(id -gn)" \
    --property=KillMode=process \
    --property=LimitMEMLOCK=infinity \
    --property=LimitNOFILE=1048576 \
    "--property=AmbientCapabilities=CAP_NET_ADMIN CAP_SYS_ADMIN" \
    "--property=CapabilityBoundingSet=CAP_NET_ADMIN CAP_SYS_ADMIN" \
    --property=SupplementaryGroups=kvm \
    --setenv="API_ADDR=${NODE_IP}:${PORT}" \
    --setenv="AENV_HOME_PATH=${HOME_DIR}" \
    --setenv="AENV_RUNTIME_PATH=${RUN_DIR}" \
    --setenv="AENV_DEPS_PATH=/var/lib/aenv/deps" \
    --setenv="AENV_API_KEY=${API_KEY}" \
    --setenv="AENV_CONFIG_PATH=${HOME_DIR}/config.toml" \
    "$SERVER" < "$SUDO_FILE" || die "systemd-run failed (is the sudo password correct?)"
  if ! wait_health; then
    sudo -S -p '' journalctl -u "$UNIT" --no-pager -n 120 < "$SUDO_FILE" || true
    die "node did not become healthy"
  fi
  log "node healthy at $API"
}

aenv_exec() { # aenv_exec CMD...
  HOME="$CLI_HOME" "$CLI" exec "$SB" -- "$@"
}

latest() { api GET "/sandboxes/metrics?sandbox_ids=${SB}" | jq -c --arg id "$SB" '.sandboxes[$id]'; }

snapshot() { # snapshot LABEL
  local label="$1" sample
  sample="$(latest)"
  if [[ "$sample" == "null" || -z "$sample" ]]; then
    echo "[e2e] no metrics sample for $label yet"
    return 0
  fi
  jq -c -n --arg label "$label" --arg ts "$(date -u +%FT%TZ)" --argjson sample "$sample" \
    '{label:$label, at:$ts, sample:$sample}' >> "$EVIDENCE/metrics.jsonl"
  printf '%s\n' "$sample" > "$EVIDENCE/latest_${label}.json"
  printf '[e2e] %-18s hostCpuPct=%-7s guestCpuPct=%-7s hostCpuUsec=%-10s hostRes=%-10s hostPeak=%-10s guestUsed=%-10s guestPeak=%-10s guestCache=%-10s guestOom=%-4s guestDisk=%-10s\n' \
    "$label" \
    "$(jq -r '.hostCpuPct // "absent"' <<<"$sample")" \
    "$(jq -r '.guestCpuPct // "absent"' <<<"$sample")" \
    "$(jq -r '.hostCpuUsec' <<<"$sample")" \
    "$(jq -r '.hostMemResident' <<<"$sample")" \
    "$(jq -r '.hostMemResidentPeak' <<<"$sample")" \
    "$(jq -r '.guestMemUsed // "absent"' <<<"$sample")" \
    "$(jq -r '.guestMemUsedPeak // "absent"' <<<"$sample")" \
    "$(jq -r '.guestMemCache // "absent"' <<<"$sample")" \
    "$(jq -r '.guestOomKills // "absent"' <<<"$sample")" \
    "$(jq -r '.guestDiskUsed // "absent"' <<<"$sample")"
}

collect_for() { # collect_for SECONDS PREFIX INTERVAL
  local seconds="$1" prefix="$2" interval="${3:-10}" i=0
  local end=$(( $(date +%s) + seconds ))
  while (( $(date +%s) < end )); do
    i=$((i + 1))
    snapshot "${prefix}_${i}"
    sleep "$interval"
  done
}

wait_for_sample() {
  for _ in $(seq 1 30); do
    [[ "$(latest)" != "null" && -n "$(latest)" ]] && return 0
    sleep 2
  done
  return 1
}

create_sandbox() {
  log "creating 2 vCPU / 4096 MiB sandbox (first pull can take ~1 min)"
  local payload response
  payload="$(jq -nc --arg image "$IMAGE" \
    '{image:$image, timeout:3600, autoPause:false, cpuCount:2, memoryMB:4096}')"
  response="$(api POST /sandboxes-cold "$payload")"
  printf '%s\n' "$response" > "$EVIDENCE/create.json"
  SB="$(jq -r '.sandboxID // empty' <<<"$response")"
  [[ -n "$SB" ]] || die "create failed: $response"
  log "sandbox $SB"
  # Wait until envd answers before workloads start.
  for _ in $(seq 1 60); do
    aenv_exec true >/dev/null 2>&1 && break
    sleep 2
  done
  wait_for_sample || die "metrics never produced a host sample"
}

scenario_cpu() {
  log "scenario 1: one busy vCPU for 60 s on a 2-vCPU guest"
  snapshot cpu_idle_before
  aenv_exec sh -c 'timeout 60 sh -c "while :; do :; done"' &
  local busy=$!
  collect_for 70 cpu_busy 10
  wait "$busy" || true
  sleep 20
  snapshot cpu_idle_after
}

scenario_memory() {
  log "scenario 2: hold ~2 GiB for ~35 s, then free"
  snapshot mem_before
  aenv_exec python3 -c '
import time
x = bytearray(2 * 1024 * 1024 * 1024)
for i in range(0, len(x), 4096):
    x[i] = 1
time.sleep(35)
del x
time.sleep(30)
' &
  local alloc=$!
  collect_for 80 mem_window 10
  wait "$alloc" || true
  collect_for 30 mem_after 10
}

scenario_cache() {
  log "scenario 3: write and read a 1.5 GiB file (page cache)"
  snapshot cache_before
  aenv_exec sh -c 'dd if=/dev/zero of=/tmp/cache.bin bs=1M count=1536 conv=fsync status=none; sync; cat /tmp/cache.bin >/dev/null; sleep 25; rm -f /tmp/cache.bin' &
  local io=$!
  collect_for 90 cache_window 10
  wait "$io" || true
}

scenario_envd_down() {
  log "scenario 4: stop envd for ~25 s, then restore"
  snapshot envd_before
  # Probe first: the Python image has no pgrep/pidof, and envd may be PID 1.
  aenv_exec sh -c '
    echo "pid1=$(cat /proc/1/comm 2>/dev/null)"
    for c in /proc/[0-9]*/comm; do
      read -r name < "$c" 2>/dev/null || continue
      if [ "$name" = "envd" ]; then p=${c#/proc/}; echo "envd_pid=${p%/comm}"; fi
    done
    for tool in iptables nft pidof pgrep; do
      command -v "$tool" >/dev/null 2>&1 && echo "tool=$tool"
    done
  ' > "$EVIDENCE/envd_probe.txt" 2>&1 || true

  # Freeze envd. SIGSTOP is ignored for a PID-1 init, so fall back to blocking
  # the control-plane port with a rule that removes itself from a child shell.
  aenv_exec sh -c '
    p=""
    for c in /proc/[0-9]*/comm; do
      read -r name < "$c" 2>/dev/null || continue
      if [ "$name" = "envd" ]; then p=${c#/proc/}; p=${p%/comm}; break; fi
    done
    if [ -z "$p" ]; then echo "mode=none reason=envd-not-found"; exit 0; fi
    kill -STOP "$p" 2>/dev/null
    sleep 1
    state=""
    while read -r key value _; do
      [ "$key" = "State:" ] && state="$value"
    done < "/proc/$p/status"
    echo "envd_pid=$p state_after_stop=$state"
    if [ "$state" = "T" ]; then
      sleep 24
      kill -CONT "$p" 2>/dev/null
      echo "mode=sigstop"
      exit 0
    fi
    if command -v iptables >/dev/null 2>&1; then
      iptables -A INPUT -p tcp --dport 49983 -j DROP 2>/dev/null || { echo "mode=none reason=iptables-failed"; exit 0; }
      ( sleep 25; iptables -D INPUT -p tcp --dport 49983 -j DROP 2>/dev/null ) &
      echo "mode=iptables-block"
      sleep 25
      exit 0
    fi
    kill -CONT "$p" 2>/dev/null
    echo "mode=none reason=sigstop-ignored-and-no-iptables"
  ' > "$EVIDENCE/envd_stop.txt" 2>&1 &
  local stopper=$!
  sleep 5
  collect_for 25 envd_stopped 8
  wait "$stopper" || true
  sleep 20
  collect_for 20 envd_restored 8
}

scenario_oom() {
  log "scenario 5: exceed guest memory (2 GiB sandbox would be safer; using this one)"
  snapshot oom_before
  aenv_exec python3 -c '
import time
blocks = []
try:
    for _ in range(10):
        block = bytearray(512 * 1024 * 1024)
        for i in range(0, len(block), 4096):
            block[i] = 1
        blocks.append(block)
        time.sleep(3)
except MemoryError:
    pass
time.sleep(15)
' &
  local oom=$!
  collect_for 60 oom_window 8
  wait "$oom" || true
}

scenario_billing() {
  log "scenario 6: metrics reads must not disturb billing counters"
  api GET "/sandboxes/${SB}/usage" > "$EVIDENCE/usage_before.json"
  snapshot billing_mid_1
  snapshot billing_mid_2
  snapshot billing_mid_3
  api GET "/sandboxes/${SB}/usage" > "$EVIDENCE/usage_after.json"
  jq -n \
    --slurpfile before "$EVIDENCE/usage_before.json" \
    --slurpfile after "$EVIDENCE/usage_after.json" \
    '{cpuBefore:$before[0].cpu.usageUsec, cpuAfter:$after[0].cpu.usageUsec,
      peakBefore:$before[0].memory.peakResidentBytes,
      peakAfter:$after[0].memory.peakResidentBytes,
      residentBefore:$before[0].memory.residentBytes,
      residentAfter:$after[0].memory.residentBytes,
      generationBefore:$before[0].meterGeneration, generationAfter:$after[0].meterGeneration}' \
    | tee "$EVIDENCE/billing_compare.json"
}

summary() {
  log "evidence in $EVIDENCE"
  if [[ -s "$EVIDENCE/metrics.jsonl" ]]; then
    jq -s '
      {
        samples: length,
        maxHostCpuPct: ([.[].sample.hostCpuPct // empty] | max),
        minHostCpuPct: ([.[].sample.hostCpuPct // empty] | min),
        maxGuestMemUsedPeak: ([.[].sample.guestMemUsedPeak // empty] | max),
        maxGuestMemCache: ([.[].sample.guestMemCache // empty] | max),
        maxGuestOomKills: ([.[].sample.guestOomKills // empty] | max),
        samplesWithoutGuestDisk: ([.[] | select(.sample.guestDiskUsed == null)] | length),
        samplesWithoutGuestMem: ([.[] | select(.sample.guestMemUsed == null)] | length)
      }' "$EVIDENCE/metrics.jsonl" | tee "$EVIDENCE/summary.json"
  fi
}

cleanup() {
  local status=$?
  set +e
  log "cleanup"
  if [[ -n "$SB" ]]; then
    api DELETE "/sandboxes/${SB}" >/dev/null 2>&1
  fi
  if [[ -r "$SUDO_FILE" ]]; then
    sudo -S -p '' systemctl stop "$UNIT" < "$SUDO_FILE" 2>/dev/null
    sudo -S -p '' systemctl reset-failed "$UNIT" < "$SUDO_FILE" 2>/dev/null
  fi
  # Remove only rules that mention this run's isolated pools.
  for table in filter nat mangle; do
    while IFS= read -r line; do
      [[ -z "$line" ]] && continue
      local chain="${line#-A }"
      chain="${chain%% *}"
      local rest="${line#-A * }"
      [[ "$chain" == "$line" ]] && continue
      # shellcheck disable=SC2086
      sudo -n iptables -t "$table" -D "$chain" $rest 2>/dev/null
    done < <(sudo -n iptables -t "$table" -S 2>/dev/null | grep -E '10\.21\.|10\.22\.')
  done
  rm -rf "$HOME_DIR" "$RUN_DIR" "$CLI_HOME" "$KEY_FILE"
  log "prod services: $(systemctl is-active aenv 2>/dev/null)/$(systemctl is-active preloop 2>/dev/null)"
  log "isolated unit: $(systemctl is-active "$UNIT" 2>/dev/null || echo inactive)"
  log "prod-range rules remaining: $(sudo -n iptables -S 2>/dev/null | grep -cE '10\.11\.|10\.12\.' || true)"
  exit "$status"
}

prepare
if (( PREPARE_ONLY )); then
  log "prepare-only complete; start with the password file at $SUDO_FILE"
  exit 0
fi

trap cleanup EXIT INT TERM
mkdir -p "$EVIDENCE"
: > "$EVIDENCE/metrics.jsonl"
start_node
create_sandbox
if should_run 1; then scenario_cpu; fi
if should_run 2; then scenario_memory; fi
if should_run 3; then scenario_cache; fi
if should_run 4; then scenario_envd_down; fi
if should_run 6; then scenario_billing; fi
if (( RUN_OOM )) && should_run 5; then scenario_oom; fi
summary
log "done"
