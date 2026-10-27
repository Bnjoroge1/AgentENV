# ComputeSDK Benchmark Comparison

> **Scope:** the measurements below are **historical and directional**. They
> were taken in September 2026 on `cpane` against the then-current
> `Bnjoroge/storage-design` branch with a mirrored driver; they are not a
> current performance guarantee for `main`. Re-run the harness in
> `benchmarks/` before quoting numbers.

TTI + DAX benchmark methodology against preloop on `cpane`, plus the published
`burst_tti` leaderboard from the upstream repo for context.

## Methodology

The ComputeSDK `tti.bench.ts` was mirrored (`~/aenv-bench/bench2.ts` on cpane)
against the e2b-compatible REST surface, not the upstream `bench run` CLI —
the runner requires platform credentials. Same metric: sandbox create through
first command (`node -v`) succeeding, destroy excluded. The stock e2b JS SDK
was unusable (its `process.Start` shape doesn't match envd 0.5.15), so the
driver used the `aenv` CLI for exec — adds ~40ms per call vs raw REST but is
dominated by VM-boot latency anyway.

Published comparators: `results/burst_tti/latest.json` (ComputeSDK master,
2026-09-25) — n=100 burst-concurrent sandboxes per provider against hosted
SaaS endpoints. Ours are n=8 sequential on `127.0.0.1:8000` — same op, lighter
shape, no network RTT. Treat as directional, not absolute.

## TTI (median, ms)

| Provider | med | p95 | Note |
|---|---|---|---|
| isorun | 44 | 49 | published |
| createos | 125 | 141 | published |
| **preloop** | **133** | 165 | this run |
| archil | 237 | 313 | published |
| arker | 254 | 267 | published |
| daytona | 341 | 497 | published |
| vercel | 453 | 569 | published |
| modal | 908 | 1043 | published |
| tensorlake | 1127 | 1197 | published |
| e2b | 1238 | 1569 | published |

**Takeaway:** top ~3 of ~30 published. ~10× faster than upstream e2b.

## SQLite filesystem I/O (tensorlake `sandbox-sqlite-bench`, lower is better)

Published comparators from `tensorlakeai/sandbox-sqlite-bench` + the tensorlake
README (2 vCPU / 4 GB, "default" WAL/small-dataset mode). preloop ran the same
`benchmark.py` on `cpane`.

| Provider | total | source |
|---|---|---|
| tensorlake | 2.45s | published |
| **preloop** | **2.65s** | this run (±0.10) |
| vercel | 3.00s | published |
| e2b | 3.92s | published |
| modal | 4.66s | published |
| daytona | 5.51s | published |

**Takeaway:** #2 behind tensorlake, ahead of vercel/e2b/modal/daytona.

This benchmark is CPU/WAL-bound, not block-bound — it does **not** surface the
overlaybd/ublk cost. preloop overlaybd and a raw `hostPath` disk both land at
~2.65s/2.73s (default), ~1.83s/1.79s (fsync), ~12.1s/12.0s (large): within
noise. The overlaybd penalty shows up on metadata-heavy small-file ops
(untar/copy/git clone are 3-11× slower on overlaybd), not on sqlite.

## DAX (real workload, med of 3 iters)

DAX = OpenCode cold build: clone → `bun install` → `bun turbo typecheck`.
`typecheck` is excluded — `bun turbo` rejects `turbo.json` under Bun 1.4 on
both variants (upstream script quirk, not a regression).

| Phase | OverlayBD rootfs | dm-thin `/work` | delta |
|---|---|---|---|
| clone | ~3.0s | ~2.7s | −9% |
| `bun install` | ~10.5s | ~9.3s | −12% |
| `bun_*` + prepare | ~8s | ~8s | wash |

Disk-bound phases favor dm-thin — OverlayBD pays per-write indirection through
ublk + the LSMT upper; dm-thin hits the block layer directly.

## VM-level snapshot/fork (per-iter, med of 3)

| Metric | OverlayBD | dm-thin `attachedDrives` |
|---|---|---|
| `snapshotCreate` | 146ms | 134ms |
| launch-from-snapshot | 42ms | 50ms |
| live `fork` | 103ms | 107ms |

## Issues surfaced by the run

1. **Snapshot launches auto-reattach raw `hostPath` drives.** A sandbox
   snapshotted with `/dev/mapper/aenv-*` mounted comes back up with the same
   LV attached — donor's disk, not a copy. For fork-isolated CI job disks this
   is wrong: two forks share one LV. Needs gating on explicit `attachedDrives`
   at launch (per `f2a7922`).
2. **`/work` mount fails on resume; `/mnt/work` works.** Guest mount helper
   doesn't `mkdir -p` the mountpoint before `mount(2)` on a snapshot restore —
   returns `Invalid argument`. Cold create is unaffected.
3. **Snapshot `name` collision returns 400.** Not an upsert — subsequent
   snapshot calls with the same name fail. Driver must generate unique aliases.
4. **No `DELETE` for snapshots.** Records accumulate; catalog and
   `managed-layers` can diverge on manual cleanup.

## Reproducing

On cpane:

```bash
cd ~/aenv-bench
E2B_API_KEY=<key> timeout 400 ~/.bun/bin/bun bench2.ts \
    tti cold 8             # create + node -v, destroy
    tti snap 8             # launch from snapshot
    tti snap-thin 8        # snapshot + dm-thin /mnt/work
    dax overlaybd 3        # OpenCode cold build on /tmp
    dax thin 3             # same on dm-thin /mnt/work
    snapfork overlaybd 3   # snapshot → launch → verify seed
    snapfork thin 3        # same with attachedDrives
```
