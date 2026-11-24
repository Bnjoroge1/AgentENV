# Working with Sandboxes

This page provides the basic commands for interacting with and managing a sandbox.

## Connect to a Sandbox

`aenv connect` opens an interactive shell inside the sandbox and attaches your terminal. `aenv cn` is its short alias:

```bash
aenv connect <sandbox-id>
aenv cn <sandbox-id>
```

If a sandbox is paused, `aenv connect` will automatically resume it.

## Execute a Command

`aenv exec` runs one non-interactive command, streams its 
output to your local terminal, and exits with the remote 
command's exit code. It does not attach an interactive shell.
Flags intended for the remote command that collide with aenv's 
own flags can be escaped with a leading `--`.

```bash
aenv exec <sandbox-id> ls -la /
aenv exec <sandbox-id> -- command-with-aenv-like-flags --timeout 10
```

## Upload Files

`aenv upload` copies a local file or directory into a running sandbox:

Usage:

```bash
aenv upload <sandbox-id> <local-path> <remote-path> [options]
```

Example:

```bash
aenv upload 018f0d93-aaaa-bbbb-cccc-0123456789ab ./config.json /workspace/config.json
```

| Argument or option | Default | Description |
| --- | --- | --- |
| `<sandbox-id>` | Required | ID of the destination sandbox. |
| `<local-path>` | Required | Local file or directory to upload. |
| `<remote-path>` | Required | Destination inside the sandbox. Directory paths must be absolute. |
| `--user <user>` | None | Resolves a relative remote file path from this user's home directory and sets the uploaded file's owner. It is not supported for directory uploads. |

## Download Files

`aenv download` copies a file or directory from a running sandbox to your local machine:

Usage:

```bash
aenv download <sandbox-id> <remote-path> [local-path] [options]
```

Example:

```bash
aenv download 018f0d93-aaaa-bbbb-cccc-0123456789ab /workspace/result.txt ./result.txt
```

| Argument or option | Default | Description |
| --- | --- | --- |
| `<sandbox-id>` | Required | ID of the sandbox to download from. |
| `<remote-path>` | Required | File or directory inside the sandbox. Directory paths must be absolute. |
| `[local-path]` | Current directory | Local destination file or directory. |
| `--user <user>` | None | Resolves a relative remote file path from this user's home directory. It is not supported for directory downloads. |
| `--force` | Disabled | Replaces conflicting local files. Without it, the download stops instead of overwriting them. |

## Pause and Resume

Pausing saves the sandbox's current runtime state and stops its 
microVM. While it is paused, programs inside it do not run, services do not handle requests,
and the sandbox releases its CPU and memory resources. Its saved state remains
in storage so the same sandbox can be resumed later.

After resume, the filesystem, running processes, environment variables, and
in-memory data are restored to the state captured at pause time. Programs
continue from that saved state instead of starting again from the beginning.

```bash
aenv pause <sandbox-id>
aenv resume <sandbox-id>
aenv resume <sandbox-id> --timeout 600
```

`aenv resume` accepts `--timeout <seconds>`, which defaults to 300 seconds and
sets the new TTL from resume time.

By default, the sandbox automatically pauses when it reaches its TTL. See
[Auto-Eviction](./auto-eviction.md) for how the deadline is set and how to delete
instead of pause.

## Persistent Snapshots

A snapshot is a durable, reusable checkpoint of a running sandbox. Creating one
does not replace the sandbox: the source returns to Running after capture, and
the snapshot can later launch one or more new sandboxes.

```bash
aenv snapshot create <sandbox-id>
aenv snapshot create <sandbox-id> --name my-base
```

The resulting snapshot appears in `aenv snapshot list` and can be started with
`aenv start <snapshot-id-or-name>`. See [Snapshots](../snapshots/index.md) for its
parameters and lifecycle.

## Fork

Forking clones a running sandbox into independent child sandboxes on the same
node. The source is briefly paused while its state is captured, then returns to
Running. Children inherit the source filesystem, memory, network policy,
security mode, and CPU/memory/disk configuration. All children use one captured
state, but each child can succeed or fail independently.

```bash
curl -X POST \
  -H 'X-API-Key: test-key' \
  -H 'Content-Type: application/json' \
  -d '{"count": 3, "timeout": 600}' \
  http://127.0.0.1:8000/sandboxes/<sandbox-id>/fork
```

