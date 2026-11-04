#!/bin/bash
# Verify that sandboxes started from one template or snapshot are resealed.
#
# A restored Firecracker guest continues the captured kernel state, so clones of
# one snapshot share its CRNG stream (at different offsets), its machine-id, its
# hostname and its boot_id unless AgentENV reseals them. This script checks a set
# of already-running siblings:
#
#   * no /dev/urandom pair overlaps (offset-aware: a "first 32 bytes differ"
#     check is a false negative because each clone consumes a different amount
#     of the stream before the read),
#   * machine-id, hostname and boot_id differ between every pair,
#   * the hostname is AgentENV's per-sandbox name and no random-seed file is left,
#   * every guest clock is within one second of the host.
#
# Usage: verify-clone-reseal.sh <sandbox-id> [<sandbox-id> ...]
#
# Requires the `aenv` CLI pointed at the server that owns the sandboxes and
# python3 on the host. Reads 8 MiB of /dev/urandom per sandbox.
set -euo pipefail
IFS=$'\n\t'

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
COMMON_SH="${SCRIPT_DIR}/../lib/common.sh"
if [[ ! -f "$COMMON_SH" ]]; then
    echo "Missing helper: ${COMMON_SH}" >&2
    exit 1
fi
# shellcheck source=/dev/null
source "$COMMON_SH"
LOG_TAG=RESEAL
export LOG_TAG

require_cmd aenv
require_cmd python3

if [[ $# -lt 2 ]]; then
    die "usage: $(basename "$0") <sandbox-id> [<sandbox-id> ...] (at least two sandboxes)"
fi

STREAM_BYTES=${STREAM_BYTES:-8388608}
WORK_DIR="$(mktemp -d)"
trap 'rm -rf "$WORK_DIR"' EXIT

ids=("$@")
pids=()
for i in "${!ids[@]}"; do
    id="${ids[$i]}"
    {
        aenv exec "$id" head -c "$STREAM_BYTES" /dev/urandom >"$WORK_DIR/stream.$i.bin"
        # Bind the guest's own wall clock reading to the host clock immediately
        # around it, so a sibling that takes seconds to answer does not look
        # like a clock skew.
        date -u +%s.%N >"$WORK_DIR/host.before.$i"
        # shellcheck disable=SC2016  # the guest shell expands these, not this one
        aenv exec "$id" sudo -n sh -c '
            echo "machine_id=$(cat /etc/machine-id)"
            echo "hostname=$(hostname)"
            echo "boot_id=$(cat /proc/sys/kernel/random/boot_id)"
            echo "random_seed=$(test -e /var/lib/systemd/random-seed && echo present || echo absent)"
            echo "wall=$(date -u +%s.%N)"
        ' >"$WORK_DIR/identity.$i.txt"
        date -u +%s.%N >"$WORK_DIR/host.after.$i"
    } &
    pids+=("$!")
done
for pid in "${pids[@]}"; do
    wait "$pid"
done

python3 - "$WORK_DIR" "${ids[@]}" <<'PY'
import os
import sys

work, ids = sys.argv[1], sys.argv[2:]
failures = []


def read_identity(index):
    values = {}
    with open(os.path.join(work, f"identity.{index}.txt")) as handle:
        for line in handle:
            line = line.strip()
            if "=" in line:
                key, value = line.split("=", 1)
                values[key] = value
    return values


identities = [read_identity(i) for i in range(len(ids))]
streams = [
    open(os.path.join(work, f"stream.{i}.bin"), "rb").read()
    for i in range(len(ids))
]

# A plain prefix comparison misses the real leak: clones sit at different
# offsets of one stream, so probe several windows of one stream inside another.
probes = (0, 256 << 10, 1 << 20, 4 << 20, 7 << 20, (1 << 20) * 8 - (8 << 10))


def overlap(a, b):
    for offset in probes:
        if offset + 8192 > len(b):
            continue
        found = a.find(b[offset : offset + 8192])
        if found >= 0:
            run = 0
            while (
                found + run < len(a)
                and offset + run < len(b)
                and a[found + run] == b[offset + run]
            ):
                run += 1
            return found, offset, run
    return None


for x in range(len(ids)):
    for y in range(x + 1, len(ids)):
        shared = overlap(streams[x], streams[y])
        if shared is not None:
            failures.append(
                f"CRNG stream shared by {ids[x]} and {ids[y]}: "
                f"{shared[2]} identical bytes at a={shared[0]} b={shared[1]}"
            )

for field in ("machine_id", "hostname", "boot_id"):
    seen = {}
    for index, identity in enumerate(identities):
        value = identity.get(field, "")
        if not value:
            failures.append(f"{ids[index]} reports no {field}")
            continue
        if value in seen:
            failures.append(
                f"{field} {value!r} shared by {seen[value]} and {ids[index]}"
            )
        seen[value] = ids[index]

for index, identity in enumerate(identities):
    hostname = identity.get("hostname", "")
    if hostname and not (hostname.startswith("aenv-") and len(hostname) == 21):
        failures.append(f"{ids[index]} hostname {hostname!r} is not aenv-<sandbox id>")
    if identity.get("random_seed") == "present":
        failures.append(f"{ids[index]} still has /var/lib/systemd/random-seed")

for index, identity in enumerate(identities):
    try:
        guest_wall = float(identity.get("wall", "nan"))
        with open(os.path.join(work, f"host.before.{index}")) as handle:
            before = float(handle.read())
        with open(os.path.join(work, f"host.after.{index}")) as handle:
            after = float(handle.read())
    except ValueError:
        failures.append(f"{ids[index]} did not report a wall clock")
        continue
    # Compare against the host interval the guest read was taken in, so a slow
    # sibling is not reported as clock skew.
    host_mid = (before + after) / 2
    tolerance = max(1.0, (after - before))
    if abs(guest_wall - host_mid) > tolerance:
        failures.append(
            f"{ids[index]} clock is {guest_wall - host_mid:+.3f}s from the host "
            f"(host interval {after - before:.3f}s)"
        )

for index, identity in enumerate(identities):
    print(
        f"{ids[index]} machine_id={identity.get('machine_id')} "
        f"hostname={identity.get('hostname')} boot_id={identity.get('boot_id')}"
    )

if failures:
    print("\nFAIL")
    for failure in failures:
        print(f"  - {failure}")
    sys.exit(1)
print("\nPASS: siblings share no CRNG stream, identity or boot_id")
PY
