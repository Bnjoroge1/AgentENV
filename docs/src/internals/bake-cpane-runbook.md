# Rebaking the GitHub x86_64 golden on cpane

Operator runbook for `scripts/bake-github-x86-golden.sh` on the cpane
self-hosted AgentENV node. The script itself, its checks, and its provenance are
described in [GitHub Ubuntu x86_64 golden bake](./github-x86-golden-bake.md);
this page is the concrete cpane tooling, invocation, cost, hazards,
verification contract, current candidates, and the lifecycle of a golden. A bake
never activates a pool, never restarts `aenv`, and never overwrites an alias.

**The repository is the canonical home of the operator tooling.** The copies in
the operator's home directory on cpane are deploys, not sources; nothing that
matters may live only on that host, and nothing at all may live in `/tmp`.

## Preconditions

The bake must be able to read `/var/lib/aenv` (mode `0750 aenv:aenv`, which
holds the guest kernel and the repository config) and `/dev/kvm`, so it
normally runs as root. `~/` paths in this page are relative to the **operator's**
home directory on cpane; `sudo -i` makes `$HOME` `/root`, so a root shell must
point the wrapper at the operator's trees with the overrides below instead of
relying on `~`.

The bake needs:

- pinned guest kernel `/var/lib/aenv/deps/kernel/6.18.0-preloop3/vmlinux.bin`
  with `modules.builtin`/`modules.builtin.modinfo` beside it. The current
  wrapper uses the built-in-metadata mode (`--modules-metadata-dir`, no
  `--modules-dir`), and `--expected-kernel 6.18.0-preloop3` must equal both the
  kernel image directory name and the guest's `uname -r`;
- Firecracker `/var/lib/aenv/deps/firecracker/1.16.1-preloop1/firecracker`;
- regctl and the AgentENV repository config that selects the authenticated
  Cloudflare R2 OSS backend (`/var/lib/aenv/config/config.toml`);
- a Preloop checkout at a reviewed commit: `preloop` CLI, `official-image.toml`,
  and a Linux `preloop-runner` bundle (the released asset, see below);
- the host probes, built from the checked-in sources and kept in
  `~/aenv-bake/bin`: `nested-kvm-probe` (static KVM ioctl probe) and
  `bpfprobe` (static eBPF probe). The current wrapper passes
  `--allow-non-dogfood`, so the ublk ABI probe is not required and the candidate
  is declared as one that never hosts nested AgentENV.

### The runner bundle must be the released asset

Use the `preloop-runner` asset published with the Preloop release that matches
the CLI (for example v0.34.4). It is built with `cargo zigbuild` and requires at
most GLIBC 2.28, so it runs from 22.04 to 26.04. A plain `cargo build` on cpane
(Ubuntu 26.04, glibc 2.43) links GLIBC 2.39 and cannot run in a 22.04 guest
(2.35); the symptom before the bake had a preflight was
`restored clone runner validation failed` after a full candidate build. The
script now reads the bundle's highest `GLIBC_2.<minor>` symbol, compares it with
the series (22.04 → 2.35, 24.04 → 2.39, 26.04 → 2.41) and fails before any guest
starts, naming both numbers. Verify the sha256 published beside the release asset
after copying it to cpane.

## Persistent operator tooling (deploy by scp)

Everything lives under the operator's home directory on cpane, outside `/tmp`:

| Path on cpane | What it is |
|---|---|
| `~/aenv-bake/bake-github-x86-golden.sh` | deployed `scripts/bake-github-x86-golden.sh` |
| `~/aenv-bake/bin/regctl` | regctl v0.11.5, used for OCI manifest/config provenance |
| `~/aenv-bake/bin/nested-kvm-probe` | static KVM ioctl probe |
| `~/aenv-bake/bin/bpfprobe` | static eBPF probe (`kernel/bpfprobe.c`) |
| `~/aenv-bake/bake-cpane/preflight/` | deployed `scripts/bake-cpane/preflight/` (gate entrypoint, guest scanner, schema) |
| `~/aenv-bake/bake-cpane/retire-old-goldens.sh`, `retire_old_goldens.py` | family retention: dry-run by default, `--apply --i-understand` after the gate; deletes this bake's builder pack |
| `~/aenv-bake/bake-cpane/prune-orphan-layers.sh`, `prune_orphan_layers.py` | managed-layer orphan report (dry-run); no automatic GC; `--apply` refuses a live bake and belongs outside a bake window |
| `~/aenv-bake/runner-0.34.4/preloop-runner` | released runner bundle |
| `~/bake-series.sh` | deployed `scripts/bake-cpane/bake-series.sh` |
| `~/bake-as-root.sh` | deployed `scripts/bake-cpane/bake-as-root.sh`; the bake must run as root |
| `~/guest-verify.sh` | deployed `scripts/bake-cpane/guest-verify.sh` |
| `~/aenv-bake-tmp/` | `TMPDIR` for bakes and the single-bake lock |
| `~/aenv-golden-<series>-<alias>.provenance.json` | provenance output per candidate alias |
| `~/preloop-build/` | Preloop checkout/build for the engine binaries and `official-image.toml` |
| `~/preloop-old/` | Preloop checkout/build that still has `build-golden` (see the CLI section) |
| `/var/tmp/mirror-<series>/` | local OCI layout behind the loopback registry |
| `127.0.0.1:5050` | `registry:2` container `aenv-mirror`, so a bake pulls over loopback |

Deploy after changing a script in the repository:

```bash
scp scripts/bake-github-x86-golden.sh cpane:~/aenv-bake/
scp scripts/bake-cpane/bake-series.sh cpane:~/bake-series.sh
scp scripts/bake-cpane/bake-as-root.sh cpane:~/bake-as-root.sh
scp scripts/bake-cpane/guest-verify.sh cpane:~/guest-verify.sh
scp scripts/bake-cpane/bake-candidates-in-order.sh scripts/bake-cpane/mirror-image.sh \
    scripts/bake-cpane/fetch-layers.py scripts/bake-cpane/fix-layout.py \
    cpane:~/aenv-bake/bake-cpane/
scp scripts/bake-cpane/retire-old-goldens.sh scripts/bake-cpane/retire_old_goldens.py \
    scripts/bake-cpane/prune-orphan-layers.sh scripts/bake-cpane/prune_orphan_layers.py \
    scripts/bake-cpane/repo_inventory.py cpane:~/aenv-bake/bake-cpane/
ssh cpane 'chmod 0755 ~/aenv-bake/bake-github-x86-golden.sh ~/bake-series.sh ~/bake-as-root.sh ~/guest-verify.sh ~/aenv-bake/bake-cpane/*.sh ~/aenv-bake/bake-cpane/*.py'
```

This layout exists because the earlier tooling lived in `/tmp`: one reboot wiped
the patched bake script, regctl, and the KVM probe, and the only copy of the fix
was gone. Treat `scripts/bake-cpane/` and `scripts/bake-github-x86-golden.sh` as
the sources of record and the home directory as a cache.

## Disk preflight

cpane has one 936 GB root filesystem shared by the image-cache conversions, the
thin pool, and docker. One series costs roughly 45–55 GB of converted layers on
top of the thin pool and docker's own copy, and the host has crashed hard three
times from exhaustion during conversions.

- Start a conversion only with **≥ 120 GB free** on `/` and keep an external
  watchdog (it is not part of the bake script) that kills the bake below 35 GB.
- `docker buildx prune -f` frees the build cache; never `-a` and never
  `docker system prune`. Removing the local image after it is pushed frees about
  100 GB.
