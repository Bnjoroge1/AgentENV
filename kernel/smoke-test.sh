#!/usr/bin/env bash
# Boot a guest kernel under Firecracker with a busybox initramfs and check the
# GitHub-runner parity features. Every option in FRAGMENT (default
# configs/preloop-x86_64-6.18.fragment) must be in the booted kernel's
# /proc/config.gz, and the new features must work. Needs /dev/kvm access, a
# static busybox, gzip, mkfs.{minix,vfat,exfat,btrfs}, and a C compiler that can
# link statically (CC overrides gcc) for kernel/bpfprobe.c. Exits non-zero when
# any required check fails.
#
# Usage: kernel/smoke-test.sh <vmlinux.bin> <firecracker binary>
set -euo pipefail

KERNEL=$(realpath "$1")
FIRECRACKER=$(realpath "$2")
BUSYBOX=${BUSYBOX:-$(command -v busybox)}
CC=${CC:-gcc}
HERE=$(cd "$(dirname "$0")" && pwd)
FRAGMENT=${FRAGMENT:-$HERE/configs/preloop-x86_64-6.18.fragment}
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

# The guest has no libc, so the probe is linked statically. Fail here with a
# fixable message rather than inside the guest with a missing binary.
if ! printf 'int main(void) { return 0; }\n' |
	"$CC" -static -x c -o "$WORK/static-check" - > "$WORK/static-check.log" 2>&1; then
	cat "$WORK/static-check.log" >&2
	echo "kernel/smoke-test.sh needs a C compiler with a static libc: '$CC -static' failed. Install libc6-dev (or musl-tools and CC=musl-gcc)." >&2
	exit 1
fi
if ! "$CC" -static -O2 -Wall -o "$WORK/bpfprobe" "$HERE/bpfprobe.c"; then
	echo "failed to build $HERE/bpfprobe.c with '$CC -static'" >&2
	exit 1
fi

root=$WORK/root
mkdir -p "$root"/{bin,proc,sys,dev,tmp,img,mnt,etc}
cp "$BUSYBOX" "$root/bin/busybox"
cp "$WORK/bpfprobe" "$root/bin/bpfprobe"
for applet in sh mount umount uname cat echo mkdir grep sysctl unshare su id reboot zcat; do
	ln -s busybox "$root/bin/$applet"
done
printf 'root:x:0:0::/root:/bin/sh\nrunner:x:1001:1001::/tmp:/bin/sh\n' > "$root/etc/passwd"
printf 'root:x:0:\nrunner:x:1001:\n' > "$root/etc/group"
cp "$FRAGMENT" "$root/etc/parity.fragment"
cat > "$root/bin/fragment-check" <<'EOF'
#!/bin/sh
# Lists each fragment option the running kernel lacks. IKCONFIG_PROC exposes its .config.
zcat /proc/config.gz > /tmp/running.config || exit 1
missing=0
while IFS= read -r line; do
	case $line in
	CONFIG_*=* | "# CONFIG_"*" is not set")
		grep -qxF "$line" /tmp/running.config || { echo "missing: $line"; missing=$((missing + 1)); } ;;
	esac
done < /etc/parity.fragment
echo "fragment options missing from the running kernel: $missing"
[ "$missing" -eq 0 ]
EOF
chmod +x "$root/bin/fragment-check"
for fs in minix vfat exfat btrfs; do truncate -s 128M "$root/img/$fs.img"; done
mkfs.minix "$root/img/minix.img" > /dev/null
mkfs.vfat "$root/img/vfat.img" > /dev/null
mkfs.exfat "$root/img/exfat.img" > /dev/null
mkfs.btrfs -q "$root/img/btrfs.img" > /dev/null

