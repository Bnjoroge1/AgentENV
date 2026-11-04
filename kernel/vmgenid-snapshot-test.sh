#!/usr/bin/env bash
# Prove that snapshot-restored guests get independent CRNG streams through the
# Firecracker VMGenID device, and bound how soon after resume the reseed takes
# effect (within one sampling period).
#
# Boot a minimal busybox initramfs under Firecracker, let the guest take
# timestamped /dev/urandom samples on the serial console, pause and snapshot
# the VM, then restore the same snapshot twice. Both restored guests resume
# from identical kernel memory, so their CRNG output is identical until
# something reseeds it. A kernel with a working VMGenID path (CONFIG_ACPI +
# CONFIG_VMGENID, and a Firecracker that writes the generation ID) logs
# "crng reseeded due to virtual machine fork" on both restores and the two
# streams diverge; a kernel without that path logs nothing and the streams
# overlap until the early-boot periodic reseed happens to separate them.
#
# The test fails unless all of these hold:
#   - both restored guests printed the DONE marker (the sampler finished);
#   - both restored guests logged the VMGenID reseed marker (REQUIRE_RESEED=1,
#     the default; set REQUIRE_RESEED=0 for an intentional control run such as
#     BOOT_ARGS_EXTRA=acpi=off, where the marker must be absent);
#   - the two post-restore streams share at most 16 bytes (one sample),
#     compared offset-aware, and at most MAX_IDENTICAL identical samples;
#   - at least MIN_SAMPLES samples were compared.
#
# Reads are bracketed by CLOCK_MONOTONIC timestamps from kernel/rngprobe.c, so
# each sample can be placed before or after the kernel's reseed log line. The
# kernel log timestamp itself uses local_clock(), which can differ from the
# guest's CLOCK_MONOTONIC right after a restore, so the sample comparison is
# the authoritative bound.
#
# Needs /dev/kvm, a static busybox, curl, gzip, python3, and a C compiler that
# can link statically (CC overrides gcc). BOOT_ARGS_EXTRA appends kernel
# arguments, for example `BOOT_ARGS_EXTRA=acpi=off` for a control run on a
# kernel that has ACPI built in; pair that with REQUIRE_RESEED=0. The work
# directory (snapshot memory copies, about 1.5 GiB) is removed on exit unless
# KEEP_WORK=1. Usage:
#   kernel/vmgenid-snapshot-test.sh <vmlinux.bin> <firecracker> [outdir]
# Exit status: 0 when the restored streams diverge and the reseed is proven,
# 1 otherwise.
set -euo pipefail

