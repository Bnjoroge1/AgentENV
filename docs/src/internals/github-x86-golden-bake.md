# GitHub Ubuntu 24.04 x86_64 golden bake

This private-repository automation builds an inactive AgentENV snapshot
candidate from Preloop's official GitHub-hosted Ubuntu 24.04 amd64 runner
export. It invokes Preloop's existing `build-golden` provisioning path with
`PRELOOP_VM_BACKEND=agentenv`; it does not copy or reimplement Preloop's
package, account, externals, or service setup. It never changes a production
pool or overwrites an existing alias.

## Preconditions

Run on the x86_64 Linux AgentENV node that owns the snapshot repository. The
operator must:

- install/select the desired AgentENV guest kernel before the bake;
- provide a Preloop checkout/binary and Linux `preloop-runner` bundle from the
  same pinned Preloop ref;
- provide a readable AgentENV config selecting
  `snapshot.repository_backend = "oss"` and an authenticated
  `backend.oss.endpoint` under `r2.cloudflarestorage.com`;
- provide the AgentENV `aenv` CLI, Firecracker binary, `/dev/kvm`, and a
  reachable AgentENV API.

The command hashes the supplied kernel image, then checks `uname -r` in the
cold build snapshot and again in the versioned candidate restore. It never
replaces the kernel file, restarts `aenv`, or infers that a host file swap
changed an existing snapshot. A mismatch fails before a candidate is accepted.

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
  --kernel-image /var/lib/aenv/deps/kernel/vmlinux-6.1.175-preloop3/vmlinux.bin \
  --expected-kernel 6.1.175-preloop3 \
  --firecracker-binary /var/lib/aenv/deps/firecracker/1.15.1-patch-v1/firecracker \
  --repository-config /etc/aenv/config.toml \
  --regctl /var/lib/aenv/deps/regctl/regctl \
  --kvm-probe /path/to/nested-kvm-probe
```

Build the probe from the checked-in `scripts/nested-kvm-probe.c` with the
host compiler before running the command. It performs the real
`KVM_GET_API_VERSION`, `KVM_CREATE_VM`, and `KVM_CREATE_VCPU` ioctls inside the
restored guest rather than only checking `/dev/kvm`.

`PRELOOP_VM_BACKEND=agentenv`, `PRELOOP_AENV_BINARY`,
`PRELOOP_REQUIRE_BASE_DIGEST`, a unique builder name, and the configured
4-vCPU/16-GiB/64-GiB bake resources are set by the command. Preloop creates a
server-side snapshot descriptor through the normal AgentENV provider and
publishes its OverlayBD artifacts through the configured OSS/R2 repository.

After `build-golden` returns, the command starts the descriptor's restored
clone, verifies the selected kernel, `git`/`gh`/`curl`/`jq`, Docker service
binaries, the Linux Preloop runner (`preloop-runner --version`, uploaded only
for this temporary check), and nested KVM (`/dev/kvm` plus `vmx`/`svm`). It
also checks nested-AgentENV readiness: the guest kernel config must set
`CONFIG_BLK_DEV_UBLK` and `/dev/ublk-control` must exist after
`modprobe ublk_drv`, because a CI guest that hosts sandboxes is itself an
AgentENV host. A kernel without ublk fails the bake; pass
`--allow-non-dogfood` only for a candidate that will never host nested
sandboxes (the verdict is recorded as `validation.nestedAgentENV` in
provenance). The command then captures a versioned snapshot alias, deletes the temporary clones, starts
that candidate alias once more, and repeats the restore checks. The runner
binary is removed before candidate capture; the normal Preloop runtime mounts
the bundle when it provisions a job.

`AENV_URL` and `AENV_API_KEY` may be supplied for a temporary 0600 `aenv`
credential file; otherwise the existing `aenv auth` credentials are used. API
keys, R2 credentials, and provision configuration values are never written to
provenance.

## Retention and provenance

The default alias family is `preloop-x86-github24-`. After the new candidate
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
snapshot ID, kernel image/hash and both guest kernel checks, Firecracker
identity, R2 endpoint/bucket (not credentials), retention results, and the
explicit `productionPoolSwitched: false` result.

## Dispatch workflow

`.github/workflows/bake-github-x86-golden.yml` is dispatch-only and targets a
self-hosted `agentenv-bake` x86_64 runner. It checks out the requested Preloop
ref, builds the existing Preloop CLI/runner and AgentENV CLI, runs the same
command, and uploads provenance as a 90-day artifact. Supply the installed
kernel path, Firecracker and regctl paths, readable R2 config, and expected `uname -r`; set
repository secrets `AGENTENV_URL` and `AGENTENV_API_KEY`. An optional mirror
reference can be supplied as `rootfs_image`.
