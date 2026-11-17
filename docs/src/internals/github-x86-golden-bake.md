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
  --ci-runtime-dir /opt/agentenv-ci-runtime \
  --image-scan-script /path/to/gh-runner-images/scripts/scan-image.sh \
  --evidence-publish-script /path/to/evidence-publish.sh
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

## Pre-flight gate

A captured candidate is not published on the strength of the restore checks
alone. Immediately after `aenv snapshot create` the bake runs the 25-item
golden pre-flight checklist from `scripts/bake-cpane/preflight/`; its siblings
start from the resolved snapshot ID. The API claims the alias at creation, so
the gate cannot prevent the alias from existing during the audit; it deletes
the candidate when the gate fails.

```bash
scripts/bake-cpane/preflight/run-preflight.sh <candidate-alias> \
  --series 24 --out /path/candidate.preflight.json
```

The result is the same JSON shape as the 2026-11-04 audit files
(`series, alias, snapshotId, imageDigest, ranAt, host, items{1..25},
siblingTest, measured`, plus `policy`, `waivers`, and `gate`). The full object
is embedded in the bake provenance as `preflight.result`; `preflight.status`
and `preflight.waivers` are also recorded. A FAIL that is not explicitly waived
refuses publication: the bake prints the failed item numbers, writes the
provenance, attempts to delete the freshly captured candidate, and exits
non-zero. If the deletion succeeds no resolvable alias survives; if it fails
the message names the alias and snapshot ID that remain. WARN and NA never
block but are recorded.

Why "delete" and not "leave unaliased": the AgentENV API assigns an alias at
snapshot creation and has no rename/add-alias operation. The gate therefore
runs after capture and removes the candidate on failure; when deletion
succeeds, no half-published candidate remains. A failed deletion is reported,
not hidden. The `EXIT`/`INT`/`TERM` cleanup also deletes the builder snapshot
on a failed run; if either delete fails, the log names the alias/ID that
survives. (`aenv start` is what activates a candidate for validation.)

| Item | Meaning | Gate policy |
|---|---|---|
| 1 | `/etc/machine-id` empty/absent, or per-clone unique after reseal | FAIL |
| 2 | no SSH host keys at capture; ssh and ssh.socket disabled/masked | FAIL |
| 3 | no /var/lib/systemd/random-seed at all | FAIL |
| 4 | no runner registration state; runner binary unconfigured | FAIL |
| 5 | no credential stores, history, journal hits, private keys, PFX; public fixtures suppressed only by the image gate's content pins; binary-safe, timeout/error fails | FAIL |
| 6 | generic hostname; no persistent-net/DHCP/netplan residue | FAIL |
| 7 | `/tmp`, apt cache, swap leftovers | WARN |
| 8 | kernel has ACPI + VMGenID | FAIL for preloop3+ (or `--require-vmgenid`); WARN for older kernels |
| 9 | dmesg shows VMGenID probed | FAIL for preloop3+ (or `--require-vmgenid`); WARN for older kernels |
| 10 | CPU has rdrand/rdseed | FAIL |
| 11 | virtio-rng attached or not, recorded | WARN until virtio-rng is decided |
| 12 | `current_clocksource=kvm-clock` | FAIL |
| 13 | exact versions recorded | FAIL when the bake metadata is absent |
| 14 | snapshot taken after full boot and >=30 s idle | FAIL |
| 15 | no builder credentials in the snapshot VM | FAIL |
| 16 | memory layer clean: any non-allowlisted hit or incomplete coverage; allowlist is exact known false positives only | FAIL |
| 17 | no tenant data or job history | FAIL |
| 18 | no long-lived stateful processes/connections; ssh disabled/inactive/not masked | WARN |
| 19 | dockerd healthy in the captured parent: overlay2, baked images, zero containers | FAIL |
| 20 | one capture, conditionally downgraded only when items 8/9 and 21 PASS | FAIL, or recorded WARN with the mitigation |
| 21 | per-clone reseal measured (machine-id, boot_id, hostname, CRNG, clock) | FAIL |
| 22 | clock within 1 s of host at resume | FAIL |
| 23 | resume latency and time-to-ready | FAIL if no resume is ready; WARN when skipped |
| 24 | resume on every host class | NA (single host class) |
| 25 | cold-cache vs cached-start latency | NA |