| Field | Default | Description |
|---|---|---|
| `count` | `1` | Number of children to create; minimum 1, maximum 100. |
| `timeout` | Source sandbox's TTL duration | TTL for each child, measured from the fork time. |
| `attachedDrives` | None | Managed drives to attach to the fork, using the same schema as sandbox start. Drives are exclusive, so `count` must be `1` when this field is set. |

The source sandbox must not have managed drives attached when it is captured
for a fork. Such a request is refused with `400` and the source stays
`Running`; fork a diskless golden instead and attach new drive IDs to the
child. Existing volume mounts are handled independently.

A successful request returns an array with one result for each requested child.
Each entry contains either a `sandbox` object—including its `sandboxID`—or an
`error` explaining why that individual child failed. It is not a plain list of
IDs. A non-201 response means the request failed before any child was attempted.
See the [API Reference](../../api/index.md) for the complete fork request and
response schemas.

## View Resource Metrics

Get the retained metrics for one sandbox:

```bash
curl -H "X-API-Key: $AENV_API_KEY" \
  "$AENV_URL/sandboxes/$SANDBOX_ID/metrics?start=1700000000&end=1700003600"
```

`start` and `end` are optional Unix timestamps in seconds and define an inclusive
time range. When omitted, the endpoint returns all retained samples for the
sandbox in timestamp order.

Get the latest metric for several sandboxes:

```bash
curl -H "X-API-Key: $AENV_API_KEY" \
  "$AENV_URL/sandboxes/metrics?sandbox_ids=$SANDBOX_ID,$OTHER_SANDBOX_ID"
```

`sandbox_ids` is required and accepts a comma-separated list of up to 100 unique
sandbox IDs. The response contains the latest available metric for each requested
running sandbox. Sandboxes without an available metric are omitted.

Each metric is a dual-source sample. Host fields are measured by the node and
are always present (`cpuCount` and `memTotal` are the configured shape). Guest
fields are optional: they are absent, not zero, when that guest source cannot
answer, and every sample still carries its host fields.

| Field | Source | Description |
| --- | --- | --- |
| `timestampUnix` | host | Sample time as Unix seconds. |
| `cpuCount` | config | Number of vCPUs the sandbox was configured with. |
| `memTotal` | config | Guest memory the sandbox was configured with, in bytes. |
| `hostCpuUsec` | host | Cumulative host CPU time of the VMM process, in microseconds. |
| `hostCpuPct` | host | Average CPU percentage since the previous sample (omitted on the first sample of a generation). |
| `hostMemResident` | host | Resident bytes of the VMM process, including pages shared with siblings. |
| `hostMemPrivate` | host | Bytes only this sandbox holds. |
| `hostMemResidentPeak` | host | Largest resident bytes since the previous metrics read; resets on read. |
| `guestMemUsed` | balloon | Guest used memory, from balloon statistics. |
| `guestMemUsedPeak` | balloon | Largest guest used memory since the previous metrics read; resets on read. |
| `guestMemCache` | balloon | Guest page cache in bytes. |
| `guestOomKills` | balloon | Cumulative guest OOM kills. |
| `guestAllocStalls` | balloon | Cumulative guest allocation stalls. |
| `guestCpuPct` | envd | CPU usage percentage reported by the guest. |
| `guestDiskUsed` | envd | Guest filesystem used bytes. |
| `guestDiskTotal` | envd | Guest filesystem total bytes. |

