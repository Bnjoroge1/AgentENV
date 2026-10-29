# Managed Drive vs OverlayBD: Block I/O Benchmark

What a CI job or a developer sandbox actually waits on when its working set lives
on a raw managed drive instead of an OverlayBD (ublk) disk, measured inside the
same Firecracker guest on the same host.

The harness lives in [`benchmarks/managed-drive`](https://github.com/preloopdev/AgentENV-private/tree/main/benchmarks/managed-drive).
Its `README.md` is the interface contract (arms, workloads, record schema); this
page explains the design, states the results, and lists what they do not prove.

## Arms

| arm | what the guest writes to | host data path |
|---|---|---|
| `managed` | a managed drive (`POST /drives`, LUKS2, `filesystem: none`, 64 GiB) attached read-write | virtio-blk -> Firecracker -> dm-crypt (AES-XTS) -> dm-thin volume -> loop device -> sparse file on the host filesystem |
| `overlaybd` | an OverlayBD image drive (`source.image`) attached read-write, virtual size 64 GiB | virtio-blk -> Firecracker -> ublk -> `uvm-ublk-daemon` (userspace LSMT, `hybridLogStructured` upper) -> files on the host filesystem |
| `rootfs` | the sandbox root disk, an OverlayBD/ublk disk of the same size | same as `overlaybd` |
| `tmpfs` | RAM; the control arm that shows how much of each task is CPU rather than storage | none |
| `host-thin`, `host-crypt` | (host reference, no VM) a bare dm-thin volume and the same volume behind LUKS2 | dm-thin, dm-thin + dm-crypt |

`rootfs` matters because it is the disk every existing sandbox already uses:
a managed drive only pays off if it beats that, not just a scratch drive.

## Method

Every measurement runs in a **cell**: a fresh drive and a fresh sandbox, so each
workload starts on never-written space the way a CI job's drive does (a thin
volume allocates on first write, and the OverlayBD upper layer starts empty).
Each cell destroys its sandbox and its drive, and the run waits for the dm-thin
pool to quiesce before the next one starts.

* Guest: 4 vCPU, 8 GiB RAM, 64 GiB disks, the same base image for every arm, the
  same in-guest `mkfs.ext4` options and the same mount options. vCPU threads are
  not pinned (this build predates `firecracker.cpu_affinity`), so the host
  scheduler places them.
* Replicates: four fresh cells per arm per workload, with the arm order rotated
  so no arm always runs first (host state drifts: SSD garbage collection,
  temperature, page-cache residency).
* Cold reads are cold twice over: the guest drops its own caches and the host
  drops its page cache before every cold task.
* Host counters bracket every command: CPU seconds split into guest vCPU,
  Firecracker VMM, ublk daemon and the kernel remainder, plus NVMe bytes and IOPS
  from the physical device under the pool and the OverlayBD uppers.
* Nothing else runs on the host. Other CI jobs, and later the `bench.sh` gate
  itself, wait until CPU busy time is below the threshold; each cell records the
  background load it started under.

### Synthetic I/O

`fio` with `O_DIRECT`, `libaio`, one job, deterministic offsets: sequential
1 MiB reads/writes at queue depth 16, random 4 KiB reads/writes at queue depth 1
and 32, a 70/30 random mix at depth 16, a flush-per-write pattern
(`fdatasync=1`), and one `layout` job that writes the 8 GiB region before the
rest so reads never touch zeroed space. Raw-layer jobs run on the whole device
before the filesystem exists; filesystem-layer jobs run on an `ext4` file.

### Real-world pipelines

One pipeline per repository, each task measured separately on a cold or warm
cache as appropriate:

| task | what it stands for |
|---|---|
| `clone` | a CI checkout: pack transfer, index-pack, then writing the tree |
| `status-cold` / `status-warm` | `lstat` of every file, cold inode cache vs warm |
| `grep-cold` | reading every file in the tree (compiler/linter source reads) |
| `checkout` | switching to an older release: rewriting tens of thousands of files |
| `tar-create` | saving a workspace or dependency cache (cold read of the whole tree) |
| `rm-tree` | deleting it (unlink-heavy journal traffic) |
| `tar-extract` | restoring a cache or `node_modules`/`target/` (bulk create) |

