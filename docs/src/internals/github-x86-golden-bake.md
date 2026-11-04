# GitHub Ubuntu 22.04/24.04/26.04 x86_64 golden bake

This private-repository automation builds an inactive AgentENV snapshot
candidate from a Preloop official GitHub-hosted Ubuntu runner export: 22.04,
24.04, or 26.04 amd64. It invokes Preloop's existing `build-golden` provisioning
path with `PRELOOP_VM_BACKEND=agentenv`; it does not copy or reimplement
Preloop's package, account, externals, or service setup. It never changes a
production pool or overwrites an existing alias.

## Preconditions

Run on the x86_64 Linux AgentENV node that owns the snapshot repository. The
operator must:

- install/select the desired AgentENV guest kernel before the bake, in a
  directory named for its release (`<uname -r>/vmlinux.bin`, for example
  `/var/lib/aenv/deps/kernel/7.0.0-38-generic/vmlinux.bin`);
- provide the matching full module tree (`/lib/modules/<uname -r>`) with
  `modules.dep`, `modules.alias`, `modules.builtin`, and the loadable `.ko`
  files. Pass it as `--modules-dir`; this is what gives the image FUSE, KVM,
  ublk, eBPF-adjacent modules, filesystems, tunnels, and other kernel-module
  consumers parity;
