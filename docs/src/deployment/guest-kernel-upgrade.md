# Guest Kernel

Each sandbox boots a Firecracker microVM with the kernel that setup places on the host. This page covers where that kernel comes from, how this fork's kernel differs from the GitHub-hosted runner kernel, how to build it, and how to rebuild and republish the golden snapshot so that new sandboxes boot a new kernel.

The supported guest kernel is the latest preloop release, `6.18.0-preloop3`. There is no older kernel line to maintain.

> [!WARNING]
> A kernel change applies to new cold boots. Snapshots and paused sandboxes restore the kernel that was running when they were captured, and they keep working with it (Firecracker semantics; see [Why a cold boot is required](#why-a-cold-boot-is-required)). A kernel bump means new bakes; keep the previous kernel image, Firecracker binary, and golden until the new ones pass the [Verification checklist](#verification-checklist) and the gates in [Deploying preloop3](#deploying-preloop3).

## What the guest kernel is

### Where it comes from

Setup provides one uncompressed `vmlinux.bin` per kernel version. The packaged default is the `[kernel.kvm]` entry in `config/deps_manifest.toml`. PVM mode uses `[kernel.pvm]` instead (see [PVM Deployment](./pvm.md)).

```toml
[kernel.kvm]
version = "6.18.0-preloop3"
url = "https://github.com/preloopdev/firecracker/releases/download/aenv-deps/{version}-{arch}"
sha256 = { x86_64 = "0aa2ab126ff10798804f49fa7a1b8437351bcb14a03fe15bae9dc718686547f7" }
```

Setup resolves the file in this order:

1. `[kernel] image_path`, if set. Setup skips the download and requires a readable, non-empty regular file.
2. `<deps_path>/kernel/<version>/vmlinux.bin`, where `<version>` is `[kernel] version` when set and the manifest version otherwise.
3. Setup downloads from the `url` template only when that path is missing or empty. A non-empty file already in place is used as is.

The supported install is `<deps_path>/kernel/6.18.0-preloop3/vmlinux.bin`. The manifest pins the sha256 of the build the vsock end-to-end suite ran on, and setup downloads that file from the `aenv-deps` release of `preloopdev/firecracker` (asset `6.18.0-preloop3-x86_64`), refusing any other bytes. A kernel build embeds its build time, so a rebuild hashes differently: upload the file the pin names and change the pin together with the file. A host that already holds a non-empty file at the install path uses it without checking the hash, and the golden build's hash in `.github/kernel-baselines.json` is a reference, not an enforced pin. `deps_path` defaults to `$AENV_HOME/deps`, and `AENV_DEPS_PATH` overrides it. See the [`[kernel]` reference](../configuration/reference.md#kernel) and the [environment variables](../configuration/env-vars.md). Each sandbox passes this path to Firecracker as its boot source, and sandbox creation fails if the file is missing (`src/cfg.rs` `resolved_kernel_image_path`, `src/setup/deps.rs` `ensure_kernel`, `src/sandbox/firecracker/config.rs`).

The runtime is paired with the kernel. Fresh installs download the published `v1.17.0-preloop.1` runtime pinned in `[firecracker.kvm]`, the build the vsock end-to-end suite ran on. Hosts whose goldens were captured on the locally built `1.16.1-preloop1` (executable sha256 `b05c688ecb547dde3514df01e5d9193fc7248d521f0a01d215da2e35c62ec766`) keep it with `[firecracker] binary_path`, `runtime_id`, and a matching `[firecracker.runtimes."1.16.1-preloop1"]` entry (see D5). `preloopdev/firecracker` publishes no release artifact for that build, so the manifest does not carry it.

### Why the rootfs's own kernel is never booted

A sandbox's root filesystem is an OCI image. A rootfs copied from the GitHub-hosted runner image contains `linux-azure` 6.17 packages and `/lib/modules/6.17.0-1020-azure`. AgentENV never boots them: no code under `src/` extracts a kernel from a rootfs, so the boot source is always the host's `vmlinux.bin`. As a result:

- Kernel packages and modules inside an image do not affect the running kernel. A module loads only when its version matches the running kernel, and the runner's modules are for a different kernel.
- Anything a workload needs from the kernel must be built in (`=y`). The parity delta below does that.
- `uname -r` reports the build's version string, including its local version suffix.

## Parity with GitHub-hosted runners

The target is the `linux-azure 6.17.0-1020.20~24.04.1` kernel from the `ubuntu-24.04` runner image `20260720.247.2`. Its config enables AppArmor, Yama, and Landlock, builds MINIX as a module (`CONFIG_MINIX_FS=m`), and sets `CONFIG_LSM="landlock,lockdown,yama,integrity,apparmor"`.

### Build inputs

These files live under `kernel/`:

| Path | Role |
|---|---|
| `kernel/configs/preloop-x86_64-6.18.0.defconfig` | `make savedefconfig` output of the 6.18 config (`CONFIG_LOCALVERSION="-preloop3"`), written by `merge-series.sh`. `merge-series.sh` checks the full `.config` it generates against the committed `preloop-x86_64-6.18.0-preloop3.config`, ignoring the toolchain-version lines, and checks the defconfig too. |
| `kernel/configs/preloop-x86_64-6.18.0-preloop3.config` | Full `.config` of the supported build. The record of what ships. Not a `build.sh` input. |
| `kernel/configs/preloop-x86_64-6.18.fragment` | Parity delta: tiers 1–4 (the runner-parity options, see [What the parity delta changes](#what-the-parity-delta-changes)), tier 5 (nested-AgentENV host role and ACPI-native discovery), tier 6 (legacy iptables/ebtables), tier 7 (BTF and BPF), and tier 8 (ACPI + VMGenID). `merge-series.sh` and `build.sh` check every line against the final `.config`; the defconfig must already carry these values. |
| `kernel/configs/preloop-nestedvirt-x86_64-6.18.baseconfig` | Nestedvirt base profile for 6.18, run through `olddefconfig` on 6.18, with `CONFIG_LOCALVERSION="-agentenv-nestedvirt"`. No Firecracker release up to v1.17.0 ships a nestedvirt 6.18 config, and v1.17.0's `microvm-kernel-ci-x86_64-6.18.config` differs from it in 772 lines (it is built for Amazon's `6.18.39-…microvm` kernel). `merge-series.sh` merges it. |
| `kernel/configs/preloop-base-x86_64.fragment` | Base settings carried into the 6.18 port: nested KVM, netfilter/nftables, bridge, device-mapper, btrfs, DAMON reclaim/LRU sort, virtio-fs/vsock, and others. A few pre-6.18 symbols have since been renamed or removed; `merge-series.sh` reports the count and the defconfig records the outcome. |
| `kernel/patches/6.18/0001-apparmor-restrict-unprivileged-userns-sysctl-shim.patch` | Adds the opt-in `CONFIG_USERNS_APPARMOR_SYSCTL_COMPAT` option and `kernel/userns_apparmor_compat.c`, the sysctl shim. `register_sysctl_init` iterates the table by size on 6.18, so the table is `const` and carries no empty sentinel entry. |
| `kernel/merge-series.sh` | The recorded port recipe and 6.18 build entry point. Merges the nestedvirt base profile with the fragments, checks the requested options, writes and verifies the full `.config` and defconfig against the committed records (toolchain lines ignored), and with `--build` builds and checks the artifacts. |
| `kernel/build.sh` | Builds a kernel from the committed defconfig. Takes one argument, a full version (default `6.18.0`); resolves the initial-release tarball (`linux-6.18.tar.xz`), applies `kernel/patches/<series>/*.patch`, runs `olddefconfig`, checks every fragment line against the final `.config`, builds `vmlinux`, and writes `vmlinux.bin`/`vmlinux.bin.sha256` plus `modules.builtin` and `modules.builtin.modinfo`. See [Built-in features](#built-in-features-and-modulesbuiltin). |
| `kernel/smoke-test.sh` | Boots a built kernel under a Firecracker binary with a busybox initramfs. Every line of the fragment must be in the booted kernel's `/proc/config.gz`, and the checks in the [verification checklist](#verification-checklist) must pass, including the eBPF load and tracefs-attach checks run by `kernel/bpfprobe.c` (built statically from source). `FRAGMENT` overrides the fragment that is checked (default `configs/preloop-x86_64-6.18.fragment`). |
| `kernel/vmgenid-snapshot-test.sh` and `kernel/rngprobe.c` | Snapshot/restore test for the VMGenID reseed: restores one snapshot twice and compares the post-restore `/dev/urandom` streams. See [VMGenID and clone reseeding](#vmgenid-and-clone-reseeding). |

Build prerequisites are `curl`, `xz`, `gcc`, `make`, `flex`, `bison`, `bc`, `libelf-dev`, `libssl-dev`, and `pahole` 1.22 or newer. Both scripts pass `HOSTCFLAGS=-Wno-error=discarded-qualifiers` because GCC 15 rejects the const discard in the libbpf bundled with `resolve_btfids`. `vmlinux.bin` is written with `objcopy --strip-debug`, which keeps `.BTF`; both scripts fail if the result has no `.BTF` section. Smoke-testing also needs a C compiler that can link statically (`gcc -static`; set `CC` to use another one), because `kernel/bpfprobe.c` is copied into the guest initramfs.

The defconfig and fragment in this repository are the record of what is built. `CONFIG_IKCONFIG` and `CONFIG_IKCONFIG_PROC` are enabled, so a booted build exposes its own `.config` at `/proc/config.gz`. Do not treat any other file as the upstream baseline.

### Reference build

The supported artifact:

- Kernel release: `6.18.0-preloop3`.
- `vmlinux.bin`: 68,093,512 bytes, sha256 `a9317f5d4d1679dc521f7b48f6fe38753766b775fc992bd2a0c836698fe0d868`.
- Toolchain: GCC 15.2.0-16ubuntu1, binutils 2.46, pahole 1.31, x86_64.
- Source: the kernel.org `linux-6.18.tar.xz`, sha256 `9106a4605da9e31ff17659d958782b815f9591ab308d03b0ee21aad6c7dced4b`, which matches kernel.org's `sha256sums.asc`.
- Build: `kernel/merge-series.sh --build 6.18.0` (or `kernel/build.sh 6.18.0` against the committed defconfig). The kernel embeds its build time, so the hash identifies this build rather than a reproducible artifact; the source, defconfig and `.config` record are the reproducibility contract.

### Boot time

Measured on cpane with Firecracker v1.16.1-preloop1, 2 vCPUs, 512 MiB, two virtio disks, and the same probe initramfs for the previous and current kernels. Ten pairs of boots, alternate kernel per pair on a shared host; "guest uptime" is the guest's `/proc/uptime` at the first userspace marker; "host wall" is the time from spawning Firecracker to that marker appearing on the serial console. With ten samples the p99 is the sample maximum.

| Kernel | guest uptime p50 | guest uptime p99 | host wall p50 | host wall p99 |
|---|---|---|---|---|
| 6.18.0-preloop2 (previous, ACPI off) | 0.43 s | 0.43 s | 0.559 s | 0.585 s |
| 6.18.0-preloop3 (supported, ACPI on) | 0.43 s | 0.45 s | 0.572 s | 0.587 s |

The supported build passes the same two-CPU, two-virtio-device probe: 2 CPUs, 2 `/sys/bus/virtio/devices`, `/dev/vda` and `/dev/vdb`, exactly one `ttyS0` in `/sys/class/tty`, exactly one `serial8250: ttyS0 at I/O 0x3f8` line, and no `virtio_mmio` region conflicts or `MPTABLE`/`APIC` errors. Discovery uses the MADT (`ACPI: Using ACPI (MADT) for SMP configuration information`) and the DSDT `LNRO0005` entries; the ACPI device list is `ACPI0013:00 AMZNC10C:00 LNRO0005:00 LNRO0005:01 LNXSYBUS:00 LNXSYBUS:01 LNXSYSTM:00 PNP0303:00 PNP0501:00 VMGENCTR:00`.

### What the parity delta changes

| Tier | Options | Why |
|---|---|---|
| 1, evidence | `kernel.apparmor_restrict_unprivileged_userns` sysctl (shim); `CONFIG_MINIX_FS=y` | The runner's `/etc/sysctl.d/10-apparmor.conf` sets the sysctl to 1, and this kernel lacks it. A `uv` CI workflow (`test.yml`) loop-mounts a MINIX image. linux-azure builds MINIX as a module, and this guest has no matching module tree, so it is built in. |
| 2 | `CONFIG_SECURITY_YAMA=y` | The runner's `/etc/sysctl.d/10-ptrace.conf` sets `kernel.yama.ptrace_scope=1`. |
| 3, insurance | FAT, VFAT, and MSDOS with NLS 437, ISO8859-1, UTF8, and ASCII; EXFAT, NTFS3, UDF, EROFS, F2FS, HFS, HFSPLUS, JFS, NILFS2, and ZONEFS; UNIX_DIAG, PACKET_DIAG, and NETLINK_DIAG; CRYPTO_USER_API_HASH, AEAD, and RNG; SECURITY_LANDLOCK and SECURITY_SAFESETID; INPUT_UINPUT; NFSD; NET_9P and 9P_FS; BLK_DEV_RAM | Not evidence-based. Built in so they work without a matching module tree. |
| 4, CI parity | 210 options, each listed with its reason in [Guest Kernel Parity Candidates](guest-kernel-parity-candidates.md): the NLS tables and legacy filesystems, the crypto and IPsec options, and the networking/tc/SCTP/congestion-control options. | linux-azure builds many of these as modules and the runner loads them on demand; this guest has no module tree, so they are built in. |
| 5 | `BLK_DEV_UBLK=y`, `MODULES=y`, `VIRTIO_MMIO=y`; `X86_MPPARSE` and `VIRTIO_MMIO_CMDLINE_DEVICES` off | The CI guest is an AgentENV host (ublk needs Linux 6.4/6.5 or later). With ACPI on, CPUs and interrupts come from the MADT and virtio-MMIO devices from the DSDT `LNRO0005` entries; Firecracker's own ACPI-enabled CI configs turn both duplicate discovery paths off. |
| 6 | legacy iptables/ebtables tables | Docker, iptables-legacy tooling, and ebtables behave as on the runner images. |
| 7 | BTF, BPF, ftrace, tracepoints, kprobes, uprobes, perf events | build.sh requires `.BTF` for CO-RE tooling; the runner kernels ship BTF. |
| 8 | `CONFIG_ACPI=y`, `CONFIG_VMGENID=y`; VMClock off | Makes Firecracker's VMGenID device reachable so snapshot restores reseed the CRNG. See [VMGenID and clone reseeding](#vmgenid-and-clone-reseeding). |

Building an LSM is not enough. An LSM takes effect only when it is built in and named in `CONFIG_LSM`, the boot-time order list. The fragment sets:

```text
CONFIG_LSM="landlock,lockdown,yama,integrity,apparmor,bpf"
```

Without `yama` and `landlock` in that list, `SECURITY_YAMA` and `SECURITY_LANDLOCK` are inert. `SECURITY_SAFESETID` is built but not listed, so it is inert too. The kernel skips listed names that are not built in (`security/security.c`). The `apparmor` entry has no effect in these builds, because the shim requires `SECURITY_APPARMOR` to be off. The list is linux-azure's list plus `bpf`. In the guest, `/sys/kernel/security/lsm` reads `capability,landlock,yama,bpf`, so `apparmor`, `lockdown`, and `integrity` are not active.

#### The sysctl shim

`kernel.apparmor_restrict_unprivileged_userns` comes from an Ubuntu patch. Mainline 6.18 does not define it: `security/apparmor/lsm.c` defines `unprivileged_userns_apparmor_policy` instead, and enabling AppArmor on a mainline-based kernel does not create the Ubuntu knob. The runner image sets the knob to 1 at boot, so the guest needs the knob to exist. The shim provides it:

- `CONFIG_USERNS_APPARMOR_SYSCTL_COMPAT` is opt-in. It depends on `USER_NS && SYSCTL && !SECURITY_APPARMOR`.
- `kernel/userns_apparmor_compat.c` registers the knob with `register_sysctl_init("kernel", …)` from a `late_initcall`.
- The knob accepts 0 and 1 and enforces nothing. Its default is 0, because user namespaces are unrestricted without AppArmor.

### Verifying the option set

Kconfig does not error when a requested option's dependencies are unmet. The option is simply absent or unset in the final `.config`. `merge-series.sh` and `build.sh` check every line of the series fragment against the final `.config`, and the merge script also checks the full `.config` and defconfig against the committed records. Kconfig auto-enables dependencies the fragment does not list (for example `CRYPTO_SIMD`, `CRYPTO_SM3`, `NETPOLL`, `NET_POLL_CONTROLLER`, `PNFS_FLEXFILE_LAYOUT`, `XZ_DEC_MICROLZMA`); those are expected and do not appear in the fragment.

### Built-in features and modules.builtin

Each option in the fragment is `=y`, so its feature is compiled into the kernel. The runner rootfs ships modules only for linux-azure, and the guest cannot load those. Two files tell the guest's `modprobe` which features are built in:

- `modules.builtin` lists every tristate feature that is compiled in, by module path (for example `kernel/drivers/block/ublk_drv.ko`).
- `modules.builtin.modinfo` holds the module information of each built-in module: license, alias, and parameter names and types.

Kbuild writes both while it links `vmlinux`, and `build.sh`/`merge-series.sh --build` copy them next to `vmlinux.bin`. They must come from the same build as the kernel that boots. A file from another build is wrong even when the names match.

Without these files, `modprobe ublk_drv` fails with "Module ublk_drv not found" even though the code is built in. With them installed at `/lib/modules/<release>/` and `depmod -a <release>` run in the guest, `modprobe` of a built-in name exits 0 and does nothing, and an unknown name still fails. This was observed on a golden clone (kmod 31): `modprobe ublk_drv`, `overlay`, `tun`, and `fuse` exited 0 once the files were installed and `depmod` had run. `depmod` warns `could not open modules.builtin.modinfo` when that file is absent.

Installing the files into a golden rootfs is a separate step. This repository's build does not change any rootfs.

### Module parameters on built-in features

`modprobe` cannot pass parameters to a built-in module. On a golden clone, `modprobe nbd nbds_max=64` exited 0, but `/sys/module/nbd/parameters/nbds_max` stayed at 16. A built-in module reads its parameters from the kernel command line at boot, as `<module>.<parameter>=<value>`. The e2b benchmark workflow bootstraps nbd with `sudo modprobe nbd nbds_max=64`, so the same value needs the boot argument `nbd.nbds_max=64`. `nbds_max` is `0444` in `drivers/block/nbd.c`, so it cannot change at runtime.

The boot arguments come from `[firecracker] boot_args`, which replaces the whole command line, and from per-sandbox `extraBootArgs` on cold starts, which are kept only when they start with an entry of `[firecracker] allowed_extra_boot_args_prefixes` (see the [`[firecracker]` reference](../configuration/reference.md#firecracker)). Snapshot restore does not read the command line again. A clone restored from a golden therefore keeps the command line the golden was booted with [INFERENCE from Firecracker snapshot semantics, the same rule as the kernel above; not tested]. The argument has to be present when the golden is cold-booted.

## VMGenID and clone reseeding

A Firecracker snapshot stores guest memory, including the kernel's CRNG state. Two siblings restored from one snapshot therefore start from the same random stream, and a guest that consumes randomness (TLS keys, session tokens, SSH host key generation) can repeat another clone's values until the kernel accumulates fresh entropy. Firecracker's VMGenID device exists for this case: it keeps a 128-bit generation ID in guest memory, writes a new random value on every restore, and raises an interrupt through its ACPI GED device (`ACPI0013`). The guest's `drivers/virt/vmgenid.c` receives the notification and calls `add_vmfork_randomness()`, which force-reseeds the CRNG and prints `crng reseeded due to virtual machine fork`.

The previous 6.18 build (`6.18.0-preloop2`) could not use it: it was built with `# CONFIG_ACPI is not set`, and on 6.18 `CONFIG_VMGENID=y` is present but its ACPI probe path is compiled out without `CONFIG_ACPI`, while the platform device itself is created by the ACPI scan. The device was never probed, so the generation ID changed in guest memory and nothing consumed it. Firecracker 1.16.1 already provides the ACPI tables (`VMGENCTR`, `ACPI0013` with `_EVT`, and `VCLK`), so the fix is a guest-kernel configuration change, not a device-model change.

Tier 8 of `preloop-x86_64-6.18.fragment` enables `CONFIG_ACPI` and pins `CONFIG_VMGENID=y`. No `virtio-rng` device is attached or needed: the generation ID is the only new entropy source, and it travels through the existing ACPI path. The boot arguments (`DEFAULT_BOOT_ARGS` in `src/sandbox/firecracker/config.rs`) pass `pci=off` but not `acpi=off`; Firecracker passes the ACPI RSDP address in the boot parameters, so `pci=off` does not disable ACPI discovery. The ACPI delta stays minimal: the power-management drivers a microVM does not use are explicitly off, and tier 8 documents the options the existing CPU-frequency stack forces on. Turning ACPI on also makes about 100 Kconfig visibility lines appear (`NET_VENDOR_HISILICON`, `SURFACE_*`, watchdog and MFD options) because they depend on ACPI or PNP; they keep their `=n` defaults and are expected. `X86_AMD_PSTATE` is built in on AMD hosts as well; its runtime effect there is untested [INFERENCE].

VMClock is left without a driver on purpose (`# CONFIG_PTP_1588_CLOCK_VMCLOCK is not set`). Firecracker enumerates the device and the GED dispatches its interrupt, but the 6.18 `ptp_vmclock` driver only registers a PTP clock whose `settime64` and `adjtime` callbacks return `-EOPNOTSUPP`; it never steps the system clock, and nothing in the guest consumes the PTP clock (`/dev/ptp0` comes from the separate KVM PTP driver). It is therefore not a clock-after-restore fix. Clock accuracy after restore is measured separately, and guests restored from a days-old snapshot have come up within about 0.1 s of the host even without VMGenID [observation from the entropy audit, cause not traced], so this change makes no clock claim.

Tier 8 also makes the base fragment's ACPI-dependent settings live: `ACPI_NUMA`, `X86_64_ACPI_NUMA`, `ACPI_VIOT`, `ACPI_HOTPLUG_IOAPIC`, `PCI_MMCONFIG`, and `MMCONF_FAM10H`, plus `PNP`, `PNPACPI`, `SERIAL_8250_PNP`, `ACPI_MADT_WAKEUP`, `X86_PM_TIMER`, `DMA_ACPI`, `PCC`, and `FIRMWARE_TABLE`. Firecracker's XSDT contains only FADT, MADT, and MCFG, so there is no SRAT (NUMA stays single-node), no VIOT (no IOMMU), and the MCFG window is unused while `pci=off` is set. The DSDT adds COM1 (`PNP0501`), a PS/2 keyboard (`PNP0303`, inert because `SERIO` is off), and the VMGenID/VMClock devices; it has no power-button device.

The reseed happens when the GED interrupt is handled after resume, so a vCPU can execute a few instructions before the IRQ lands. `kernel/vmgenid-snapshot-test.sh` bounds that window: it samples `/dev/urandom` in the guest, snapshots, restores the snapshot twice, and compares the post-restore streams offset-aware. It requires both restores to log the reseed marker, requires both samplers to finish, requires at least 200 compared samples, and fails on a shared run longer than 16 bytes or more than two identical samples. A separate AgentENV change proposes a clone-time reseal that writes fresh host entropy with `RNDADDENTROPY` and `RNDRESEEDCRNG` before any user traffic; that reseal is not on `main` yet, so until it lands the kernel reseed is the only control that exists in the guest.

VMGenID reseeds the kernel CRNG only. Userspace PRNG state (OpenSSL's DRBG, language runtimes, application PRNGs) is part of the snapshot too and can repeat values until the library reseeds itself; VMGenID does not touch it.

Measured on the supported artifact (sha256 `a9317f5d…`) and on the previous preloop2 binary, both under Firecracker v1.16.1-preloop1: across runs the supported kernel shared 0–1 samples (0–16 bytes; the only longer match was an 8-byte chance collision) and both restores logged `crng reseeded due to virtual machine fork`. The preloop2 kernel failed every run: no reseed marker, 30–50 identical samples and a 480–800-byte shared run. The same supported kernel booted with `acpi=off` failed as a control: the marker was absent (asserted) and the streams shared 544–560 bytes. The reseed therefore takes effect within one 10 ms sampling period of resume. The kernel's reseed log line is timestamped from `local_clock()`, which differed from the guest's `CLOCK_MONOTONIC` by about 40 ms immediately after a restore in these runs, so the sample comparison, not the log timestamp, is the usable bound.

Rollout: the kernel lives in the snapshot's memory, so every golden must be re-baked on `6.18.0-preloop3` for this to take effect, and existing snapshots keep the kernel they captured until they are rebuilt ([Why a cold boot is required](#why-a-cold-boot-is-required)).

## Verification checklist

Items 1–2 need a host with `/dev/kvm` and no sandbox. Items 3, 5, 6, and 8 run in the golden, which is read-only. Item 4 writes a sysctl, so run it in a throwaway sandbox. Item 9 runs on the host. Items 10–11 run on a clone of the new golden.

1. **Automated smoke test.** Run `FRAGMENT=kernel/configs/preloop-x86_64-6.18.fragment kernel/smoke-test.sh <vmlinux.bin> <firecracker>`. It boots the kernel under the given Firecracker binary with a busybox initramfs and runs 50 checks: the 46 parity checks plus four eBPF checks, described below. Without `FRAGMENT`, the script defaults to the 6.18 fragment. It prints `uname -r`, the active LSM list, the `damon_reclaim` parameter, and the uptime; it exits non-zero if any check fails. The host needs `/dev/kvm`, a static busybox (`BUSYBOX` overrides), gzip, `mkfs.{minix,vfat,exfat,btrfs}`, and a C compiler that can link statically (`CC`, default `gcc`) for `kernel/bpfprobe.c`. Reported: `6.18.0-preloop3` under Firecracker `1.16.1-preloop1` passes 50/0. Before the eBPF checks existed, the same kernel passed 46/0.

   The eBPF checks exercise the path `preloop-instrument` uses to observe a build. `kernel/bpfprobe.c` is a static `bpf(2)` probe with no libbpf; each check runs it in one mode and fails with the probe's per-capability lines (`SMOKE DETAIL`), so a failure names the layer that broke:
   - `ebpf_maps`: `BPF_MAP_CREATE` for hash, array, and ringbuf maps.
   - `ebpf_prog_types`: `BPF_PROG_LOAD` for socket_filter, kprobe, tracepoint, and raw_tracepoint programs.
   - `ebpf_raw_tp_attach`: `BPF_RAW_TRACEPOINT_OPEN` on `sys_enter` and `sys_exit`.
   - `ebpf_sched_fork_tracepoint`: the `sched/sched_process_fork` tracefs id, `perf_event_open`, `PERF_EVENT_IOC_SET_BPF`, and `PERF_EVENT_IOC_ENABLE`.

   `CONFIG_BPF_SYSCALL`, `CONFIG_BPF_JIT`, and `CONFIG_KPROBES` being on does not prove tracing works. The tracing program types are registered only under `CONFIG_BPF_EVENTS`, which Kconfig gates behind `if FTRACE`; without `CONFIG_FTRACE`, `BPF_PROG_LOAD` returns `EINVAL` for kprobe, tracepoint, and raw_tracepoint programs while map creation and socket filters still work. Tracefs and the sched tracepoints also need `CONFIG_TRACING`, `CONFIG_TRACEPOINTS`, and `CONFIG_EVENT_TRACING`. `CONFIG_FTRACE_SYSCALLS` and `CONFIG_FUNCTION_TRACER` are not needed. `Observer::Auto` falls back to ptrace without a message when eBPF is unusable, so only these checks make such a regression fail loudly. The negative control is `6.18.0-preloop1`, built with `# CONFIG_FTRACE is not set`: it passes `ebpf_maps` and fails the other three eBPF checks (`errno=22`, "rejected before the verifier ran").

2. **Options.** Every line of the series fragment appears unchanged in the final `.config`:

   ```bash
   AGENTENV=/path/to/AgentENV
   grep -E '^(CONFIG_[A-Za-z0-9_]+=|# CONFIG_[A-Za-z0-9_]+ is not set)' \
     "$AGENTENV/kernel/configs/preloop-x86_64-6.18.fragment" |
     while IFS= read -r line; do
       grep -qxF -- "$line" .config || echo "not honoured: $line"
     done
   ```

   Check only the series fragment; the base fragment is merged when the port is regenerated and its few renamed/removed pre-6.18 symbols are expected to drop (the defconfig records the outcome). Any `not honoured` line from the series fragment blocks the build. Dependencies Kconfig enables on its own do not appear in the fragment and are expected.
3. **Local version.** `uname -r` ends with `-preloop3`. Use this, not the snapshot record, to identify the running kernel.
4. **LSMs.** With securityfs mounted at `/sys/kernel/security`, `cat /sys/kernel/security/lsm` reads `capability,landlock,yama,bpf`. If an expected LSM is missing, add `lsm.debug` to the boot arguments and run `dmesg | grep 'not built'`.
5. **Sysctl.** `sysctl kernel.apparmor_restrict_unprivileged_userns` exists, and `sysctl -w kernel.apparmor_restrict_unprivileged_userns=0` succeeds and reads back `0`. Writing `1` also succeeds, and writing `2` is rejected.
6. **Yama.** `sysctl kernel.yama.ptrace_scope` exists.
7. **DAMON reclaim.** `/proc/cmdline` contains `damon_reclaim.enabled=Y`, and `/sys/module/damon_reclaim/parameters/enabled` reads `Y`.
8. **Cold start.** `aenv start --cold <base image>` reaches the ready state.
9. **Built-in modules in the golden.** In a clone of the new golden, after `modules.builtin` and `modules.builtin.modinfo` are in `/lib/modules/<release>/` and `depmod -a <release>` has run, `modprobe ublk_drv`, `overlay`, and `nbd` exit 0 and `modprobe` of an unknown name fails.
10. **ACPI and VMGenID are live in the guest.** `ls /sys/bus/acpi/devices` contains `VMGENCTR:00`, `ACPI0013:00` (the GED), and `AMZNC10C:00` (VMClock, enumerated but unbound), and `/sys/bus/platform/drivers/vmgenid` contains `VMGENCTR:00`. `/proc/config.gz` contains `CONFIG_ACPI=y`, `CONFIG_VMGENID=y`, `# CONFIG_X86_MPPARSE is not set`, and `# CONFIG_VIRTIO_MMIO_CMDLINE_DEVICES is not set`. VMClock has no driver on purpose; `/dev/ptp0` still exists because `CONFIG_PTP_1588_CLOCK_KVM` registers the KVM PTP clock.
11. **Snapshot restore reseeds.** Run `kernel/vmgenid-snapshot-test.sh <vmlinux.bin> <firecracker>` against the built kernel. It fails unless both restores finish (`DONE`), both log `crng reseeded due to virtual machine fork`, at least 200 samples are compared, no shared run longer than 16 bytes appears at any offset, and no more than two samples are identical. For a control run, use `BOOT_ARGS_EXTRA=acpi=off REQUIRE_RESEED=0`: the marker must then be absent, and the test must still fail on the overlap.
12. **Device discovery, console, and boot time.** Boot the previous and current kernels with the same Firecracker configuration (2 vCPUs, two virtio disks). Both must report 2 CPUs, 2 virtio devices, `/dev/vda` and `/dev/vdb`, one `ttyS0`, and one `serial8250: ttyS0 at I/O` line; neither may log `virtio_mmio` conflicts, `MPTABLE`/`APIC` errors, or a second console. Ten paired boots: the numbers above.
13. **CPU template and shutdown.** Boot once with a Firecracker CPU template and confirm the guest reaches the same marker. On cpane, Firecracker v1.16.1-preloop1 rejected both `T2` and `C3` with `The current CPU model is not permitted to apply the CPU template`, so this needs a supported host. `reboot -f` and `poweroff -f` pass; an orderly `systemctl poweroff` and shutdown on a supported host are unverified. AgentENV stops a sandbox by signalling the Firecracker process (`src/sandbox/firecracker/instance.rs`), not through ACPI, so it does not depend on the power-button driver that tier 8 leaves off.

## Deploying preloop3

`6.18.0-preloop3` is prepared, not deployed. Run these gates on the final artifact, in order, before `[kernel] version` changes on a host. D1–D3 were measured on the supported artifact (sha256 `a9317f5d…`).

- **D1: discovery, console and boot time.** Boot the previous and current kernels with the same Firecracker configuration; both must report the device and console facts in check 12. Measured: both pass; the supported build uses the MADT and the DSDT `LNRO0005` devices, with the boot times above. On AMD hosts `X86_AMD_PSTATE` is built in; its runtime effect there is untested [INFERENCE].
- **D2: CRNG reseed.** `kernel/vmgenid-snapshot-test.sh` with defaults on the supported binary must PASS with the marker in both restores; the previous preloop2 binary must FAIL (no marker, shared run), and the `BOOT_ARGS_EXTRA=acpi=off REQUIRE_RESEED=0` control must FAIL on the overlap with the marker absent. Measured: PASS (0–1 identical samples, at most a 16-byte run); preloop2 FAIL (30–50 identical, 480–800 bytes, no marker); control FAIL (544–560 bytes, marker absent). Keep the run logs with the release.
- **D3: smoke.** `FRAGMENT=kernel/configs/preloop-x86_64-6.18.fragment kernel/smoke-test.sh <vmlinux.bin> <firecracker>` must pass every check, including the four eBPF checks: measured 50/0 on `6.18.0-preloop3`.
- **D4: NET_DROP_MONITOR.** Kept at `=y` for CI parity; the alerting service is inert without a netlink listener. Decide before the golden bake whether any workload listens for drop alerts (none is known to).
- **D5: runtime identity.** The goldens must be captured with the same Firecracker build they resume on. For the supported pair that is the locally built `1.16.1-preloop1` (executable sha256 `b05c688ecb547dde3514df01e5d9193fc7248d521f0a01d215da2e35c62ec766`). The deployed config currently sets `[firecracker] binary_path` without a `runtime_id`; current code requires `binary_path` and a matching runtimes entry before the process will start (`src/cfg.rs`). Add:

  ```toml
  [firecracker]
  runtime_id = "1.16.1-preloop1"
  binary_path = "/var/lib/aenv/deps/firecracker/1.16.1-preloop1/firecracker"

  [firecracker.runtimes."1.16.1-preloop1"]
  binary_path = "/var/lib/aenv/deps/firecracker/1.16.1-preloop1/firecracker"
  sha256 = "b05c688ecb547dde3514df01e5d9193fc7248d521f0a01d215da2e35c62ec766"
  ```

  Verify after installation: `sha256sum /var/lib/aenv/deps/firecracker/1.16.1-preloop1/firecracker` must print that digest, and `server --config <file> --setup-only` must finish and resolve every asset before the restart. Capture the golden with this exact binary. Verify the kernel image before installing it: `sha256sum vmlinux.bin` must print `a9317f5d4d1679dc521f7b48f6fe38753766b775fc992bd2a0c836698fe0d868` for this build. `preloopdev/firecracker` publishes no release artifact for this runtime; `binary_path` is the supported configuration.
- **D6: Preloop fork-snapshot cache.** The delete-record procedure in [Operator caveat for preloop](#operator-caveat-for-preloop) is unverified against the current Preloop source. Confirm the cache key and the record field in the deployed build before deleting a golden record.
- **D7: known-untested.** CPU templates are rejected on cpane by Firecracker (`T2` and `C3`: "The current CPU model is not permitted to apply the CPU template"); `reboot -f` and `poweroff -f` pass, orderly `systemctl poweroff` and shutdown on a supported host remain unverified.
- **D8: restart window and rollback.** `[kernel] version` is process-global: restarting with it set changes every new cold boot on that host, with no canary and no per-sandbox choice. Paused sandboxes and existing snapshots keep the kernel they captured. Before the restart, keep the previous kernel image, a golden captured with it, and the Firecracker binary that captured it; rollback is reverting the setting and restarting. Plan a maintenance window and a fresh cold-start probe after the restart.

## Restored-clone entropy and VMGenID

A restored snapshot continues the captured kernel state, so a guest that is
cloned from a golden inherits the golden's CRNG stream. AgentENV reseals every
clone from userspace before it becomes reachable (fresh host entropy,
machine-id, hostname, boot_id and clock; see
[Clone Reseal](../concepts/snapshots/clone-reseal.md)). That works on any guest
kernel, including every kernel already baked into an existing snapshot, and
needs no config change here.

The kernel-side complement is the VMGenID device. Firecracker always exposes an
ACPI VMGenID device on x86_64, and a guest kernel that has the driver probes it
at resume and reseeds the CRNG itself, which also covers the milliseconds
between resume and the userspace reseal. The preloop2 6.18 build has
`CONFIG_VMGENID=y` but `# CONFIG_ACPI is not set`, so the driver never probes:
`/sys/firmware/acpi` does not exist, `dmesg` has no `vmgenid` line, and the
kernel does nothing on restore.

Enabling the device therefore means building the guest kernel with `CONFIG_ACPI`
(and the minimal dependency chain `CONFIG_VMGENID` selects through
`drivers/virt/Kconfig`), not touching `pci=off`: ACPI tables are parsed without
PCI, and the shipped boot arguments in `config/default.toml` do not pass
`acpi=off`. `CONFIG_PTP_1588_CLOCK_VMCLOCK` is the same kind of optional
addition for the VMClock ACPI device, which lets the guest derive wall time from
host-provided clock data across a restore.

Rollout: a kernel change applies to new cold boots only. Every golden has to be
re-baked to carry the new kernel in its snapshot, while existing snapshots keep
working on the kernel they were captured with and stay protected by the
userspace reseal.

## Rebuilding and publishing the golden

In this page, the golden is a cold-booted sandbox that you snapshot and then clone from.

### Install the new kernel next to the old one

Choose one way to make the server use the new build. In every case, keep the previous kernel in place for rollback.

- **Versioned directory (recommended).** Place the build at `<deps_path>/kernel/<expected-uname>/vmlinux.bin`, for example `6.18.0-preloop3/vmlinux.bin`, and set `[kernel] version = "<expected-uname>"`. The directory name must be the release the guest reports: `scripts/bake-github-x86-golden.sh` requires the image's parent directory to equal `--expected-kernel`, and it fails before any sandbox starts otherwise. Stage a copy under that name when baking; the automated workflow does this.
- **Explicit file.** Set `[kernel] image_path` to the build. For a bake, pass a copy whose parent directory is exactly `<expected-uname>`.

Whichever way you choose, the golden needs the `modules.builtin` and `modules.builtin.modinfo` from the same build in `/lib/modules/<release>/`, with `depmod -a <release>` run there. See [Built-in features and modules.builtin](#built-in-features-and-modulesbuiltin).

Then:

1. Point `[firecracker]` at the binary the goldens were captured with (D5) and register its runtime entry.
2. Run `server --config <file> --setup-only` and confirm that every asset resolves.
3. Restart the server. Configuration is read once per process (`src/cfg.rs`, `ConfigManager`).

To roll back, revert the kernel override and the `[firecracker]` change together. Firecracker checks the snapshot data-format version when it loads a snapshot, and snapshots must be resumed on an identical software configuration, with limited exceptions ([Firecracker snapshot support](https://github.com/firecracker-microvm/firecracker/blob/main/docs/snapshotting/snapshot-support.md#snapshot-versioning)). AgentENV records `firecracker_version` in snapshot metadata but does not compare it, so pair each golden with the binary that captured it. Old kernel directories stay on disk until you delete them ([Persistence Artifact Inventory](../internals/persistence-artifact-inventory.md)).

### Why a cold boot is required

- A snapshot stores the guest's memory and device state, and restoring it resumes the original guest workload ([Firecracker snapshot support](https://github.com/firecracker-microvm/firecracker/blob/main/docs/snapshotting/snapshot-support.md)). A restored golden keeps the kernel that was in memory at capture. Only a cold boot loads the new `vmlinux.bin`. [INFERENCE from Firecracker semantics; AgentENV does not test kernel swaps under restore.]
- Firecracker advises taking snapshots after the guest kernel has booted, because a snapshot taken during early boot can crash on resume. Snapshot once the sandbox is ready.
- The snapshot record stores guest kernel identity under `runtime_versions`: `kernel_version` is the guest's `uname -r`, and, when the kernel came from the managed `deps_path` tree, `kernel_deps_version` is the installed-kernel key and `kernel_image_digest` is the `sha256:<hex>` digest of the kernel image file. Template builds from a cold boot probe `uname -r` in the build guest (`src/template/runner.rs`, `src/snapshot/types/version.rs`); the key and digest come from the node's default kernel. A template built `fromTemplate`, and any sandbox restored from a snapshot or its clones, inherits the base's kernel identity unchanged, because the guest kernel lives in the memory snapshot. A sandbox cold-booted from the node default kernel takes its key and digest from the node default and reads the release from the kernel image's `Linux version` banner, the same string `uname -r` reports for that image (`src/orchestrator/service.rs`, `configured_runtime_versions`). The API's `kernelIsDefault` field compares a record's kernel identity against the node's current default kernel, so a `false` value flags a snapshot or template still running an older kernel even though it keeps working. Check the kernel with `uname -r` in the guest to confirm directly.

### Cold-start, snapshot, and publish

Publishing goes to the backend selected by `[snapshot] repository_backend`. For R2, set it to `oss` and configure [`[backend.oss]`](../configuration/reference.md#backendoss) with the R2 `endpoint`, `bucket`, `region`, and credentials. R2 is S3-compatible, and some R2 deployments need `addressing_style = "virtual"`. [INFERENCE: R2's region value is `auto`, from Cloudflare's documentation; not checked here.] Keep `[snapshot.publish_compression]` unchanged from the previous publish, because it changes uploaded digests. Leave `[snapshot.image_publish]` disabled. This page does not cover source-registry publishing.

1. Cold-start from the same base image reference the previous golden used, for example `aenv start --cold ubuntu:24.04`. `--cold` takes an OCI image, not a template or snapshot ID ([`aenv start`](../getting-started/aenv-cli/sandboxes.md)). A moved tag changes the base layers, which then upload again.
2. Wait until the sandbox is ready. Run the golden checks from the [Verification checklist](#verification-checklist).
3. Capture and publish: `aenv snapshot create <golden-sandbox-id> --name <new-alias>`. The golden keeps running. The command publishes the snapshot to the configured repository before it returns ([Create a Snapshot](../concepts/snapshots/create.md)).
4. Confirm that the alias resolves: `curl -H 'X-API-Key: <key>' http://127.0.0.1:8000/snapshots/<new-alias>` ([Manage Snapshots](../concepts/snapshots/manage.md)).
5. Start a clone with `aenv start <new-alias>`, and run the clone checks there.

### What is uploaded and what is reused

The OSS backend keys every managed layer by digest and uploads it only when that key is absent (`upload_managed_layer_if_missing` in `src/snapshot/repository/backends/oss/repository.rs`). Digests cover the bytes actually uploaded, so the publish compression settings affect them (`prepare_layer_upload` in `src/snapshot/repository/backends/common/recontainerize.rs`). For a kernel-only rebake from the same base image:

| Object (OSS key) | Rebake | Why |
|---|---|---|
| Base rootfs layers with a local file and a descriptor, under `managed-layers/{digest}` | **Reused** when an object with the same digest exists; otherwise uploaded | The digest covers the recompressed bytes. The layer is reused only if the raw lower is unchanged and `[snapshot.publish_compression]` is unchanged. [INFERENCE: the same inputs and settings give the same digest; not tested.] |
| Base rootfs lowers that have only a `repoBlobUrl` | **Not copied**; referenced | Recorded as an external layer. |
| Sealed writable rootfs upper (`snapshot.commit`, or its zfile form), under `managed-layers/{digest}` | **New**, uploaded | Runtime-generated delta. [INFERENCE: writes from the new boot differ.] |
| Memory layers, under `managed-layers/{digest}` | **New**, uploaded | Every local memory layer goes through the same existence check. [INFERENCE: a fresh boot produces new memory contents.] |
| `artifacts/{id}/vm_state.bin` | **New** | One per snapshot ID. |
| `artifacts/{id}/firecracker-manifest.json` | **New** | One per snapshot ID. |
| `catalog/records/{id}.json` | **New** | One per snapshot ID. |
| `catalog/aliases/{name}.json` | Created for a new name. For an existing name, see [Repoint an alias](#repoint-an-alias). | `bind_alias` refuses a live target. |

### Repoint an alias

The alias object `catalog/aliases/{name}.json` holds the snapshot ID as a JSON string. `bind_alias` writes it, and `resolve_alias` reads it. Three facts shape the procedure:

- `bind_alias` refuses to rebind a name whose current target still exists (`AliasConflict`).
- No AgentENV command unbinds a name. Deleting the old snapshot removes its alias, but it also removes the rollback target.
- `resolve_alias` deletes an alias whose target record is missing, so point names only at committed snapshots.

Recommended: give each golden its own alias, such as `<new-alias>` above, and switch the consumer to it. Rollback is switching the consumer back, and no object edits are needed.

If the consumer must keep a fixed name, replace the alias object by hand. This is not an AgentENV command, and it has not been tested. [INFERENCE from the object format in `bind_alias` and `resolve_alias`.]

1. Confirm that the new snapshot resolves (step 4 of the publish procedure).
2. Overwrite `catalog/aliases/<name>.json` with the new snapshot ID as a quoted JSON string, `"<new-snapshot-id>"`.
3. Confirm that `GET /snapshots/<name>` returns the new ID.

To roll back, write the old ID back the same way. Keep both snapshots until the switch is verified.

### Retention

`aenv template delete <id-or-alias>` removes the snapshot's catalog record, its alias if the alias still points to it, and `artifacts/{id}/`. It leaves `managed-layers/` in place because those objects are shared by digest. The code defers that cleanup to a separate GC, and this repository has no OSS GC. Each rebake therefore adds storage that outlives the snapshot that created it. Before removing any `managed-layers/` object by hand, check that no remaining record under `catalog/records/` names its digest. [INFERENCE: check a sample record first.]

## Moving templates to a new kernel

A template keeps the kernel its build ran under. A restore resumes that kernel from the memory snapshot, and only a cold boot loads the node's `[kernel]` image, so switching the kernel leaves every existing template on the old kernel until it is rebuilt. `aenv template rebuild` replays a template's recorded build under the node's current default kernel.

Run these steps after the new kernel is installed, `[kernel]` points at it, and the server has restarted ([Install the new kernel next to the old one](#install-the-new-kernel-next-to-the-old-one)):

1. List the templates still on the old kernel. `aenv template list` marks them `(stale)` in the KERNEL column, and `aenv template list --output json` reports them with `kernelIsDefault: false`.
2. Rebuild them with `aenv template rebuild --all --stale-kernel`. Each stale template is rebuilt in turn, oldest first. The command waits for each build and prints one line per template: `rebuilt`, `skipped` (the server refused it, with the reason), or `failed`. It exits non-zero if any rebuild failed.
3. Resolve the skipped templates with the table below.
4. Confirm that `aenv template list` shows no `(stale)` rows. A rebuilt template keeps its name.

A rebuild replays the recorded base and recipe: the base image pinned to its recorded digest, or the newest build of the base template, then the recorded steps and startup commands, under the node's current default kernel. The replacement is published unnamed and takes the template name in one step after it is ready, so a failed rebuild leaves the name on the build it replaces. The failed replacement shows status `error`. The build it replaces is marked superseded: it stays readable by ID, so sandboxes that still use it keep working, and template listings hide it.

| Refusal (HTTP 409 unless noted) | Cause | Action |
|---|---|---|
| `built before build sources were recorded` or `built before its build steps were recorded` | The template predates recipe recording, so there are no steps to replay. | Create the template again from its original request, then delete the old one. It stays on its old kernel until then. |
| `built from a Dockerfile` | The build context exists only on the machine that ran `aenv build`, so the server cannot replay it. | Run `aenv build` again under a new name, then move the name. |
| `needs build arguments` | The template uses `ARG` steps. Their values are not stored. | Run `aenv template rebuild <name> --build-arg NAME=VALUE` for each name listed. |
| `base template ... was built under an older guest kernel` | A build on top of a stale base keeps that base's kernel. | Rebuild the base first. `--all` does this in order. |
| `was superseded by build` or `now names another build` | The template was already rebuilt. | Rebuild the build named in the message. |
| `does not use build arguments` (HTTP 400) | A `--build-arg` name is not one the template uses. | Remove the extra argument. |

Build arguments: an `ARG` step's value is visible to `RUN` steps while the template builds, but it is not exported into the template's runtime environment, and it is not stored. Templates built before this change exported `ARG` values, and they keep them. A rebuilt template does not. Set any value that sandboxes must read with an `ENV` step before rebuilding.

Removing the old kernel: `<deps_path>/kernel/<old-version>/vmlinux.bin` is needed for cold boots and for rollback. Remove it only after `aenv template list` shows no `(stale)` template, you no longer need to roll back, and nothing cold-boots from it. Restores do not read the image: a snapshot resumes the kernel saved in its memory ([Why a cold boot is required](#why-a-cold-boot-is-required)). Superseded builds are hidden from listings and keep their kernel until you delete them by ID with `aenv template delete <id>`.

## Operator caveat for preloop

The deployed Preloop provider (`preloopdev/preloop`) is observed to run `aenv snapshot create <golden-sandbox> --name <golden>-snap-<8 hex>` once, on the first fork, and to reuse that name on later forks. The cache is keyed on the golden record, not on the kernel, so a kernel change is not picked up. The source file previously cited here (`crates/preloop-vm/src/agentenv.rs`) is not present on Preloop's default branch as of this change, so the behaviour and the field name (`fork_snapshot` in `agentenv-machines.json`) are unverified against the current source; confirm them in the deployed build before relying on the procedure.

To pick up a new kernel, delete the golden's record in `agentenv-machines.json`, recreate the golden so that it cold-boots on the new kernel, and let the next fork snapshot it. This applies to preloop deployments only, and it is deploy gate D6 on this page.

## Automated rebuild

There is one supported guest kernel, the latest preloop release (`6.18.0-preloop3`), pinned in `.github/kernel-baselines.json`:

- `guest.build_version` selects `kernel/configs/preloop-x86_64-<version>.defconfig`.
- `guest.expected_uname` is the exact `uname -r` the baked guest must report.
- `guest.vmlinux_sha256` is a reference hash of the deployed artifact; the build embeds its time, so it is not enforced.
- `host.validated` lists the exact host `uname -r` values allowed on the bake host.
- `guest.firecracker_runtime` is the runtime the goldens are captured with (`1.16.1-preloop1`).

`.github/workflows/kernel-rebuild.yml` is **dispatch-only**. It has no push trigger: a merge never starts the self-hosted bake, because that job spends the shared `agentenv-bake` host, publishes a candidate golden, and can retire older candidates through `retire_old_candidates`. Validate any kernel change, including a pin change, by dispatching it with `kernel_version` (default `6.18.0`), `fragment` (default `kernel/configs/preloop-x86_64-6.18.fragment`), `firecracker_binary` (default the deployed `1.16.1-preloop1`), your `repository_config`, and a versioned `candidate_alias` so retirement stays explicit. It:

1. Checks the bake host `uname -r` against `host.validated`.
2. Builds the guest kernel from the selected defconfig with `kernel/build.sh`.
3. Stages the image at `$RUNNER_TEMP/kernel-stage/<expected_uname>/vmlinux.bin` (with `modules.builtin` and `modules.builtin.modinfo` next to it), because `scripts/bake-github-x86-golden.sh` requires the image's parent directory to equal `--expected-kernel`.
4. Runs `kernel/smoke-test.sh` on the staged image with the `fragment` input.
5. Builds the AgentENV/Preloop CLIs and the nested-KVM probe.
6. Runs `scripts/bake-github-x86-golden.sh` with `--kernel-image` on the staged path to bake and validate a candidate golden.

The workflow requires a self-hosted `agentenv-bake` x86_64 runner with `/dev/kvm`, the bake prerequisites, a readable OSS/R2 repository config, the paired Firecracker/regctl binaries, and the `AGENTENV_URL`/`AGENTENV_API_KEY` secrets. The bake workflow (`bake-github-x86-golden.yml`) is also dispatch-only; its defaults track the baseline (`expected_kernel=6.18.0-preloop3`, `firecracker_binary=1.16.1-preloop1`). `[kernel] version` is process-global: restarting the server with a new value changes every new cold boot on the host, there is no canary or per-sandbox choice, existing snapshots and paused sandboxes keep the kernel they captured, and rollback is reverting the setting and restarting.

## Related pages

- [Configuration Reference](../configuration/reference.md)
- [Persistence Artifact Inventory](../internals/persistence-artifact-inventory.md)
- [Sandbox Internals and Testing](../internals/sandbox-testing.md)
- [Snapshots](../concepts/snapshots/index.md)
- [Clone Reseal](../concepts/snapshots/clone-reseal.md)
- [Guest Kernel Parity Candidates](guest-kernel-parity-candidates.md)
- [PVM Deployment](./pvm.md)
