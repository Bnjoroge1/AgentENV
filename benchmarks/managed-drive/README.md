# Managed drive vs OverlayBD block-I/O benchmark

Measures what a CI job or developer sandbox waits on when its working set lives on
a managed drive instead of an OverlayBD (ublk) disk.

| arm | what the guest sees | host data path |
|---|---|---|
| `managed` | a managed drive (`POST /drives`, `filesystem: none`, LUKS2) attached read-write | virtio-blk -> Firecracker -> dm-crypt (LUKS2, aes-xts) -> dm-thin -> loop -> sparse file on the host fs |
| `overlaybd` | an OverlayBD image drive (`source.image`) attached read-write, virtual size 64 GiB | virtio-blk -> Firecracker -> ublk -> `uvm-ublk-daemon` (userspace LSMT, `hybridLogStructured` upper) -> files on the host fs |
| `rootfs` | the sandbox root disk (itself OverlayBD/ublk), virtual size 64 GiB (the converted image's size; an OverlayBD rootfs cannot be shrunk) | same as `overlaybd` |
| `tmpfs` | RAM (control only; shows the CPU floor of each task) | none |

All arms get the same guest (4 vCPU, 8 GiB RAM; vCPU threads are not pinned, the
host scheduler places them), the same
in-guest `mkfs.ext4` options, and the same mount options (`noatime,nodiratime`).
The workloads are identical; only the target directory (`/bench`) moves.

The structure follows
[starslingdev/hpc-sandbox-benchmarks](https://github.com/starslingdev/hpc-sandbox-benchmarks):
every arm does equivalent work on a pinned spec, synthetic I/O (fio, `O_DIRECT`,
libaio) is reported separately from real-world pipelines (one per repository),
every number is traceable to raw samples, within-guest passes and between-guest
replicates are tracked separately, and failed or skipped measurements stay
visible instead of being dropped.

## Layout

```text
benchmarks/managed-drive/
  README.md                 this file (design + interface contract)
  repos.json                pinned repositories (tags + peeled commits)
  bench.sh                  host entry point (starts the privileged harness container)
  docker/                   Dockerfile.base  Dockerfile.mirrors  Dockerfile.scratch  fetch-mirrors.sh
  scripts/                  stage-inputs.sh  run.sh  lib.sh  host-metrics.sh
  guest/bench-guest.sh      runs inside the sandbox
  report/report.py          aggregates results/<run-id>/ into summary.md/json + figures
  results/<run-id>/         committed summaries only: run.json, summary.json, summary.md, figures/
```

## Cells

A **cell** is one fresh drive plus one fresh sandbox running one workload, so
every workload starts on never-written space like a CI job's drive does. Per
replicate and arm the cells are:

| cell | workload |
|---|---|
| `fio` | raw-layer fio (`managed`/`overlaybd` only), `mkfs-mount`, meta phases, fs-layer fio |
| `linux`, `kubernetes`, `rust`, `node` | the repo pipeline for that repository |
| `hostref` | host reference, no VM: the raw fio profiles against a bare dm-thin volume (`host-thin`) and the same volume behind LUKS2 (`host-crypt`) on the private pool, once per replicate |

The arm order rotates per replicate. A replicate runs every cell of an arm back
to back, then the next arm. Before every cell the host's background CPU busy
share is sampled and recorded, so a contaminated measurement is visible next to
its numbers.

## Inputs (`scripts/stage-inputs.sh`)

Host-side, once. Output under `$BENCH_DATA` (default `$HOME/bench/data`):

* `oci/base.tar`, `oci/mirrors.tar`, `oci/scratch.tar`: `docker save` archives of
  three images, imported into the harness registry as `bench/base:1`,
  `bench/mirrors:1`, `bench/scratch:1`.
  * `base`: `ubuntu:24.04` + `fio git python3 jq e2fsprogs util-linux procps tar time zstd ca-certificates`.
    This is the guest root filesystem.
  * `mirrors`: data only. `/mirrors/<name>.git` is a bare repository per entry
    in `repos.json` holding exactly two depth-1 refs, `refs/tags/bench-new` and
    `refs/tags/bench-old`, each verified against the pinned peeled commit.
  * `scratch`: a few-KiB image used as the lower layer of the writable
    OverlayBD extra drive.
* `inputs.json`: provenance (image ids, tool versions, per-repo file counts,
  working-tree bytes, mirror bytes).

## Guest interface (`guest/bench-guest.sh`)

`bash /opt/bench/bench-guest.sh <command> [args]`. Runs as root. The script,
`repos.json`, and nothing else are uploaded to `/opt/bench/` at sandbox start.
Every command prints diagnostics to stderr and **exactly one JSON object as the
last line of stdout**. A failed measurement prints `"status":"failed"` with a
`"reason"` and exits non-zero; it never prints partial numbers as `ok`.

State persists in `/opt/bench/state.env` (`BENCH_ARM`, `BENCH_DEV`,
`BENCH_DEV_NAME`, `BENCH_ROOT`, `BENCH_RAM`). Environment overrides (defaults):
`BENCH_ROOT=/bench`, `BENCH_RAM=/mnt/ram`, `BENCH_MIRRORS_DIR=/mnt/mirrors`,
`BENCH_FIO_SIZE=8G`, `BENCH_FIO_RUNTIME=20`, `BENCH_FIO_RAMP=3`,
`BENCH_META_FILES=50000`, `BENCH_META_DIRS=500`.

| command | purpose |
|---|---|
| `info` | kernel, cpu model, vcpus, memory, fio/git/python/e2fsprogs versions |
| `find-dev <arm>` | resolve the target block device for `managed` (the only unmounted, non-root disk of `$BENCH_DISK_GIB` GiB, default 64), `overlaybd` (the disk mounted at `/mnt/bench-ovl`, else the single non-root non-mirror disk of that size), `rootfs` (the disk holding `/`; no raw layer), `tmpfs` (none); `BENCH_DEV=/dev/x` overrides; persist to `state.env`; reports a `disks` array (lsblk) for diagnosis |
| `mount-mirrors` | mount the read-only mirrors disk at `$BENCH_MIRRORS_DIR` unless it is already mounted there |
| `mkfs-mount` | `managed`/`overlaybd`: unmount, `mkfs.ext4 -F -q -m 0 -E lazy_itable_init=0,lazy_journal_init=0,nodiscard`, mount at `/bench` with `noatime,nodiratime`. `rootfs`: `mkdir /bench` and remount `/` `noatime,nodiratime`. `tmpfs`: mount tmpfs at `/bench`. Always mounts a 5 GiB tmpfs at `$BENCH_RAM`. Reports `mkfs_s` |
| `dropcaches` | `sync; echo 3 > /proc/sys/vm/drop_caches`; reports `sync_s` |
| `mirror <repo>` | copy `$BENCH_MIRRORS_DIR/<repo>.git` to `$BENCH_RAM/mirror/`, verify both pinned commits against `/opt/bench/repos.json` |
| `fetch-old <repo>` | `git -C /bench/<repo> fetch --depth 1 <mirror> refs/tags/bench-old:refs/tags/bench-old` |
| `drop-mirror <repo>` / `cleanup <repo>` | remove the RAM mirror / the `/bench/<repo>` tree (untimed setup) |
| `repo <task> <repo>` | timed pipeline task (below) |
| `fio <layer> <profile>` | one fio job; `layer` is `raw` (`$BENCH_DEV`, managed/overlaybd only) or `fs` (`/bench/fio.dat`) |
| `meta <phase>` | small-file metadata microbenchmark phase |

### Repo pipeline tasks, in order

Each repository runs the same pipeline. Cold tasks are preceded by the
orchestrator's `dropcaches` (guest) and a host page-cache drop; the task itself
does not drop caches.

| task | command | note |
|---|---|---|
| `clone` | `git clone --depth 1 --no-tags --single-branch --branch bench-new file://$BENCH_RAM/mirror/<repo>.git /bench/<repo>` | CI checkout; includes pack transfer, index-pack, checkout. `sync_s` reported after |
| `status-cold` | `git -C /bench/<repo> status --porcelain` after cache drop | `lstat` of every file with a cold inode cache |
| `status-warm` | the same, immediately again | CPU/page-cache floor |
| `grep-cold` | `grep -rIlsF --exclude-dir=.git -e <token-that-does-not-occur> /bench/<repo>` after cache drop | reads every file; exit 1 (no match) is success |
| `checkout` | `git -C /bench/<repo> checkout -q --detach bench-old` | branch switch rewriting tens of thousands of files. `sync_s` after |
| `tar-create` | `tar -cf $BENCH_RAM/out/<repo>.tar -C /bench <repo>` after cache drop | cold sequential + metadata read of the whole tree |
| `rm-tree` | `rm -rf /bench/<repo>` | unlink-heavy. `sync_s` after |
| `tar-extract` | `tar -xf $BENCH_RAM/out/<repo>.tar -C /bench` | bulk create (cache/workspace restore). `sync_s` after |

The pipeline value of an arm is the sum of its per-task medians (as in the
reference benchmark); an arm that did not finish every task is listed
separately, never charted as a short pipeline.

### fio profiles

Common: `--ioengine=libaio --direct=1 --numjobs=1 --time_based
--runtime=$BENCH_FIO_RUNTIME --ramp_time=$BENCH_FIO_RAMP
--output-format=json --percentile_list=50:90:99:99.9:99.99` (percentiles are
completion latency). Offsets are deterministic (`randrepeat=1`) so every arm sees
the same sequence.

| profile | job |
|---|---|
| `layout-seq-write-1m` | `--rw=write --bs=1M --iodepth=16 --size=$BENCH_FIO_SIZE --end_fsync=1`, **not** time based: first write of fresh space |
| `seq-read-1m-qd16` | `--rw=read --bs=1M --iodepth=16` |
| `seq-write-1m-qd16` | `--rw=write --bs=1M --iodepth=16` (overwrite) |
| `rand-read-4k-qd1` / `rand-read-4k-qd32` | `--rw=randread --bs=4k` |
| `rand-write-4k-qd1` / `rand-write-4k-qd32` | `--rw=randwrite --bs=4k` |
| `rand-rw-4k-qd16` | `--rw=randrw --rwmixread=70 --bs=4k --iodepth=16` |
| `sync-write-4k-qd1` | `--rw=randwrite --bs=4k --iodepth=1 --direct=0 --fdatasync=1` (a commit-per-write pattern; exposes the flush path) |

All profiles except `layout-seq-write-1m` run over the region the layout job
wrote, so reads never hit unwritten (thin-zero) space. The raw layer works on
the region `[dev_bytes - size - 1 GiB, dev_bytes - 1 GiB)` (aligned down to
1 MiB) so the ext4 file laid out afterwards still lands on never-written space.
Order: raw layer first (fresh device), then `mkfs-mount`, then the fs layer.

### meta phases

`create` (`$BENCH_META_FILES` files of 4 KiB across `$BENCH_META_DIRS`
directories, no fsync), `stat`, `read-cold` (after the orchestrator's cache
drops), `unlink`, `create-fsync` (5000 files, `fsync` per file). Reported as
operations per second.

## Result record (one JSON object per line, `results/<run-id>/raw/<arm>-r<rep>-<cell>.jsonl`)

The orchestrator wraps every guest object:

```json
{
  "run_id": "…", "arm": "managed", "rep": 1, "cell": "linux", "order": 2,
  "suite": "fio|repo|meta|lifecycle|setup",
  "layer": "raw|fs", "profile": "rand-write-4k-qd32",
  "task": "clone", "repo": "linux",
  "status": "ok|failed|skipped", "reason": "",
  "ts_start": 1790000000.1, "ts_end": 1790000012.4,
  "wall_s": 12.3, "sync_s": 1.2, "user_s": 30.1, "sys_s": 8.2, "maxrss_kb": 123456,
  "dev":  {"name":"vdc","read_bytes":0,"write_bytes":0,"read_ios":0,"write_ios":0},
  "fio":  {"read": null, "write": {"iops":0,"bw_bytes":0,"io_bytes":0,
           "clat_ns":{"mean":0,"p50":0,"p90":0,"p99":0,"p99.9":0,"p99.99":0}},
           "cpu":{"usr":0.0,"sys":0.0}},
  "ops": {"count":0,"per_s":0.0},
  "host": {"wall_s":12.3,"cpu_busy_s":0.0,"cpu_iowait_s":0.0,"fc_vcpu_s":0.0,
           "fc_other_s":0.0,"ublk_s":0.0,"cpu_mhz":2100,
           "nvme_read_bytes":0,"nvme_write_bytes":0,"nvme_ios":0}
}
```

Fields that do not apply are absent or `null`. `suite: lifecycle` records carry
`task` in `drive-create`, `sandbox-boot`, `mkfs`, `sandbox-delete`,
`drive-delete` and `wall_s` only. A `suite: setup, task: background-cpu` record
carries `host.cpu_busy_pct`: the host's CPU busy share in the five seconds
before that cell's own processes started.

`results/<run-id>/run.json` holds host kernel, CPU model, governor (and the
governor the run restored on exit), git commit, harness config, image digests,
pinned repos, and start/end times.
`results/<run-id>/raw/<arm>-r<rep>-fio/fio/<layer>-<profile>.json` keeps every
full fio output. Only the summaries (`run.json`, `summary.json`, `summary.md`)
and `figures/` are committed; `raw/`, `logs/` and `warmup/` stay on the
benchmark host, so `report.py` has to be run there before the summaries are
copied into the repository.

## Reading the numbers

* Replicates are fresh sandboxes. The arm order rotates per replicate so slow
  drift on the host (SSD state, thermal) does not always land on the same arm.
* Medians across replicates; min/max shown. A difference is called a win only
  when the ranges do not overlap and the medians differ by more than 10%; with
  fewer than three samples, or overlapping ranges, the tables say
  "within noise" / "n too small" instead.
* `sync_s` is reported next to `wall_s` and never folded into it: the
  OverlayBD drives run Firecracker with its default (`Unsafe`) cache type, so a
  guest flush is not a durability barrier there, while writable managed drives
  use `Writeback` and every guest flush reaches the backing store. Flush-heavy
  workloads therefore compare a durability barrier against no barrier; the
  `sync_s` columns and `sync-write-4k-qd1` exist to make that visible instead of
  hiding it.
* The CPU governor is pinned to `performance` for the run (restored on exit) and
  the mean frequency is sampled at the end of every command: this CPU otherwise
  moves between about 0.8 and 5.6 GHz with load and temperature.
* The host counters only add up to an attribution when the host is otherwise
  idle; `host.cpu_busy_pct` per cell says whether it was.

## Running

```bash
benchmarks/managed-drive/bench.sh --deps DIR --build-dir DIR \
  [--data-dir DIR] [--results DIR] [--run-id ID] [--arms "a b"] [--cells "a b"] \
  [--reps N] [--upper-mode M] [--smoke]
```

Environment knobs that matter for a published run: `BENCH_CPU_GOVERNOR=performance`,
`BENCH_IDLE_WAIT_S` / `BENCH_IDLE_MAX_PCT` (how long to wait for a quiet host and
what counts as quiet), `BENCH_REP_START` (append more replicates to one run id),
`BENCH_DISK_MB`, `BENCH_FIO_SIZE` / `BENCH_FIO_RUNTIME`, `BENCH_META_FILES`,
`BENCH_FIO_COLD_READS=1` (drop the guest and host caches before every read
profile; without it read profiles are host-cache-warm for every arm, since they
read the region the layout job just wrote).

Only the summaries are committed (see "Result record"); `raw/` stays on the
benchmark host.

Published runs and their analysis live in
`docs/src/internals/managed-drive-benchmark.md`.