Repositories are pinned by tag and commit in `repos.json`:

| repository | new | old | files (new) | tree (new) |
|---|---|---|---|---|
| linux | `v7.3` | `v6.18` | 96,080 | 1.53 GiB |
| kubernetes | `v1.37.1` | `v1.34.12` | 31,265 | 253 MiB |
| rust | `1.99.1` | `1.91.1` | 62,023 | 214 MiB |
| node | `v26.12.1` | `v24.22.1` | 52,287 | 675 MiB |

Both refs are fetched depth-1 into a bare mirror, so the guest clones from a
local mirror over `file://`: that removes GitHub's network variance but keeps
git's real work (pack hashing, object writes, checkout).

## Results

### The run

| | |
|---|---|
| run id | `drive-20261027` (results: `benchmarks/managed-drive/results/drive-20261027/`) |
| host | cpane, Intel i9-14900HX, 32 threads, 30 GiB RAM, one NVMe; kernel 7.0.0-38-generic |
| guest | 4 vCPU, 8 GiB RAM, 64 GiB disks, Firecracker 1.15.1-patch-v1, guest kernel 6.1.175 |
| replicates | 4 (rotated arm order), 80 guest cells + 8 host-reference cells, 1,732 ok records, 12 skipped (documented below), 0 failed |
| knob settings | `fio` 8 GiB region, 20 s profiles; LUKS KDF at the production default (`luks_iter_time_ms` unset, ~2 s Argon2id); OverlayBD upper `hybridLogStructured`; CPU governor pinned to `performance`, restored to `powersave` afterwards |
| external load | **the host was not idle: 30–35% CPU busy from another tenant's job** (median before each cell, up to 99% in bursts) |
| harness commits | run `32ffaba`, analysis `84d00fc` |

The background load is the single biggest caveat on this page. The arm order
rotated and every table below is a median over four replicates, and each cell
recorded the load it started under, but load-sensitive differences of 10–25%
cannot be separated from that noise. This is why many rows below say
"within noise": the report only calls a result decisive when the min/max ranges
of the two arms do not overlap.

### What it shows

**Managed wins where the drive is used as a hot write set.** Random 4 KiB writes,
the CI/cache workload a per-job drive exists for:

| profile | managed | overlaybd | rootfs | verdict |
|---|---|---|---|---|
| raw rand-write 4K qd1 | 7,930 IOPS | 1,590 | — | decisive, ~5x |
| raw rand-write 4K qd32 | 11,300 IOPS | 3,750 | — | decisive, ~3x |
| fs rand-write 4K qd1 (p99) | 277 µs | 13,300 µs | 12,400 µs | decisive, ~48x lower p99 |
| fs rand-write 4K qd32 | 14,700 IOPS | 2,600 | 5,620 | decisive, ~5.6x |

OverlayBD's write path pays for the log-structured upper: its p99.9 on
`fs rand-write qd1` is 31 ms against managed's 479 µs.

**Managed loses wherever a guest flush must be honoured.** With Firecracker's
default cache types, a writable managed drive is `Writeback` (guest flushes reach
the backing store) while an OverlayBD drive is `Unsafe` (they are dropped).
Every flush-heavy measurement lands there:

| measurement | managed | overlaybd | verdict |
|---|---|---|---|
| `sync-write-4k-qd1` flush latency | 3,530 µs | 148 µs | decisive |
| `sync-write-4k-qd1` throughput | 304–349 IOPS | 4,630–5,900 IOPS | decisive |
| metadata `create-fsync` (5,000 files, fsync each) | 132 ops/s | 2,860 ops/s | decisive, 22x |
| `linux` `checkout` then `sync` | 25.7 s | 0.89 s | decisive, 29x |
| `linux` `tar-extract` (96 k files) | 25.1 s | 4.71 s | decisive, 5.3x |

