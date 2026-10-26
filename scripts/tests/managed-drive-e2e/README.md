# Managed-drive real E2E harness

Standalone, containerized black-box harness for the managed encrypted-drive
feature. The default run restores the configured existing AgentENV snapshot from
R2, then creates real child sandboxes with a new managed encrypted drive bound
atomically at restore time. It uses the real HTTP API, Firecracker, dm-thin,
LUKS2, and guest mounts; it does not build the product or use mocks.

The R2 path never cold-boots Ubuntu, captures or publishes a template, or writes
to the production snapshot repository. A missing golden or matching runtime
dependency fails closed rather than falling back to a cold image.

## Host prerequisites (cpane)

- Docker with `aenv-drive-e2e:20261023` built from `docker/Dockerfile`.
- A private build target containing `server`, `aenv`, and `uvm-ublk-daemon`.
- Read-only mounts for `/var/lib/aenv/config/config.toml`,
  `/home/bnjoroge/.config/preloop-aenv/engine.env`, and
  `/var/lib/aenv/deps`. The node config supplies R2 credentials; `engine.env`
  supplies the configured snapshot alias.
- Matching runtime files under `/var/lib/aenv/deps`:
  Firecracker `1.16.1-preloop1`, tools drive `0.1.0`, and the kernel configured
  by the active node. The snapshot record's kernel identity is unknown; see
  [resolved metadata](#resolved-r2-golden-and-lazy-cache).
- Devices: `/dev/kvm`, `/dev/mapper/control`, `/dev/loop-control`,
  `/dev/net/tun`, `/dev/ublk-control`.
- At least 40 GiB free under this directory and 6 GiB `MemAvailable`.
- Docker bridge egress to the configured R2 endpoint. No host service is
  restarted or changed, no ports are published, and test API traffic remains
  on loopback inside the container.

### Cold-image path (explicit non-R2 case only)

The legacy cold-image matrix is not used by the default run. Only an explicitly
requested non-R2 case may prepare the Ubuntu seed:

```bash
cd /home/bnjoroge/incr/DriveE2E
DRIVE_E2E_BUILD_DIR=/path/to/private/build/debug ./scripts/host-prepare.sh
```

This extracts the static registry binary, saves `ubuntu:24.04`, and verifies
the old cold-path dependencies. It does not start anything.

### Run the existing R2 golden

```bash
cd /home/bnjoroge/incr/DriveE2E
RUN_ID=$(date -u +%Y%m%dT%H%M%SZ)-$$
docker run --rm --init --name "drive-e2e-$RUN_ID" \
  --network bridge --privileged \
  --device /dev/kvm --device /dev/mapper/control --device /dev/loop-control \
  --device /dev/net/tun --device /dev/ublk-control \
  --mount type=bind,src=/home/bnjoroge/incr/DriveE2E,dst=/e2e \
  --mount type=bind,src=/home/bnjoroge/incr/DriveE2E/build-target/debug,dst=/build,readonly \
  --mount type=bind,src=/var/lib/aenv/config/config.toml,dst=/run/host-aenv/config.toml,readonly \
  --mount type=bind,src=/home/bnjoroge/.config/preloop-aenv/engine.env,dst=/run/host-aenv/engine.env,readonly \
  --mount type=bind,src=/var/lib/aenv/deps,dst=/node-deps,readonly \
  --env RUN_ID="$RUN_ID" \
  --env DRIVE_E2E_SERVER_BIN=/build/server \
  --env DRIVE_E2E_AENV_BIN=/build/aenv \
  --env DRIVE_E2E_UBLK_DAEMON=/build/uvm-ublk-daemon \
  --env DRIVE_E2E_NODE_CONFIG=/run/host-aenv/config.toml \
  --env DRIVE_E2E_PRELOOP_ENGINE_ENV=/run/host-aenv/engine.env \
  --env DRIVE_E2E_DEPS=/node-deps \
  --env DRIVE_E2E_STATE_ROOT=/e2e-state \
  --env DRIVE_E2E_EVIDENCE_ROOT=/e2e-evidence \
  --mount type=bind,src=/home/bnjoroge/incr/DriveE2E/state/run,dst=/e2e-state \
  --mount type=bind,src=/home/bnjoroge/incr/DriveE2E/evidence,dst=/e2e-evidence \
  aenv-drive-e2e:20261023 \
  /e2e/scripts/run.sh
```

`run.sh` defaults to the R2 golden runner, which resolves metadata using
read-only GET/HEAD requests, writes a private per-run config, starts an
isolated server and pool, and runs only `s12_r2_golden_disk.sh`. Its private
config copies only the node's OSS endpoint/bucket and credentials; it does not
copy the production API key, node identity, scheduler, or custom-extension
settings. The node config, engine settings, and runtime dependencies remain
read-only mounts. `--network bridge` permits R2 reads and lazy block fetches;
the API stays on `127.0.0.1` and Docker publishes no ports.

The explicit non-R2 cold matrix requires both:

```bash
DRIVE_E2E_BOOT_MODE=cold DRIVE_E2E_NON_R2_CASE=1 ./scripts/run.sh
```

`--privileged` and the listed device mappings are required for dm-thin, LUKS2,
KVM, TAP, and ublk.

### CI

`.github/workflows/drive-tests.yml` runs the cold-image matrix on the preloop
runner. `make test-drive-e2e` is the same entrypoint locally:

```bash
DRIVE_E2E_DEPS=/path/to/aenv/deps make test-drive-e2e
```

It builds `server`, `aenv`, and `uvm-ublk-daemon` (debug) unless
`DRIVE_E2E_BUILD_DIR` already points at a directory holding them; the workflow
stages the three binaries and deletes the ~12 GiB cargo tree so the harness has
the room it needs. It then builds the harness image, seeds the loopback registry
from `ubuntu:24.04`, and runs the matrix in the same privileged container
documented above. The R2-golden profile is never used in CI: the runner has no
repository credentials.

The container shares the host PID namespace (`--pid=host`). On kernels older
than 7.0 the ublk driver accepts `START_DEV` only when the daemon's `getpid()`
equals the init-namespace tgid it recorded at `open(/dev/ublkcN)`; in a private
PID namespace the call fails with `EINVAL` before the first guest boots. The
harness only signals processes whose command line contains its own state
directory, so sharing the namespace does not expose unrelated host processes.

Only one harness may run per host at a time. The engine's
`aenv-drive-ledger` mapping has a single global name, so a second concurrent
run fails closed with "existing drive ledger mapping does not belong to the
configured pool". Startup and cleanup remove mappings whose pool no longer
exists, so a crashed run does not poison the next one.

#### Focused runs

The full cold matrix takes about 30 minutes (the two exhaustion profiles
dominate). To iterate on one scenario, pass these through
`make test-drive-e2e` or `scripts/ci-run.sh`:

| Variable | Effect |
|---|---|
| `DRIVE_E2E_ONLY=s03,s09` | Run only scenarios whose name starts with one of the comma- or space-separated prefixes. Setup and teardown still run. A filter that matches no scenario exits 78 instead of reporting a green empty run. |
| `DRIVE_E2E_TRACE=s09` | Run the matching scenario under `bash -x`; the trace lands in its `logs/<scenario>.stdout.log`. |
| `DRIVE_E2E_MIN_FREE_GIB=10` | Free-space preflight gate (default 20). |

Example: `DRIVE_E2E_ONLY=s03 DRIVE_E2E_TRACE=s03 make test-drive-e2e`.

## What runs

The default path starts one isolated server on loopback `127.0.0.1:18080` and
one private dm-thin pool. It restores child sandboxes from the same immutable
R2 snapshot and sends `attachedDrives` in each initial sandbox request, so the
managed drive is bound before the guest's first resume. This is not a live
guest hotplug or a source-sandbox capture.

| Script | Coverage |
|---|---|
| `scripts/golden-e2e.sh` | R2-only setup, restore, and isolated cleanup; no registry seeding or template bootstrap |
| `scenarios/s12_r2_golden_disk.sh` | Real golden restores with new encrypted managed drives and drive lifecycle/isolation checks |

Cold-image scenarios remain available only through the explicit non-R2 command
above. The R2 path does not import an Ubuntu image or run the cold matrix.

## Evidence and cleanup

Each run writes evidence under `evidence/<RUN_ID>/`:

```
preflight.txt
r2-golden.json              sanitized golden metadata and R2 HEAD sizes
r2-cache-bytes.tsv          allocated/apparent cache sizes; R2 transfer is UNKNOWN
scenarios/<name>/guest/drive-capacity.tsv guest sectors vs dm-crypt payload bytes
scenarios/s12_r2_golden_disk/
logs/                       isolated server/scenario logs
ownership.jsonl             generated resources for this run
```

The copied credential fragment and complete generated server config remain in
`state/<RUN_ID>-main/` with mode `0600`; neither is copied to evidence or
printed. Set `DRIVE_E2E_STATE_ROOT` and `DRIVE_E2E_EVIDENCE_ROOT` to host-mounted
directories (as in the command above) so they stay outside the checkout.

Every generated sandbox, drive, loop device, dm device, and process is recorded
in `state/<RUN_ID>-<profile>/ownership.jsonl`. `cleanup.sh` removes only those
records plus the private pool and processes owned by this run. It never touches
the production R2 repository, `aenv-thinpool`, another run's resources, or the
live aenv/preloop services. Cleanup is idempotent and retains state only when
`DRIVE_E2E_KEEP_STATE=1`.

## Resolved R2 golden and cache audit

The read-only `PRELOOP_RUNNER_BASE_IMAGE` setting is
`agentenv-snapshot:preloop-x86-github24-6-18-0-preloop2-20261019T0130Z`.
The actual snapshot alias is
`preloop-x86-github24-6-18-0-preloop2-20261019T0130Z`; its R2 alias record
resolves to snapshot ID `01a1518e-1b4b-72f2-9602-2bef67658e66`. The record is a
committed KVM snapshot (`source=Sandbox`, 4 CPUs, 16,384 MiB memory). The
Firecracker manifest reports 80 GiB rootfs virtual size and 16 GiB memory
virtual size.

Snapshot metadata records Firecracker `1.16.1-preloop1`, envd `0.5.15`, and
tools drive `0.1.0`. It records `kernel_version=unknown`,
`kernel_deps_version=""`, and `kernel_image_digest=""`; therefore the golden's
kernel identity is **unknown**. The active node config separately selects
`/var/lib/aenv/deps/kernel/6.18.0-preloop2/vmlinux.bin`; this is the node's
configured kernel path, not evidence of the snapshot's kernel identity.

Verified matching local runtime files on cpane:

- `/var/lib/aenv/deps/firecracker/1.16.1-preloop1/firecracker` — 6,731,400 B.
- `/var/lib/aenv/deps/tools/0.1.0/tools.ext4` — 17,825,792 B.
- `/var/lib/aenv/deps/kernel/6.18.0-preloop2/vmlinux.bin` — 67,694,512 B
  (active node config only; snapshot identity remains unknown).
- `/var/lib/aenv/deps/overlaybd/bin/overlaybd-create` — 9,060,536 B.

Read-only R2 metadata sizes observed during preparation: alias 38 B, record
15,707 B, manifest 216 B, and `vm_state.bin` HEAD 72,664 B. The four memory
layer objects have HEAD sizes 648,177,466 B, 3,356,158 B, 167,261,995 B, and
197,984,722 B (1,016,780,341 B total). The rootfs has 23 layer references;
its two managed R2 objects total 43,306,029 B, and its 21 external refs point
to the same configured R2 bucket. These are object sizes, not bytes fetched by
a boot. The prepared evidence lists the exact IDs and HEAD sizes without
logging credentials or external object URLs.

The isolated config caps the R2 artifact cache at 4 GiB and each OverlayBD
remote-block cache at 2 GiB, and disables memory-snapshot background downloads.
These settings do not alone prove transfer laziness. `r2-cache-bytes.tsv`
resolves cache paths from the generated TOML and OverlayBD global configs and
records allocated and apparent bytes before/after restores. Its `transfer_bytes`
field remains `UNKNOWN` without R2 request accounting; apparent sparse-file size
is not transferred data. `config/e2e.toml` remains a reference sample; the
runner generates a private per-run `config.toml`.
