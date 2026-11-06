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