These are not the same operation: one arm persists, the other does not. The
numbers are what a job experiences with each disk as shipped, not a measure of
"who writes faster".

**Reads and sequential throughput: managed is slower, mostly within noise.**

| profile | managed | overlaybd | rootfs |
|---|---|---|---|
| raw seq read 1M qd16 | 2,950 MiB/s | 4,250 MiB/s | — |
| fs seq read 1M qd16 | 1,550 MiB/s | 2,710 MiB/s | 3,110 MiB/s |
| fs rand read 4K qd32 | 111,000 IOPS | 139,000 IOPS | 163,000 IOPS |
| metadata `stat` (warm) | 140,000 ops/s | 378,000 ops/s | 300,000 ops/s |

Ranges overlap on the fio rows, so only the direction is worth reading. `stat`
(no I/O in the timed phase) being 2.7x slower is the odd one out; the plausible
explanation is the writeback the previous phase left behind, not the read path.

**Whole pipelines: no arm wins.** Sum of per-task medians, seconds, lower is
better (median over four replicates; every arm completed every task):

| repository | managed | overlaybd | rootfs | tmpfs |
|---|---|---|---|---|
| linux (96 k files, 1.5 GiB) | 121 | **94.3** | 110 | 37.2 |
| kubernetes (31 k files, 253 MiB) | 27.2 | 24.0 | **22.3** | 5.9 |
| rust (62 k files, 214 MiB) | **29.2** | 32.4 | 43.2 | 9.5 |
| node (52 k files, 675 MiB) | 48.1 | **39.1** | 69.7 | 12.7 |

`tmpfs` is the floor: between 3.4x (rust) and 5x (node) of the best disk arm is
CPU, not storage. Pipeline totals are "within noise" everywhere except linux,
where managed is slower, driven by `tar-extract` and `clone` (`clone` 35.5 s vs
23.1 s, both carrying a 41 s vs 5.2 s post-clone `sync`).

### Cold-cache reads (addendum run `drive-20261027-cold`)

In the main run the read profiles read the region the layout job had just
written, so they were host-cache-warm for every arm. The addendum drops the guest
and host caches before each read profile — what a job that reads a workspace it
did not just write actually sees. Three arms, four replicates, `fio` cell only.

| profile | managed | overlaybd | rootfs | verdict |
|---|---|---|---|---|
| fs rand read 4K qd32 | **6,650 IOPS**, p50 4,780 µs | **47,800 IOPS**, p50 627 µs | 46,300 IOPS | decisive, 7.2x lower throughput, 7.6x higher p50 |
| fs rand read 4K qd1 | 4,660 IOPS | 5,150 IOPS | 5,200 IOPS | within noise |
| raw rand read 4K qd32 | 135,000 IOPS | 169,000 IOPS | — | within noise |
| fs seq read 1M qd16 | 1,840 MiB/s | 3,400 MiB/s | 2,790-3,790 MiB/s | within noise |

The qd32 row is the sharpest result in this whole exercise: a cold 4 KiB random
read on the managed drive costs 7x the IOPS and 7.6x the median latency of the
same read on OverlayBD, with per-replicate CVs under 7%. Mechanics: an uncached
read through dm-crypt -> dm-thin -> loop must resolve thin metadata that is
itself cold on the pool's metadata device, so one guest read can cost several
device reads; the ublk daemon answers from host-side file caches instead.

Caveat for this addendum specifically: external load was **not** balanced across
arms here (median 29.5% for managed vs 8.2% for overlaybd), but every managed
replicate landed in the same 6.5-7.5 k IOPS band regardless, so the gap is not a
load artefact.

Also decisive in the addendum: `mkfs` 15.4 s vs 1.03 s and `create-fsync`
151 ops/s vs 5,020 ops/s — the same two effects as the main run (formatting and
fsync through dm-crypt).

### Equal durability (addendum runs `drive-cache2-unsafe`, `drive-cache2-writeback`)

