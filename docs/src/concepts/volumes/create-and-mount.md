# Create and Mount Volumes

## Create a Volume

`aenv volume create` creates an empty volume, a copy-on-write fork of an
existing volume, or a volume initialized from an OCI image.

Usage:

```bash
aenv volume create <name> [options]
```

| Argument or option | Default | Description |
| --- | --- | --- |
| `<name>` | Required | Unique name for the new volume. |
| `--size-mb <MiB>` | `65536` | Volume size in MiB. A fork must match its source; an image-backed volume defaults to the image's virtual size. The value must be greater than zero. |
| `--mode <exclusive\|ro>` | `exclusive` | Access mode for the new volume. |
| `--from-volume <volume>` | None | Create a copy-on-write fork from an existing volume ID or name. Conflicts with `--image`. |
| `--image <image>` | None | Initialize the volume from an OCI image. Conflicts with `--from-volume`. |
| `--gc-when-unaliased` | Off | Allow repository garbage collection to delete this volume once no external volume alias targets it, it is not reserved, and the GC grace period has passed. |

### Access Modes

A volume's mode is selected when the volume is created and cannot be changed.

| Mode | Writable | Mount concurrency | Intended use |
| --- | --- | --- | --- |
| `exclusive` | Yes | One sandbox | Per-sandbox workspaces, caches, databases, and mutable state |
| `ro` | No | Multiple sandboxes | Shared datasets, models, tools, and other immutable inputs |

An exclusive volume is reserved by its mounted sandbox. Another sandbox cannot
mount or delete it until that reservation is released. A read-only volume can
be mounted by multiple sandboxes at the same time, but guest writes fail.

### Volume Garbage Collection Opt-In

Volumes are permanent by default: nothing collects them except an explicit
`aenv volume delete`. Pass `--gc-when-unaliased` to make a volume collectable
once no external volume alias targets it, it is not reserved, and the grace
period of the collection pass has passed:

```bash
aenv volume create cache-acme-api-1 --mode exclusive \
  --from-volume cache-acme-api --gc-when-unaliased
```

Read the flag as "this volume belongs to a chain that an alias manages, not to
a user". Orchestrators that create one volume per job and move a head alias to
the winner set it on every clone; the losing volume of a race is then reclaimed
by the next collection pass without an explicit delete. Volumes created
without the flag keep the historical never-collected behaviour.

Collecting is done by [store garbage collection](./manage.md#garbage-collection),
not by the create path.

### Create an Empty Volume

Create an empty volume by omitting both `--from-volume` and `--image`:

```bash
aenv volume create workspace --size-mb 65536 --mode exclusive
```

Both options in this example use their default values, so
`aenv volume create workspace` creates the same volume.

### Fork an Existing Volume

Use `--from-volume` to create a copy-on-write fork from an existing volume ID
or name:

```bash
aenv volume create job-data --mode exclusive --from-volume dataset-base
```

The fork captures the source volume's state at creation time. Later changes to
the fork do not change the source or another fork. It must have the same size
as its source; if the source has a custom size, pass that size with
`--size-mb`. An exclusive source must be unmounted before a fork is created,
while a read-only source may remain mounted.

> **Recommended workflow: fork before use**
>
> Treat a shared volume as an immutable, read-only base and create one
> exclusive fork for each sandbox that needs to modify it. This gives every
> sandbox an independent writable volume without copying all source data
> eagerly.
>
> ```bash
> aenv volume create job-a-data --mode exclusive --from-volume dataset-base
> aenv volume create job-b-data --mode exclusive --from-volume dataset-base
> ```
>
> This is an explicit volume operation. Mounting a volume does not change its
> mode or automatically fork it.

### Create a Volume from an OCI Image

Use `--image` to initialize a volume with the contents of an OCI image:

```bash
aenv volume create models-base \
  --mode ro \
  --image registry.example.com/team/models:latest
```

For a standard OCI image, AgentENV downloads and converts its
layers when the volume is created. For an OverlayBD-native
image, AgentENV keeps the remote layer references and does not
download the layer contents during volume creation. Blocks are
fetched from the OCI registry on demand when the mounted volume
is read, and then retained in the local remote-block cache.

The volume's size is the image's virtual block-device size: omit `--size-mb`
to record that size, or pass it and it must match, otherwise creation is
refused with both sizes. For an OverlayBD-native image whose layer contents
are not on the node, creation does not fetch them, so the recorded size is the
default (or the given) one and the mount verifies it against the image.

### During a Primary Store Outage

When an OSS fallback mirror is configured, creating a fork from a volume alias
and attaching a volume continue without a primary write. AgentENV chooses the
newest complete chain: host-local pending chains take precedence, then the
mirror alias and record versions are checked with every managed layer verified.
The new volume is reported with `publishState: pending`; its sealed layers are
kept under the host's `volumes/pending` directory and published after the
primary recovers.

## Mount Volumes when Starting a Sandbox

Use `aenv start --volume MOUNT_PATH=VOLUME_ID_OR_NAME` to mount a volume while
creating a sandbox. The option works for both warm and cold starts and can be
repeated:

```bash
aenv start ubuntu \
  --volume /workspace=workspace \
  --volume /models=models-base
```

Mount paths must be absolute guest paths other than `/`, and cannot overlap another mount.

## Mount Volumes when Resuming a Sandbox

Use `aenv resume <sandbox-id> --volume MOUNT_PATH=VOLUME_ID_OR_NAME` to attach
volumes to a paused sandbox while it resumes. The option uses the same syntax
and validation as `aenv start --volume` and can be repeated:

```bash
aenv resume <sandbox-id> --volume /cache=repo-cache
```

Resume-time mounts use the reserved Firecracker drive slots captured in the
sandbox's snapshot; no virtio device is hotplugged. A volume that was not part
of the paused state is bound into a free slot after the snapshot loads and
mounted in the guest once envd is ready; volumes already captured in the paused
state are rebound to their existing slots before the snapshot loads. Constraints:

- Only paused sandboxes can attach volumes at resume. A paused sandbox that was
  paused with volumes mounted must repeat its exact existing mount set (same
  paths, same volume IDs); changing the mount set of a paused sandbox is
  rejected with `409`.
- A paused sandbox can attach at most as many volumes as it has free reserved
  drive slots; exceeding that is rejected with `400`.
- Resuming a running sandbox with `volumeMounts` succeeds only when the
  requested mounts exactly match the sandbox's existing mounts (an idempotent
  retry after a successful resume). Any other mount set is rejected with `409`.
- Reservation failures, binding failures, snapshot-load failures, and
  guest-mount failures release the new volume reservations and leave the
  sandbox paused.

The same rules apply to the API: `POST /sandboxes/{sandbox_id}/resume` and
`POST /sandboxes/{sandbox_id}/connect` accept an optional
`volumeMounts: [{name, path}]` array with `NewSandbox` semantics.