abspath() {
	case $1 in
	/*) printf '%s\n' "$1" ;;
	*) printf '%s\n' "$(cd "$(dirname "$1")" && pwd)/$(basename "$1")" ;;
	esac
}

KERNEL=$(abspath "$1")
FIRECRACKER=$(abspath "$2")
OUT=$(abspath "${3:-$(mktemp -d)}")
BUSYBOX=${BUSYBOX:-$(command -v busybox)}
CC=${CC:-gcc}
HERE=$(cd "$(dirname "$0")" && pwd)
SAMPLES=${SAMPLES:-400}
SNAP_AT=${SNAP_AT:-100}
MAX_IDENTICAL=${MAX_IDENTICAL:-2}
MAX_SHARED_BYTES=${MAX_SHARED_BYTES:-16}
MIN_SAMPLES=${MIN_SAMPLES:-200}
REQUIRE_RESEED=${REQUIRE_RESEED:-1}
KEEP_WORK=${KEEP_WORK:-0}
WORK=$OUT/work
mkdir -p "$WORK"
orig_pid=
# shellcheck disable=SC2329 # invoked via trap
cleanup() {
	if [ -n "$orig_pid" ]; then
		kill "$orig_pid" 2>/dev/null || true
	fi
	if [ "$KEEP_WORK" != 1 ]; then
		rm -rf "$WORK"
	fi
}
trap cleanup EXIT

say() { printf '%s\n' "$*"; }

# Fail closed on a misspelt switch: any value other than 0 or 1 would otherwise
# make the reseed marker optional and let a VMGenID-less kernel pass.
case $REQUIRE_RESEED in
0 | 1) ;;
*)
	say "REQUIRE_RESEED must be 0 (control) or 1 (default), got '$REQUIRE_RESEED'"
	exit 2
	;;
esac

api() {
	local sock=$1 method=$2 path=$3 body=${4:-}
	if [ -n "$body" ]; then
		curl -sS --fail-with-body --unix-socket "$sock" -X "$method" \
			-H 'Content-Type: application/json' -d "$body" "http://localhost$path"
	else
		curl -sS --fail-with-body --unix-socket "$sock" -X "$method" \
			"http://localhost$path"
	fi
}
wait_sock() {
	local sock=$1
	for _ in $(seq 1 200); do
		[ -S "$sock" ] && return 0
		sleep 0.05
	done
	return 1
}

# ── initramfs ────────────────────────────────────────────────────────────────
root=$WORK/root
mkdir -p "$root"/{bin,proc,sys,dev,tmp}
cp "$BUSYBOX" "$root/bin/busybox"
# Every applet the init script calls.
for applet in sh mount umount cat echo tr dmesg poweroff ls uname readlink grep head; do
	ln -sf busybox "$root/bin/$applet"
done

# The guest has no libc, so the sampler is linked statically. Fail here with a
# fixable message rather than inside the guest.
if ! "$CC" -static -O2 -Wall -o "$root/bin/rngprobe" "$HERE/rngprobe.c"; then
	say "kernel/vmgenid-snapshot-test.sh needs a C compiler with a static libc: '$CC -static' failed."
	exit 1
fi

# The sampler prints one line per sample: index, CLOCK_MONOTONIC before and
# after a 16-byte /dev/urandom read, and the bytes. It runs until SAMPLES
# lines exist, then the init dumps the kernel log (which carries the reseed
# notice and its timestamp) and powers off. The loop survives snapshot and
# restore: the restored process continues from the same index.
cat > "$root/init" <<EOF
#!/bin/sh
mount -t proc proc /proc
mount -t sysfs sysfs /sys
mount -t devtmpfs dev /dev
echo "VMGENID INFO release=\$(uname -r)"
echo "VMGENID INFO acpi=\$(ls /sys/bus/acpi/devices 2>/dev/null | tr '\n' ' ')"
echo "VMGENID INFO ged_driver=\$(readlink /sys/bus/acpi/devices/ACPI0013:00/driver 2>/dev/null)"
echo "VMGENID INFO platform=\$(ls /sys/bus/platform/devices 2>/dev/null | tr '\n' ' ')"
echo "VMGENID INFO vmgenid_driver=\$(ls /sys/bus/platform/drivers/vmgenid 2>/dev/null | tr '\n' ' ')"
echo "VMGENID INFO acpi_tables=\$(ls /sys/firmware/acpi/tables 2>/dev/null | tr '\n' ' ')"
/bin/rngprobe $SAMPLES
echo "VMGENID INFO dmesg_begin"
dmesg | grep -iE 'random|vmgenid|ACPI: (RSDP|MADT|XSDT|DSDT)' | head -20
echo "VMGENID INFO dmesg_end"
echo DONE
poweroff -f
EOF
chmod +x "$root/init"
(cd "$root" && find . -print0 | "$BUSYBOX" cpio --null -o -H newc 2>/dev/null) | gzip -1 > "$WORK/initramfs.cpio.gz"

boot_args="console=ttyS0 reboot=k panic=1 pci=off rdinit=/init${BOOT_ARGS_EXTRA:+ $BOOT_ARGS_EXTRA}"

# ── boot, sample, snapshot ───────────────────────────────────────────────────
orig_sock=$WORK/orig.sock
orig_log=$WORK/orig.log
"$FIRECRACKER" --api-sock "$orig_sock" > "$orig_log" 2>&1 &
orig_pid=$!
wait_sock "$orig_sock" || { say "firecracker did not create its API socket"; exit 1; }
api "$orig_sock" PUT /boot-source "{\"kernel_image_path\":\"$KERNEL\",\"initrd_path\":\"$WORK/initramfs.cpio.gz\",\"boot_args\":\"$boot_args\"}" >/dev/null
api "$orig_sock" PUT /machine-config '{"vcpu_count":2,"mem_size_mib":512}' >/dev/null
api "$orig_sock" PUT /actions '{"action_type":"InstanceStart"}' >/dev/null

say "waiting for sample $SNAP_AT"
for _ in $(seq 1 1200); do
	grep -q "^S $SNAP_AT " "$orig_log" 2>/dev/null && break
	sleep 0.05
done
if ! grep -q "^S $SNAP_AT " "$orig_log"; then
	say "guest never reached sample $SNAP_AT; log tail:"
	tail -20 "$orig_log"
	exit 1
fi
api "$orig_sock" PATCH /vm '{"state":"Paused"}' >/dev/null
api "$orig_sock" PUT /snapshot/create \
	"{\"snapshot_type\":\"Full\",\"snapshot_path\":\"$WORK/snap.vmstate\",\"mem_file_path\":\"$WORK/snap.mem\"}" >/dev/null
kill "$orig_pid" 2>/dev/null || true
wait "$orig_pid" 2>/dev/null || true
orig_pid=

# ── restore twice ───────────────────────────────────────────────────────────
for n in 1 2; do
	cp "$WORK/snap.mem" "$WORK/snap$n.mem"
	cp "$WORK/snap.vmstate" "$WORK/snap$n.vmstate"
	sock=$WORK/restore$n.sock
	log=$WORK/restore$n.log
	"$FIRECRACKER" --api-sock "$sock" > "$log" 2>&1 &
	pid=$!
	wait_sock "$sock" || { say "restore $n: no API socket"; exit 1; }
	api "$sock" PUT /snapshot/load \
		"{\"snapshot_path\":\"$WORK/snap$n.vmstate\",\"mem_backend\":{\"backend_path\":\"$WORK/snap$n.mem\",\"backend_type\":\"File\"},\"enable_diff_snapshots\":false,\"resume_vm\":true}" >/dev/null
	for _ in $(seq 1 800); do
		grep -q '^DONE' "$log" 2>/dev/null && break
		sleep 0.05
	done
	kill "$pid" 2>/dev/null || true
	wait "$pid" 2>/dev/null || true
done

# ── required guest evidence ─────────────────────────────────────────────────
say ""
say "== guest view =="
grep -ah 'VMGENID INFO\|crng reseeded' "$orig_log" "$WORK"/restore*.log | sort -u
say ""
failed=0
for n in 1 2; do
	log=$WORK/restore$n.log
	grep -q '^DONE' "$log" || { say "restore$n: missing DONE marker (sampler did not finish)"; failed=1; }
done
if [ "$REQUIRE_RESEED" = 1 ]; then
	for n in 1 2; do
		grep -q 'crng reseeded due to virtual machine fork' "$WORK/restore$n.log" ||
			{ say "restore$n: missing 'crng reseeded due to virtual machine fork' (VMGenID did not reseed)"; failed=1; }
	done
else
	# Control run: the point is that this kernel cannot reseed, so a marker
	# here means the test or the build is wrong.
	for n in 1 2; do
		if grep -q 'crng reseeded due to virtual machine fork' "$WORK/restore$n.log"; then
			say "restore$n: unexpected reseed marker in a control run"
			failed=1
		fi
	done
	say "REQUIRE_RESEED=0: control run; the reseed marker must be absent"
fi
# ── compare ─────────────────────────────────────────────────────────────────
# Run the comparison even when a required marker is missing, so a failing run
# still reports whether the streams overlapped.
cmp_rc=0
python3 - "$orig_log" "$WORK/restore1.log" "$WORK/restore2.log" \
	"$MAX_IDENTICAL" "$MAX_SHARED_BYTES" "$MIN_SAMPLES" <<'PY' || cmp_rc=$?
import re
import sys

orig_path, r1_path, r2_path = sys.argv[1], sys.argv[2], sys.argv[3]
max_identical, max_shared, min_samples = (int(v) for v in sys.argv[4:7])
sample_re = re.compile(r"^S (\d+) (\d+\.\d+) (\d+\.\d+) ([0-9a-f]{32})")


def parse(path):
    samples = {}
    with open(path, errors="replace") as fh:
        for line in fh:
            m = sample_re.match(line)
            if m:
                samples[int(m.group(1))] = (float(m.group(2)), float(m.group(3)), m.group(4))
    return samples


orig = parse(orig_path)
r1 = parse(r1_path)
r2 = parse(r2_path)
if not orig:
    sys.exit("no samples in the original guest log")
last = max(orig)
last_read_end = orig[last][1]
new1 = {i: v for i, v in r1.items() if i > last}
new2 = {i: v for i, v in r2.items() if i > last}
print(f"pre-snapshot samples: {len(orig)} (last index {last}, last read ended at {last_read_end:.6f}s)")
print(f"post-restore samples: restore1={len(new1)} restore2={len(new2)}")

common = sorted(set(new1) & set(new2))
if len(common) < min_samples:
    print(f"RESULT: FAIL (only {len(common)} post-restore samples in common, need {min_samples})")
    sys.exit(1)
first = common[0]
print(
    f"first post-restore sample: index {first}, read "
    f"[{new1[first][0]:.6f}, {new1[first][1]:.6f}]s, "
    f"{'differs' if new1[first][2] != new2[first][2] else 'identical'} across restores"
)
identical = 0
first_diff = None
for i in common:
    if new1[i][2] == new2[i][2]:
        identical += 1
    elif first_diff is None:
        first_diff = i


# Byte-level, offset-aware overlap: a shared CRNG stream can start at a
# different byte offset in the two guests, so compare 8-byte probes anywhere.
def shared_run(a, b):
    best, where = 0, None
    for off in range(len(a)):
        probe = a[off:off + 8]
        pos = b.find(probe)
        if pos < 0:
            continue
        run = 8
        while off + run < len(a) and pos + run < len(b) and a[off + run] == b[pos + run]:
            run += 1
        if run > best:
            best, where = run, (off, pos)
    return best, where


A = b"".join(bytes.fromhex(new1[i][2]) for i in common)
B = b"".join(bytes.fromhex(new2[i][2]) for i in common)
run, where = shared_run(A, B)
print(f"identical post-restore samples: {identical} of {len(common)}")
print(f"first divergent sample index: {first_diff if first_diff is not None else 'none'}")
print(f"bytes compared per stream: {len(A)}")
print(f"longest shared byte run (offset-aware): {run}" + (f" at {where}" if where else ""))

ok = run <= max_shared and identical <= max_identical
print("RESULT:", "PASS (restored siblings diverge)" if ok else "FAIL (restored siblings share the CRNG stream)")
sys.exit(0 if ok else 1)
PY

if [ "$REQUIRE_RESEED" = 0 ] && [ "$cmp_rc" = 0 ]; then
	say "control run diverged: expected the shared CRNG stream with VMGenID disabled; investigate before trusting a passing candidate run"
	failed=1
fi
if [ "$failed" != 0 ]; then
	say "RESULT: FAIL (missing required guest evidence)"
	exit 1
fi
exit "$cmp_rc"