- alternatively, for a completely built-in kernel, ship `modules.builtin` next
  to `vmlinux.bin`; see [Guest module metadata](#guest-module-metadata);
- provide a Preloop checkout/binary and Linux `preloop-runner` bundle from the
  same pinned Preloop ref. Prefer the released `preloop-runner` asset: it is
  built with `cargo zigbuild` (GLIBC 2.28) and runs in all three series, while a
  plain `cargo build` on a newer host links a glibc no 22.04 guest can load. The
  command reads the bundle's highest `GLIBC_2.<minor>` symbol and compares it with
  the series (22.04 → 2.35, 24.04 → 2.39, 26.04 → 2.41) before any guest starts,
  failing with both numbers;
- provide a readable AgentENV config selecting
  `snapshot.repository_backend = "oss"` and an authenticated
  `backend.oss.endpoint` under `r2.cloudflarestorage.com`;
- provide the AgentENV `aenv` CLI, Firecracker binary, `/dev/kvm`, and a
  reachable AgentENV API.

The rootfs export is checked against the series it claims to be: only an
`ubuntu22-*`, `ubuntu24-*`, or `ubuntu26-*` amd64/x86_64 runner export is
accepted, and the alias family follows the series
(`preloop-x86-github22-`, `…24-`, `…26-`).

The command hashes the supplied kernel image and its module metadata, then
checks `uname -r` in the cold build snapshot and again in the versioned
candidate restore. The kernel image directory name and `--expected-kernel` must
both equal that `uname -r`; a mismatch fails before a candidate is accepted. The
command never replaces the kernel file, restarts `aenv`, or infers that a host
file swap changed an existing snapshot.

## Manual command

Use a Preloop checkout at a reviewed commit. The `official-image.toml` file is
not fetched from an implicit stock Ubuntu default; its amd64 pin is parsed with
Python `tomllib` and passed to `build-golden`. An optional mirror must declare
`--rootfs-source-ref` equal to that official pin and remain digest-pinned.

```bash
scripts/bake-github-x86-golden.sh \
  --preloop /path/to/preloop/target/release/preloop \
  --aenv /usr/local/bin/aenv \
  --runner-bundle /path/to/preloop/target/x86_64-unknown-linux-gnu/release \
  --official-image-toml /path/to/preloop/official-image.toml \
  --kernel-image /var/lib/aenv/deps/kernel/7.0.0-38-generic/vmlinux.bin \
  --expected-kernel 7.0.0-38-generic \
  --modules-dir /lib/modules/7.0.0-38-generic \
  --firecracker-binary /var/lib/aenv/deps/firecracker/1.16.1-preloop1/firecracker \
  --repository-config /etc/aenv/config.toml \
  --regctl /var/lib/aenv/deps/regctl/regctl \
  --kvm-probe /path/to/nested-kvm-probe \
  --ublk-probe /path/to/ublk-probe \
  --ci-runtime-dir /opt/agentenv-ci-runtime
```

Build the probes from the checked-in sources with the host compiler before
running the command: `scripts/nested-kvm-probe.c` performs the real
`KVM_GET_API_VERSION`, `KVM_CREATE_VM`, and `KVM_CREATE_VCPU` ioctls inside the
restored guest rather than only checking `/dev/kvm`, and the ublk ABI probe
(`--ublk-probe`, required unless `--allow-non-dogfood`) creates and deletes a
ublk device through the ioctl-encoded control commands AgentENV's ublk daemon
uses. With `--ci-runtime-dir` the bake also copies the pinned kernel and
Firecracker (plus `cpu-template-helper` when present) into that absolute guest
path, so nested AgentENV CI jobs install the runtime from the image instead of
downloading it.

`PRELOOP_VM_BACKEND=agentenv`, `PRELOOP_AENV_BINARY`,
`PRELOOP_REQUIRE_BASE_DIGEST`, a unique builder name, and the configured
4-vCPU/16-GiB/128-GiB bake resources are set by the command. The captured
snapshot keeps that tuple forever — a restore ignores later resource requests —
so the defaults are also what the engine must advertise. Preloop creates a
server-side snapshot descriptor through the normal AgentENV provider and
publishes its OverlayBD artifacts through the configured OSS/R2 repository. The
cpane invocation, disk preflight, and engine switch-over are in
[Rebaking the GitHub Golden on cpane](./bake-cpane-runbook.md).

After `build-golden` returns, the command starts the descriptor's restored
clone and runs these checks on that base clone, in order:

1. the kernel: `uname -r` must equal `--expected-kernel` and the kernel image
   directory name;
2. the runner's `/dev/kvm` access (granted on the base clone only, mirroring
   GitHub's hosted runner), then the guest module metadata: installed, indexed,
   and probed (see [Guest module metadata](#guest-module-metadata)), then guest
   systemd settled to `running` before capture (see [Guest systemd boot](#guest-systemd-boot));
3. `git`/`gh`/`curl`/`jq`, the Docker service binaries, and the Linux Preloop
   runner (`preloop-runner --version`, uploaded only for this temporary check);
4. nested KVM with the static ioctl probe (`/dev/kvm` plus `vmx`/`svm`);
5. nested-AgentENV readiness: the kernel config must set
   `CONFIG_BLK_DEV_UBLK`, `sudo modprobe ublk_drv` must succeed,
   `/dev/ublk-control` must exist, and the static ABI probe must create and
   delete a real ublk device, because a CI guest that hosts sandboxes is itself
   an AgentENV host. A kernel without ublk, a failing modprobe, or a failing
   probe fails the bake. Pass `--allow-non-dogfood` only for a candidate that
   will never host nested sandboxes; the verdict is recorded as
   `validation.nestedAgentENV` in provenance, and the `ublk_drv` module probe is
   skipped with it;
6. the resource shape the candidate will report forever: `aenv ls` must show the
   bake's `--cpus`/`--memory-mib`/`--storage-gb` tuple for the restored clone
   (AgentENV persists the tuple in the snapshot and a restore passes no resource
   flags). The build clone's shape is only recorded and warned about, because
   `build-golden` may answer with a storage floor;
7. the parity reservoir: the restored clone's `/etc/resolv.conf` shape, whether
   the runner can actually ping, `/etc/hosts` lines left by the bake host, and
   the docker storage/cgroup/dns shape. Those fixes live in Preloop's
   per-machine bootstrap rather than in this image, so each item is recorded in
   `validation.parityReservoir` and logged as a warning instead of failing the
   bake; see
   [Rebaking the GitHub Golden on cpane](./bake-cpane-runbook.md#guest-dns-who-writes-etcresolvconf)
   for the resolver mechanism.

The command then captures a versioned snapshot alias, deletes the temporary
clones, starts that candidate alias once more, and repeats the restore checks:
kernel, resource shape, module metadata, tools, runner, KVM probe, ublk, and the
parity reservoir. The runner binary is removed before candidate capture; the
normal Preloop runtime mounts the bundle when it provisions a job.

`AENV_URL` and `AENV_API_KEY` may be supplied for a temporary 0600 `aenv`
credential file; otherwise the existing `aenv auth` credentials are used. API
keys, R2 credentials, and provision configuration values are never written to
provenance.

## Guest module metadata

The official runner image ships no index for AgentENV's guest kernel, while CI
workflows call `modprobe` for features such as `fuse`, `overlay`, `nbd`, `tun`,
`ublk_drv`, and `kvm`. The bake supports two modes.

### Full loadable module tree

Pass `--modules-dir /lib/modules/<uname -r>`. This is the preferred mode for
near-parity with the official image:

- Host checks require `modules.dep`, `modules.alias`, `modules.builtin`, and
  more than 100 `.ko`/`.ko.gz`/`.ko.xz`/`.ko.zst` files.
- The bake archives the complete tree, uploads it, extracts it under
  `/lib/modules/<uname -r>` in the base clone, and runs `depmod -a`.
- Base and restored candidate checks require the same loadable-module count,
  `modules.dep`, `modules.builtin.bin`, and the original `modules.builtin`
  sha256.
- The bake loads `overlay`, `tun`, `fuse`, `nbd`, and (unless
  `--allow-non-dogfood`) `ublk_drv`, and records the result.
- The module tree is captured in the snapshot, so FUSE, KVM, ublk, filesystems,
  tunnels, and other module consumers work after restore.

### Built-in-only kernel

Without `--modules-dir`, the bake requires `modules.builtin` (and optionally
`modules.builtin.modinfo`) from the kernel image directory or
`--modules-metadata-dir` (`AENV_GITHUB_X86_MODULES_METADATA_DIR`). A missing or
empty `modules.builtin`, or a file with a line that is not `kernel/<path>.ko`,
fails the bake. The bake hashes both files, uploads them with `aenv upload`, and
installs them as `0644 root:root` under `/lib/modules/<uname -r>/`.

`sudo -n depmod -a <uname -r>` writes `modules.builtin.bin` and the other index
files. Its exit status is recorded and must be 0. depmod warns that
`modules.order` is absent; that warning is benign for a fully built-in kernel.

Verified in the guest on the base clone, then repeated on the restored candidate:

- `modules.builtin.bin` exists, and each installed file has owner `root:root`,
  mode `0644`, and the sha256 of the host copy.
- `overlay`, `tun`, `fuse`, `nbd`, and (when nested AgentENV is required)
  `ublk_drv`: `modprobe -n -v` as the runner and a real `sudo -n modprobe` both
  exit 0.
- An absent name (`aenv_bake_absent_module`) fails both ways.

Known limitation: built-in modules ignore module parameters. `modprobe nbd
nbds_max=64` exits 0 but leaves `/sys/module/nbd/parameters/nbds_max` at the
built-in default; the value can be set only from the kernel command line
(`nbd.nbds_max=64`). The bake proves that the features resolve, not that
parameters were applied, and it records no parameter claim in provenance.

A new kernel build supplies the files by copying its kernel build tree's
top-level `modules.builtin` and `modules.builtin.modinfo` into
`/var/lib/aenv/deps/kernel/<uname -r>/`, next to `vmlinux.bin`, from the same
configuration that produced the image. The bake only reads them from that
directory (or `--modules-metadata-dir`); it never generates or edits them.

## Guest systemd boot

The golden is captured while systemd is still booting (about 54 s of guest
uptime), and every clone resumes that state. On this image the boot never
completes: `systemctl is-system-running` stays `initializing`, and start jobs
are refused. Observed in clones of the golden:

- `systemd-remount-fs.service` fails. The image `fstab` names `/` as
  `UUID=4fb3a8bb-…`, but the root that the AgentENV pivot-init mounts (`/dev/vdb`)
  has no UUID (`mount: /: can't find UUID=…`). The kernel's `root=/dev/vda ro` is
  the initial tools disk and is not the cause.
- `boot.mount` (`LABEL=BOOT`) and `boot-efi.mount` (`UUID=8973-8468`) wait for
  devices that do not exist. Their device jobs time out after
  `DefaultDeviceTimeoutUSec=1min 30s`, `local-fs.target` fails, and its
  `OnFailure=emergency.target` (`replace-irreversibly`) is queued.
- `cloud-init-local.service` (`TimeoutStartUSec=infinity`) runs
  `dhcpcd --waitip` on eth0 for Azure's datasource. The VM has a static address
  from the kernel `ip=` argument and no DHCP server, so the unit never finishes.
  `sysinit.target` waits for it, and so does the queued emergency job.
- While the emergency job is queued, transactions that would stop it are refused,
  for example `Transaction for redis-server.service/start is destructive
  (emergency.service has 'start' job queued …)`.

`finalize_guest_systemd_boot` runs on the base clone before capture, in this order:

1. Cancels queued emergency and rescue jobs. This must come first: stopping
   cloud-init lets sysinit start, and a queued emergency job then runs.
2. Rewrites `/etc/fstab` to its header. Root is set up by pivot-init, and no other
   device or swap file exists in this VM (`/swapfile` is absent; swap was never
   active).
3. Creates `/etc/cloud/cloud-init.disabled` and masks cloud-init-local,
   cloud-init, cloud-config, cloud-final, and cloud-init-hotplugd (socket and
   service). Networking comes from the kernel `ip=` argument, and runners need
   nothing from cloud-init.
4. Masks `hv-kvp-daemon`, `hv-fcopy-daemon`, and `hv-vss-daemon`. There is no
   `/sys/bus/vmbus`, so the `hv_kvp` device job times out, and the other two
   skip on `ConditionPathExists=/dev/vmbus/…`.
5. Masks `walinuxagent`. Run unmasked here, it repeats `Failed to send DHCP
   request: [DhcpError] timed out` on eth0 every 10 s: a DHCP client on the static
   NIC.
6. Masks `nvmf-autoconnect`. `nvme connect-all` exits 1 with `Failed to scan
   topology`, and `/dev/nvme-fabrics` does not exist.
7. Masks `chrony`. Its only source in the image is `refclock PHC /dev/ptp_hyperv`,
   and chronyd exits 1 with `Could not open /dev/ptp_hyperv`. No NTP server or
   pool is configured, so clock handling is unchanged: chrony never ran in clones.
8. Masks `docker.socket`, `docker.service`, and `containerd.service`. The preloop
   `docker-start.sh` owns the engine: it chooses the data root and storage driver,
   then starts `dockerd` itself. An active `docker.socket` holds `/run/docker.sock`
   (observed listening during boot), which would collide with that start. None of
   the three runs in clones before this change, so masking keeps today's owner.
9. Masks `ssh.service` and `ssh.socket`. The image's sshd would start at boot with
   host keys generated at image build time, so every clone of the snapshot would
   present the same keys. No clone needs an SSH daemon: the bake and the operator
   reach guests through the AgentENV API (`aenv upload`/`aenv exec`). This is the
   fix for verify's "host keys older than boot" warning, which was the visible
   symptom.
10. Disables `primer.service` and `hosted-compute-agent.service`. Both are real
   files in `/etc/systemd/system` from the image, so `systemctl mask` does not
   replace them and their enablement is removed instead. `primer` exits with
   `failed to get VM metadata: invalid character 'N'` and hits its restart limit.
   The hosted-compute agent exits with `HCA detected this environment has already
   been used for a job`.
11. Reloads systemd, stops the masked and disabled units and the stale device,
    fsck, and mount jobs for devices this VM lacks, resets failed units, and starts
    `local-fs.target`.
12. Waits up to 150 s for an empty job queue and `running`, then verifies every
    mask and disable. It fails closed unless the state is `running` with no failed
    units, no jobs, `local-fs.target` active, and `emergency.target` inactive.

Left alone on purpose: `ephemeral-disk-warning` (skips on its device condition),
`open-vm-tools` (skips: not VMware), and the Ubuntu units that finish on their own
after boot (`snapd.seeded`, `pollinate`, `esm-cache`, `apt-news`). The image already
disables the `apt-daily` timers, so no apt lock contention comes from them.

Provenance records the base clone's evidence as `guestSystemdBoot.base`: state,
jobs, and failed units before and after, cancelled emergency jobs, masked and
disabled units, the sha256 of the original `fstab`, and elapsed seconds. The
restored candidate is checked in `validate_clone` by `verify_guest_systemd_boot`,
which requires `running` with zero failed units within 15 s and records
`guestSystemdBoot.candidate`. That check never changes the guest.

Limits: no NTP daemon runs in guests (chrony is masked), as before this change.
The services that now start at boot (for example cron, rsyslog, snapd, php-fpm,
podman, udisks2, polkit, ModemManager) add idle memory. `/tmp` is emptied by
`systemd-tmpfiles-setup` at each boot (`D /tmp`), so the finalize log is kept in
`/var/log/agentenv-systemd-finalize.log`. The runner user is not in the `docker`
group, which is unchanged: docker commands run as the runner still need sudo.

## Retention and provenance

The alias family follows the series: `--family-prefix preloop-x86-github22-`,
`…24-` (the default), or `…26-`. After the new candidate
restores successfully, the command enumerates that family and uses the
existing `aenv template delete` snapshot lifecycle for older records. It never
deletes aliases outside the family, protected aliases, mixed/unrelated alias
records, or snapshots referenced by live sandboxes. Set
`AENV_GITHUB_X86_PROTECTED_ALIASES` for additional active aliases.

The repository has no safe reference-counted managed-layer GC. Retention
therefore leaves shared `managed-layers` objects in place and reports that fact
in provenance; it does not guess at deleting shared chunks. A host lock avoids
concurrent local bakes. Cross-host operators should use one dispatch runner for
this managed family.

Provenance records the official-image file/hash and rootfs digest, candidate
snapshot ID, kernel image/hash and both guest kernel checks, the guest module
metadata (`validation.guestModuleMetadata`: kernel release, installed module
count, archive sha256 for a full tree, filenames/sha256 for built-in metadata,
depmod exit status, and the modprobe probe rows), the captured resource tuple
and the shape both clones reported (`resources`), the parity reservoir rows
(`validation.parityReservoir`, including each warning), the ublk ABI probe and
CI-runtime seeding results, Firecracker identity, R2 endpoint/bucket (not
credentials), retention results, and the explicit `productionPoolSwitched: false`
result.

## Dispatch workflow

`.github/workflows/bake-github-x86-golden.yml` is dispatch-only and targets a
self-hosted `agentenv-bake` x86_64 runner. It checks out the requested Preloop
ref, builds the existing Preloop CLI/runner and AgentENV CLI, runs the same
command, and uploads provenance as a 90-day artifact. Supply the installed
kernel path and matching `--modules-dir` tree (or `modules_dir` for the
built-in metadata), Firecracker and regctl paths, readable R2 config, and
expected `uname -r`; set repository secrets `AGENTENV_URL` and
`AGENTENV_API_KEY`. An optional digest-pinned mirror reference can be supplied
as `rootfs_image`.

The workflow file itself must not use the `runner` context in job-level `env`:
the engine rejects it at parse time ("context `runner` is not allowed here"), so
the workflow fails evaluation instead of running. This file was fixed; the same
pattern remains in `kernel-rebuild.yml` on `main`, and the cpane runbook covers
running the bake by hand.