knob=/proc/sys/kernel/apparmor_restrict_unprivileged_userns
cat > "$root/init" <<EOF
#!/bin/sh
mount -t proc proc /proc; mount -t sysfs sysfs /sys
mount -t devtmpfs dev /dev; mount -t tmpfs tmp /tmp
mount -t securityfs securityfs /sys/kernel/security
mount -t tracefs tracefs /sys/kernel/tracing
mount -t bpf bpf /sys/fs/bpf
check() { if eval "\$2" > /tmp/out 2>&1; then echo "SMOKE PASS \$1"; else echo "SMOKE FAIL \$1: \$(cat /tmp/out)"; fi; }
# bpfprobe prints one line per capability; keep each line visible in the CI log
# under the check it belongs to instead of collapsing them into one message.
check_probe() { if /bin/bpfprobe "\$2" > /tmp/out 2>&1; then echo "SMOKE PASS \$1"; else echo "SMOKE FAIL \$1"; while IFS= read -r line; do echo "SMOKE DETAIL \$1: \$line"; done < /tmp/out; fi; }
echo "SMOKE INFO release=\$(uname -r) lsm=\$(cat /sys/kernel/security/lsm)"
check userns_knob_default_0 'test "\$(cat $knob)" = 0'
check userns_knob_accepts_1 'echo 1 > $knob && test "\$(cat $knob)" = 1'
check userns_knob_prettier  'echo 0 > $knob && test "\$(sysctl -n kernel.apparmor_restrict_unprivileged_userns)" = 0'
check userns_knob_rejects_2 '! sh -c "echo 2 > $knob" && test "\$(cat $knob)" = 0'
check yama_ptrace_scope_1   'test "\$(cat /proc/sys/kernel/yama/ptrace_scope)" = 1'
check unprivileged_userns   'test "\$(su runner -c "unshare -U -r id -u")" = 0'
for fs in minix vfat exfat btrfs; do
	check "loop_mount_\$fs" "mkdir -p /mnt/\$fs && mount -o loop -t \$fs /img/\$fs.img /mnt/\$fs && echo hi > /mnt/\$fs/f && test \"\\\$(cat /mnt/\$fs/f)\" = hi && umount /mnt/\$fs"
done
for fs in ntfs3 udf erofs f2fs hfs hfsplus jfs nilfs2 zonefs 9p nfsd overlay fuse; do
	check "registered_\$fs" "grep -qw \$fs /proc/filesystems"
done
for fs in affs bfs omfs qnx4 qnx6 ufs cramfs romfs ntfs adfs befs efs hpfs vxfs ecryptfs; do
	check "registered_\$fs" "grep -qw \$fs /proc/filesystems"
done
# ss -x / -0 / -f netlink need the sock_diag modules built in; IKCONFIG_PROC
# exposes the config, so check the options rather than an unrelated proc file.
check sock_diag_built 'test "\$(zcat /proc/config.gz | grep -cxE "CONFIG_(UNIX|PACKET|NETLINK)_DIAG=y")" = 3'
check fragment_options_built 'fragment-check'
# preloop-instrument loads kprobe/tracepoint/raw_tracepoint programs. BPF_EVENTS
# registers those program types, and it is unreachable without FTRACE; tracefs
# and the sched tracepoints need TRACING/TRACEPOINTS/EVENT_TRACING. Each check
# is separate so a failure names the layer that regressed.
check_probe ebpf_maps maps
check_probe ebpf_prog_types prog-types
check_probe ebpf_raw_tp_attach raw-tp
check_probe ebpf_sched_fork_tracepoint tracepoint
check_probe ebpf_block_rq_issue_tracepoint block-tp
check pfkey_registered 'test -e /proc/net/pfkey'
check tcp_cong_dctcp_listed 'grep -qw dctcp /proc/sys/net/ipv4/tcp_available_congestion_control'
check sctp_proc_dir 'test -d /proc/net/sctp'
check mpls_sysctl_present 'test -e /proc/sys/net/mpls/platform_labels'
check aesni_crypto_driver 'grep -q aesni /proc/crypto'
check nls_codepage_850_mount 'mkdir -p /mnt/cp850 && mount -o loop,codepage=850,iocharset=utf8 -t vfat /img/vfat.img /mnt/cp850 && umount /mnt/cp850'
echo "SMOKE INFO damon_reclaim=\$(cat /sys/module/damon_reclaim/parameters/enabled)"
echo "SMOKE INFO uptime_s=\$(cut -d' ' -f1 /proc/uptime)"
reboot -f
EOF
chmod +x "$root/init"
(cd "$root" && find . -print0 | "$BUSYBOX" cpio --null -o -H newc 2> /dev/null) | gzip -1 > "$WORK/initramfs.cpio.gz"

cat > "$WORK/vm.json" <<EOF
{
  "boot-source": {
    "kernel_image_path": "$KERNEL",
    "initrd_path": "$WORK/initramfs.cpio.gz",
    "boot_args": "console=ttyS0 reboot=k panic=1 pci=off rdinit=/init damon_reclaim.enabled=Y"
  },
  "drives": [],
  "machine-config": { "vcpu_count": 2, "mem_size_mib": 2048 }
}
EOF
timeout 120 "$FIRECRACKER" --no-api --config-file "$WORK/vm.json" --api-sock "$WORK/fc.sock" > "$WORK/boot.log" 2>&1 || true
grep -a 'SMOKE ' "$WORK/boot.log" | tr -d '\r'
grep -aq 'SMOKE PASS' "$WORK/boot.log" || { echo "guest produced no results; boot log:" >&2; tail -30 "$WORK/boot.log" >&2; exit 1; }
! grep -aq 'SMOKE FAIL' "$WORK/boot.log"