Severity policy: **FAIL blocks publication**, WARN and NA do not. A waiver is
CLI-only, explicit and recorded; the non-waivable items and the skip escape
hatch are listed below. Item 19 is a hard FAIL: the parent starts docker before
capture, so an inactive/masked daemon fails the bake. Item 11's raw FAIL is a
policy WARN until the virtio-rng decision. Items 8/9 FAIL only for preloop3+
kernels or with
`--require-vmgenid`; older kernels get the recorded legacy WARN.

Item 5 shares `scripts/secret-scan-allowlist.txt` with the image secret gate
(`preloopdev/gh-runner-images`). The guest emits each token/private-key hit as
class, sha256 and path; a hit is suppressed only when the pin names the same
class, a path regex that full-matches it and the exact sha256. A fixture whose
bytes change therefore fails both gates, and the file is the single source of
truth for what counts as public. Supply it with `--secret-allowlist` or
`PREFLIGHT_SECRET_ALLOWLIST`; an absent file suppresses nothing and is recorded
in `measured.secretAllowlist`.

Notes on the conditional items:

- **8/9 (VMGenID).** preloop3 and later are the supported kernels and require
  ACPI + VMGenID: an absent/undeclared device is FAIL automatically (the
  preflight detects `preloopN` from the guest `uname`; `--require-vmgenid` is
  also accepted). Only kernels older than preloop3 get the legacy WARN. The
  wrapper passes `--require-vmgenid` for preloop3+, and a captured snapshot
  keeps the kernel it was baked with.
- **11 (virtio-rng).** Neither the current kernels nor the aenv device set
  attach a virtio-rng device. The check records the state (and the stale
  `/dev/hwrng` node) but does not block until the entropy policy is decided.
- **19 (docker in the parent).** The decision is to keep containerd and
  dockerd running in the captured parent: a running parent removes about 1.2 s
  of docker-ready latency per fork (1234/1439 ms vs 2454/2751 ms p50/p99), with
  no resume penalty, ~40.6 MB (+3.8%) memory layer and ~0.95 MB rootfs; the
  one-off cost is ~17 s at bake. Item 19 is a hard FAIL unless `docker info`
  answers with the `overlay2` driver, at least one baked image and zero
  containers (`docker ps -a` empty). The settle step unmasks and starts
  containerd/docker and waits for that state before capture; a parent with an
  inactive/masked daemon is a failed bake, not a warning. The Docker engine ID
  is baked into `/var/lib/docker/engine-id`, so every clone shares it
  regardless; that is documented, not fixed. The old 24.04 candidate, whose
  daemon is masked and inactive, reports item 19 FAIL and is not promotable.
- **14 (capture-time uptime).** The preflight reads uptime in a clone, so it
  can only show the clone has been up long enough at audit time; the bake's
  `guest_systemd_settle_script` is the authoritative pre-capture check that the
  base clone was settled. The item is not used to reconstruct capture time.
- **20 (conditional single-capture mitigation).** The bake passes
  `--single-capture` because its flow is known: build-golden snapshot, restore
  the base clone, finalize it, and call `snapshot create` once. That alone is
  not enough for the downgrade. Item 20 becomes WARN only when the same
  preflight run has **items 8 and 9 PASS** (VMGenID required for preloop3+ or `--require-vmgenid`)
  live) and **item 21 PASS** (per-clone reseal measured). The reason string and
  evidence item numbers are written to the item and to `conditionalWaivers` in
  provenance. Otherwise it stays FAIL. Standalone runs have no bake attestation and item 20 is FAIL; the sibling
  test only informs items 1/2/3/21. This is acceptable for now
  because both the base clone and every restored clone are reseeded on restore;
  capturing from a VM that never did work is a later bake redesign.
- **21 (reseal).** This is measured, never read from a config flag. It passes
  only when every sibling reported, all machine-id/boot_id/hostname values are
  distinct, the CRNG test is complete, the clock is within 1 s, and the
  independent-reseed exception is proven per clone. When no positive CRNG run
  is found (UNPROVEN, the normal branch for a working reseal), every sibling
  must carry `/run/aenv/reseal-status.json`, written by the reseal helper after
  its read-backs pass: `machine_id`/`boot_id` must equal that sibling's live
  values, the nonces must be distinct 32-hex values on every sibling, and the
  credited entropy must be at least 512 bits. A missing/inherited file, an
  identity mismatch or a duplicate nonce keeps item 21 FAIL. The candidate's
  parent is itself a resume, so the dmesg `crng reseeded` line is captured into
  every clone and is supporting evidence only; VMGenID (items 8/9) is recorded
  the same way. A positive CRNG run, partial identity, a missing sibling, or an
  unproven stream without an attestation is FAIL. Item 21 is waivable only
  while the server has no `[sandbox] clone_reseal` capability; once active, a
  failing measured reseal is non-waivable. Item 20 stays FAIL rather than
  taking its conditional WARN.
