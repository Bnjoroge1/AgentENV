# Managed Drives

Managed drives are fixed-size scratch block devices created by AgentENV. Create
one with a size, then attach its ID to a sandbox. The CLI never accepts a host
path. See [Managed Drives](../../concepts/drives/index.md) for lifecycle,
encryption, key-recovery, and host-requirement details.

## `aenv drive create`

Create a managed drive. The server must have `[drive].enabled = true` and a
configured dm-thin pool; otherwise the command fails with `503`.

```bash
aenv drive create --size-mb 8192
aenv drive create --size-mb 8192 --filesystem none
aenv drive create --size-mb 8192 --ephemeral
```

| Flag | Description |
|------|-------------|
| `--size-mb <MiB>` | Required drive size. Fixed at creation. |
| `--filesystem <ext4\|none>` | Format at create (default: `ext4`). Drives are always LUKS2-encrypted. |
| `--ephemeral` | Delete the drive when its owning sandbox terminates. |

## `aenv drive list`

List managed drives. Alias: `aenv drive ls`.

```bash
aenv drive list
aenv drive list --output json
```

| Flag | Description |
|------|-------------|
| `--output <table\|json>` | Output format. Defaults to table on a TTY and JSON when redirected. |

## `aenv drive get <drive-id>`

Print a drive record as formatted JSON.

```bash
aenv drive get 6f1c2f9e-6d7a-4c8d-9f4a-1b2c3d4e5f60
```

## `aenv drive delete <drive-id>`

Delete a drive and destroy its data. Deletion fails with `409` while the drive
is reserved or attached to a sandbox.

```bash
aenv drive delete 6f1c2f9e-6d7a-4c8d-9f4a-1b2c3d4e5f60
```

## Attach a drive with `aenv start`

Pass `--drive-id` for each drive. The guest mount path defaults to
`/mnt/{drive-id}`, and the attachment is read-only unless `:rw` is appended.

```bash
aenv start my-template --drive-id 6f1c2f9e-6d7a-4c8d-9f4a-1b2c3d4e5f60:rw
aenv start --cold ubuntu:24.04 \
  --drive-id 6f1c2f9e-6d7a-4c8d-9f4a-1b2c3d4e5f60
```

All managed drives are encrypted. Plaintext drives are rejected at create
(`400`), so there is no plaintext attachment path.

Attachment fields:

| Field | Description |
|-------|-------------|
| `source.driveID` | Managed drive UUID. |
| `driveID` | Attachment identifier; must equal `source.driveID`. |
| `mountPath` | Absolute guest path; defaults to `/mnt/{driveID}`. |
| `readOnly` | Blocks guest writes when true. |
| `subPath` | Optional sub-directory exposed at `mountPath`. |

Only one sandbox may attach a drive at a time. Pausing preserves the
attachment; deleting or timing out the sandbox releases it.