Guest fields are estimates, not measurements, and metrics are never a billing
source: billing reads `GET /sandboxes/{id}/usage` and only host-observed
counters. See [Usage metering](../usage-metering.md#sandbox-metrics-are-dual-source-and-never-billing).

See the [API Reference](../../api/index.md) for complete request, response, and
error schemas.

Configure collection under `[orchestrator]` in your config file:

```toml
[orchestrator]
metrics_interval_secs = 15
metrics_retention_secs = 3600
```

`metrics_interval_secs` sets the collection interval in seconds; `0` disables
collection. `metrics_retention_secs` sets how long samples remain available.

## Manage Sandboxes

List sandboxes:

```bash
aenv list  # alias: aenv ls
aenv list --output json
```

`--output` accepts `table` or `json`. It
defaults to a table in an interactive terminal and JSON when output is piped or
redirected.

Delete a sandbox:

```bash
aenv delete <sandbox-id>  # alias: aenv rm
```

Deletion is permanent, but snapshots
previously created from the sandbox are unaffected.

## Update Sandbox Metadata

A sandbox accepts `metadata` when it is created. To add or overwrite keys
afterwards, for example to attribute a pool member to the tenant that claimed
it, send a `PATCH` to the control-plane API:

```bash
curl -X PATCH http://127.0.0.1:8000/sandboxes/<sandbox-id>/metadata \
  -H 'X-API-Key: test-key' \
  -H 'Content-Type: application/json' \
  -d '{"metadata": {"owner": "preloop", "pool": "batch-7"}}'
```

The body merges. The keys in `remove` are deleted first, then the keys in
`metadata` are set or overwritten, so a key listed in both ends up set. Every
other key keeps its value. Replaying the same body leaves the sandbox unchanged.
Listings and the `?metadata=key=value` filter reflect the new values immediately.

Keys with the `preloop.attr.` prefix are job-identity labels, such as the run,
job and attempt that claimed a sandbox. They persist through pause and resume
like any other key, and the create, pause, resume, fork, snapshot and delete
lifecycle spans record them in a `preloop_attrs` log field, and the PATCH handler
logs the labels it applies, showing a removed label as `<removed>`. A label's
separators and control characters are escaped in that field, so a caller-supplied
label cannot read as another label or forge a log line. A fork child does not
inherit them, and a snapshot does not record them, because each describes a
different claim.

Resuming a paused pool member can set the new claim's labels in the resume
itself, so a warm claim costs one call and one record write instead of a resume
followed by a PATCH:

```bash
curl -X POST http://127.0.0.1:8000/sandboxes/<sandbox-id>/resume \
  -H 'X-API-Key: test-key' \
  -H 'Content-Type: application/json' \
  -d '{"timeout": 60, "metadata": {"preloop.attr.run": "run-42", "preloop.attr.job": "job-7"}}'
```

Resume metadata is attribution-only: `preloop.attr.` is the reserved
attribution namespace, so every requested key must use that prefix or the
request answers `400`. The stored keys under the prefix are replaced
wholesale, so the labels of a previous claim never carry into the new one,
while stored keys outside the prefix keep their values. The resume logs the
labels it applies in its own `preloop_attrs` field, the same way the PATCH
handler does. Omitting `metadata` resumes with the sandbox's stored metadata
unchanged. The labels are written in the resume's own record update — the same
WAL-only durability as a PATCH on a paused sandbox — before the sandbox
starts, and the response carries the stored metadata. Resuming a sandbox that
is already running replaces the labels in its in-memory metadata only; they
become durable when it next pauses, like any other metadata change to a
running sandbox. The PATCH route below remains the correction path and always
merges.

Durability depends on the sandbox state. For a paused sandbox, the merged
metadata is written to its persisted record before the `204` returns. The write
is WAL-only, not fsynced: it survives a server process restart, but a power loss
can drop a merge acknowledged just before it. A running sandbox has no persisted
record until it pauses. Its merged metadata is persisted by that pause,
including the pause that server shutdown performs for running sandboxes, so it
survives a graceful restart. A running sandbox that is lost in a crash was not
restored in any case.

The sandbox must be running or paused. A sandbox that is creating, resuming,
pausing, snapshotting, forking, or being deleted answers `409`; retry once it
settles. An unknown sandbox answers `404`. If the record cannot be written the
merge is rolled back and the request answers `500`.

The metadata map is limited to 64 entries, with keys of at most 128 bytes and
values of at most 1024 bytes. A create request that exceeds any of them answers
`400`, and so does a merge whose result would exceed them. The `remove` list holds
at most 64 keys, each non-empty and at most 4096 bytes. Sandboxes created before
the limits were enforced may already hold larger metadata; until their oversized
keys are removed with `remove`, every merge that leaves them in place answers `400`.
A removal-only request (an empty `metadata`) may still shrink such a map while the
result is above the limit: removals never add entries, so batch removals repair a
legacy map one request at a time.

This route requires the normal control-plane API key and is never proxied to
the sandbox.