- **16 (memory scan).** The scanner builds its patterns from fragments, never
  copies a match into a scanner buffer, and excludes its own PFNs. Two
  acceptance mechanisms exist and neither is a prefix or substring allowlist:
  static SHA-256 hashes of exact known false positives (libunistring fixtures
  and Go runtime rodata, pinned in source and never nominated by the guest),
  and fixture provenance — JWT, AKIA and ssh-public-key values that also
  appear in the version-pinned upstream fixture trees (`FIXTURE_ROOTS`) are
  fixture text, not credentials. Private-key and header tokens (PEM, `ghp_`)
  never get fixture provenance.
  Every other non-allowlisted hit, and any of `gh[pous]_`, `github_pat`,
  `AKIA`, private-key, JWT, docker-auth or public-key shape, is FAIL. Coverage
  is computed from every direct-map PT_LOAD and MemTotal; a short read, read
  error, or coverage below 100% is an infrastructure FAIL. Non-direct-map
  segments alias the same physical pages and are excluded by design. The bake
  keeps the memory layer clean rather than broadening this list: the settle
  restarts containerd/docker after the alpine preload (a fresh dockerd holds
  no registry bearer-token cache) and zeroes free RAM, since freed pages are
  captured verbatim.

### Documented non-gating exceptions

- The Docker engine ID is baked in `/var/lib/docker/engine-id`, so every clone
  reports the same engine ID even though the daemon runs. Documented, not fixed.
- ASLR and the optional user-space canary can show shared state in the parent;
  this is informational and not a gate item.
- A state-holding user-space PRNG in the parent can be cloned; that limitation
  is documented, and clone reseal plus item 21 are the protection.

### Waivers and the skip escape hatch

An item a given bake cannot satisfy is waived explicitly, with a reason that is
written to both the preflight JSON and the bake provenance:

```bash
scripts/bake-github-x86-golden.sh ... \
  --preflight-waive 6 \
  --preflight-waive-reason "netplan residue accepted for this series"
```

Waivers are CLI-only (environment variables cannot weaken the gate), logged,
applied only at the gate, and never change the measured item status: a waived
FAIL remains FAIL in `items` with `"waived": true` and `waiverReason`. Items
**1, 2, 3, 4, 5, 16, 19 and 20 are non-waivable**. Item 21 is waivable only while
the server does not advertise `[sandbox] clone_reseal`; once active, a failing
measured reseal is refused even with a waiver. An infrastructure/unproven
failure is refused even for a waivable item and recorded in `waiverRefusals`. `--skip-preflight` is refused unless it is paired with
`--i-know-this-publishes-an-unchecked-golden`; both the skip and the
acknowledgement are recorded in provenance. Do not use either to make a red
golden look green.

### Image-layer scan before the bake

`--image-scan-script PATH` is called as `PATH <rootfs-image@sha256:…>` after the
rootfs manifest is verified and **before the first VM starts**. A non-zero exit
aborts the bake early, which is much cheaper than discovering a secret in an
image layer after a ~30 minute bake. The hook is optional until the
gh-runner-images `scripts/scan-image.sh` (Trivy layer secret/vulnerability scan
plus SBOM evidence) is merged; when it is absent the bake logs a WARN and
records `imageScan.status = "warn: …"` in provenance.

### Running the checklist standalone

Against an existing golden (it starts and deletes its own siblings, and never
modifies the snapshot or alias):

```bash
scripts/bake-cpane/preflight/run-preflight.sh \
  preloop-x86-github24-parity-618-20261103 \
  --series 24 --out /tmp/github24.preflight.json
```

The default is 3 siblings and 30 sequential resumes for item 23; pass
`--siblings N` or `--measure-latency N` to change that, or
`--measure-latency 0` to skip latency. `--require-vmgenid` enforces items 8/9.
`validate-preflight.py <json>` checks the schema without third-party packages.

### Trust boundary

The checklist runs inside the image under test and invokes image-supplied
binaries as root. A malicious image can lie; this is a hygiene measurement, not
remote attestation. Treat a pass as necessary, not sufficient.

### The offset-aware CRNG lesson

