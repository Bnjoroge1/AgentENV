#!/usr/bin/env bash
# Build the minimal guest rootfs and run the real-Firecracker relay tests.
#
# Usage: ./run.sh [bench.py options]
#   ./run.sh --keep        keep the run directories and serial logs
#   ./run.sh --tcp         also measure plain TCP baselines (creates a uniquely
#                          named tap and one INPUT rule, removed on exit; needs
#                          passwordless sudo for ip/iptables; off by default)
#
# Environment:
#   FC        Firecracker binary (required; 1.15.1 is what this was written for)
#   KERNEL    guest kernel with vsock built in (required; the bake kernel works)
#   RELAY_SRC / GO_IMAGE / BULK_BYTES / CONNECTIONS / LATENCY_SAMPLES / VCPUS / MEM_MIB
#
# No host network configuration is required: the VM uses only vsock. Requires
# docker (to build the relay exactly like the tools drive does), gcc, and
# e2fsprogs (mkfs.ext4).
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
cd "$SCRIPT_DIR"

FC="${FC:?set FC to a Firecracker binary (1.15.1 is what this harness was written against)}"
KERNEL="${KERNEL:?set KERNEL to a guest kernel with vsock built in}"
GO_IMAGE="${GO_IMAGE:-golang:1.25.9-bookworm}"
if [ -z "${RELAY_SRC:-}" ]; then
  RELAY_SRC="$(cd "$SCRIPT_DIR/../../../tools-image/vsock-relay" && pwd)"
fi
RELAY_SRC="$(cd "$RELAY_SRC" && pwd)"

case "$(uname -m)" in
  x86_64|amd64) ARCH=amd64 ;;
  aarch64|arm64) ARCH=arm64 ;;
  *) echo "unsupported architecture: $(uname -m)" >&2; exit 1 ;;
esac

for tool in docker gcc mkfs.ext4 truncate; do
  command -v "$tool" >/dev/null || { echo "missing required tool: $tool" >&2; exit 1; }
done
for file in "$FC" "$KERNEL"; do
  [ -e "$file" ] || { echo "missing required file: $file" >&2; exit 1; }
done

echo "building relay for $ARCH with $GO_IMAGE" >&2
docker run --rm \
  --user "$(id -u):$(id -g)" \
  -e HOME=/tmp \
  -e GOCACHE=/tmp/gocache \
  -v "$RELAY_SRC":/src \
  -v "$PWD":/out \
  -w /src \
  "$GO_IMAGE" \
  sh -c "CGO_ENABLED=0 GOOS=linux GOARCH=$ARCH go build -trimpath -ldflags '-s -w' -o /out/aenv-vsock-relay ."

echo "building guest init and host services" >&2
gcc -O2 -Wall -Wextra -pthread -static init.c -o init
gcc -O2 -Wall -Wextra -pthread hostsvc.c -o hostsvc

echo "assembling rootfs.ext4" >&2
rm -rf rootdir
mkdir -p rootdir/dev rootdir/proc rootdir/sys rootdir/tmp rootdir/agentenv
cp init rootdir/init
cp aenv-vsock-relay rootdir/agentenv/aenv-vsock-relay
chmod 0755 rootdir/init rootdir/agentenv/aenv-vsock-relay
rm -f rootfs.ext4
truncate -s 64M rootfs.ext4
mkfs.ext4 -q -F -d rootdir rootfs.ext4

export FC KERNEL ROOTFS="$PWD/rootfs.ext4"
if [ "${1:-}" = "--setup-only" ]; then
  echo "setup complete: $ROOTFS" >&2
  exit 0
fi
exec python3 bench.py "$@"
