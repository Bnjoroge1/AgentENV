#!/usr/bin/env bash
# Entrypoint INSIDE the privileged, network-isolated container.
# Prepares /dev (devtmpfs for ublk, devpts for PTY tests), then hands over to
# the Python driver. Always returns state to the host user on exit.
set -Eeuo pipefail

finalize() {
  local rc=$?
  set +e
  # The driver already stopped its servers; make sure nothing of ours survives
  # in the container (it is --rm anyway, but state files must be host-owned).
  # With a shared PID namespace (VSOCK_E2E_PID_HOST) these patterns also see the
  # host's processes, so each one is scoped to this run's mounts.
  pkill -TERM -f /bin-e2e/ 2>/dev/null
  pkill -TERM -f 'firecracker.*--api-sock /state/' 2>/dev/null
  sleep 1
  pkill -KILL -f 'firecracker.*--api-sock /state/' 2>/dev/null
  pkill -KILL -f /bin-e2e/ 2>/dev/null
  pkill -KILL -f '/assets/registry' 2>/dev/null
  chown -R "${E2E_HOST_UID:-0}:${E2E_HOST_GID:-0}" /state /results /deps 2>/dev/null
  exit "$rc"
}
trap finalize EXIT

# ublk needs the kernel's devtmpfs view (device nodes appear as devices are made).
# devtmpfs is one filesystem shared with the host: mount it, but never unlink or
# replace entries in it. Everything below is a mount in this container's
# namespace, so nothing outlives the container.
if ! findmnt -rn -T /dev -o FSTYPE | grep -qx devtmpfs; then
  mount -t devtmpfs devtmpfs /dev
fi
mkdir -p /dev/pts /dev/shm /dev/mapper
mount -t devpts -o newinstance,ptmxmode=0666,mode=0620 devpts /dev/pts
# Point /dev/ptmx at this namespace's private devpts instance with a bind
# mount. Replacing the node (rm + ln -s) rewrites the host's /dev/ptmx and
# leaves unprivileged host users unable to open a PTY after the run.
[[ -c /dev/ptmx ]] || { echo "container-entry: /dev/ptmx is not a character device; refusing to modify the shared devtmpfs" >&2; exit 1; }
mount --bind /dev/pts/ptmx /dev/ptmx
mountpoint -q /dev/shm || mount -t tmpfs tmpfs /dev/shm

# OverlayBD tools look for this config when none is passed explicitly.
if [[ ! -f /etc/overlaybd/overlaybd.json && -f /deps/overlaybd/etc/overlaybd/overlaybd.json ]]; then
  install -D -m 0644 /deps/overlaybd/etc/overlaybd/overlaybd.json /etc/overlaybd/overlaybd.json
fi

ulimit -n 1048576 2>/dev/null || ulimit -n 65536 || true
export PYTHONUNBUFFERED=1 LC_ALL=C
cd /results
python3 /harness/driver/run_scenarios.py