The checklist's DIFFER rows ("first 32 bytes", "uuid x5") are false negatives
for a cloned CSPRNG. Siblings of one snapshot sit at different offsets of the
same stream because startup consumers advance it by different amounts, so their
first bytes differ even when the generator state was cloned. The authoritative
test is the offset-aware overlap search in
`scripts/bake-cpane/preflight/stream-overlap.sh`: read 64 MiB (floor 32 MiB)
of `/dev/urandom` from each sibling and search both alignments with 8 KiB
anchors every 64 KiB. The detection floor is 128 KiB: a shorter run is not
evidence of anything; the grid can miss a shared run below 196607 bytes
(128 KiB + 64 KiB - 1), which is why those are UNPROVEN rather than
independent. A positive shared run proves a cloned CRNG. **No positive
run is UNPROVEN, never independence**; items 20/21 fail unless item 21 has a
verified per-clone reseal attestation (identity match, distinct nonces, >=512
credited bits) and every identity field is unique. The dmesg `crng reseeded`
line and VMGenID are supporting evidence only, because the candidate's parent
is itself a resume. The bake pins the
window with `--stream-bytes`; `PREFLIGHT_STREAM_BYTES` cannot go below 32 MiB.
Provenance records `measured.streamTest` (window, anchors, stride, floor,
coverage and per-pair offsets/runs). First-byte equality is informational only.

## Guest unit state at capture

This section states only what the checked-in settle script enforces. The
independent measured unit-state table is still being produced by the unit-state
audit; do not infer it from this prose. (Placeholder: add the measured table
here when it lands.)

`guest_systemd_settle_script` runs as root in the base clone before capture:

- **Docker/containerd run in the parent.** `docker.socket`, `docker.service`
  and `containerd.service` are explicitly unmasked (the old settle script
  masked them; an image-side mask owned by gh-runner-images, if present, is
  neutralized by the same `systemctl unmask`), started, and then polled until
  `docker info` answers. The settle fails unless the driver is `overlay2`,
  at least one image is present, and `docker ps -a` is empty. The settle is
  part of `validate_clone BASE finalize`, which runs before
  `capture_candidate`; a docker failure aborts before a candidate snapshot
  exists. After the alpine preload the settle restarts containerd and docker:
  the preload leaves registry bearer tokens in dockerd's live heap, and a
  resumed clone exposes them through `/proc/kcore`. A fresh daemon holds no
  auth cache, and the pulled image plus engine-id persist in
  `/var/lib/docker`, so the ~1.2 s fork benefit survives. Free RAM is then
  zeroed (~90% of MemAvailable) so freed heap pages are not captured verbatim.
  The captured memory layer therefore includes a running dockerd with an empty
  token cache; the engine ID in `/var/lib/docker/engine-id` is shared by every
  clone and is documented, not fixed.
- **SSH is unmasked, stopped and disabled, never masked.** `ssh.service`,
  `ssh.socket`, `sshd.service` and `sshd-keygen.service` (where the series has
  them) are added to the `unmask`/`disable`/`stop` lists. A clone can therefore
  `systemctl start ssh`. The image's own golden boot can still create host keys
  before this disable runs: 22.04 has `ssh.service` enabled; 24.04 has
  `ssh.socket` enabled and creates keys on the first connection; 26.04 runs
  `sshd-keygen.service` because `ConditionFirstBoot=yes` fires when the image
  machine-id is truncated. The image fix removes those enablement symlinks; the
  settle additionally FAILs before capture if any `/etc/ssh/ssh_host_*` exists.
  sshd is inactive at capture; item 2/5 and `guest-verify.sh` also FAIL on any
  baked host key, regardless of mtime.
- **The rest of the mask list is unchanged:** cloud-init, Azure/hypervisor
  agents, nvmf-autoconnect and chrony stay masked; primer and
  hosted-compute-agent stay disabled.

The settle's `SYSTEMD_BOOT_JSON` evidence now records `docker.ready`,
`docker.driver`, `docker.containers`, `sshActive`, the unmasked units and the
masked/disabled lists, so the bake provenance states what the script did.

## Evidence publication hook

`--evidence-publish-script PATH` is optional. After the preflight gate passes,
the candidate is validated and the first provenance is written, the bake calls:

```text
PATH --digest <image@sha256:...>      --provenance <provenance.json>      --preflight <preflight.json>      --alias <candidate-alias>      --snapshot-id <snapshot-id>      --kernel <expected-uname-r>      --firecracker <firecracker-version>
```

