# Volumes

> **Beta:** The volume feature is still in beta. For node-local scratch disks,
> use [managed drives](../drives/index.md), which allocate engine-owned block
> devices and support both warm and cold sandbox starts. OCI-backed
> `attachedDrives` remain available for image-sourced drives; see the
> [API reference](../../api/index.md) for the request schema.

Volumes are persistent block filesystems managed independently from sandboxes.
A volume has a stable ID, a unique name, a fixed size, and an access mode. You can
mount it at an absolute guest path when creating a sandbox.

Deleting a sandbox does not delete its volumes. Before stopping a running
sandbox, AgentENV commits the latest writes from its writable volumes so they
can be mounted by another sandbox later. If this commit cannot be completed
safely, AgentENV prevents the incomplete volume data from being mounted.
Use `aenv delete <sandbox-id> --discard-volumes` when the writable uppers must
be dropped instead of committed.

Pausing is different: it preserves the complete sandbox state, including its
memory and root filesystem, for a later resume.

The default volume size is 65536 MiB (64 GiB); a volume created from an OCI
image instead takes the image's virtual size. By default, one sandbox may
mount up to four volumes and each volume may be at most 262144 MiB (256 GiB).
Administrators can change these limits in the [`[volume]` configuration](../../configuration/reference.md#volume).

---

Where to Go Next:

- [Create and Mount Volumes](./create-and-mount.md) — create empty, forked, or image-backed volumes and mount them in sandboxes.
- [Manage Volumes](./manage.md) — list, inspect, delete, and compact volumes and run store garbage collection.
- [Sandbox Forks and Snapshots](./sandbox-forks-and-snapshots.md) — understand how mounted volumes behave during sandbox fork and snapshot operations.