- Old candidates inside the family are fair game (`aenv snapshot ls --output
  json`, `aenv template delete <snapshotID>`), as are paused/running sandboxes
  from earlier experiments (`aenv ls --output json`, `aenv rm <sandboxID>`);
  every running sandbox holds its full guest memory.
- Do not `du` large trees while conversions are running: it turns I/O pressure
  into a stall.
- Do not delete the pinned runner-images digest or `managed-layers/*`; there is
  no reference-counted managed-layer GC.

Before starting, check `df -h /`, `free -g`, and that no other bake is running:

```bash
pgrep -af bake-github-x86-golden.sh
```

The lock is the concurrency guard, not the `pgrep`: the bake takes an exclusive
`flock` on `${TMPDIR}/agentenv-github-x86-golden.lock` (or an atomic `mkdir` of
`<lock>.d` with a pid file where `flock` is unavailable). A leftover file from a
killed bake is stale and does not block; the wrapper never deletes the lock.
Still run the `pgrep`: two bakes on this host share the cache, the thin pool,
and the uplink, and will starve each other.

Never run `prune-orphan-layers.sh --apply` in a bake window. It takes the same
exclusive lock for its whole inventory+delete run (and refuses if a live bake
holds it), but the lock cannot make a layer upload/commit atomic: a blob
uploaded while prune lists the bucket may be classified orphan before its
record is committed. Run prune between bakes, with no bake queued.

The historic "builder disk + 20 GiB" rule (148 GiB free for the 128 GiB builder)
belongs to the older 128 GiB-storage invocation. The current wrapper captures
64 GiB of guest storage, so the 120 GB conversion budget above is the number that
matters.

## Invocation

For several series in a row, `bake-candidates-in-order.sh` is the entry point:
it reuses an image whose evidence shows passing secrets and vulnerability
gates, builds and gates the image when it does not, and then bakes the candidate
and lets its preflight decide. It runs one registry-heavy job at a time, because
a bake and an image build compete for the same link and a 12 GB image makes that
visible:

```bash
PRELOOP_BIN=/home/<operator>/preloop-old/target/release/preloop \
/home/<operator>/aenv-bake/bake-candidates-in-order.sh 26.04 24.04 22.04
```

When an image gate reports findings you intend to accept, derive the pins with
`preflight/pins-from-findings.py`; it emits anchored, content-addressed pins for
fixture rules and refuses identity or credential-store rules, which belong in
the image build instead.

The wrapper is the current invocation. It pins the kernel from `BAKE_KERNEL`,
Firecracker, regctl/probe paths and the resource tuple, keeps `TMPDIR` and the
lock in `~/aenv-bake-tmp`, protects the rollback aliases, and passes
`--allow-non-dogfood`:

```bash
sudo -i
export BAKE_HOME=/home/<operator>/aenv-bake \
       BAKE_TMPDIR=/home/<operator>/aenv-bake-tmp \
       PRELOOP_BUILD=/home/<operator>/preloop-build
setsid nohup /home/<operator>/bake-series.sh \
  24.04 \
  'ghcr.io/preloopdev/gh-runner-images:ubuntu24-parity-amd64-v20261103p1@sha256:729411ef05995821d19f8df0977c32397726f4a97a9eba0c2eb5aa7ab87872b9' \
  preloop-x86-github24-parity-618-20261103 \
  >/home/<operator>/bake-24p1.log 2>&1 &
```

Keep the log out of `/tmp` as well; it is the only record of a bake that may run
for hours.

`bake-series.sh SERIES ROOTFS_REF@DIGEST ALIAS [EXTRA_PROTECTED]` accepts
`22.04`, `24.04`, and `26.04`, derives the alias family
`preloop-x86-github<series>-`, and writes the provenance to
`$HOME/aenv-golden-<series>-<alias>.provenance.json` — for a `sudo -i` run that is
`/root`, so copy it out or set `HOME` to the operator's. It passes
`--cpus 4 --memory-mib 8192 --storage-gb 64`; that tuple is captured in the
snapshot forever. Overrides: `BAKE_HOME`, `BAKE_TMPDIR`, `PRELOOP_BUILD`,
`BAKE_RUNNER_BUNDLE`, `BAKE_KERNEL`.

`BAKE_KERNEL` defaults to `6.18.0-preloop3` and names both the kernel image
directory (`/var/lib/aenv/deps/kernel/$BAKE_KERNEL/vmlinux.bin`) and
`--expected-kernel`. The supported kernel is the latest preloop release; use
`BAKE_KERNEL` only to select a different installed release. The wrapper parses
`preloopN` and adds `--require-vmgenid` when `N >= 3`, and the preflight also
treats preloop3+ as requiring VMGenID even when run standalone. A captured
snapshot keeps the kernel it was baked with; changing `BAKE_KERNEL` affects
only the next bake.

