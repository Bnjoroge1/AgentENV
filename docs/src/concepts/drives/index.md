# Managed Drives

> **Experimental, frozen:** Use [volumes](../volumes/index.md) for sandbox
> storage. Managed drives stay available but get no new features, and their
> end-to-end tests only run on manual dispatch of the `Drive Tests` workflow.

> **Operator feature:** Managed drives are disabled by default. They require a
> pre-provisioned dm-thin pool and host privileges described in
> [Host requirements](#host-requirements). AgentENV fails closed when the pool,
> device-mapper access, `cryptsetup`, or the master key is unavailable; it never
> falls back to sparse files or plaintext.

Managed drives are scratch block devices owned by AgentENV. You create a drive
with a fixed size, then attach its UUID to a sandbox at start time. Unlike a
raw host path, the caller never names a host file or block device: AgentENV
allocates the device, owns its lifecycle, and keeps host details out of the
API.

Drives are separate from [volumes](../volumes/index.md). Volumes are durable,
named, and can be shared or forked; managed drives are node-local scratch disks
with an exclusive attachment and an explicit delete API.

## Create a drive

```bash
aenv drive create --size-mb 8192
aenv drive create --size-mb 8192 --filesystem none
aenv drive create --size-mb 8192 --ephemeral
```

```bash
curl -sS -X POST "$AENV_API_URL/drives" \
  -H "X-API-Key: $AENV_API_KEY" \
  -H 'content-type: application/json' \
  -d '{"sizeMB":8192,"encrypted":true,"filesystem":"ext4","ephemeral":false}'
```

The response is a drive record:

```json
{
  "driveID": "6f1c2f9e-6d7a-4c8d-9f4a-1b2c3d4e5f60",
  "sizeMB": 8192,
  "encrypted": true,
  "filesystem": "ext4",
  "ephemeral": false,
  "state": "ready",
  "createdAt": "2026-10-23T12:00:00Z"
}
```

| Field | Meaning |
|-------|---------|
| `sizeMB` | Fixed size in MiB. It cannot be grown or shrunk at attach time. |
| `encrypted` | Always `true`. Drives use LUKS2 with a per-drive key; `false` is rejected with `400` because the LUKS header UUID is the drive's verifiable identity. |
| `filesystem` | `ext4` (default) formats ext4 at create; `none` leaves the block device raw. |
| `ephemeral` | When `true`, deleting, timing out, or failing to start the owning sandbox deletes the drive. Persistent drives survive sandbox termination. |

Create is the only place size is chosen. Attachments reference the drive ID and
cannot request a different size.

## Attach a drive to a sandbox

```bash
aenv start my-template --drive-id 6f1c2f9e-6d7a-4c8d-9f4a-1b2c3d4e5f60
aenv start --cold ubuntu:24.04 --drive-id 6f1c2f9e-6d7a-4c8d-9f4a-1b2c3d4e5f60:rw
```

The same attachment shape is accepted by `POST /sandboxes` (snapshot/template
start) and `POST /sandboxes-cold`:

```json
{
  "driveID": "6f1c2f9e-6d7a-4c8d-9f4a-1b2c3d4e5f60",
  "readOnly": false,
  "mountPath": "/mnt/6f1c2f9e-6d7a-4c8d-9f4a-1b2c3d4e5f60",
  "source": { "driveID": "6f1c2f9e-6d7a-4c8d-9f4a-1b2c3d4e5f60" }
}
```

Rules enforced by the server:

- For a managed source, the top-level `driveID` must equal the drive UUID in
  `source.driveID`; a mismatch returns `400`.
- `mountPath` defaults to `/mnt/{driveID}` and follows the same validation as
  other attached drives. Duplicate drive IDs or mount paths, and mount conflicts
  with `volumeMounts`, return `400`.
- `readOnly` defaults to `true` in the API and in `aenv start --drive-id`.
  Append `:rw` to the CLI value (or send `"readOnly": false`) to mount a
  scratch drive read-write. AgentENV enforces read-only on the host through
  LUKS `--readonly`; every managed drive is encrypted, so there is no plaintext
  attachment path. Attachments are exclusive: one sandbox owns a drive at a
  time.
- Attaching a missing drive returns `404`. A running or paused sandbox retains
  its reservation, so `DELETE /drives/{driveID}` returns `409` until the
  sandbox is deleted or the drive is explicitly released.
- Raw host paths are not accepted. A request that only supplies a former
  `hostPath` source fails with `400`.
- OCI image drives remain available separately through `source.image`; that
  source keeps its existing OverlayBD behavior and is not a managed drive.

Read-only attachments are enforced inside the guest: writes to a read-only
drive fail rather than being silently redirected.

## Inspect and delete drives

```bash
aenv drive list
aenv drive list --output json
aenv drive get 6f1c2f9e-6d7a-4c8d-9f4a-1b2c3d4e5f60
aenv drive delete 6f1c2f9e-6d7a-4c8d-9f4a-1b2c3d4e5f60
```

Equivalent HTTP endpoints: `GET /drives`, `GET /drives/{driveID}`, and
`DELETE /drives/{driveID}`. Deletion returns `204`, or `409` while the drive is
reserved or attached. Deleting a drive destroys its data.

States reported by the API:

| State | Meaning |
|-------|---------|
| `creating` | The drive record exists and the block device is being prepared. |
| `ready` | The drive is unowned and can be attached. |
| `reserved` | A sandbox launch has claimed the drive. |
| `attached` | The sandbox is running or paused with the drive attached. |
| `deleting` | Deletion is in progress. |
| `failed` | The create or delete operation did not complete; inspect the server log. |

## Lifecycle and snapshots

- Pausing a sandbox keeps the drive reservation and guest state. Resuming the
  sandbox reuses the same drive.
- Deleting a sandbox, timing out, or failing to start releases its drives.
  Ephemeral drives are deleted at that point; persistent drives return to
  `ready`.
- Managed drives are host devices outside the snapshot. They are never
  serialized as host paths and are never inherited by a fork or snapshot.
  Attach a drive to a fork explicitly, or create a new isolated drive for it.
- `POST /sandboxes/{sandboxID}/fork` accepts `attachedDrives` with the same
  attachment shape. Drives are exclusive, so the request must use `count: 1`
  (other counts return `400`). A source sandbox that already has managed
  drives attached is refused as a fork golden with `400` while the source
  stays `Running`; fork a diskless golden and attach the new drive IDs to the
  child instead. The child receives the drive through a reserved device slot.
- Image-sourced attached drives keep their existing snapshot-capture behavior;
  managed drives do not change that path.

## Encryption and key recovery

Each encrypted drive uses a random LUKS2 volume key wrapped by a node master
key. The master key is stored at
`$AENV_HOME/drives/secrets/master.key` (directory mode `0700`, file mode
`0600`, owner checked, symlinks rejected). AgentENV passes unlock keys to
`cryptsetup` over stdin, zeroizes them after use, and does not write them to
plaintext files, argv, or logs.

Scope of protection: a local master key on the same host protects drive
backings and offline copies (backups, stolen disk images, hosted artifacts)
against disclosure, and keeps API responses free of host paths and keys. It
does **not** protect against compromise of the host root account, theft of the
host together with the master key, or escape from a privileged container that
can reach the pool and the key. This is local key management, not KMS/HSM
separation; use host hardening, disk encryption, and backup access controls
alongside it.

Back up the whole drive state directory: `catalog.db` (the RocksDB catalog),
`pool-id` (pool-identity binding), and `secrets/master.key`, **and** preserve
or back up the thin pool itself. The pool contains the `aenv-drive-ledger`
device, so state files alone are not a complete backup. Restore all of these
from the same point in time; mixing generations is not supported.

`catalog.db` is a live RocksDB database: do **not** copy it while the engine is
running. Stop the engine, copy `catalog.db`, `pool-id`, and
`secrets/master.key` together, then start it again. Copying an open database
can yield a torn catalog that fails closed on open.

Identity and stale-catalog protection:

- `pool-id` is required whenever drive records exist and is never lazily
  recreated. It binds the thin-pool name and device-mapper UUID, so a state
  directory copied to a different pool fails closed.
- The `aenv-drive-ledger` dm-thin device occupies the highest thin ID
  (`2^24-1`) and records the allocation high-water mark. **Never delete
  `aenv-drive-ledger`.** With drive records present, a missing ledger fails
  closed and the drives stay unusable until it is restored or state is
  deliberately reinitialized.
- Allocation advances the ledger before the catalog/device operation. A stale
  same-point catalog restored against the surviving pool is advanced beyond the
  ledger's high-water mark, so new allocations cannot reuse IDs belonging to
  newer drives.
- Each drive's LUKS header UUID equals its drive UUID. Before attach, detach,
  or delete, the backing volume's `luksUUID` must match; foreign, mismatched, or
  non-LUKS non-empty volumes are refused, and a missing backing is never
  recreated blank.
- The ledger protects allocations made by this engine; it does not detect
  arbitrary foreign volumes that predate the feature.

Recovery boundaries:

- **Lost master key:** every encrypted drive on that node is unrecoverable.
  There is no recovery path, and AgentENV deliberately does not regenerate the
  key while encrypted drive records exist.
- **Restored master key without matching state:** drive records cannot be
  matched to their devices. Restore `catalog.db`, `pool-id`, and the master key
  from the same backup and against the same pool.
- **Restore without the pool:** `pool-id` binding rejects state restored to a
  different pool. Restoring only the state files while the original pool is
  gone cannot recover drive contents.
- **Lost catalog:** with drive records present, a missing catalog, pool
  identity, or ledger fails closed. Restore the full set; if you instead wipe
  the ledger and identity, all existing drives become unusable.
- **Total identity loss:** losing the catalog, master key, `pool-id`, **and**
  the in-pool ledger (or reinitializing the pool with privileged tooling) while
  volumes survive makes the installation indistinguishable from a fresh one.
  Those volumes can be reused for new IDs. This is destructive pool
  manipulation, not a recoverable state.
- **Copied master key:** any copy of the key plus the backing thin-pool data
  can decrypt the drives. Treat it as a secret and restrict backups
  accordingly.
- **Node loss:** drives and keys are node-local. A drive ID cannot be attached
  on another node, and copying only the drive ID is not sufficient.
- **Plaintext drives:** not supported. `encrypted: false` returns `400`. A
  plaintext thin volume has no verifiable on-device identity, so stale-catalog
  safety cannot be guaranteed; the LUKS header UUID is what binds a backing
  volume to its drive record.

## Host requirements

Managed drives require operator provisioning before `[drive].enabled` is set:

1. An existing dm-thin pool. Set `[drive].thin_pool` to its name. AgentENV
   allocates thin volumes and accounts for both data and metadata exhaustion;
   it does not create or resize the pool. The pool also contains the
   `aenv-drive-ledger` thin device, which is part of durable drive state:
   preserve/back it up with the pool and never delete it while drives exist.
2. `dmsetup` (usually from `lvm2`), `cryptsetup`, and `mkfs.ext4` (from
  `e2fsprogs`) installed and resolvable by the service user. All three are
  required when the manager initializes, even when a drive uses
  `filesystem: "none"`. AgentENV checks fixed, root-owned system locations in
  order: `/usr/sbin`, `/sbin`, `/usr/bin`, `/bin`; it then permits only a
  trusted fallback found through `PATH`. Child commands clear the inherited
  environment and use the same fixed system `PATH`.
3. Kernel device-mapper, dm-thin, dm-crypt, and LUKS2 support.
4. DAC access to `/dev/mapper/control` for the AgentENV service user. The
   control node is normally `root:root` mode `0600`; granting
   `CAP_SYS_ADMIN` alone is **not** sufficient. Use a private device-mapper
   namespace or device nodes owned by the service user/group rather than
   loosening permissions on the host's global `/dev/mapper`. AgentENV fails
   closed if the control node is inaccessible.
5. Free space above `[drive].minimum_free_bytes` on the **state directory**
   filesystem (`state_dir`), plus thin-pool usage below the configured data and
   metadata limits.

The Docker image installs `cryptsetup-bin` and `lvm2`; host installations must
provide equivalent packages. Do not run AgentENV as root solely to work around
device-node ownership.

## Configuration

See [`[drive]`](../../configuration/reference.md#drive) for enabling drives,
size and count limits, usage thresholds, and the state directory. Environment
overrides such as `AENV_DRIVE_THIN_POOL` and `AENV_DRIVE_STATE_DIR` are listed
in [Environment Variables](../../configuration/env-vars.md).
