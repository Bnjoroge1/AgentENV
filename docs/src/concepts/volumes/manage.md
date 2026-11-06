# Manage Volumes

This page provides the basic commands for managing a volume.

## List Volumes

`aenv volume list` lists all volumes.

```bash
aenv volume list  # Alias: aenv volume ls
```

`--output` accepts `table` or `json`. It defaults to `table` in an interactive
terminal and `json` when output is piped or redirected.

## Inspect a Volume

`aenv volume inspect <volume>` prints the complete record for a volume ID or
name as formatted JSON.

The volume status controls whether it can be mounted:

| Status | Meaning |
| --- | --- |
| `ready` | The volume can be mounted. |
| `uploading` | Publication is in progress; the volume is temporarily unavailable. |
| `failed` | Publication failed; the volume is unavailable until recovered. |

The volume record also reports publication state and its logical chain:

| Field | Meaning |
| --- | --- |
| `publishState: published` | The record and all managed layers are in the shared store. |
| `publishState: pending` | The chain is sealed on the local host and waits for deferred publication. |
| `publishState: discarded` | A local pending chain lost an alias CAS or was explicitly discarded. |
| `parentVolumeId` | The source volume ID when the volume was cloned. |
| `layerCount` | Number of logical lower layers in the chain. |

## Promote a Cache Head

Move an alias with an expected-target compare-and-swap:

```bash
aenv volume promote <volume> --alias cache-head --expect <volume-id>
aenv volume promote <volume> --alias cache-head --expect none
```

`--expect none` requires that the alias does not exist. A concurrent writer
returns a conflict with the current target. When the primary object store is
unavailable, the command returns `pending`; the host records the operation and
publishes it after recovery.

## Compact a Volume Alias

`aenv volume compact <alias>` merges the layer chain behind a volume alias
(its head) into a single managed layer, publishes a successor volume with that
layer, and atomically moves the alias to it:

```bash
aenv volume compact cache-acme-api
```

The HTTP equivalent is `POST /volumes/{volumeID}/compact` with a
`{"alias": "<name>"}` body.

The command reports the outcome:

| State | Meaning |
| --- | --- |
| `swapped` | The alias now targets a new single-layer volume; the reported depth goes from the old chain length to `1`. |
| `noop` | The alias target already has at most one layer; nothing was created or moved. |
| `conflict` | Another writer moved the alias between chain resolution and the compare-and-swap. The new volume was discarded, the winning target is reported, and the API answers `412 Precondition Failed`; retry later. |

Compaction never modifies or deletes the previous chain. Its layers remain
until a later [garbage collection](#garbage-collection) pass reclaims them, so
an interrupted or failed compaction is always safe to retry.

## Garbage Collection

`aenv storage gc` runs one repository-level garbage-collection pass over
managed layers and collectable volumes:

```bash
aenv storage gc --dry-run --grace-secs 86400
```

The HTTP equivalent is `POST /storage/gc` with a
`{"graceSecs": 86400, "dryRun": true}` body.

| Option | Default | Description |
| --- | --- | --- |
| `--grace-secs <seconds>` | `86400` | How long an object must have remained unreferenced before it may be deleted. |
| `--dry-run` | Off | Report what would be deleted without deleting anything. |

The pass reports what it found and did:

```json
{
  "markedLayers": 42,
  "unreferencedLayers": 3,
  "deletedLayers": 3,
  "deletedVolumes": 1,
  "bytesFreed": 1073741824,
  "leaseHeld": true
}
```

Roots keep an object alive: volume head aliases (and, while a head is still
being reconciled from an unpublished chain, the ancestors it descends from),
volumes attached to running jobs (reservations and read-only mounts), pending
publication records and their staged layer digests, in-progress compactions,
volumes created without `--gc-when-unaliased`, and snapshot/template records
including their memory and vm-state artifacts. Layers that no root reaches are
remembered as unreferenced (also across restarts) and only deleted once they
have stayed unreferenced for the whole grace period.

One collection pass runs per store at a time, coordinated by a CAS lease object
in that store. When another runner holds the lease, the pass does nothing and
reports `"leaseHeld": false`. Collecting is per store: an AgentENV pointed at a
mirror collects on the mirror only, and the primary is never touched.

## Delete Sandbox Volumes Without Committing

The normal sandbox delete commits exclusive volume uppers. Use
`--discard-volumes` to drop those writes instead:

```bash
aenv delete <sandbox-id> --discard-volumes
```

This does not delete the volume record or its previously committed lower
layers.

## Check Storage Health

`aenv storage health` (or `GET /storage/health` on the API) reports the health
of the repository object store behind volumes and snapshots:

- `primary`: `up`, `degraded` (reads work but a recent durable write failed),
  `down` (the read breaker is routing reads to the fallback mirror), or `null`
  when the backend has no remote object store.
- `fallbackConfigured`, `breakerOpenUntil`, `lastError`: breaker and mirror
  state for the `[backend.oss.fallback]` deployment.
- `pendingPublishes`: volume publications queued on the host while the primary
  store is unavailable. They are flushed and reconciled when it recovers.

See [`[backend.oss.fallback]`](../../configuration/reference.md#backendossfallback-read-only-mirror)
for the failover semantics.

## Delete a Volume

`aenv volume delete <volume>` deletes a volume by ID or name.

A mounted volume cannot be deleted. Delete its sandbox first, then delete the
volume.

