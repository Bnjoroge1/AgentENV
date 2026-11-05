# Golden image lifecycle and guarantees

This page is the single place that explains what a golden is in AgentENV, what
is guaranteed when a sandbox starts from one, what a change costs, and where the
remaining limits are. It consolidates behaviour that is otherwise spread across
the bake runbook, the reseal design, the pre-flight gate and the image
repository.

## What a golden is

A golden is three things recorded together:

1. **Rootfs layers** — OverlayBD layers converted from a pinned OCI image.
2. **A memory snapshot** — the VM's RAM and device state at capture.
3. **A record and alias** — the digest, kernel, Firecracker build and the
   human-readable alias that bakes and pools refer to.

Because the memory snapshot is a running VM, a golden cannot be patched in
place. Any change to the image, the kernel or the capture-time state means a new
capture. Runtime behaviour (entropy, identity, cache) can change without a
rebake.

## What each change costs

| Change | Image layers | Snapshot | Typical cost |
|---|---|---|---|
| Runtime fix in `aenv` (reseal, GC hold) | unchanged | unchanged | none |
| Security updates as an additive top layer | 1 new layer | re-bake | minutes + one bake |
| Tool version in a late installer | a few layers | re-bake | partial rebuild + bake |
| Base image or early installer change | nearly all | re-bake | full rebuild + bake |
| Guest kernel | unchanged | re-bake | rebuild + bake |

The image build orders stable, expensive work first and volatile, cheap work
last (see the layer table in the image repository). A patch layer at the top is
therefore one layer, with every layer below still a conversion cache hit.

## Guest kernel

Only the latest preloop kernel is supported. The current pin is
`6.18.0-preloop3`, installed at
`$AENV_HOME/deps/kernel/6.18.0-preloop3/vmlinux.bin`; the build recipe lives in
`kernel/`.

It enables `CONFIG_ACPI`, which is what makes Firecracker's VMGenID device reach
the guest: on resume the kernel reseeds its CRNG from a fresh, per-restore
identifier. Two consequences worth knowing:

- Snapshots and paused sandboxes keep the kernel they captured. They keep
  working; only new bakes pick up a new kernel.
- A kernel bump means every golden is re-baked.

## Clone-time reseal

Every sandbox created by restoring a snapshot is resealed before it is marked
`Running` and before any request can reach it:

| Property | How |
|---|---|
| Kernel CRNG | host entropy mixed in (`RNDADDENTROPY`) and the CSPRNG reseeded (`RNDRESEEDCRNG`) |
| machine-id, boot_id, hostname | fresh per clone; boot_id is bind-mounted over procfs |
| `random-seed` | removed, so the clone cannot restore the parent's seed |
| clock | set from the host |
| Proof | `/run/aenv/reseal-status.json` carries a nonce drawn *after* the reseed and the identity applied |

The reseal is bounded (`[sandbox] clone_reseal_timeout_secs`, default 10 s), and
a failure fails the sandbox start rather than handing out a clone with inherited
state. The knob is read at startup; turning it off requires a restart and
reopens the shared-entropy hole.

**What it does not fix.** Processes already alive in the snapshot keep their
ASLR layout, stack canaries and userspace PRNG state, and the guest kernel runs
without KASLR (AgentENV boots an uncompressed ELF image). These are documented
as informational: there is no cross-tenant path to another sandbox's daemons,
because each sandbox has its own microVM, network namespace and token-gated
agent. The mitigation, should the network model ever change, is to re-exec the
long-lived daemons after the reseal.

## Image cache GC hold

An in-flight template build holds a lease over the commits its resolved image
references, from resolve until publish returns. Without it, capacity eviction
could un-root a build whose config outlived the eviction minimum age, and the
build failed at publish after deleting its own layers. The hold is released on
success, failure and cancellation; a crash is cleaned up by startup
reconciliation. GC must never be disabled for a bake.

## Image hygiene

The image repository enforces two rules that matter here:

- **No secret in any layer.** Keys and identity files are removed in the same
  `RUN` that creates them, because a later layer's deletion leaves the bytes
  readable in the lower layer.
- **Nothing starts sshd in the golden.** The units stay installed but are not
  enabled; host keys are generated at first start inside the clone, from the
  reseeded CRNG, so they differ per sandbox.

The build refuses to publish when a secret scan or the vulnerability policy
fails, and it attaches the scan evidence to the image digest.

## Pre-flight gate

The bake refuses to publish a golden that fails the 25-item pre-flight. The
result is recorded in the provenance, and a failing candidate is deleted rather
than left aliased.

Policy in one paragraph: items 1–5 (identity, secrets, machine-id), 16 (memory
scan) and 20/21 (CRNG and sibling identity) are fail-closed and non-waivable;
an infrastructure error is never a pass; a memory or stream test that cannot
prove independence reports `unproven` and fails rather than assuming. Waivers
are command-line only, recorded with a reason.

**The sibling test is offset-aware.** Two clones resume at different offsets of
one random stream, so comparing the first 32 bytes (or a few UUIDs) *differs*
even when the CRNG is cloned. The gate compares a 64 MiB stream from each
sibling, in both alignments, with a 128 KiB detection floor, and treats "no
overlap found" as unproven unless the per-clone reseal attestation proves an
independent reseed.

Two items are environment-bound: item 24 (resume on every host class) is N/A
while only one host exists, and item 25 (lazy first start elsewhere) needs a
second host.

## Guest state at capture

Measured on the current goldens (22.04 / 24.04 / 26.04): systemd reports
`running` with no failed units; apt timers are masked and no cron daemon runs;
journald is persistent; docker, containerd and ssh units are not enabled. Clones
resume the bake VM's memory rather than rebooting, so `boot_id` and systemd
timestamps are inherited — which is exactly what the reseal replaces.
`/proc/uptime` is therefore not a usable sandbox age.

## Retention

A publish retires the superseded aliases of the same series
(`--retire-keep N`, default 1) and the builder pack that bake created, by its
exact name. It never touches other families: `mainsnap-*`, `ig-warm-*`, other
series or protected aliases are refused.

Managed layers are reclaimed only when no record references them. As of the last
inventory there were **no orphan layers**: all space is held by live records,
including scratch snapshots. Deleting those records is the only way to reclaim
it, so the prune is a reporting tool unless records are deliberately retired.

## Publishing evidence

Each bake can publish its pre-flight result and deployment record to the control
plane, next to the image build's SBOM and vulnerability report. Publication
never fails a good bake: a failure is recorded and can be replayed. See
[Publishing Golden Evidence](./golden-evidence-publishing.md).

## Operating a rebake

1. Merge the changes; run the repository's checks on the merged tip.
2. Install the kernel and Firecracker build under `$AENV_HOME/deps`, deploy the
   server binary, and restart `aenv.service` in a window.
3. Rebuild the image from the merged image rules and let the scan gate publish
   it.
4. Bake one series first, with the pre-flight gate and latency measurement on.
5. Promote by alias only after the gate passes; keep the previous goldens until
   then.
