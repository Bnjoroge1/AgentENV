#!/usr/bin/env bash
# Read-only prerequisites for the containerized harness. Fails with an exact
# message; never starts a server, pool, VM, or test.
set -Eeuo pipefail
E2E_ROOT="${E2E_ROOT:-$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)}"
RUN_ID="${RUN_ID:-$(date -u +%Y%m%dT%H%M%SZ)-$$}"
export E2E_ROOT RUN_ID
# shellcheck source=lib.sh
. "$E2E_ROOT/scripts/lib.sh"

problems=()
[[ "$(id -u)" == "0" ]] || problems+=("harness must run as root inside the isolated privileged container (uid=$(id -u))")
# Docker gives the container a tmpfs /dev, so ublk char/block nodes created
# after boot never appear. Mounting devtmpfs exposes the kernel's own device
# view, which is what a normal host has.
if [[ "$(findmnt -no FSTYPE /dev 2>/dev/null || true)" != "devtmpfs" ]]; then
  mount -t devtmpfs devtmpfs /dev 2>/dev/null || problems+=("could not mount devtmpfs on /dev")
fi
# devtmpfs does not necessarily carry the /dev/mapper directory, and
# libdevmapper needs it to create device nodes without udev.
mkdir -p /dev/mapper
for cmd in curl jq dmsetup cryptsetup mkfs.ext4 losetup blockdev truncate findmnt ip; do
  command -v "$cmd" >/dev/null 2>&1 || problems+=("missing command: $cmd")
done
[[ -x "$SERVER_BIN" ]] || problems+=("server binary not executable: $SERVER_BIN")
[[ -x "$AENV_BIN" ]] || problems+=("aenv CLI not executable: $AENV_BIN")
[[ -x "$UBLK_DAEMON_BIN" ]] || problems+=("uvm-ublk-daemon not executable: $UBLK_DAEMON_BIN")
[[ -x "$REGISTRY_BIN" ]] || problems+=("registry binary not executable: $REGISTRY_BIN (run scripts/host-prepare.sh on the host)")
[[ -x "$REGCTL" ]] || problems+=("regctl not executable: $REGCTL")
if command -v ldd >/dev/null 2>&1; then
  for bin in "$SERVER_BIN" "$AENV_BIN" "$UBLK_DAEMON_BIN" /usr/sbin/dmsetup; do
    [[ -e "$bin" ]] || continue
    while IFS= read -r lib; do
      [[ -n "$lib" ]] && problems+=("$bin has unresolved shared library: $lib")
    done < <(ldd "$bin" 2>/dev/null | awk '/not found/ {print $1}')
  done
fi
for dev in /dev/kvm /dev/mapper/control /dev/loop-control /dev/net/tun /dev/ublk-control; do
  [[ -e "$dev" ]] || problems+=("missing device node: $dev")
done
for f in \
  "$DEPS_PATH/firecracker/1.15.1-patch-v1/firecracker" \
  "$DEPS_PATH/kernel/vmlinux-6.1.175/vmlinux.bin" \
  "$DEPS_PATH/tools/0.1.0/tools.ext4" \
  "$DEPS_PATH/overlaybd/bin/overlaybd-create"; do
  [[ -f "$f" ]] || problems+=("missing runtime dependency: $f")
done
if [[ ! -d "$SEED_OCI" && ! -f "$SEED_TAR" && "${DRIVE_E2E_ALLOW_EGRESS:-0}" != "1" ]]; then
  problems+=("missing base image seed: $SEED_OCI or $SEED_TAR (run scripts/host-prepare.sh on the host, or set DRIVE_E2E_ALLOW_EGRESS=1)")
fi
mkdir -p "$STATE_ROOT" "$EVIDENCE_ROOT"
# `server --setup` installs the packaged default at this path on a real host.
# The pre-seeded dependency bundle skips that install step, so create it here;
# the offline OverlayBD tools look for it when no explicit config is supplied.
if [[ ! -f /etc/overlaybd/overlaybd.json && -f "$DEPS_PATH/overlaybd/etc/overlaybd/overlaybd.json" ]]; then
  install -D -m 0644 "$DEPS_PATH/overlaybd/etc/overlaybd/overlaybd.json" /etc/overlaybd/overlaybd.json
fi
[[ -w "$STATE_ROOT" ]] || problems+=("state root is not writable: $STATE_ROOT")
[[ -w "$EVIDENCE_ROOT" ]] || problems+=("evidence root is not writable: $EVIDENCE_ROOT")
avail_kb=$(df -Pk "$STATE_ROOT" | awk 'NR==2 {print $4}')
if [[ -z "$avail_kb" || "$avail_kb" -lt $((20 * 1024 * 1024)) ]]; then
  problems+=("less than 20 GiB free on the harness filesystem (${avail_kb:-?} KiB)")
fi
mem_avail=$(awk '/MemAvailable:/ {print $2}' /proc/meminfo)
if [[ -z "$mem_avail" || "$mem_avail" -lt $((6 * 1024 * 1024)) ]]; then
  problems+=("less than 6 GiB MemAvailable (${mem_avail:-?} KiB)")
fi
if dmsetup info "$POOL" >/dev/null 2>&1; then
  problems+=("private pool name already exists: $POOL")
fi
if curl -fsS --max-time 2 "$API_BASE/health" >/dev/null 2>&1; then
  problems+=("API port is already serving: $API_BASE")
fi
if (( ${#problems[@]} )); then
  mkdir -p "$EVIDENCE_DIR"
  printf '%s\n' "${problems[@]}" > "$EVIDENCE_DIR/prereq-missing.txt"
  printf 'PREREQUISITES MISSING (%d):\n' "${#problems[@]}" >&2
  printf ' - %s\n' "${problems[@]}" >&2
  exit 78
fi
mkdir -p "$EVIDENCE_DIR"
{
  echo "preflight ok $(date -u +%FT%TZ)"
  echo "run=$RUN_ID"
  echo "server=$SERVER_BIN"
  echo "aenv=$AENV_BIN"
  echo "deps=$DEPS_PATH"
  echo "pool=$POOL data=${POOL_DATA_MB}MiB meta=${POOL_META_MB}MiB"
  echo "api=$API_BASE registry=$REGISTRY_BASE image=$BASE_IMAGE"
  echo "free_kb=$avail_kb mem_available_kb=$mem_avail"
  echo "guest_base_disks=${DRIVE_E2E_GUEST_BASE_DISKS:-vda vdb}"
  echo "dmsetup=$(dmsetup --version 2>&1 | head -n 1)"
  echo "cryptsetup=$(cryptsetup --version 2>&1 | head -n 1)"
  echo "mkfs_ext4=$(mkfs.ext4 -V 2>&1 | head -n 1)"
} | tee "$EVIDENCE_DIR/preflight.txt"
