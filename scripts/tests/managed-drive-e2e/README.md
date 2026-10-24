# Managed-drive real E2E harness

Standalone, containerized black-box harness for the managed encrypted drive
feature on PR20. It drives the real HTTP API, a real Firecracker guest, real
dm-thin/LUKS2 devices, and real guest mounts. It does not build the product, run
cargo tests, or use a mock backend.

Each run writes its own evidence tree; this harness ships no evidence and does
not build the product. The operator supplies a fresh build target and the image
seed before running.

## Host prerequisites (cpane)

- Docker with the isolated runtime image (`aenv-drive-e2e:20261023` in the cpane command) built from `docker/Dockerfile`; it includes lvm2/dmsetup, cryptsetup, and e2fsprogs.
- `registry:2` and `ubuntu:24.04` images present (seed source).
- A private build target containing `server`, `aenv`, and `uvm-ublk-daemon`.
  Point `DRIVE_E2E_BUILD_DIR` at it for `host-prepare.sh`.
- Staged runtime deps under `state/deps` (firecracker, kernel, tools.ext4,
  regctl, overlaybd tools).
- Devices: `/dev/kvm`, `/dev/mapper/control`, `/dev/loop-control`,
  `/dev/net/tun`, `/dev/ublk-control`.
- At least 40 GiB free under this directory and 6 GiB `MemAvailable`.
- No live aenv/preloop service is touched. The harness uses only loopback
  ports inside its own container network namespace.

### Prepare host assets (once)

```bash
cd /home/bnjoroge/incr/DriveE2E
DRIVE_E2E_BUILD_DIR=/path/to/private/build/debug ./scripts/host-prepare.sh
```

This extracts the static `registry` binary from `registry:2`, saves
`ubuntu:24.04` as a Docker tar, and verifies deps/build artifacts. It does not
start anything.

### Run

```bash
cd /home/bnjoroge/incr/DriveE2E
RUN_ID=$(date -u +%Y%m%dT%H%M%SZ)-$$
docker run --rm --init --name "drive-e2e-$RUN_ID" \
  --network none --privileged \
  --device /dev/kvm --device /dev/mapper/control --device /dev/loop-control \
  --device /dev/net/tun --device /dev/ublk-control \
  -v /home/bnjoroge/incr/DriveE2E:/e2e \
  -v /path/to/private/build/debug:/build:ro \
  -e RUN_ID="$RUN_ID" \
  -e DRIVE_E2E_SERVER_BIN=/build/server \
  -e DRIVE_E2E_AENV_BIN=/build/aenv \
  -e DRIVE_E2E_UBLK_DAEMON=/build/uvm-ublk-daemon \
  -e DRIVE_E2E_STATE_ROOT=/e2e-state \
  -e DRIVE_E2E_EVIDENCE_ROOT=/e2e-evidence \
  -v /home/bnjoroge/incr/DriveE2E/state/run:/e2e-state \
  -v /home/bnjoroge/incr/DriveE2E/evidence:/e2e-evidence \
  -e DRIVE_E2E_CONTAINER_IMAGE=aenv-drive-e2e:20261023 \
  aenv-drive-e2e:20261023 \
  /e2e/scripts/run.sh
```

`--network none` is deliberate: the API, OCI registry, and all test traffic
stay on loopback inside the container. No port publishing and no host iptables
changes. `--privileged` is required for dm-thin, LUKS2, KVM, TAP, and ublk. The preflight records packaged dmsetup/cryptsetup/mkfs versions and runs ldd checks against the product binaries.

## What runs

The harness starts one isolated main node (loopback `127.0.0.1:18080`, private
dm-thin pool named from `RUN_ID`), a loopback OCI registry
(`127.0.0.1:5000`), bootstraps a diskless golden snapshot from the local
registry, then runs:

| Script | Matrix coverage |
|---|---|
| `scenarios/s01_basic_persistence.sh` | 1 GiB drive create/attach/write/read, detach/reattach persistence, CLI `drive get` / `start --drive-id :rw` |
| `scenarios/s02_ephemeral_cleanup.sh` | ephemeral vs persistent on delete, TTL timeout, failed start rollback, cancelled create rollback |
| `scenarios/s03_read_only.sh` | encrypted readOnly attachment: reads succeed, mounted writes fail, data unchanged |
| `scenarios/s04_concurrency.sh` | concurrent attach race, attach vs delete race, duplicate ids/mounts/overlap, per-sandbox limit |
| `scenarios/s05_pause_restart_reconcile.sh` | pause/resume reservation retention, crash restart, stale-mapping reconcile, orphan inventory |
| `scenarios/s06_snapshot_fork_isolation.sh` | snapshot/fork refusal with managed drive, diskless fork, fork with a new drive via reserved slot, sibling isolation |
| `scenarios/s11_balloon_mmds.sh` | fresh-VM virtio-balloon device/free-page-reporting + MMDS V2 token and metadata identity, token redaction |
| `scenarios/s07_encryption_at_rest.sh` | LUKS2 header UUID = drive id, marker absent in raw backing, raw-sentinel control scan, state/log/argv scans |
| `scenarios/s08_key_fail_closed.sh` | missing/corrupt/mode/symlink master key fail closed; wrong key marks ready drives failed; recovery with correct key |
| `scenarios/s09_validation_negative.sh` | auth, malformed fields/enums, zero/oversize/unknown ids, hostPath rejection, mount paths, default readOnly, encrypted-only rejection, max_drives quota + recovery |
| `scenarios/s10a_data_exhaustion.sh` | private small pool filled through a real guest; data-admission 409 and recovery |
| `scenarios/s10b_metadata_exhaustion.sh` | private tiny-metadata pool filled with thin volumes; metadata-admission 409 and recovery |

Expected product contract encoded in assertions:

- drive state strings `creating|ready|reserved|attached|deleting|failed`;
- `DELETE /drives/{id}` -> 204/404/409 attached; `GET /drives` bare array;
- missing drive on attach -> 404; concurrent ownership -> 409;
- user drives are encrypted-only; `encrypted:false` -> 400;
- fork with `attachedDrives` requires `count=1`;
- snapshot/fork with a managed drive attached -> 400 and source stays running;
- ephemeral drives are deleted on terminal delete/timeout/failed start/rollback,
  persistent drives return to `ready`;
- guest extra drives begin after the 4 reserved 4 KiB placeholder slots (filter placeholders by size; vda tools, vdb user rootfs).

## Evidence and cleanup

Each run writes evidence under `evidence/<RUN_ID>/`:

```
summary.json / summary.txt
preflight.txt
setup/                      bootstrap API evidence
scenarios/<name>/result.json, assertions.log, failures.log, commands.log
scenarios/<name>/api/       sanitized HTTP responses (no access tokens)
scenarios/<name>/guest/     guest stdout/stderr/exit codes
scenarios/<name>/host/      dmsetup/cryptsetup/argv scans
logs/                       server/registry/scenario logs
ownership-*.jsonl           generated resources per profile
```

Set `DRIVE_E2E_STATE_ROOT` and `DRIVE_E2E_EVIDENCE_ROOT` to host-mounted
directories (as in the command above) so per-run state and evidence stay
outside the checkout; the repo copy only commits the scripts. When omitted they
default under the harness directory.

Every generated sandbox, drive, template, loop device, dm device, and process
is recorded in `state/<RUN_ID>-<profile>/ownership.jsonl`. `cleanup.sh`
removes only those records plus the private pool whose name is derived from
`RUN_ID`; it never touches `aenv-thinpool`, another run's names, or live
aenv/preloop services. Cleanup is idempotent and keeps state only when
`DRIVE_E2E_KEEP_STATE=1`.

## Notes / prerequisites

- The base guest is the official Ubuntu image seeded into the loopback
  registry; the harness does not pull from the internet when
  `DRIVE_E2E_ALLOW_EGRESS=0` (default).
- The harness uses the new `aenv` CLI from the current build for guest exec;
  `build-target/debug/aenv` from an older tree must not be used.
- Guest drive automation mounts writable drives at their `mountPath` via the
  tools-drive init; read-only encrypted drives are mounted by the test itself.
- `DRIVE_E2E_GUEST_BASE_DISKS` defaults to `vda vdb`; change only if the guest
  image contract changes.
- `config/e2e.toml` is a reference sample only; `run.sh` generates an exact
  per-run config at `state/<RUN_ID>-main/config.toml`.