The contract is deliberately explicit so the image/runner evidence API being
built elsewhere can adapt. A failure is a **loud WARN**, never a bake failure:
the digest and the exact argument vector are appended to
`$HOME/aenv-bake/evidence-retry.jsonl` (override with
`AENV_GITHUB_X86_EVIDENCE_RETRY_FILE`), with no secret material. The second
provenance write records `evidencePublish.status`, the script hash and the
retry path (the hook output stays in the transient work directory). When the script is absent the hook is skipped and
recorded; nothing depends on the API existing.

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
8. **Runs** `docker.socket`, `docker.service`, and `containerd.service` in the
   captured parent. They are explicitly unmasked and started, then polled until
   `docker info` reports `overlay2`, at least one baked image, and zero
   containers. The measured trade is ~1.2 s less docker-ready latency per fork
   (1234/1439 ms vs 2454/2751 ms p50/p99), no resume penalty, +40.6 MB memory
   layer (+3.8%) and +0.95 MB rootfs, for one extra ~17 s snapshot at bake. The
   engine ID in `/var/lib/docker/engine-id` is baked into the rootfs and is
   shared by every clone; that is documented, not fixed. The preloop
   `docker-start.sh` owner is therefore not used for the golden's engine; the
   settle starts the image's units and item 19 FAILs if they are not healthy.
9. **Disables and stops** `ssh.service`, `ssh.socket`, and `sshd.service` where
   it is a real unit; it never masks them, so a workflow inside a clone can
   `systemctl start ssh`. The golden must not be running sshd at capture.
   Host keys are a separate problem: the image's own boot can create them before
   any bake-time disable runs. 22.04 has `ssh.service` enabled; 24.04 has
   `ssh.socket` enabled and creates keys on the first connection; 26.04 runs
   `sshd-keygen.service` because `ConditionFirstBoot=yes` fires when the image
   machine-id is truncated. A bake-time mask or disable cannot prevent that
   boot. The image-side fix (gh-runner-images) removes the enablement symlinks
   and keeps the units unmasked; the bake disables+stops them as defence in
   depth, FAILs at settle time if any `/etc/ssh/ssh_host_*` exists, and
   `guest-verify.sh` FAILs on any host key at capture regardless of mtime.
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
`…24-` (the default), or `…26-`. After the new candidate restores successfully
and the preflight gate passed, the bake calls
`scripts/bake-cpane/retire-old-goldens.sh --apply`. The script is dry-run by
default; `--apply` is the only destructive mode and the bake reaches it only
after capture, gate pass, and candidate validation.

`--keep N` (default 1) keeps the published alias plus `N-1` newer older family
aliases; use `--keep 2` for one rollback slot. It deletes this bake's builder
pack, whose alias prefix the bake captures from
`PRELOOP_GOLDEN_NAME_PREFIX` (`agentenv-github-x86-<epoch>-<pid>`) and passes as
`--builder-pack`. It never deletes aliases outside the family, protected
aliases (`AENV_GITHUB_X86_PROTECTED_ALIASES`), mixed/unrelated alias records,
snapshots referenced by live sandboxes, or an unknown name. A legacy
`agentenv-github-x86-*` bake artifact is deleted only with the explicit
`--include-legacy-bake-artifacts`; the bake never passes it.

The manifest is written to `--retirement-output` (default
`<provenance>.retirement.json`) and embedded in provenance under
`retention.manifest` and `retirement` (`status`, `planned`, `deleted`,
`refused`, `skipped`, `failures`, `bytesFreed`). A retention failure is a loud
WARN and a non-zero script exit, but it does not fail the bake: the new
candidate is already validated, and the operator can rerun the script by hand.
The provenance path is written before and after the evidence hook, so the
retirement result survives an evidence failure.

The repository has no safe reference-counted managed-layer GC. Retention
therefore leaves shared `managed-layers` objects in place. Use
`scripts/bake-cpane/prune-orphan-layers.sh --config /var/lib/aenv/config/config.toml`
for a dry-run report of layers referenced by no record; `--apply` is explicit
and refuses while the bake lock exists, while a record is unparsable, or when a
record body is missing. Never run it against a live bake. A host lock avoids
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
result. It also embeds the whole pre-flight object under `preflight.result`
(with `preflight.status`, the entrypoint, waivers and reason, and the
`--require-vmgenid`/latency/sibling settings), plus the early image-layer scan
under `imageScan` (`status`, script path and script sha256; the raw scanner
output stays in the transient work directory so matched text never reaches
provenance or publication).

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