Every series is baked with `--rootfs-source-ref` set to the official 24.04 amd64
pin, which the wrapper hardcodes. That flag is the provenance gate that
authorizes a digest-pinned mirror of the official export; it is not a claim that
the mirror is a 24.04 image (the 22.04 and 26.04 bakes pass it too, and the
series is proven by the rootfs manifest's `ubuntu22-*`/`ubuntu26-*` version).

Direct invocation of the underlying script is still supported and is the only
way to change a pin the wrapper hardcodes; `--help` lists every flag, and every
flag has an `AENV_GITHUB_X86_*` environment variable. Retention is configurable
with `--retire-keep N` (default 1, meaning the published alias plus N-1 older
family aliases) and `--retirement-output PATH`. The variables worth
knowing:

### The Preloop CLI the bake needs

`--preloop` must point at a CLI that still has `build-golden` with the AgentENV
backend, and that backend rejects a per-sandbox resolver. `preloopdev/preloop`
removed both: `golden build` is SmolVM-only and reads no `PRELOOP_VM_BACKEND`,
and its `build-golden` name is now an unknown subcommand. The working
combination is commit `b3b409680` plus one change in
`crates/preloop-cli/src/main.rs`: replace both `dns: Some(runner_dns()),`
initialisers with

```rust
dns: match vm_backend()? {
    VmBackend::Agentenv => None,
    VmBackend::Smolvm => Some(runner_dns()),
},
```

Without that, AgentENV fails the bake with `invalid VM configuration: AgentENV
exposes no per-sandbox resolver setting; `dns` cannot be honoured`.

The same commit needs a second fix, in
`crates/preloop-vm/src/agentenv.rs` (`prepare_guest_dirs`). It creates
`/run/preloop-vm-staging` and `/run/preloop-vm-secrets` inside the guest, but
`aenv exec` runs as the image's default user and `/run` belongs to root, so the
bake dies with `prepare_guest_dirs failed … Permission denied`. Escalate through
the image's passwordless sudo contract, which the gate verifies anyway, and hand
the directories to the exec user so the uploads that follow can write:

```sh
sudo -n mkdir -p /run/preloop-vm-staging /run/preloop-vm-secrets \
  && sudo -n chown "$(id -u):$(id -g)" /run/preloop-vm-staging /run/preloop-vm-secrets \
  && chmod 700 /run/preloop-vm-secrets
```

A third fix is needed at capture. The shared golden flow calls
`provider.stop()` before `provider.pack()` because smolvm needs a powered-off
VM, but AgentENV snapshots a running sandbox and refuses a paused one, and
pause-then-resume rotates the envd token the host tracks while the restored
guest keeps the one in memory. That mismatch surfaces later as
`envd init: … status code 401 Unauthorized` when the next clone boots. Make
`stop` leave the sandbox running when the bake asks for it, and let `pack`
resume as a belt-and-braces no-op:

```rust
async fn stop(&self, name: &MachineName) -> Result<(), VmError> {
    if std::env::var("PRELOOP_AENV_KEEP_RUNNING_ON_STOP").ok().as_deref() == Some("1") {
        return Ok(());
    }
    …
}
```

The wrapper exports `PRELOOP_AENV_KEEP_RUNNING_ON_STOP=1`, and `pack` still
calls `aenv resume` first so a paused sandbox from an earlier attempt can be
captured too.

The wrapper also exports `PRELOOP_AENV_TTL_SECS` (default `7200`). The provider
creates the builder sandbox with that TTL, and a short TTL pauses the VM before
the multi-minute provisioning finishes.

The bake then has to run as root (it also stages host directories under `/run`,
and root's `regctl` needs the local-registry trust below). The deployed build
for the 2026-11-09 candidates is `~/preloop-old/target/release/preloop`, built
with `cargo build --release -p preloop-cli` in a worktree at that commit; select
it with `PRELOOP_BIN` and start the bake through `~/bake-as-root.sh`, which
reads the operator's `aenv` credential and exports it rather than printing it.

### Getting a 12 GB image onto the host

The bake pulls its rootfs from a registry, and every gated image is 10-12 GB.
GHCR's blob CDN truncates such layers on a long link (`unexpected EOF`), regctl
restarts a whole blob on a short read, and the sandbox service gives up after
five copy attempts: two bakes died there after ninety minutes each. A loopback
registry removes the download from the bake entirely.

```bash
# once per host
docker run -d --restart unless-stopped -p 127.0.0.1:5050:5000 --name aenv-mirror registry:2
# regctl accepts plain HTTP only when told to, for the operator AND for the
# sandbox user (the service runs regctl as `aenv` with HOME=/var/lib/aenv)
regctl registry set --tls disabled 127.0.0.1:5050
sudo -u aenv env HOME=/var/lib/aenv <regctl> registry set --tls disabled 127.0.0.1:5050

# get the image across, resumably
scripts/bake-cpane/mirror-image.sh <ref@sha256:...> 24.04
scripts/bake-cpane/fetch-layers.py --layout /var/tmp/mirror-24.04 --image sha256:...
scripts/bake-cpane/fix-layout.py --layout /var/tmp/mirror-24.04 --image-ref <ref@sha256:...>
regctl image copy ocidir:///var/tmp/mirror-24.04:latest 127.0.0.1:5050/gh-runner-images:24.04

# bake from loopback; the digest is the same manifest digest
PRELOOP_BIN=... ~/bake-series.sh 24.04 \
  127.0.0.1:5050/gh-runner-images@sha256:<digest> preloop-x86-github24-parity-618-<stamp>
```

`fetch-layers.py` needs the layer list, so give it the manifest digest; it
verifies every assembled file against that digest, and `fix-layout.py` refuses
to write an index while a layer is missing. A file's size proves nothing: an
interrupted copy leaves pre-truncated files at the right size.

A build can skip that work entirely: `scripts/build-parity.sh --mirror-ref
127.0.0.1:5050/gh-runner-images:<series>` copies the gated layout it already
scanned, so the mirror holds the published digest without a second transfer.



| Variable | Meaning |
|---|---|
| `PRELOOP_BIN`, `PRELOOP_AENV_BINARY`, `PRELOOP_RUNNER_BUNDLE`, `PRELOOP_OFFICIAL_IMAGE_TOML` | CLI, `aenv`, runner bundle, and Toml paths for the corresponding flags |
| `AENV_GITHUB_X86_KERNEL_IMAGE`, `AENV_GITHUB_X86_EXPECTED_KERNEL`, `AENV_FIRECRACKER_BINARY`, `AENV_REGCTL` | guest kernel, expected `uname -r`, Firecracker, regctl |
| `AENV_GITHUB_X86_REPOSITORY_CONFIG` (or `AENV_CONFIG_PATH`) | AgentENV config proving the OSS/R2 backend |
| `AENV_GITHUB_X86_ROOTFS_IMAGE`, `AENV_GITHUB_X86_ROOTFS_SOURCE_REF` | digest-pinned runner export and the official pin authorizing it |
| `AENV_GITHUB_X86_CANDIDATE_ALIAS`, `AENV_GITHUB_X86_GOLDEN_FAMILY_PREFIX`, `AENV_GITHUB_X86_PROTECTED_ALIASES` | new inactive alias, retention family, extra protected aliases |
| `AENV_GITHUB_X86_CPUS`, `AENV_GITHUB_X86_MEMORY_MIB`, `AENV_GITHUB_X86_STORAGE_GB` | captured resource tuple |
| `AENV_GITHUB_X86_MODULES_DIR`, `AENV_GITHUB_X86_MODULES_METADATA_DIR`, `AENV_GITHUB_X86_ALLOW_NON_DOGFOOD` | full module tree, built-in metadata directory, skip the nested-AgentENV gate |
| `AENV_GITHUB_X86_PROVENANCE_OUTPUT`, `AENV_GITHUB_X86_LOCK_FILE` | provenance JSON, single-bake lock (default `${TMPDIR:-/tmp}/agentenv-github-x86-golden.lock`) |
| `AENV_GITHUB_X86_PREFLIGHT_{SCRIPT,VALIDATOR,OUTPUT,REQUIRE_VMGENID,LATENCY,SIBLINGS}` | preflight entrypoint/validator, JSON path, VMGenID enforcement, latency resumes, sibling count |
| `AENV_GITHUB_X86_IMAGE_SCAN_SCRIPT`, `AENV_GITHUB_X86_EVIDENCE_PUBLISH_SCRIPT`, `AENV_GITHUB_X86_EVIDENCE_RETRY_FILE` | early image-layer scan, optional evidence hook, retry JSONL path |
| `AENV_GITHUB_X86_RETIRE_SCRIPT`, `AENV_GITHUB_X86_RETIRE_KEEP`, `AENV_GITHUB_X86_RETIREMENT_OUTPUT` | retention entrypoint, number of family aliases to keep including the published one (default 1), manifest path |
| `AENV_URL`, `AENV_API_KEY` | temporary `0600` aenv credentials; otherwise the existing `aenv auth` credentials are used |

Waivers and `--skip-preflight` are CLI-only; no environment variable can set them.
`PREFLIGHT_SECRET_ALLOWLIST` is the default for the preflight's
`--secret-allowlist` (the image gate's content-pinned fixture list); it can only
suppress a hit that matches rule, path and sha256.

`PRELOOP_VM_BACKEND`, `PRELOOP_REQUIRE_BASE_DIGEST`, `PRELOOP_RUNNER_BASE_IMAGE`,
`PRELOOP_GOLDEN_NAME_PREFIX`, and `PRELOOP_RUNNER_{CPUS,MEMORY_MIB,STORAGE_GB}`
are set by the script for `build-golden`; do not set them yourself.

## Expected cost

Measured on cpane for the historical `6.18.0-preloop2` p1 candidates:

- The alias is named before `build-golden`, and the candidate snapshot appears
  11–13 minutes later; the restored validation clone starts about 3 minutes
  after that. Plan **30 minutes for a warm bake**, and reserve an hour for a cold
  image cache. The dispatch workflow allows 180 minutes.
- **Publish is upload-bound.** cpane's uplink is about 40 Mbit/s, so a cold
  series takes **65–75 minutes** to upload even when all 20 image layers are
  conversion-cache hits (the layers are 2–4 GB each). A config-only patch that
  reuses 20 cache hits converts one new layer and still spends that hour
  publishing.
- The whole operation therefore costs about two hours of wall clock per series
  from a cold cache, and most of it is not CPU.

## Image-cache GC deletes in-flight conversions

The scheduled image-cache maintenance pass reaps converted layers that no
config, operation hold, or live sandbox references. A template build's converted
layers look exactly like that until the build publishes, so a pass that lands
inside the convert → publish window deletes the build's own working set. The
build then fails at `canonicalize managed layer '<…>/overlaybd.commit'` (the file
is gone), and the conversion index is reclaimed too:

```
2026-11-02 22:34:45 image cache reclaimed stale conversion indexes stale_indexes=19
2026-11-02 22:34:45 image cache maintenance pass complete reclaimed=19 freed_bytes=41794733056
2026-11-02 22:36:29 template build failed: … canonicalize managed layer … No such file or directory
```

This is [issue #48](https://github.com/preloopdev/AgentENV-private/issues/48);
the fix direction is to hold the build's converted commits for the build's
lifetime. Until it lands, disable the pass around conversions:

```ini
# /var/lib/aenv/config/config.toml
[image.cache.gc]
enabled = false
```

```bash
systemctl restart aenv.service
journalctl -u aenv.service -n 300 --no-pager | grep -F 'maintenance pass complete'
# run conversions, bakes, and publishes
```

Restarting is not optional: `start_local_image_maintenance_task` reads the
config at startup, so a running process keeps the previous value (observed:
config said `enabled = false` and passes kept running). Confirm no
`maintenance pass complete` line appears after the restart — the pass runs every
1800 s, at about `:04:44` and `:34:44` past the hour on cpane. When the work is
done, re-enable the pass, restart, and let one pass run only while nothing is
converting.

Deleting prefetch templates and then letting a pass run has the same effect on a
later bake: it reaps converted layers that bake could have reused, which cost a
60-minute reconversion once.

## Verification

`guest-verify.sh` is the verification contract for a baked candidate. Start a
throwaway sandbox from the alias and push the script through the AgentENV API
(the guests have sshd masked, so use `aenv upload`/`aenv exec`, not scp):

```bash
aenv start preloop-x86-github24-parity-618-20261103
aenv upload <sandbox> ~/guest-verify.sh /tmp/guest-verify.sh
aenv exec <sandbox> -- sudo sh /tmp/guest-verify.sh | tee ~/guest-verify-24p1.log
```

It prints one `CHECK <name> PASS|FAIL|WARN - <detail>` line per check and ends
with `VERIFY_RESULT fails=N warns=M`; the exit status is nonzero when any check
failed. A candidate is only promotable with `fails=0`.

Accepted warnings — everything else is a finding:

| Warning | Why it is benign today |
|---|---|
| `identity.listeners-agent` | the guest agent listens on `:49983` |
| `docker.cgroup-delegation` | cgroup controllers are visible inside containers |
| `runner.toolcache-python` | the toolcache python3 probe finds no runnable interpreter |
| `system.nofile` | `ulimit -n` is 1024 |
| `absence.users` | the image ships an extra login user `ubuntu` |

`identity.ssh-host-keys` is **not** accepted anymore: baked host keys are a
FAIL in `guest-verify.sh` and in preflight item 2, because they are a shared
private key in every clone. The row used to be a WARN; the next image bake
removes the keys.

The last measured `guest-verify.sh` baseline (before the dockerd-in-parent and
ssh-disable changes) was `fails=0` and `warns=4` on 22.04, `warns=5` on 24.04
and 26.04; re-measure it on the next bake. The three 2026-11-04 candidates now report
`fails=1` (`identity.ssh-host-keys`) because that check was raised from WARN to
FAIL; they are inactive inspection candidates, not promotable (see
[Current goldens](#current-goldens-retired-p1-candidates)).

### eBPF

`kernel/bpfprobe.c` (the static observer added on the `test/kernel-ebpf-smoke`
branch, PR #47) is the eBPF check: it loads a program and reads the map back. It
was verified on all three current candidates. Use the static build; the prebuilt
observer runs on 22.04 even though it carries weak `GLIBC_2.39` symbol
references.

## Pre-flight gate (25 items)

The bake now runs the 25-item checklist from
`scripts/bake-cpane/preflight/run-preflight.sh` immediately after capture and
before the candidate is used for validation; its siblings start from the
resolved snapshot ID, not the alias. The full result is embedded in the bake
provenance under `preflight.result`; `preflight.status` is `pass`, `fail`, or
`skipped`. A FAIL is refused unless explicitly waived. The detailed table and
the design are in
[GitHub Ubuntu x86_64 golden bake § Pre-flight gate](./github-x86-golden-bake.md#pre-flight-gate);
this section is the operator's summary.

| Item | Check | Gate |
|---|---|---|
| 1 | machine-id empty, or unique after reseal | FAIL |
| 2 | no SSH host keys at capture; ssh and ssh.socket disabled/masked | FAIL |
| 3 | no /var/lib/systemd/random-seed at all | FAIL |
| 4 | no runner registration; runner unconfigured | FAIL |
| 5 | no credentials/private keys/PFX/history/journal hits; same content pins as the image gate; binary-safe, timeout/error fails | FAIL |
| 6 | generic hostname and no network residue | FAIL |
| 7 | `/tmp`, apt cache, swap | WARN |
| 8 | ACPI + VMGenID in the kernel | FAIL for preloop3+ (or `--require-vmgenid`); WARN older |
| 9 | dmesg/sysfs VMGenID evidence | FAIL for preloop3+ (or `--require-vmgenid`); WARN older |
| 10 | rdrand/rdseed | FAIL |
| 11 | virtio-rng state recorded | WARN until the entropy decision |
| 12 | `clocksource=kvm-clock` | FAIL |
| 13 | versions recorded (`/etc/preloop-bake.json`) | FAIL when absent |
| 14 | full boot and >=30 s idle | FAIL |
| 15 | no builder credentials in the VM | FAIL |
| 16 | memory scan: real secret material | FAIL on any non-allowlisted hit or incomplete coverage |
| 17 | no tenant data/job history | FAIL |
| 18 | long-lived processes/connections; ssh unit state | WARN |
| 19 | dockerd healthy in the captured parent (overlay2, images, 0 containers) | FAIL |
| 20 | one capture, conditionally downgraded only when items 8/9 and 21 PASS | FAIL or recorded WARN |
| 21 | per-clone reseal measured | FAIL |
| 22 | clock within 1 s of host | FAIL |
| 23 | resume latency/time-to-ready | FAIL when no resume is ready; WARN if skipped |
| 24 | every host class | NA (one host class) |
| 25 | cold-cache vs cached-start | NA |

Severity policy: **FAIL blocks publication**, WARN and NA do not. Item 19 is a
hard FAIL: the settle step unmasks and starts containerd/docker, waits for
`docker info` (overlay2, zero containers), and fails before capture if it
cannot, so a captured parent with an inactive/masked daemon is a failed bake.
Item 11 remains WARN until the virtio-rng decision. Items 8/9
are REQUIRED (FAIL when absent) for preloop3 and later; the preflight detects
`preloopN` from the guest and the wrapper also passes `--require-vmgenid`.
Only kernels older than preloop3 get the legacy WARN. Item 5 shares the image
gate's content pins. The guest reports every token and private-key hit as its
class, SHA-256 and path; the host suppresses a hit only when
`scripts/secret-scan-allowlist.txt` from `preloopdev/gh-runner-images` carries
the same class/rule, an anchored path regex that full-matches the path, and the
exact SHA-256 of the file's bytes. That file is the single source of truth for
"this fixture is public": a fixture the image gate proved harmless is accepted
inside the guest too, and there is no second list to drift. A version bump or
any other change to the fixture changes the bytes, so the pin stops matching
and **both** gates fail until someone reviews the new fixture and re-derives
the hash. The bake supplies the file with `--secret-allowlist` or by exporting
`PREFLIGHT_SECRET_ALLOWLIST`; an absent file suppresses nothing and is recorded
in `measured.secretAllowlist` (with no hits the item still passes). A path-only
entry, an unknown class, an unhashed directory hit or an incomplete structured
report is a FAIL with the offending path and hash in the evidence, never a
silent pass. Item 16's scanner allowlists only static SHA-256
hashes of exact known false-positive values: libunistring/libgnutls fixtures and
Go runtime rodata concatenations (the `gho_brew...` and base64-looking `AKIA...`
strings). There is no prefix or substring allowlist; any non-allowlisted
`gh[pous]_`, `AKIA`, private-key or other hit is FAIL, and short/incomplete
kcore coverage is an infrastructure FAIL. Item 20 is not a blanket waiver: it
becomes WARN only when
items 8/9 PASS (required for preloop3+) and item 21 PASS in the same run; the
reason and evidence item numbers are recorded in provenance
(`conditionalWaivers`).

Waivers are CLI-only (environment variables cannot weaken the gate), explicit and recorded:

```bash
--preflight-waive 6 --preflight-waive-reason "netplan residue accepted for this series"
```

Items **1, 2, 3, 4, 5, 16, 19 and 20 are non-waivable**. Item 21 is waivable only
while the server does not advertise `[sandbox] clone_reseal`; once that
capability is active, a failing measured reseal is refused even with a waiver.
A waiver attempt on a protected item is rejected by the shell and by the
preflight parser. Items 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 17, 18, 21
(while `clone_reseal` is absent), 22, 23, 24 and 25 may be waived explicitly,
but an infrastructure/unproven failure is never waived and the refusal is
recorded.

A waived FAIL still appears as FAIL in the JSON with `"waived": true` and the
reason; `gate.status` passes. `--skip-preflight` is refused without
`--i-know-this-publishes-an-unchecked-golden`, and both are written to
provenance. The image-layer hook is `--image-scan-script PATH`; it runs before
the first VM, fails the bake early, and records `imageScan.status` (WARN when
the script is absent until gh-runner-images ships `scan-image.sh`).

### Run it standalone

```bash
~/aenv-bake/bake-cpane/preflight/run-preflight.sh \
  <candidate-snapshot-id> --alias <candidate-alias> --series 24 \
  --out ~/aenv-bake/bake-cpane/preflight/github24.preflight.json \
  --siblings 3 --measure-latency 30 --single-capture \
  --image <rootfs-ref>@sha256:<digest> \
  --server-config /var/lib/aenv/config/config.toml \
  --firecracker /var/lib/aenv/deps/firecracker/1.16.1-preloop1/firecracker \
  --aenv /usr/local/bin/aenv --require-vmgenid
```

That is the bake's own argument set (`run_candidate_preflight` in
`bake-github-x86-golden.sh`). A shorter invocation omits flags the bake passes,
including `--single-capture`: without it item 20 FAILs, because a standalone
run cannot attest a single capture. Use the full set for any verdict.

Run the gate in a fresh clone of the candidate, never in a clone used for
investigation. The memory scan reads all of guest RAM, and freed pages are not
zeroed, so anything a previous command loaded (greps, Python, uploads) can
appear as a secret-shaped hit that the candidate itself never held in a file.
The bake applies the same rule to itself: after the alpine preload it restarts
containerd and docker (clearing dockerd's registry bearer-token cache) and
zeroes free RAM before capture, so the candidate's memory layer holds no token
residue.

Do not widen `FIXTURE_ROOTS` in `memory-scan.py` to whole package trees. A
value found under a root is accepted without provenance, so a broad root turns
the fixture rule into a blanket allowlist. Add a root only at the
version-pinned package directory whose files were checked to contain the
value, and review the change as a gate change. Fixture provenance covers JWT,
AKIA and ssh-public-key values only; private keys and header tokens are never
provenanced.
Item 22's clock check samples over several execs and keeps the smallest
round trip: a single exec under load times the agent, not the guest clock
(one 11 s exec read as -5.686 s of skew on a clone whose real offset was
-0.064 s). A clock FAIL with a large `best exec RTT` in evidence is the
host being slow, not the candidate.


The tooling is in the repository under `scripts/bake-cpane/preflight/`; the
copy on cpane is a deploy. The bake defaults to
`bake-cpane/preflight/run-preflight.sh` next to the script; when the deployed
wrapper lives elsewhere (for example `~/aenv-bake/bake-github-x86-golden.sh`),
set `AENV_GITHUB_X86_PREFLIGHT_SCRIPT=~/aenv-bake/bake-cpane/preflight/run-preflight.sh`
so the gate uses the deployed copy. It starts and deletes its own siblings, runs
the CRNG stream test immediately after start, then the memory scan as the first
guest command (before any key file is read), and never writes to the snapshot or
alias. Defaults: 3 siblings, 30 latency
resumes. `--measure-latency 0` skips item 23. `--work-dir` creates a private 0700
`run-*` child and only that child is removed; the supplied directory and its
other contents are never deleted. `--keep-work` keeps the child.
`--stream-bytes` pins the CRNG window (floor 32 MiB). Validate the output with
`validate-preflight.py <json>`. Exit status is 0 pass, 1 runtime/error, 2
gate/argument failure; the bake treats any non-zero as refusal.

### Trust boundary

The checks run inside the image under test, as root, and invoke image-supplied
binaries (`ssh-keygen`, `docker`, `systemctl`, `grep`, …). A malicious image can
lie to the gate; this is a hygiene measurement, not remote attestation. The
harness scripts are uploaded into the ephemeral clone under `/tmp`; the
snapshot, alias and host are never written. Treat a pass as necessary, not
sufficient, and keep the image source and build provenance independent.

### The offset-aware lesson

DIFFER rows such as "first 32 bytes" and "uuid x5" are **false negatives** for a
cloned CRNG: siblings sit at different offsets of one stream, so their first
bytes differ even when the state was cloned. The gate therefore uses the
offset-aware overlap search (`stream-overlap.sh`, 64 MiB default / 32 MiB
floor per sibling, 8 KiB anchors every 64 KiB, both alignments, 128 KiB
detection floor). A positive run proves a clone; **no positive run is
UNPROVEN** and fails items 20/21 unless item 21 has independent reseed evidence
and unique identity. `--stream-bytes` pins the window in the preflight and
`PREFLIGHT_STREAM_BYTES` cannot lower it below 32 MiB. Never "fix" a red CRNG
test by comparing first bytes.

## Guest unit state at capture

The source of truth for this section is `guest_systemd_settle_script` in the
bake; the independent measured unit-state table is still being produced by the
unit-state audit. (Placeholder: add that table when it lands; do not infer it
from this prose.)

- **Docker/containerd are running in the parent.** The settle script removes
  them from the mask list, runs `systemctl unmask containerd.service
  docker.socket docker.service` (this also neutralizes an image-side mask owned
  by gh-runner-images), starts them, and polls `docker info` until the driver is
  `overlay2`, at least one image is present, and `docker ps -a` is empty. It
  fails the bake otherwise. This settle runs inside `validate_clone BASE
  finalize`, which is called **before `capture_candidate`**; a docker failure
  therefore aborts the bake before any candidate snapshot exists. This costs
  about 17 s at bake and buys ~1.2 s of
  docker-ready latency per fork; the measured trade was +40.6 MB memory layer
  (+3.8%) and +0.95 MB rootfs, no resume penalty.
- **The Docker engine ID is shared.** `/var/lib/docker/engine-id` is baked in
  the rootfs, so every clone reports the same engine ID even though the daemon
  is running. Documented; not fixed here.
- **SSH is disabled, stopped and NOT masked.** `ssh.service`, `ssh.socket`, `sshd.service` and `sshd-keygen.service` (when
  the series has them) are unmasked, stopped and disabled so
  a workflow inside a clone can `systemctl start ssh`. The image's own golden
  boot can still create host keys before the disable runs: 22.04 has
  `ssh.service` enabled; 24.04 has `ssh.socket` enabled and creates keys on the
  first connection; 26.04 runs `sshd-keygen.service` because
  `ConditionFirstBoot=yes` fires when the image machine-id is truncated. The
  image-side fix removes those enablement symlinks; the bake also FAILs at
  settle time if any `/etc/ssh/ssh_host_*` exists, and `guest-verify.sh` FAILs
  on any host key at capture regardless of mtime. Items 2/5 keep the
  post-capture check, and item 18 records the unit states.
- **The image-side source of the old docker/ssh masks.** The only
  docker/containerd/ssh mask in this repository was the settle script's old
  `MASKS` list; it is gone. If the image itself masks these units, that mask is
  owned by gh-runner-images; the settle's unconditional unmask handles docker,
  and ssh is explicitly disabled (not masked) after any image state. This
  document does not claim what the current image contains.

Evidence publish is an optional post-publication hook: after the gate passes and
the candidate is validated, the bake calls
`<path> --digest <image@digest> --provenance <json> --preflight <json>
--alias <alias> --snapshot-id <id> --kernel <uname-r> --firecracker <version>`.
A failure is a loud WARN, never a bake failure, and appends the digest plus the
exact argument vector to `$HOME/aenv-bake/evidence-retry.jsonl` (no secrets).
The provenance records status, script hash and retry path; the hook output stays
in the transient work directory.
It is skipped and recorded when absent.

## Current goldens (retired p1 candidates)

The three p1 candidates recorded on 2026-11-04 (aliases carry the 20261103
stamp) were baked with `6.18.0-preloop2` and are **retired inspection/rollback
candidates**. All three FAIL the fail-closed gate and are inactive inspection
candidates; **no promotion is allowed from this set**. The 2026-11-04 audit
listed items **1, 2, 3, 5, 8, 9, 11, 12, 16, 19, 20 and 21**. After the scanner
allowlist fix, item 16 is PASS on the 24.04 candidate (the audit's `AKIA` and
`gho_` hits were exact known false positives: a libunistring fixture and Go
runtime rodata, not credentials), so the 24.04 real FAILs are **1, 2, 3, 5, 12,
19, 20 and 21** (item 19 is a hard FAIL because docker is not running in the
captured parent), item **11** a policy WARN (virtio-rng undecided), and
items **8/9** WARN because preloop2 has no ACPI/VMGenID (they become FAIL for
preloop3+ or with `--require-vmgenid`). Re-measure 22.04/26.04 with the corrected
scanner before quoting their item-16 state. The historical audit JSON is under
`~/golden-audit/*.preflight.json`; it is not the permanent verdict.

The **next bake** — preloop3 (ACPI/VMGenID) + the gh-runner-images hygiene image
(no host keys/snakeoil/random-seed) + a clone-reseal-capable server — is
expected to pass the gate. Read the preflight result against this table; any
other FAIL means do not publish.

| Items | Expected result for the upcoming 24.04 bake |
|---|---|
| 1, 2, 3, 4, 5, 6, 10, 12, 13, 14, 15, 16, 17, 19, 21, 22 | **PASS** |
| 8, 9 | **PASS** is mandatory for preloop3+; with `--require-vmgenid` a missing ACPI/VMGenID is FAIL, not WARN |
| 20 | the recorded **conditional WARN** only when 8/9/21 PASS in the same run; the code never returns PASS and FAIL means not ready |
| 7, 11, 18, 23 | **WARN allowed** (non-blocking); 11 is the undecided virtio-rng policy |
| 24, 25 | **NA** (one host class; no cold-cache host) |

Items 1/2/3/5/16/19/21 are the hard hygiene/identity rows and must PASS. Item 20
never passes on a standalone run and must not FAIL for the bake when the
conditional mitigation is complete. Items 24/25 are NA by nature and do not
block. Any FAIL not listed here, or an item 20 FAIL, is a stop.

Documented exceptions (not gate items):

- the Docker engine ID is baked in `/var/lib/docker/engine-id` and is shared by
  every clone;
- ASLR and the optional user-space canary can show shared state in the parent;
  this is informational, not a gate verdict;
- a state-holding user-space PRNG in the parent can be cloned; that limitation
  is documented, and the clone reseal + item 21 are the protection.

Item 21 is measured and remains FAIL on a cloned CRNG. When the stream test
finds no positive overlap (the normal branch for a working reseal), the
independent-reseed exception applies only if **every** sibling carries the
reseal helper's attestation at `/run/aenv/reseal-status.json`: its
`machine_id`/`boot_id` must equal that sibling's live values, its nonce must be
a distinct 32-hex value on every sibling, and it must credit at least 512
bits. An inherited file, a missing file, a mismatched identity or a duplicate
nonce keeps the item FAIL/UNPROVEN. dmesg `crng reseeded` and VMGenID stay in
the evidence as supporting detail only; the candidate's parent is itself a
resume, so its dmesg line is captured into every clone. Item 21 may be waived
only while the server has no `[sandbox] clone_reseal` capability; once that
capability is active, a failing measured reseal is non-waivable. A waiver is
recorded, but the current three candidates still cannot publish because items
1/2/3/4/5/16/19/20 are non-waivable.

| Series | Snapshot | Candidate alias | Image |
|---|---|---|---|
| 22.04 | `01a1a5c0-49c8-7e31-b393-3554c3063449` | `preloop-x86-github22-parity-618-20261103` | `ghcr.io/preloopdev/gh-runner-images:ubuntu22-parity-amd64-v20261103p1@sha256:5a3ceaf620fccc6cd606d2c732905749fe37e195e650750e8bd9fcbfb25b4455` |
| 24.04 | `01a19f47-2a8d-7dc1-b6e7-c72ebe3cca36` | `preloop-x86-github24-parity-618-20261103` | `ghcr.io/preloopdev/gh-runner-images:ubuntu24-parity-amd64-v20261103p1@sha256:729411ef05995821d19f8df0977c32397726f4a97a9eba0c2eb5aa7ab87872b9` |
| 26.04 | `01a1a0e6-2764-7313-9a81-d6cf2a9ac732` | `preloop-x86-github26-parity-618-20261103` | `ghcr.io/preloopdev/gh-runner-images:ubuntu26-parity-amd64-v20261103p1@sha256:1f2a24deb526a6695a39c4f231b9d9718cf07c93e81aab0e9c5ba80fc15f7c70` |

| Series | Verify (pre-gate audit) | R2 | eBPF |
|---|---|---|---|
| 22.04 | fails=0 warns=5 | all referenced managed layers present (27/27) | pass |
| 24.04 | fails=0 warns=6 | all referenced managed layers present (26/26) | pass |
| 26.04 | fails=0 warns=6 | all referenced managed layers present (27/27) | pass |

The Verify column is the 2026-11-04 pre-gate audit. It predates the
`identity.ssh-host-keys` change from WARN to FAIL and the fail-closed item-16
scanner; do not read it as the current verdict. All three candidates are
non-promotable.

The 22.04 image has 21 layers: the 20-layer base (`sha256:5740691b…`) plus the
udev layer, which 22.04 alone needed because its base did not install udev
transitively. Snapshots are published to the `preloop-aenv-overlaybd-snapshots`
R2 bucket: alias, record, artifacts, and every referenced managed-layer digest. A
bake emits no SBOM and no package list.

## Guest DNS: who writes `/etc/resolv.conf`

AgentENV never writes the file itself. At **cold boot only** the guest kernel
runs IP autoconfiguration from the Firecracker boot argument built by
`Slot::build_ip_boot_arg()` (`src/sandbox/network/slot.rs:435-453`, called from
`src/sandbox/firecracker/sandbox.rs:1745-1758`), whose 8th field is the DNS
server chosen on the host by `resolve_guest_dns_server()`
(`src/sandbox/network/slot.rs:935-947`: `/run/systemd/resolve/resolv.conf`,
else `/etc/resolv.conf`, skipping loopback/unspecified, else `8.8.8.8`).
`start_resume` passes no boot arguments at all
(`src/sandbox/firecracker/sandbox.rs:1816-1830`: the VM state "is part of
vm_state.bin and is restored automatically by Firecracker"), so a sandbox
restored from a snapshot never re-runs that code.

Measured on a raw `aenv start <golden alias>` (2026-10-18):

- `/etc/resolv.conf` is a plain `0644 root:root` file of 23 bytes containing
  `nameserver 75.75.75.75`, mtime `2026-10-17 05:25:46 UTC` — the bake's cold
  boot, hours before the sandbox started; `systemctl` reports the guest as still
  inside that boot (`journalctl --list-boots`: first entry 2026-10-17 05:26:01,
  last entry now, and the boot id equals `kernel/random/boot_id`), and no file on
  the rootfs has been written since the restore.
- `dmesg` shows the same boot configuring it: `IP-Config: Complete:` …
  `nameserver0=75.75.75.75` at `[ 0.602108]`, with `CONFIG_IP_PNP=y` in
  `/proc/config.gz`; the boot argument is
  `ip=169.254.0.21::169.254.0.22:255.255.255.252:instance:eth0:off:75.75.75.75`.
- `systemd-resolved` is active and enabled but in `resolv.conf mode: foreign`, so
  it does not own the file; its stub is `/run/systemd/resolve/stub-resolv.conf`
  (`nameserver 127.0.0.53`).

Consequences for the container resolver (`docker network create` + `docker run`
on the same sandbox, `alpine:3.20`):

| Guest `/etc/resolv.conf` | Container `/etc/resolv.conf` | `/etc/hosts`-only name | `github.com` (guest and container) |
|---|---|---|---|
| static file, `75.75.75.75` (today) | `nameserver 127.0.0.11`, `ExtServers: [host(75.75.75.75)]` | **NXDOMAIN** | resolves |
| static file (default bridge) | `nameserver 75.75.75.75` (host copy) | **NXDOMAIN** | resolves |
| `--dns 127.0.0.53` | `ExtServers: [127.0.0.53]`, `Overrides: [nameservers]` | NXDOMAIN | **fails too** |
| stub first, non-loopback second | `ExtServers: [host(127.0.0.53) host(75.75.75.75)]` | **resolves** | resolves |
| `127.0.0.53` only (file or stub symlink) | `ExtServers: [host(127.0.0.53)]` | resolves | **fails in the whole guest** |

The last row is the trap: on AgentENV `eth0` has no DHCP or systemd-networkd
provider (`resolvectl status` reports every link with `Current Scopes: none`), so
`systemd-resolved` takes its upstream servers from this file and nowhere else.
Replace the file with one that names only `127.0.0.53` and resolved drops the
loopback address as itself: `resolvectl dns` prints `Global:` with no addresses,
`dig @127.0.0.53 github.com` is empty while `dig @75.75.75.75 github.com` answers,
and `curl https://github.com` fails with "Could not resolve host" — while
`/etc/hosts` names still answer, so a hosts-only probe hides the breakage. A
symlink to `/run/systemd/resolve/stub-resolv.conf` has the same flaw here (it
works on hosted runners only because networkd feeds resolved its upstreams
there); it survives a `systemd-resolved` restart but still leaves resolved with
no upstream.

So the contract must keep a **non-loopback nameserver after** the stub:

```
nameserver 127.0.0.53      # what containers see, and what resolves /etc/hosts
nameserver 75.75.75.75     # resolved's upstream; must be the value from the boot-time ip= file
options edns0 trust-ad
```

measured to give container `ExtServers: [host(127.0.0.53) host(75.75.75.75)]`,
resolving both `/etc/hosts`-only names and external names, and to survive a
`systemd-resolved` restart (`resolvectl dns` → `Global: 75.75.75.75`). Pinning
`DNS=` in `/etc/systemd/resolved.conf.d/*.conf` (plus the stub listener) is the
equivalent alternative. **No docker restart is required**: a container created
after the file changed, with `dockerd` running since the bake, already reports
the new `ExtServers` (`Overrides: []`). Pinning the daemon instead (`dns` in
`/etc/docker/daemon.json`, or `--dns`) overrides the host-file path and breaks
every container lookup, because a loopback upstream is unreachable from the
container network namespace.

The bake records the resolver shape, whether resolved still has an upstream, the
ping mechanism, the `/etc/hosts` leak, and the docker storage/cgroup/dns shape in
`validation.parityReservoir` and warns instead of failing, because the fix lands
in Preloop's per-machine bootstrap rather than in this image.

## Golden lifecycle: patching and adding a series

### What a snapshot is, and why nothing is patched in place

A golden is a committed AgentENV snapshot: the memory image and the disk of a
booted VM, captured while systemd had settled. `aenv start <alias>` restores
that memory and disk; nothing re-runs boot, so the snapshot keeps its kernel,
Firecracker ABI, device layout, and guest state forever. It is not patchable in
place — there is no code path that edits a memory or layer image of a captured
VM, and a changed kernel or Firecracker would invalidate the restored state.

Every change therefore follows the same path:

```
change the input image (or kernel / Firecracker)
  → new image digest
  → aenv pull the new digest on the bake host
  → bake a NEW inactive candidate alias
  → verify (guest-verify.sh, fails=0)
  → promote by pointing the consumer at the new alias
  → old snapshots are removed by the family retention
     (and the rollback target keeps its protected alias)
```

Rollback is the reverse step: point the consumer back at the previous alias and
restart. That is why the bake protects the previous candidate
(`--protected-aliases`) and why a bake never writes to an existing alias.

### What a change costs

| Change | What rebuilds | Measured cost on cpane |
|---|---|---|
| Runner version or runner config tweak | the last layers of the image, then a bake | a warm rebuild of those layers, an upload-bound republish of the changed layers (the layers are 2–4 GB each), and a ~30 min bake |
| Ubuntu security update (apt) | apt is layer 1 of the parity image, so every layer below it rebuilds | ~1–1.5 h build + all layers reconvert and republish (65–75 min publish) + ~30 min bake |
| Additive security-patch layer (not implemented) | one extra layer spliced onto the published manifest via the `scripts/patch-image-env.sh` machinery, base layers byte-identical | image grows one layer per patch until a periodic full rebase; no reconversion of existing layers, but a full publish is avoided only for the unchanged layers |
| Toolset pin bump (`RUNNER_IMAGES_REF` in `docker/Dockerfile.parity`) | every layer from the upstream-installer group down | a cascade from the changed layer: rebuild + reconvert + republish + bake |
| New series | everything: new base image, new toolset, new series env files, then a cold bake | cold image cache: ~1–1.5 h build + reconversion and upload of every layer (65–75 min) + ~30 min bake |
| Kernel or Firecracker bump | no image rebuild, but **every golden must be re-baked** because the snapshot keeps the old kernel/ABI | one bake per series (~30 min each, publish-bound) |

A toolset bump is a `gh-runner-images` change (`RUNNER_IMAGES_REF` and the pins
in `series/<v>/<arch>.env`); a kernel bump is an AgentENV host change
(`/var/lib/aenv/deps/kernel/<uname>/` plus `--expected-kernel`). Neither is a
snapshot edit.

### Adding a series

A new Ubuntu series needs work on both sides.

Image side (`gh-runner-images`): an upstream `actions/runner-images` toolset for
that series, a `series/<version>/amd64.env` and `series/<version>/arm64.env` with
`BASE_DIGEST`, `TOOLSET`, and the runner/tool pins, the matching
`RUNNER_IMAGES_REF` build ARG in `docker/Dockerfile.parity`, and for arm64 the
rewrites in `docker/parity-arm64.sh`. (26.04 currently has no `arm64.env`.)

Bake side (this repository): these places hardcode the series today and must be
extended together:

- the rootfs manifest guard `ubuntu2[246]*amd64|x86_64` in
  `scripts/bake-github-x86-golden.sh`;
- the `SERIES_GLIBC` map (22.04 → 2.35, 24.04 → 2.39, 26.04 → 2.41) that the
  runner-bundle preflight compares against;
- the wrapper's `case "$SERIES"` (series → alias family number) and the default
  alias family prefix `preloop-x86-github24-` in the script;
- the engine's `PRELOOP_RUNNER_BASE_IMAGE` guard, which matches the family the
  unit is configured for.

### What is automated and what is not

Do not assume any of the Preloop golden automation reaches these snapshots:

- **The parity image build has no CI.** `gh-runner-images` has `build.yml` and
  the older dump-based `build-full.yml` (weekly cron, cosign-signed); neither
  builds the layered parity image, and `scripts/build-parity.sh` is run by hand.
  A "refreshed" image exists only if someone ran that script and pushed the
  digest.
- **The bake is not scheduled.** `.github/workflows/bake-github-x86-golden.yml`
  is dispatch-only, and on the current base its workflow file fails to parse
  (`runner` context is used in job-level `env`; fixed for this file in the
  current bake branch, still present in `kernel-rebuild.yml`).
  `kernel-rebuild.yml` is dispatch-only too and covers only the 24.04 family.
- **Nothing rotates these goldens.** Preloop's pool rotation
  (`golden_rotation_task`) re-resolves an OCI-ref or URL golden source
  (`PRELOOP_GOLDEN_OCI_REF` / `PRELOOP_GOLDEN_URL`) into packed smolvm
  artifacts; the `agentenv` backend builds its golden in-guest and honours
  neither variable. The alias is re-resolved only when the engine is pointed at
  it.
- **Preloop's golden scans do not see them.** `golden-security-scan.yml` (SBOM
  against Ubuntu advisories, `golden_max_age_days = 21` in
  `official-image.toml`) and `golden-runtime-drift.yml` are dispatch-only and
  aimed at the smolvm artifacts. The bake emits no SBOM and no package list, so
  freshness and CVE state of these snapshots are the operator's problem.
- **Retention is the only automatic part.** The bake enumerates its alias family
  and deletes older candidates through `retire-old-goldens.sh --apply
  --i-understand`, skipping
  protected aliases, sandboxes in any state (running or paused), other series,
  and unknown names; it also
  deletes this bake's builder pack. Layer orphan pruning is a dry-run report,
  not an automatic GC.

## Switch-over (engine side)

The bake leaves the new snapshot inactive. Cut over by pointing the engine at the
new alias, in `${HOME}/.config/preloop-aenv/engine.env`:

```ini
PRELOOP_RUNNER_BASE_IMAGE=agentenv-snapshot:<new-alias>
PRELOOP_RUNNER_MEMORY_MIB=8192
PRELOOP_RUNNER_STORAGE_GB=64
```

The two numbers must match the tuple the candidate was baked with (the wrapper
passes 4 vCPU / 8192 MiB / 64 GiB); a restore ignores later resource requests, so
a mismatch is only a reporting lie, not a resize.

If `runner.env` carries the old values it is loaded after `engine.env` and wins,
so update it there too. Then:

```bash
systemctl --user restart preloop-aenv.service
systemctl --user status  preloop-aenv.service --no-pager
```

The unit's `ExecStartPre` refuses to start unless `PRELOOP_RUNNER_BASE_IMAGE`
matches the alias family the unit is configured for (`preloop-x86-github24-?*`
for the 24.04 family), so a typo stops the engine instead of silently running on
AgentENV. The snapshot's resources are immutable: after the cut-over the guest
always reports the tuple baked into it, and a later `PRELOOP_RUNNER_*` change
cannot resize it — rebake instead. To roll back, put the previous alias back and
restart; retention keeps the protected previous candidates, and the pre-change
environment files are the `engine.env.bak-*` copies beside `engine.env`.

Verify after the cut-over with a real job (`aenv ls` must show the baked
`cpuCount`/`memoryMB`/`diskSizeMB` for sandboxes started from the alias) and with
`jq .validation.parityReservoir "$HOME/aenv-golden-<series>-<alias>.provenance.json"` to
see which parity items the bake still reported as warnings.

## Known issues

- [Image-cache GC deletes converted layers of an in-flight template build](https://github.com/preloopdev/AgentENV-private/issues/48)
  — disable `[image.cache.gc]` and restart `aenv.service` around conversions
  (procedure above).
- The dispatch-only workflows fail to parse on the current base because
  `${{ runner.temp }}` is used in job-level `env`; `bake-github-x86-golden.yml`
  is fixed on the bake branch, `kernel-rebuild.yml` still carries it. They do not
  gate a bake; run the script by hand.
- `guest-verify.sh` and preflight items 2/5 FAIL on any baked SSH host key.
  The image's own boot can create them (22.04 `ssh.service` enabled, 24.04
  `ssh.socket` enabled, 26.04 `sshd-keygen.service` first-boot condition); a
  bake-time disable cannot prevent that boot. Wait for the gh-runner-images
  enablement-symlink fix, then rebake. The bake settle also fails before capture
  if `/etc/ssh/ssh_host_*` exists.
- **Restoring a snapshot of a secure sandbox failed `envd init` with 401
  (fixed 2026-11-10, AgentENV-private #76).** The base snapshot published, but
  the clone failed readiness with `envd init: error in response: status code 401
  Unauthorized`. Every v2 create is secure, so the builder held an envd token;
  the snapshot captured envd's memory with it, and readiness sent `init` under
  the clone's new token instead of the source's. The clone now authenticates as
  the source and installs its own token in the same call. cpane runs a server
  built from that fix; a server predating it cannot restore any candidate.
- **`~/gh-runner-images-bake` on cpane is a copy, not a checkout.** It carries
  the gate from `feat/local-registry-mirror` (content-pinned allowlist plus the
  `--mirror-ref` path) and has no `.git`, so edits made in that directory are
  invisible to Git and drift silently. Sync the gate files from that branch
  instead of editing on the host:

  ```sh
  for f in scan-image.sh scan-layers-for-secrets.sh \
           secret-scan-allowlist.txt trivy-secret.yaml; do
    scp "scripts/$f" cpane:~/gh-runner-images-bake/scripts/
  done
  ```

  Mixing files from different branches fails loudly (`scan-layers: error:
  unknown option: --allowlist`) rather than producing a wrong verdict.
- **The R2 layer upload can fail mid-bake** (observed 2026-11-10):
  `primary object store is unavailable: upload 'managed-layers/sha256:…': oss put
  file …: Unexpected (persistent) at write … part_number: 2`, then
  `failed to publish captured snapshot`. This is the object store, not the
  snapshot: the clone and reseal succeeded first. Re-run the bake; the builder
  snapshot is rebuilt. If it repeats on the same layer, check R2 before
  suspecting the bake.