The published run compared the arms as they ship, which mixes speed and
durability: a writable managed drive runs Firecracker `Writeback` (guest flushes
reach the backing store) while an OverlayBD drive runs `Unsafe` (they are
dropped). These two addendum runs therefore used a temporary build on this
branch's history (commit `61065f5`, not merged) that forced one cache policy on
both arms, so the same arms could be compared at equal durability. Write
profiles only, 3 replicates, 2 GiB region.

| profile | managed | overlaybd | verdict |
|---|---|---|---|
| `sync-write-4k-qd1` flush latency, **both Writeback** | 3,580 µs | **159 µs** | 23x slower |
| `sync-write-4k-qd1` throughput, **both Writeback** | 278 IOPS | **6,140 IOPS** | 22x slower |
| raw `rand-write-4k-qd32`, both Writeback | 21,600 IOPS | **93,800 IOPS** | 4.3x slower |
| raw `seq-write-1m-qd16`, both Writeback | 882 MiB/s | **3,570 MiB/s** | 4x slower |
| raw `layout-seq-write-1m` (2 GiB, `end_fsync`), both Writeback | 29 MiB/s | **2,330 MiB/s** | 80x slower |
| `create-fsync` (5 k files), both Writeback | 103 ops/s | **3,070 ops/s** | 30x slower |
| raw `rand-write-4k-qd32`, **both Unsafe** | 114,000 IOPS | 195,000 IOPS | 1.7x slower |
| fs `rand-write-4k-qd32`, **both Unsafe** | **142,000 IOPS** | 38,900 IOPS | 3.6x faster |

This **reverses the published run's write conclusion**: the managed drive's
3–6x random-write advantage exists only while flushes are dropped. Told to
honour flushes, it pays a 3.6 ms barrier (dm-crypt -> dm-thin -> loop -> ext4
fsync) against OverlayBD's 159 µs (Firecracker flushes the ublk device, whose
target calls `image.sync()`), and loses 4–80x on every write profile.

