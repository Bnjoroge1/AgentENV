# Clone Reseal

A Firecracker snapshot captures guest memory. Restoring it produces a second VM
that continues from the captured instruction and kernel state, which means every
sandbox started from the same snapshot or template begins with the *same* state
for anything the guest kernel keeps in memory:

- The CRNG stream behind `/dev/urandom`, `getrandom(2)`, `random/uuid` and the
  entropy pool. Clones are at different offsets of one stream, so the values
  differ while the sequence stays predictable from any sibling.
- `/etc/machine-id`, the hostname, and `/proc/sys/kernel/random/boot_id`.
- The wall clock, as captured at snapshot time, together with the guest's
  monotonic and boot-time bases.

AgentENV reseals the guest on every restore that becomes a sandbox, before that
sandbox becomes reachable, so clones of one snapshot never share those values.
The one internal exception — a throwaway startup-pack recorder that never
becomes a sandbox — is described in [Startup-pack recording](#startup-pack-recording).

## When it runs

| Launch | Resealed | Why |
| --- | --- | --- |
| Start from a template, golden alias or committed snapshot | yes | A new VM cloned from captured state. |
| Fork child | yes | Each child is a new VM cloned from the source's captured state. |
| Resume of a paused sandbox | no | The same VM continues; its CRNG and identity are already its own. |
| Cold boot (`POST /sandboxes` with an image, `--cold`) | no | The kernel seeds itself during boot. |

The reseal runs inside the readiness gate, **after** envd `init`. It has to be
after: a restored envd still authenticates with the *source* sandbox's access
token until `init` installs this clone's token, so an upload before `init` is
rejected with 401 for any source that had a token (secure v2 sandboxes, their
snapshots and their forks). `init` only sets env, workdir, user and the token;
it does not expose the guest to traffic.

`init` itself authenticates with the token envd holds, so a clone first hands
the guest over: one `init` sent with the *source* token in `X-Access-Token` and
the clone's token in the body, then the full `init` under the clone's token.
envd never stores its token in the snapshot, so the server re-derives the
source token from the snapshot's `source_sandbox_id` with the node's
[access token seed](../authentication/access-token-seed.md); a fork takes its
parent's token directly. Restoring a snapshot captured on another node
therefore needs the same `access_token_hash_seed` on both. A source that never
had a token installed none, and envd accepts the handover unchanged. Without
the handover every clone of a secure source fails readiness with
`envd init: ... 401 Unauthorized`.

While readiness is outstanding the orchestrator keeps the sandbox in
`Creating`/`Resuming`, every control-plane API that talks to the guest rejects
it, and no proxy route exists yet, so no **aenv-mediated** API, exec, file or
proxy request reaches an unresealed clone. That is not the same as network
isolation: envd listens on the guest's interaction address and services that
were running at snapshot time keep listening after resume, so whether anything
else can reach them depends on the sandbox's network policy, not on this gate.

The readiness call failing fails the sandbox start and the launch rolls back.

## What it applies

The host draws a fresh plan per clone and uploads a small static helper
(`guest/reseal-helper.c`, embedded in the server at build time) to
`/run/aenv/reseal-helper.<attempt>`, a tmpfs path that never enters the rootfs
layer. The upload comes first because envd creates missing parent directories on
upload; the next step `chmod 0700`s `/run/aenv`, and only then is the seed
uploaded, so the seed never sits in a world-readable directory. The helper runs
as root and re-verifies the directory (`/run` is a tmpfs, `/run/aenv` a real
root-owned directory with no group/other access) before it opens the seed.

1. **Reseeds the CRNG.** It reads a 64-byte seed from `/run/aenv/reseal-seed.<n>`,
   unlinks the file (the in-memory copy is cleared with `explicit_bzero`; the
   file's contents are not overwritten on disk), mixes the bytes with
   `RNDADDENTROPY` (credited) and then forces `RNDRESEEDCRNG`, the sequence
   Firecracker documents for restored guests in
   [random-for-clones.md](https://github.com/firecracker-microvm/firecracker/blob/main/docs/snapshotting/random-for-clones.md).
   The seed is delivered as a root-only file rather than an argument, because
   argv is visible in `/proc/<pid>/cmdline` and can reach exec logs; the host
   never logs it either. Each attempt draws a fresh seed: a retry never credits
   the same 512 bits twice.
2. **Replaces identity.** A new 32-character `/etc/machine-id` (and
   `/var/lib/dbus/machine-id` when it is a regular file), a hostname derived
   from the random tail of the sandbox UUID (`aenv-<16 hex>`), the matching
   `127.0.1.1` entry in `/etc/hosts`, and deletion of
   `/var/lib/systemd/random-seed`, which otherwise seeds the next boot from the
   captured file. The identity values are *public* inside the clone (machine-id
   is `0444` and boot_id is world-readable), so they come from an **independent
   host draw**: no byte that is credited as entropy can end up in a
   guest-readable file. The hostname is a readability identifier, unique per
   sandbox with overwhelming probability (62 random bits from the UUID tail),
   not a security boundary.
3. **Replaces boot_id.** `/proc/sys/kernel/random/boot_id` is a read-only procfs
   value derived at boot, so the helper bind-mounts a freshly generated UUID
   over it, unmounting any earlier reseal mount first so retries replace rather
   than stack. That unmount is `umount2(..., MNT_DETACH)` on the path, so it
   detaches whatever is *top-most* there — it is bounded to one layer per run,
   but a nested mount a tenant placed at that exact path would be removed too.
   Scope: the mount lives in this mount namespace only, so a container with its
   own procfs mount still reads the kernel's captured value; guest root can
   unmount it. It is not what makes randomness diverge: `random/uuid` differs
   because the CRNG was reseeded (`proc_do_uuid` reads fresh bytes), not because
   boot_id changed.
4. **Sets the clock.** `CLOCK_REALTIME` is set from the host at the moment of
   the restore, so a snapshot parked for days does not leave the guest behind or
   ahead.
5. **Writes the per-clone attestation.** Only after every read-back above
   passed, the helper draws a 16-byte nonce from the guest CRNG *after* the
   reseed and writes `/run/aenv/reseal-status.json` (0600 in the root-only
   tmpfs): the nonce, the machine-id and boot_id it applied, the credited
   entropy bits, the attempt number and a UTC timestamp. It writes a
   per-attempt temp and renames it into place, so a killed helper leaves no
   half-written file; it unlinks the previous file at startup, so an inherited
   attestation from the captured parent never survives a restore. The seed is
   never in it. The pre-flight uses this file (identity match, distinct nonces,
   at least 512 credited bits on every sibling) as the only per-clone
   independent-reseed evidence, because the parent's dmesg line is captured
   into every clone.

Every step except the `/etc/hosts` refresh is fatal (that one is best effort), and every applied value is read back and compared
(machine-id, dbus machine-id, `/etc/hostname`, the kernel hostname, boot_id, and
the clock within one second), so a silent no-op fails the reseal instead of
passing. The helper exits non-zero with the failing step and errno.

A retry (one is allowed, within the deadline) is safe but is not a no-op: it
uses per-attempt helper and seed paths and a fresh seed, re-reads the host clock
so a slow first attempt cannot leave a stale time, and replaces the boot_id
mount. The identity values stay stable within one clone, so a retry never churns
them. There is a hard deadline (`[sandbox] clone_reseal_timeout_secs`, default
10 s) on the whole reseal, 5 s bounds on each upload and each chmod/helper
invocation, and a 30 s bound on each mount exec that follows on the same
guard-held path: readiness holds the drive-owner reconcile lock, so a wedged
guest must fail rather than stall every other launch, fork, pause and snapshot.
`init` is bounded by the envd readiness timeout for the same reason.

## Limits and complements

- The reseal is a userspace action and works on any guest kernel, including the
  ones already baked into existing snapshots. Existing snapshots keep working
  unchanged; there is no snapshot or image format change.
- Cold boots are not resealed: the kernel initializes its CRNG during boot
  (architectural randomness such as RDRAND/RDSEED, or jitter) and `getrandom`
  blocks until that completes. A host without a usable hardware RNG is slower to
  initialize but not weaker; guests are never handed an unseeded CRNG at boot.
- It is not instantaneous: the guest can run for the milliseconds between VM
  resume and the reseal. A guest kernel with `CONFIG_VMGENID` and `CONFIG_ACPI`
  reseeds the CRNG automatically on the VMGenID notification during resume,
  which closes that window. Firecracker always exposes the device, but a guest
  kernel built without ACPI cannot see it; see
  [Guest Kernel Upgrade](../../deployment/guest-kernel-upgrade.md). The two
  mechanisms are complementary: VMGenID handles the kernel, the reseal handles
  identity, clock and boot_id.
- `virtio-rng` is not required. The entropy comes from the host over the
  existing envd channel.
- The helper only reseals what it can verify from inside the guest. A guest
  that denies `RNDADDENTROPY`, `clock_settime`, or a bind mount over procfs
  fails the start; check `agentenv_sandbox_clone_reseal_duration_seconds` and
  the `clone reseal completed` log line for the applied values and measured
  latency.
- **Process state is not reseeded.** Userspace PRNG state in processes that were
  alive at snapshot time (OpenSSL's DRBG, application PRNGs, Go's global
  `math/rand`) continues from the captured state; only the kernel CRNG is
  reseeded. Address-space randomization of those processes (and their stack
  canaries) is also inherited. In practice a snapshot restores one tenant's own
  processes, so this is informational rather than a cross-tenant leak, and aenv
  boots a raw ELF `vmlinux`, so KASLR is not applied in the first place.
- **Identity changes are tenant-visible.** `hostname`, `/etc/machine-id`,
  `/etc/hostname` and `/etc/hosts` change in every clone. Anything baked into a
  golden and keyed to the old values (licences, pre-registration, cloud-init
  instance ids) sees the change; hosts that need a fixed identity should not
  bake registrations into a golden.
- **The seed's exposure window is bounded, not zero.** The seed is a root-only
  file that the helper unlinks (it overwrites the buffer with `explicit_bzero`,
  but the file is unlinked, not overwritten). A root process inherited from the
  golden could read it between the upload and the unlink; the template author is
  already trusted for that template.
- **A non-tmpfs `/run` fails the start and leaves a seed file behind.** The
  helper refuses to credit a seed when `/run` is not a tmpfs (or `/run/aenv` is
  not a root-owned real directory), because the file would then persist on the
  rootfs. In that case the uploaded `reseal-seed.<n>` stays on disk (root-only,
  0600) next to the helper; the sandbox start fails closed, so nothing runs with
  inherited entropy. Guests are expected to have the normal tmpfs `/run`.
- **The knob is read once at startup.** `[sandbox] clone_reseal` comes from the
  process-wide config, so disabling it needs a server restart, and disabling it
  reopens the shared-entropy hole for every new clone.
- The clock step can move the guest clock **backwards** if the golden's clock
  was ahead of the host's; host time wins by design.
- Disabling `[sandbox] clone_reseal` is a debugging switch only. Do not run a
  multi-tenant deployment with it off.

## Startup-pack recording

Startup-pack recording boots a throwaway VM from the just-captured snapshot to
trace first-touch memory reads. That VM is **not** resealed, and it is the only
restore that is not. The exemption is deliberate and bounded:

- The recorder is armed *before* `snapshot/load`, so the trace includes
  load-time reads. Resealing after the VM starts would add the helper's own
  faults to the trace and corrupt the startup pack; there is no point after
  arming at which the VM is a neutral observer.
- The VM is not a sandbox: it gets a fresh internal id, is never registered with
  the orchestrator, has no control-plane entry, no proxy route, and the
  `pack_recording` flag suppresses custom-extension start/stop hooks.
- It restores into its own network slot and namespace, so it has no published
  address to reach it through.
- Its only output is the page-order trace (offsets, not contents). The trace
  file is written next to the snapshot artifacts; on any failure the VM is
  stopped and partial files are removed.
- Its lifetime is bounded by `snapshot.memory_startup_pack.record_budget_secs`,
  after which it is stopped.

It does inherit the source's CRNG stream and identity for that window, as any
clone would. It is the same tenant's captured state, it serves no traffic, and
it is destroyed after the trace, so it does not widen the shared-entropy hole
that the reseal closes for real sandboxes.

## Verifying

Start three sandboxes from the same template and read 32 MiB of `/dev/urandom`
from each concurrently (`head -c 33554432 /dev/urandom`). Compare every pair at
several offsets: unresealed clones overlap with an identical run at shifted
offsets (a plain "first 32 bytes differ" check is a false negative, because each
clone consumes a different amount of the stream before the read). With the
reseal in place there is no overlap, and `machine-id`, `hostname`, `boot_id`,
`random/uuid` and `/var/lib/systemd/random-seed` all differ between siblings
while the guest clock is inside the host interval the read was taken in
(`scripts/tests/verify-clone-reseal.sh` automates this).

Measured coverage so far: tokenless golden clones on one host, three siblings of
`preloop-x86-github24-parity-618-20261103`, before/after, re-run with the final
helper source (64-byte root-only seed, `chmod 0700` through
`/agentenv/bin/busybox`, readback verification, a second run on one clone
replacing the boot_id mount: 1 mount, seed unlinked). The `aenv`-side debug
negative cases are covered too. The fork/snapshot runbook commands were
exercised against a deployed server that predates the v2 create route: the v1
fork route, the 201 array shape (`.[0].sandbox.sandboxID`), the state lookup and
create-from-a-snapshot-id all work; `POST /v2/sandboxes` itself needs a server
with this change. **Not** covered: the reseal through a live secure v2
source/fork or snapshot restore (the deployed server was built before this
branch), multi-host, a non-systemd or distroless guest, a guest whose kernel
lacks `CLOCK_REALTIME` write access, and end-to-end in-server latency (the
numbers quoted during development are CLI round trips and include ~58 ms of CLI
startup; there is no in-server benchmark yet).

## Post-deploy acceptance

The unit tests cover ordering and failure policy, and the guest-side proof runs
on golden clones, but a **secure** source (a v2 sandbox that has a token, its
snapshot and its forks) can only be exercised on a deployed server. Run this
after deploying, before pointing tenants at it.

All commands use `$AENV_URL` and `$AENV_API_KEY`. The CLI reads no `AENV_*`
environment variable; it stores the server URL and key in its credentials file
(`${XDG_CONFIG_HOME:-$HOME/.config}/aenv/credentials` on Linux,
`$HOME/Library/Application Support/aenv/credentials` on macOS). Export them in
the shell that runs this runbook, e.g. on Linux:

```bash
CRED="${XDG_CONFIG_HOME:-$HOME/.config}/aenv/credentials"
AENV_URL=$(sed -n 's/^url *= *"\(.*\)"/\1/p' "$CRED")
AENV_API_KEY=$(sed -n 's/^api_key *= *"\(.*\)"/\1/p' "$CRED")
test -n "$AENV_URL" -a -n "$AENV_API_KEY"
```

**(a) Golden aliases are resealed.**

```bash
aenv start -d --timeout 900 <golden-alias>   # repeat three times
scripts/tests/verify-clone-reseal.sh <id1> <id2> <id3>   # must PASS
```

**(b) A secure sandbox forks and the fork is resealed.** The CLI has no fork
command, so use the API. A v2 sandbox is always `secure: true`, so its envd holds
a token: this is the path that fails if the reseal runs before `init`. The fork
route is `/sandboxes/{id}/fork` (there is no `/v2` fork route), the body is
`{"count":1}`, and the 201 body is a bare array of
`{"sandbox": {...}, "error": ...}` entries.

```bash
SRC=$(curl -fsS -X POST "$AENV_URL/v2/sandboxes" \
  -H "X-API-Key: $AENV_API_KEY" -H 'content-type: application/json' \
  -d '{"templateID":"<golden-alias>"}' | jq -r .sandboxID)
FORK=$(curl -fsS -X POST "$AENV_URL/sandboxes/$SRC/fork" \
  -H "X-API-Key: $AENV_API_KEY" -H 'content-type: application/json' \
  -d '{"count":1}' | jq -r '.[0].sandbox.sandboxID // empty')
test -n "$FORK"   # empty means the fork entry carried .error instead
scripts/tests/verify-clone-reseal.sh "$SRC" "$FORK"   # must PASS
# and the fork must be running, not rolled back:
curl -fsS "$AENV_URL/sandboxes/$FORK" -H "X-API-Key: $AENV_API_KEY" | jq .state
# a 404 here means the launch failed and rolled back
```

**(c) A snapshot of a secure sandbox is resealed on start.**

```bash
SNAP=$(aenv snapshot create "$SRC" | sed -n 's/^Created snapshot //p')
test -n "$SNAP"
CLONE=$(curl -fsS -X POST "$AENV_URL/v2/sandboxes" \
  -H "X-API-Key: $AENV_API_KEY" -H 'content-type: application/json' \
  -d "{\"templateID\":\"$SNAP\"}" | jq -r .sandboxID)
scripts/tests/verify-clone-reseal.sh "$SRC" "$CLONE"   # must PASS
```

**(d) Minimal images start.** A cold start is not resealed, so snapshot it
first and then start from that snapshot: `aenv start -d --cold <image>`,
`aenv snapshot create <id>`, `aenv start -d <snapshot-id>`. The helper's
`chmod` goes through `/agentenv/bin/busybox` (the tools drive), not the image's
`/bin/chmod`, so a BusyBox-only or distroless image with the tools drive must
reach ready and `verify-clone-reseal.sh` must pass against a golden and a clone
of that image.

**(e) Failure injection fails closed.** The reliable, no-image-change injection
is to make the guest's `/run/aenv` path unusable before taking the snapshot:

```bash
BAD=$(aenv start -d --timeout 900 <golden-alias>)
aenv exec "$BAD" sudo -n sh -c 'rm -rf /run/aenv && : > /run/aenv'
SNAP=$(aenv snapshot create "$BAD" | sed -n 's/^Created snapshot //p')
aenv start -d "$SNAP"; echo "start exit: $?"
# clean up (the failed start creates no sandbox):
aenv delete "$BAD"
curl -fsS -X DELETE "$AENV_URL/snapshots/$SNAP" -H "X-API-Key: $AENV_API_KEY"
```

The restore must fail (non-zero exit; the sandbox does not appear as
`running`, and a fork of it is absent). The API/CLI error contains
`sandbox <id> failed the init-then-reseal handshake`; the server log carries the
specific cause, one of:

- `clone reseal attempt timed out` — a guest call exceeded its 5 s bound;
- `clone reseal deadline of 10s exceeded` — the whole reseal ran out of budget
  (`[sandbox] clone_reseal_timeout_secs`);
- the helper's own `reseal: error: <step>: <errno>` line, e.g. a refused
  `/run/aenv` directory or a denied syscall.

A guest whose `/run` is not a tmpfs, and a guest that is healthy but hangs
during the reseal (to trip the deadline), need a custom image or a stalled
guest; the deadline path is covered by the `a_hung_guest_call_fails_closed_at_the_deadline`
unit test. Restore the knob afterwards.

**(f) Rolling back.** `[sandbox] clone_reseal` and its timeout are read once at
startup, so changing either needs a server restart. Turning the reseal off is a
debugging action only: it reopens the shared-entropy window for every new
clone.
