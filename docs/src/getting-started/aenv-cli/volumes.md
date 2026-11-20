# Volumes

## `aenv volume create <name>`

Create an independent persistent volume. Volumes default to 65536 MiB (64 GiB)
and `exclusive` mode.

```bash
aenv volume create workspace
aenv volume create models --mode ro --image ghcr.io/example/models:latest
aenv volume create job-workspace --from-volume workspace
```

| Flag | Description |
|------|-------------|
| `--size-mb <MiB>` | Volume size (default: 65536, or the image's virtual size for `--image`). A copy-on-write fork must use the same size as its source. |
| `--mode <exclusive\|ro>` | Access mode (default: `exclusive`). Exclusive volumes are writable by one sandbox; read-only volumes can be shared. |
| `--from-volume <volume>` | Create a copy-on-write fork from an existing volume ID or name. Conflicts with `--image`. |
| `--image <image>` | Initialize the volume from an OCI image. Conflicts with `--from-volume`. |
| `--gc-when-unaliased` | Let store garbage collection delete the volume once no alias targets it and it is not reserved. |

We recommend creating an exclusive fork for each sandbox instead of mounting a
shared writable volume directly:

```bash
aenv volume create job-data --mode exclusive --from-volume dataset-base
aenv start ubuntu --volume /workspace/data=job-data
```

See [Volumes](../../concepts/volumes/index.md) for access-mode semantics, lifecycle
behavior, automatic sandbox fork and snapshot handling, and complete CLI
examples.

## `aenv volume list`

List persistent volumes. Alias: `aenv volume ls`.

```bash
aenv volume list
aenv volume list --output json
```

| Flag | Description |
|------|-------------|
| `--output <table\|json>` | Output format. Defaults to table on a TTY and JSON when redirected. |

## `aenv volume inspect <volume>`

Inspect a volume by ID or name. The command prints the complete volume record
as formatted JSON.

```bash
aenv volume inspect job-data
```

## `aenv volume delete <volume>`

Delete a volume by ID or name.

```bash
aenv volume delete job-data
```

A mounted volume cannot be deleted.


## `aenv volume compact <alias>`

Merge the layer chain behind a volume alias into a single layer and move the
alias to the resulting volume. Useful for aliases that accumulate one layer per
commit:

```bash
aenv volume compact cache-acme-api
```

The previous chain is left in place for store garbage collection to reclaim,
so running the command again after a failure is safe. A conflict caused by a
concurrent alias move is reported with the winning target; retry later.

## `aenv storage gc`

Run repository-level garbage collection over managed layers and volumes
created with `--gc-when-unaliased`:

```bash
aenv storage gc --dry-run --grace-secs 86400
aenv storage gc
```

| Flag | Description |
|------|-------------|
| `--grace-secs <seconds>` | How long an object must have been unreferenced before deletion (default: 86400). |
| `--dry-run` | Report what would be deleted without deleting anything. |

The command prints the pass report as JSON, including `deletedLayers`,
`deletedVolumes`, `bytesFreed`, and `leaseHeld`. `leaseHeld: false` means
another runner owns the store-wide lease and nothing was collected; it is not
an error.