Caveat: with a 2 GiB working set the non-flush write paths are page-cache
resident, so the `both Unsafe` rows describe cache throughput, not the device.
The `both Writeback` rows are flush-bound and therefore device-bound, which is
exactly the comparison the durability question needs. Growing the region back to
8 GiB (the published run's size) needs ~10 GiB of free host memory.

### ublk request batching (rejected)

The OverlayBD write-path p99 above is the most obvious thing to fix, so we tried
draining up to 16 ublk completions per queue-loop pass and merging contiguous
4 KiB writes into one image write. It was rejected.

The test was an interleaved A/B on cpane: a 2 GiB region, a 2 vCPU / 4 GiB guest,
3 replicates per side, alternating between the unmodified daemon and batch=16
with the timer stall fixed. Median write IOPS, new ÷ old: raw rand-write-4k-qd32
0.51x, fs rand-write-4k-qd32 0.64x, fs layout-seq-write-1m 0.30x, raw layout
0.86x. qd1 p50 was unchanged (22→25 µs on the filesystem, 27→25 µs on the raw
device) and fsync latency was unchanged.

The cause is architectural: one queue loop that serves a batch at a time loses
the 16-way concurrency the per-slot tasks already have. An earlier
timed-accumulation variant also added ~1.25 ms per request, because tokio sleep
rounds to the 1 ms timer and idle slots always look in flight.

Two runs that motivated the attempt did not measure the daemon: on a quiet host
the unmodified daemon already reaches 33–84k IOPS at qd32 with p99 0.3–0.75 ms,
and the qd32 collapse in earlier runs came from host contention. The long 1 MiB
layout-write tails (p99 1–13 s) track host iowait and NVMe writeback — the ublk
daemon uses ~1 s of CPU in every run and the host-only reference arms show the
same tails — so they measure the host disk (a consumer SSD with `/` at 95%), not
ublk.

### Cost of a drive

| step | managed | overlaybd | note |
|---|---|---|---|
| `drive-create` (thin volume + LUKS2 at production KDF) | 9.47 s (5.76–15.7) | — | n=20 cells |
| sandbox boot with the disk attached | 3.39 s | 1.30 s (rootfs 1.25 s) | includes `luksOpen` (~0.18 s measured separately) |
| `mkfs.ext4` in the guest (64 GiB, eager inode init) | 34 s (8.7–96.4) | 3.78 s | formatting through dm-crypt |
| `drive-delete` | 0.165 s | — | |
| host CPU per GiB of guest I/O (repo suite) | 302 CPU-s | 212 CPU-s | dm-crypt + dm-thin workers |
| host CPU per GiB (metadata microbenchmark) | 2,460 CPU-s | 222 CPU-s | small-file work is crypto-bound |
| NVMe write amplification (write-heavy tasks) | 1.09 | 0.64 | overlaybd writes less to the device than the guest writes (its upper absorbs them) |

### What this does and does not settle

Settled: a managed drive is materially better for random 4 KiB writes and their
tail latency, which is the shape of a per-job hot write set. It is materially
worse wherever durability is exercised (per-file `fsync`, journal commits,
`sync`) because it is the only arm that actually persists those flushes, and its
provisioning and formatting are ~10 s and ~30 s respectively.

Not settled, and worth measuring before a production decision:

* **A durability-matched comparison at the published run's region size.** The
  addendum forces one cache policy on both arms, but at 2 GiB; at 8 GiB the
  non-flush rows would describe the device instead of the page cache.
* **An idle host.** Every number here carries 30–35% external CPU load.
* **Concurrency.** One guest at a time; a fleet runs many against one ublk
  daemon and one thin pool, which is where a userspace block stack usually
  degrades first.
* **Larger-than-RAM write sets and sequential throughput** under a quiet host,
  where the writeback ceiling this run hit (30–70 MiB/s on both block arms)
  would be visible rather than confounded.

## Decision

**OverlayBD stays the backing disk for job workspaces; managed drives stay
opt-in.** The evidence behind it:

* cold reads: equal at the queue depth a single CI process produces, and
  OverlayBD is 7x better at qd32, which is what a parallel build reaches;
* writes at equal durability: OverlayBD is 4-80x faster;
* the only case where a managed drive wins is random writes with guest flushes
  dropped — a durability trade, not a speed one;
* cost: ~9.5 s to create a drive, ~34 s to format it in the guest, +2 s per boot,
  ~40% more host CPU per GiB, node-bound keys, and a second storage stack.

What this decision does **not** claim: that the OverlayBD write path is good. Its
p99 for a 4 KiB write at queue depth 1 was 13 ms (31 ms at p99.9) — that, not the
device class, is what makes installs and checkouts feel slow. Fixing it means
batching/coalescing in the ublk daemon, though simply draining a batch per loop
pass made things worse (see above); adding a block layer below the guest does
not address it.

Durability is implied by "OverlayBD as shipped": those drives run Firecracker's
`Unsafe` cache type, so guest flushes are dropped. That is acceptable for a
workspace (a crash loses unflushed writes, and the cache is rebuilt from CAS),
but it is a property to state rather than inherit by accident. The managed-drive
code stays available for the cases where a durable, per-tenant block device is
required, and is otherwise frozen.

## Reproducing

```bash
# once, on the host: the dependency tree and the three images
server --setup-only                     # AENV_DEPS_PATH, official release assets
benchmarks/managed-drive/scripts/stage-inputs.sh

# every run
benchmarks/managed-drive/bench.sh \
  --deps "$AENV_DEPS_PATH" --build-dir target/release \
  --data-dir ~/bench/data --run-id <id> --reps 4

# analysis, on the benchmark host while raw/ is still present
python3 benchmarks/managed-drive/report/report.py \
  benchmarks/managed-drive/results/<id>
```

`report.py` reads `raw/*.jsonl`, which is not committed. Run it on the benchmark
host, then commit `run.json`, `summary.json`, `summary.md` and `figures/` only.
