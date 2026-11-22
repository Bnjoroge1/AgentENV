# Starting a Sandbox

There are two ways to start a sandbox: warm start from a reusable template or
snapshot, or cold start directly from an OCI image.

## From a Template or Snapshot

Before using a warm start, create a [template](../templates/index.md) or a
[snapshot](../snapshots/index.md). You can then start any number of sandboxes from its alias or ID:

Usage:

```bash
aenv start <template-or-snapshot> [options]
```

Example:

```bash
# Start by alias
aenv start my-python-template

# Start by ID
aenv start 018f0d93-aaaa-bbbb-cccc-0123456789ab
```

Warm-start options:

| Argument or option | Default | Description |
|---|---|---|
| `<template-or-snapshot>` | Required | Template or snapshot ID or alias. |
| `--timeout <seconds>` | `300` | Set the sandbox TTL. The sandbox auto-pauses when it reaches the TTL; see [Auto-Eviction](./auto-eviction.md). |
| `--volume <mount-path>=<volume>` | None | Mount a persistent volume by ID or name. Repeat the option to mount multiple volumes. Not allowed when the snapshot already has volume mounts. |
| `--image-mount <mount-path>=<image>` | None | Attach a writable drive from an image; see [Attach image drives](#attach-image-drives). Repeatable. Not allowed when the snapshot already has volume mounts or attached drives. |
| `--image-mount-ro <mount-path>=<image>` | None | Attach a read-only drive from an image. Repeatable. Not allowed when the snapshot already has volume mounts or attached drives. |
| `-d`, `--detach` | Off | Print the sandbox ID and exit instead of attaching an interactive shell. |

Without `--detach`, `aenv start` waits for the sandbox to become ready and then
attaches an interactive shell. CPU, memory, and disk settings are inherited
from the template or snapshot and cannot be overridden on a warm start. The CLI
always enables secure sandbox authentication and manages the envd access token
automatically; see [Secure Sandbox Authentication](../authentication/secure-sandbox.md).

To retrieve the current state and configuration of one sandbox, use the HTTP
API:

```bash
curl -H 'X-API-Key: test-key' \
  http://127.0.0.1:8000/sandboxes/<sandbox-id>
```

## Cold Start from an OCI Image

A cold start resolves an OCI image directly and prepares a fresh writable root filesystem at runtime:

Usage:

```bash
aenv start --cold <image> [options]
```

Example:

```bash
aenv start --cold ubuntu:24.04
aenv start --cold ubuntu:24.04 --cpu 4 --memory 4096 --disk-size-mb 65536
```

Cold-start options:

| Argument or option | Default | Description |
|---|---|---|
| `<image>` | Required | External OCI image reference, published image digest (`sha256:...`), or image tag (`aenv/name:tag`). |
| `--cold` | Required for an OCI image | Cold start directly from `<image>`. |
| `--timeout <seconds>` | `300` | Set the sandbox TTL. The sandbox auto-pauses when it reaches the TTL; see [Auto-Eviction](./auto-eviction.md). |
| `--cpu <count>` | `[machine].vcpu_count` from your AgentENV config file | Set the sandbox's vCPU count. Alias: `--cpu-count`. |
| `--memory <MiB>` | `[machine].mem_size_mib` from your config file | Set sandbox memory. Aliases: `--memory-mb`, `--mem`. |
| `--disk-size-mb <MiB>` | Source image virtual size | Set root filesystem size. The value must be greater than zero and divisible by 1024 MiB. Alias: `--disk-mb`. |
| `--volume <mount-path>=<volume>` | None | Mount a persistent volume by ID or name. Repeat the option to mount multiple volumes. |
| `--drive-id <drive-id[:ro\|rw]>` | None | Attach a managed drive by UUID, read-only unless `:rw` is given. Repeatable. |
| `--image-mount <mount-path>=<image>` | None | Attach a writable drive from an image; see [Attach image drives](#attach-image-drives). Repeatable. |
| `--image-mount-ro <mount-path>=<image>` | None | Attach a read-only drive from an image. Repeatable. |
| `-d`, `--detach` | Off | Print the sandbox ID and exit instead of attaching an interactive shell. |

`--cpu`, `--memory`, and `--disk-size-mb` are cold-start-only. A template or
snapshot start does not accept them and reuses the CPU, memory, and rootfs size
recorded in the template or snapshot. `memoryMB` defaults to
`[machine].mem_size_mib` and must be at least 128 MiB on a cold start.

Cold-started sandboxes also use secure sandbox authentication by default.

The AgentENV config file is `config/default.toml` by default, or the file
specified by `AENV_CONFIG_PATH`.

An OverlayBD-native image can start without downloading
the complete image first; its filesystem data is loaded from the registry on
demand. See [On-Demand Loading](../../getting-started/on-demand-loading.md).

Growth of the disk size is allowed by
default. Shrinking below the source image size requires
`ublk.overlaybd.allow_shrink = true` in your AgentENV config file. Resizing
applies only when creating a fresh writable root filesystem, not to read-only
images, images with an existing upper layer, or snapshot resume. Sandbox
responses report the effective size as `diskSizeMB`.

## Retrying a create with `requestID`

All three create endpoints (`POST /sandboxes`, `POST /v2/sandboxes`, and
`POST /sandboxes-cold`) accept an optional `requestID`. A create carrying one is
journaled before any VM work starts, so a client can resend the same request
after a timeout instead of risking a second sandbox:

| Situation | Response |
|---|---|
| First request under this `requestID` | The sandbox is created as usual. |
| Same `requestID`, same request, original create succeeded | `201` with the sandbox the first attempt created. |
| Same `requestID`, same request, original create succeeded before a server restart | `201` with that sandbox if it survived the restart. A graceful shutdown pauses running sandboxes and restores them. After a crash a running sandbox is gone, so the replay launches a new one. |
| Same `requestID`, different request describing a different machine | `409`; the key belongs to the original request. |
| Same `requestID`, original create failed | `409` with the recorded failure. Resend a new sandbox with a new `requestID`. |
| Same `requestID`, original create is still in flight | `500` saying the create is still launching; retry later. |
| Same `requestID`, original create was interrupted by a crash or restart before it finished | The interrupted attempt is discarded at startup, so the replay launches a new sandbox and answers `201`. |
| Same `requestID`, original sandbox has since been deleted | `500` until the server restarts; send a new `requestID`. |

A `requestID` is not a sandbox ID: it is any string the caller chooses to
identify one create request, and it is deduplicated per node. Retrying a create
that failed for a transient reason therefore needs a new `requestID`.

## Attach image drives

Warm and cold starts can attach image filesystems as drives at guest paths:

```bash
aenv start my-template \
  --image-mount /workspace=aenv/repo:main \
  --image-mount-ro /mnt/models=aenv/models:v1
```

The CLI sends these as `attachedDrives` entries, on `POST /v2/sandboxes` for
warm starts and on `POST /sandboxes-cold` for cold starts. Each entry has a
`driveID`, a `source.image`, and optional `mountPath`, `subPath`, `readOnly`,
and `diskSizeMB`. The API defaults `readOnly` to `true`; the CLI sets it to
`false` for `--image-mount` and derives `driveID` from the mount path, such as
`image_mnt_models` for `/mnt/models`. The image accepts the same references as
a cold-start `<image>`.

An attached drive belongs to its sandbox and is removed with it. Writes are not
kept elsewhere; use a [volume](../volumes/index.md) for data that must outlive
the sandbox.

| Operation | Attached drives |
|---|---|
| Snapshot | Captures each drive's current state into the snapshot. |
| Launch from a snapshot | Restores the captured drives. On v2, providing image `attachedDrives`, including an empty array, is rejected when the snapshot has volume mounts or attached drives. Managed-only additions use free slots without replacing captured drives. |
| Fork | Gives each child its own copy of the drive state. |
| Pause and resume | Keeps the drives and their writes. |

On a warm start, attached drives and new volumes share the snapshot's reserved
drive slots, so their combined count cannot exceed the slots it has free.
Snapshots captured before reserved slots existed have none.

## Attach managed drives

Create a managed drive with `aenv drive create`, then attach its UUID:

```bash
aenv start my-template --drive-id <drive-uuid>
aenv start --cold ubuntu:24.04 --drive-id <drive-uuid>:rw
```

These flags may be combined with image mounts and volumes. Managed attachments
default to read-only at `/mnt/{drive-uuid}`; read-only requires an encrypted
drive. Unencrypted raw drives must use `:rw`. The API uses matching top-level
`driveID` and `source.driveID` values and never accepts a host backing path.

A managed drive is exclusively reserved until sandbox deletion or failed
startup. Pause and resume retain that reservation. Snapshot and fork are
refused while a managed drive is attached, so its data cannot be inherited
implicitly by another sandbox. Deleting a sandbox releases, but does not
delete, the drive. See [Managed drives](../../getting-started/aenv-cli/drives.md).


## Build reusable images

To build a standalone image, run `aenv build --image --name my-app ./app`. The
command prints the published `sha256:...` reference on stdout; build progress
goes to stderr. Use that reference, or a tag such as `aenv/my-app:latest`, in a
sandbox `image` field, or cold start it with `aenv start --cold sha256:...`.
Dockerfile, build arguments, secrets, cache, progress, and timeout flags work as
for template builds. Startup overrides and sandbox resource flags do not apply
to image builds; worker resources come from the server configuration.

Images are referenced by the SHA256 of its canonical OverlayBD
image description (`sha256:...`), rather than its original OCI manifest digest.
The description binds the ordered layer digests, platform, and OCI runtime
configuration, including entrypoint, command, environment, and healthcheck.
Descriptions live at `images/descriptions/{digest}.json`; layer data uses the
same content-addressed managed-layer storage as snapshots. Node-local paths are
materialized on resolution and are not part of the image identity.

Builders and runtime nodes must use the same repository. Every compatible node
with repository access can resolve an image independently of the build node's
cache. Local cache eviction does not remove published images. With a POSIX
backend, cross-node use requires a shared filesystem. Publication completes
before status becomes `ready`; failed publication does not expose a usable build
result. Uploaded immutable objects may remain for reuse after a failed build.

Image builds use the template build API. `POST /v3/templates` with
`"imageOnly": true` creates the build; `name` (optionally `name:tag`) and `tags`
name the image, and no template is created. The builder, status, and logs
endpoints under `/templates/{templateID}/builds/{buildID}` then work as for a
Dockerfile template build, and a ready status reports `imageDigest`. The build
record lives at `images/builds/{buildID}.json`, so any node reports the
status after the worker exits. `DELETE /templates/{templateID}` removes the
build record and logs and keeps the published image and its tags. Upgrade the
server, gateway, and CLI together to use image builds.

### Tag images

An image tag is a mutable `name:tag` pointer to one image built under that
name. Reference it as `aenv/name:tag` wherever a `sha256:...` image reference
is accepted, for example `aenv start --cold aenv/my-app:v1`. Omitting `:tag`
means `latest`. The name uses lowercase letters and digits joined by single
`.`, `_`, or `-`; the tag uses letters, digits, `.`, `_`, and `-` and does not
start with `.` or `-`. Each is at most 128 characters. Short names under
`aenv/` always refer to tags; reference an OCI image in a registry's `aenv`
namespace by its full name, such as `docker.io/aenv/app:v1`.

Tags belong to their image name, like template tags. A build points the tag in
`--name NAME:TAG` and every `--tag TAG` at its image, or `latest` if neither is
given. Tags live at `images/tags/{name}/{tag}.json` in the shared repository.

A tag resolves to its digest when a sandbox, volume, or template build uses it.
Sandboxes, snapshots, and node caches record only the digest, so moving a tag
later does not change existing workloads. Each tag resolution reads one more
repository object than a digest reference.

## Asynchronous Start and Resume (HTTP API)

`POST /sandboxes`, `POST /sandboxes-cold`, `POST /sandboxes/{id}/resume` and
`POST /sandboxes/{id}/connect` block until the sandbox is up. A cold start or
the first restore of a snapshot on a node can take minutes, and a client that
gives up on a blocking request learns nothing about the work. Add
`?async=true` to ask for an asynchronous operation instead. The CLI and
E2B-style clients do not send it and keep the blocking behavior.

With `async=true` the node answers `202` with the sandbox ID as soon as it has
accepted the work. The work runs on the node whatever becomes of the
connection. Poll `GET /sandboxes/{id}`; the `operation` field reports:

| Field | Meaning |
|---|---|
| `status` | `creating` or `resuming` while the work runs, then `running` or `failed`. |
| `stage` and `stageAt` | The step the work is in and when it began. |
| `bytesDone` and `bytesTotal` | Image layer bytes available locally while an image's layers are fetched. |
| `error` and `errorCode` | Why the operation failed, and the HTTP status the blocking request would have answered. |

Progress moves only when the work does, a new `stage` or more `bytesDone`,
never on a timer, so an operation whose record stops changing has stopped.

Stages, in the order a path reaches them (a path skips those it does not have):

- Image (cold) create: `resolve_rootfs`, `fetch_manifest`, `fetch_image_config`,
  `download_layers`, `convert_layers`, `resolve_attached_drives`,
  `create_sandbox`, `attach_rootfs`, `prepare_drives`, `setup_network`,
  `start_firecracker`, `configure_vm`, `boot`.
- Snapshot or template create: `load_snapshot`, `resolve_attached_drives`,
  `create_sandbox`, `attach_rootfs`, `prepare_drives`, `start_firecracker`,
  `attach_memory`, `load_vm_state`, `resume_vcpus`.
- Resume: `resume`, then the restore stages above.
- Every path ends with `wait_guest_agent`, `init_guest`, `reseal` (restores
  from a snapshot only) and `running`.

Until the sandbox is registered, and after a failed create, `GET
/sandboxes/{id}` is answered from the operation alone: `state` is `running`
while it works and `paused` once it failed, and the shape fields are 0 when not
yet known. A failed create leaves nothing behind except this record, which
stays readable for an hour or until the sandbox is deleted.

- `DELETE /sandboxes/{id}` on an operation that is still running cancels it and
  cleans up. A cancelled create leaves nothing; a cancelled resume leaves the
  sandbox paused.
- Repeating a `requestID` returns the existing operation (`202`), or the
  sandbox itself (`201`) once the create finished. A different request under the
  same `requestID` is a `409`.
- A node that restarts marks an operation it was running `failed`.
- A connect that has nothing to resume (the sandbox is already running) answers
  `200` as it always did.
