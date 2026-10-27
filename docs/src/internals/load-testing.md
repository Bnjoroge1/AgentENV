# Load & Chaos Testing Plan

> **Scope:** this page records a plan and the measurements taken while developing
> it on the `Bnjoroge/storage-design` branch (September 2026) on one host
> (`cpane`, 32 vCPU). The numbers are **historical and directional**: they
> motivated the store and server changes and reproduce with the harness in
> `benchmarks/`, but they are not a current performance guarantee for `main`.
> The mock backend is a load/chaos tool, not a production backend, and requires
> `AGENTENV_ALLOW_MOCK_BACKEND=1` in addition to `--backend mock`.

Goal: exercise AgentENV's full API surface under sustained concurrency —
**10,000 in-flight sandbox operations** — and injected faults, on the
`MockBackendFactory`/`MockSandboxBackend` layer, without needing real
Firecracker VMs. The mock layer turns a cloud-scale chaos run into a CI job:
the orchestrator, scheduler, and REST surface carry the full 10k load while
per-sandbox cost is in-memory, not a VM.

> Chaos ≠ coverage. The plan below enumerates every fault class that real
> deployments see, mapped onto the existing `MockAction`/`MockOperation`
> surface, plus the measured benchmark results from the ComputeSDK comparison
> run (see [`computesdk-benchmarks.md`](./computesdk-benchmarks.md)).

## 1. Harness

Two layers, both live in-repo:

| Layer | Purpose |
|---|---|
| **Stochastic policy wrapper** | Wrap `MockBehavior` with a per-call fault policy instead of the current FIFO `VecDeque`. Each `MockOperation` draws its `MockAction` from a weighted distribution on every call (e.g. `Start`: `Succeed` 85%, `SucceedAfter(80ms)` 10%, `Fail` 4%, `FailAfter(2s)` 1%), instead of popping a fixed script. Deterministic per-run via a seedable RNG so failures reproduce. |
| **Driver** | A load generator hitting `POST /sandboxes`, `POST /sandboxes/{id}/snapshots`, `POST /sandboxes/{id}/fork`, `POST /sandboxes/{id}/exec`, pause/resume, kill, `GET /sandboxes`, `POST /volumes`, `POST /templates` — randomized interleaving, configurable concurrency and duration, measures latency per op + end-to-end throughput, and asserts invariants on completion. |

The existing primitives are already correct for this: `MockAction::{Succeed,
SucceedAfter, Fail, FailAfter, FailTerminal}` cover latency, soft-failure,
and hang-then-fail; `MockOperation` covers every lifecycle hook including
`BuildFromSnapshot`, `Fork`, `ForkChild`, `Pause`, `Resume`, `Stop`,
`SnapshotVolumes`, `ThawVolumes`, `UpdateNetwork`. What is missing is the
*stochastic* driver and the *per-call* sampling — the current queue is
scripted and per-sandbox. Add `MockChaosPolicy` that the `MockBehavior` pulls
through when no scripted action is queued.

## 2. Load shapes

Run each shape against every fault class in §3 (cartesian product, plus a
"kitchen-sink" run that randomizes all shapes and faults).

| **Steady state** | fixed concurrency C=10_000, fixed op mix, T=60s | Baseline throughput/latency; tail latencies under constant pressure |
| **Burst** | 10_000 creates in parallel, settle, repeat ×N | Cold-start admission, resource accounting, template-cache thundering herd, accept-loop starvation |
| **Ramp** | C: 1 → 1k → 10k → 1 over T | Back-pressure, linear scalability, graceful load shedding, where the knee is |
| **Soak** | C=10k, T=30min+ | Leaks: `PausedSandboxState`, `CapturedSandboxSnapshot`s, volume reservations, fd growth, per-sandbox record memory |
| **Sawtooth** | 10k ↔ 100, alternating | Cooldown: pool drain, in-flight cleanup between bursts |
| **Hot key** | all 10k ops on one template/one snapshot | Contention on a single `templateID` / snapshot record; snapshot-read vs -write locking at scale |
| **Cold key** | 10k ops each on a fresh template | Build path dominates; template-cache miss rate; dedup stampede |
| **Scale-out fork** | one donor, 10k forks | Per-fork `attachedDrives` allocation under fan-out; LV allocator throughput |
| **Churn** | sustained 10k creates+destroys, no reuse | State accumulation rate; whether the catalog keeps up or backs up |

At 10k the driver is the bottleneck by default — needs its own machinery:
- **fd budget**: 10k concurrent HTTP conns need ≥ 40k fds (conn + TLS + epoll
  overhead); driver must `ulimit -n 1048576` or shard across N driver processes.
- **Accept loop**: the server-side listener must not starve; measure
  `TCP syn backlog` overflow + `accept4` latency under 10k SYNs in one tick.
- **Heartbeat storm**: 10k live sandboxes each polling ready/exec — the mock
  must not serialize on a single lock; check for O(n) scans per op in the
  orchestrator.
- **Per-sandbox memory**: at 10k records, a 1KiB `SandboxRecord` is 10MB —
  fine; a 100KiB `SandboxRecord` is 1GB — leak. Assert resident memory stays
  flat vs live-count, not vs total-created.
- **Sweep to the knee**: run 1k → 2k → 5k → 10k → 20k → 50k and find where
  latency/error-rate breaks. The knee *is* the number that matters.

## 3. Fault classes to inject

Injected via `MockChaosPolicy` at the `MockOperation` level, plus a few
host-level faults that don't go through the mock (listed last). At 10k
concurrency the policy is what decides whether a run is interesting: a 1%
per-op failure rate is ~100 failures across 10k ops — enough to exercise
every error path and leak every lazy cleanup that only triggers on failure.

### 3.1 Latency
- `SucceedAfter`: normally-distributed delay per op. `WaitForReady` is the highest-value target (slow envd → ready probe). Sweep {0, 10, 50, 100, 500ms, 2s}.
- `FailAfter`: delay then `Fail` — models a slow failure that wastes a slot.
- Hang: `FailAfter(huge)` approximates a stuck VM; tests whether the caller has an effective timeout.

### 3.2 Error modes
- `Fail` (recoverable) — transient cloud errors; caller must retry or surface a 5xx.
- `FailTerminal` — unrecoverable: must not be retried, must tear down cleanly.
- Partial-failure chains: `Build` succeeds but `Start` fails; `Snapshot` succeeds but `ThawVolumes` fails; `Fork` returns OK but `ForkChild` fails mid-flush. These are the cross-layer consistency bugs.
- Error *storms*: raise the global failure rate to 30-50% — tests backpressure and error-path contention, not just correctness.

### 3.3 Concurrency/race faults
- Same-op fan-in: N concurrent `Start` on one sandbox record (must be idempotent).
- `Fork` racing `Pause`/`Stop` on the source — fork must either serialize or reject cleanly; observe which wins and that the loser returns a sane error.
- `Snapshot` racing `Exec` — exec must see a consistent view; a `Fail` on `Snapshot` mid-exec must leave exec unaffected.
- `Kill` racing `WaitForReady` — ready probe must not hang forever after the sandbox is gone.

### 3.4 State-machine violations
- `Resume` on a `Running` sandbox — must fail fast or no-op, not corrupt state.
- `Snapshot` on a non-`Running` sandbox — reject.
- Double `Stop`/`Kill` — second call must be idempotent.
- `build_from_paused_state` on a torn-down sandbox — surface "not resumable," not panic.

### 3.5 Resource-pressure faults (host-level, not mocked)
- Memory pressure: cap the test process cgroup to force allocation failures under load.
- Disk full on `AENV_HOME_PATH` during snapshot writes — verify write failure is surfaced and the repository doesn't half-commit a snapshot record.
- `epoll`/`fd` exhaustion — run with a low `ulimit -n` and high concurrency; confirm graceful degradation, not panic.

### 3.6 Persistence/repository faults
- Point `snapshot.repository_backend` at a `posix_fs` path on a slow/failing mount — snapshot commit timeout must propagate and not corrupt the durable catalog.
- Kill the test process mid-`Snapshot`, restart, assert the `LocalKvStore` is consistent (no half-written records, WAL replay works).
- Corrupt a managed layer file between snapshot and launch — launch must fail cleanly, not restore garbage.

### 3.7 External-dependency faults
- `envd` unreachable (block the port) — ready probe must time out, not hang the sandbox.
- Registry unavailable during template build — build fails cleanly and the template is removed.
- P2P transport offline — OSS artifacts resolve through the fallback path without stalling.

## 4. Orchestration patterns to combine

Cross-faults against multi-sandbox topologies — the bugs live in the
intersections, not the single-op paths.

| Pattern | Description |
|---|---|
| **Fork storms** | A single sandbox, K forks racing, M fork-children each doing `Exec`. Then snapshot one fork, fork again — tests recursive fork + attached-drive isolation (`f2a7922`). |
| **Snapshot chains** | snap → launch → write → snap → launch … ×20. Assert each generation reads its own layer set and that intermediate snapshots stay valid after later commits. |
| **Pause/resume ping-pong** | Pause → resume → pause … with concurrent `Exec`. Assert the running sandbox never loses a request across a resume boundary. |
| **Template churn** | Build and delete templates under load while sandboxes reference them — the use-after-free case. |
| **Volume attach/detach churn** | `volumeMounts` on a fork while the parent is still writing — verify the exclusive-volume reservation doesn't leak. |

## 5. Invariants to assert on completion

Every run asserts at shutdown:

- **No leaks**: zero `PausedSandboxState` records for sandboxes that were
  `Kill`ed; zero `CapturedSandboxSnapshot`s still held by the orchestrator
  after publication; all dm-thin devices for deleted sandboxes released
  (`dmsetup ls | wc` matches pre-run count); resident memory returns to
  baseline after all 10k sandboxes are torn down — not just proportional to
  live count, but flat vs. total-created.
- **No torn state**: every sandbox in `sandboxes` has a defined `state` in
  `{Running, Paused, Destroyed}` — never `Unknown`/`Error` persisted.
- **Idempotency**: re-issuing a `Kill` on a dead sandbox returns the same code
  as a clean kill, not a 5xx.
- **Ordering**: a fork's `volume_snapshots` reference resolves to layers that
  actually exist in the repository (no dangling `hostPath` into a freed LV —
  the bug found in the benchmark run).
- **Latency budget**: p99 TTI < configured SLO, p99 snapshot-create < SLO —
  fail the run if breached. At 10k the SLO must hold at the knee, not just the
  baseline.

## 6. Metrics emitted

Per-op histogram: create/launch-from-snapshot/fork/snapshot/pause/resume/exec/kill.
Aggregate: success rate, error class breakdown, latency quantiles (p50/p95/p99),
throughput, in-flight gauge vs concurrency set-point (detects back-pressure),
post-run leak counts. Emit as `METRIC name=value` lines — same contract the
autoresearch harness already scrapes (`b343bef`).

## 7. Exit criteria

- All invariants hold under every single-fault scenario.
- Under combined faults + C=10k, no panic, no leaked state, graceful error
  propagation.
- p99 latency within 2× of the clean-run baseline for the same op mix at the
  same C — including at C=10k where the knee is measured.
- Scale sweep 1k→2k→5k→10k→20k→50k identifies a knee ≥ 10k (we fail if it
  breaks before the target).
- Re-running with the same seed reproduces the same fault sequence and the
  same outcome — the run is a regression test, not a smoke check.

## 8. Results

Measured on `cpane` (32 vCPU, Ubuntu 24.04, preloop paused) against
`--backend mock`, driver `benchmarks/load.ts` (raw-socket HTTP/1.1, one socket
per in-flight op unless noted).

### 8.1 Method (and the four ways this benchmark lied first)

Load-testing this box produced four measurement artifacts worth recording,
because each one looked like a server limit:

1. **Leaked sandboxes polluted later runs.** A create-heavy point leaves
   hundreds of thousands of records in the store, so every subsequent point ran
   against a bigger table. Throughput appeared to *degrade* with concurrency
   (13k → 8k rps) purely because later points started dirtier. Fix: restart the
   server before **every** concurrency point (`scripts`/`sweep2.sh` pattern).
2. **Duplicate-target waits masqueraded as slow deletes.** Random sampling
   makes concurrent ops collide on one sandbox, and the orchestrator
   deliberately serializes duplicate deletes (the second waits for the first).
   Kill measured 0.9k-2.6k rps that way; with `--sample distinct` the same node
   does **86.6k deletes/s**.
3. **Ephemeral-port exhaustion faked a 500k rps result.** Above ~30k client
   sockets a single source address runs out of ports, connects fail instantly,
   and the driver counted those failures as throughput. Fixes: source-IP
   rotation (`--src-ip-base`) and accounting that excludes connection failures
   from `rps`.
4. **The driver's own bookkeeping capped it.** Spreading the live-sandbox `Set`
   per op (`[...live]`) allocated a 10k-element array per kill. Fixed with an
   index-backed O(1) sampler.

### 8.2 Per-operation ceilings (single server, fresh state)

| Operation | rps | p50 | Notes |
|---|---|---|---|
| `GET /health` (empty body) | 96,000 (1 driver) / ~135,000 (2-8 shards) | 10ms | HTTP stack ceiling, not payload |
| `GET /v2/sandboxes` (100-row page) | 103,000 (1 shard) / 140,000 (2-8 shards) | 18ms | ~30 KB per response; 32,600 rps with 100k sandboxes tracked |
| `DELETE /sandboxes/{id}` | 42,600 | 21ms | live targets: 200k pool, 3s window, so the pool cannot bound it. An earlier 86,600 figure was measured while re-deleting already-removed ids, which take the fast not-found path |
| `POST /sandboxes` (create) | 36,700 | 26ms | |
| `POST /sandboxes/{id}/fork` | 33,800 | 29ms | |
| `POST /sandboxes/{id}/snapshots` | 2,700 | 397ms | filesystem-lock bound, see 8.4 |

Mixed workload (the op mix in `benchmarks/load.ts`), fresh server per point:

| C | rps | p50 | p95 | leaks |
|---|---|---|---|---|
| 1,000 | 13,708 | 21ms | 63ms | 0 |
| 2,000 | 16,683 | 93ms | 191ms | 0 |
| 5,000 | 16,746 | 292ms | 570ms | drain incomplete |
| 10,000 | 18,092 | 607ms | 808ms | drain incomplete |

### 8.2b Chaos run on the final build

Same mix with `chaos-policy.json` injecting ~20% failures across every mock
operation, fresh server per point, drain allowed to finish:

| C | rps | p50 | p95 | error rate | leaks |
|---|---|---|---|---|---|
| 2,000 | 7,137 | 249ms | 527ms | 18.5% | **0** |
| 10,000 | 6,356 | 1,300ms | 4,015ms | 20.0% | **0** |

Every kill/delete still reconciled with the store after 10k-way churn with a
fifth of operations failing: the drain emptied the live set at both points.
For reference, the first chaos run of this campaign measured 2,395 rps with
p50 4,580ms at C=10k under the same policy — 2.7x throughput and 3.5x lower
median latency after the fixes above.

**What caps the mixed workload.** Snapshots do. The same mix with the snapshot
op removed runs at **29,240 rps** versus 18,092 with it — a 62% difference from
10% of the op mix, because snapshot publish saturates first (2.8k/s ceiling).
Sharding the driver does not change this: four driver processes against one
server measure 19,237 rps, so the ceiling is the server, not load generation.
Every other op has headroom at that point (create runs at ~18% of its isolated
ceiling, kill at ~8%, fork at ~6%).

**Aggregate ceilings on one host.** Four independent server processes, each
driven by its own shard group:

| Workload | 1 server | 4 servers | Scaling |
|---|---|---|---|
| `/health` (empty body) | 135,000 | 195,000-212,000 | 1.5x — loopback/TCP saturates (servers used ~10 of 32 cores) |
| mixed without snapshots | 29,897 | **52,081** | 1.7x — shared host and disk |
| mixed with snapshots | 18,092 | 34,100 | 1.9x |

The no-snapshot mix is a *per-server* concurrency ceiling, not a CPU one: at
C=20k the server used 5.2 of 32 cores, each op consumed ~0.17ms of CPU but
~0.67s of wall time, and the `perf` profile was flat (memmove 7.6%, RocksDB
write-thread waits 2.5%, then nothing above 1.5%). Raising concurrency from
C=10k to C=20k moved throughput from 29,240 to 29,897 — the only way up is more
servers, and that scales sublinearly because the host is shared.

### 8.3 What actually moved the needle

In order of measured effect:

| Fix | Effect |
|---|---|
| Catalog reads stop taking the exclusive alias lock file (writers publish by atomic rename) | create 5.2k → **36.7k rps** |
| `Arc<SandboxMetadata>` in the store + partial-select pagination + the documented `limit` default | list ~6k → **103k rps**; mixed 7.5k → 17k |
| O(1) live-set sampling + per-point fresh state + honest accounting in the driver | uncovered the above; removed fake ceilings |
| Resolved-runnable cache keyed by snapshot id + `updated_at` | create 4.2k → 5.2k (small; the lock was the real cost) |
| Store-side page walk (`by_created` index) + O(1) state counters for the running count | list at 100k sandboxes: 8.7k → **32.6k rps** (the count alone was 72% of the request) |
| Accept backlog 65,535 via `socket2` | +24% at 10k concurrent connects |
| WAL durability for lifecycle records, explicit flush for paused records | ~20% fewer write IOPS; no throughput change on its own |

Two hypotheses were **disproved** by measurement and reverted: persistence
fsync as the ceiling (no throughput change), and HTTP pipelining as a
throughput multiplier (fewer sockets meant *less* server parallelism — 2.6k vs
6.7k rps at C=2000; the knob stays for connection-behaviour tests only).

### 8.4 Remaining limits

1. **Snapshot publish is metadata-volume bound, not contention bound
   (measured).** Snapshot-only throughput is 2.8k rps on ext4 and **31.3k rps on
   tmpfs** for identical code — an 11x gap. Three probes pin down why, and each
   one removes a plausible fix:

   | Probe | Result | What it rules out |
   |---|---|---|
   | C=10 → 50 → 200 | 13ms per publish at C=10; scales to ~2.3k rps by C=50, then flat while latency grows | directory/inode contention — throughput would keep rising with concurrency |
   | skip artifact `sync_all` on ext4 | 2,836 vs 2,833 rps | explicit fsync as the cost |
   | path histogram | ~40 opens per publish, only ~5 in the shared `catalog/` dirs | shared catalog directories as the cost |
   | `perf` | 404% CPU, ~45% in kernel spin locks (`osq_lock`, `queue_spin_lock_slowpath`, `rwsem_spin_on_owner`) + ext4 frames (`crc32c_x86_3way`, `lookup_bh_lru`) | userspace locking |
   | batched durability barrier (group commit via `syncfs`, one flush per concurrent wave) | flushes per publish 3.3 -> 0.45, throughput unchanged (2,693 vs 2,833 rps) and low-concurrency publish latency rose 13ms -> 22ms | flush *latency* as the wall — reverted |
   | drop the redundant `commit` marker file (the record already carries committed state and is written last) | publish latency at C=5 unchanged (17ms) and C=200 throughput within noise (2,808 vs 2,833 rps) | op *count* as the wall at this margin — reverted rather than change a durable format for no measurable gain |

   The plateau at ~50 concurrent publishes with ~45% of CPU spinning on kernel
   locks is the signature of ext4 journal commit serialization: every file
   create/rename/write joins a transaction that commits through one journal.
   The cost is the *number of metadata operations per publish* (~10 files
   written or renamed, plus lock files), not which directory they land in —
   and not how many explicit flushes the process issues, as the group-commit
   probe showed.

   Four candidate fixes were implemented or probed and all four failed to move
   throughput, which is itself the result: on this storage the publish path is
   bounded by ext4's serialized metadata handling, and removing one or two of
   its ~10 operations is inside the noise. What would move it:
   - fewer files per publish (the commit marker, the PID written into each lock
     file, and temp+rename where a single write suffices are all candidates);
   - batching multiple publishes into one transaction;
   - a filesystem with concurrent metadata handling (xfs/btrfs) — a deployment
     choice, not a code change.

   Context for the number: a real capture writes hundreds of MB of VM state, so
   2.8k tiny mock publishes/s is not what limits production snapshot traffic.

2. **The HTTP stack caps at ~135k rps on this host** for *empty* responses
   (server at 6.7 of 32 cores, flat profile across the runtime and hyper), and
   list responses are payload-bound: 100 rows × ~300 B × 140k/s ≈ 4 GB/s.
3. **The driver is a single-threaded runtime per process.** Past a few thousand
   rps per process it is the bottleneck; `benchmarks/load-multi.sh` shards it.

### 8.5 The 1M/s question

One host, this stack: **~135k requests/s** for trivial responses, **~30k ops/s**
for state-changing mixed traffic (~52k across four server processes), and
**~18k ops/s** when snapshots are in the mix (~34k across four).
Reaching 1M/s therefore needs roughly an order of magnitude more nodes (~5 for
trivial responses, far more for snapshot-heavy traffic), or a transport that is
not HTTP-over-loopback per operation. The state-changing path is bounded by
real work (a publish writes files and fsyncs), so the honest target for
production is *aggregate* throughput across nodes, not a single-host number.

## 9. Implementation status

Present on this branch:

- `src/sandbox/mock.rs` — `MockBehavior` consults `ChaosPolicy` (weighted,
  seeded, per-op sampling) when the scripted queue is empty; `snapshot()`
  returns `MockCapturedSnapshot` carrying synthetic artifacts, so orchestrator
  tests keep their payload contract while publishing still exercises the real
  repository.
- `src/bin/server.rs` — `--backend mock` builds `Orchestrator<Arc<dyn
  SandboxBackendFactory>>` with `MockBackendFactory`, skips host provisioning,
  seeds a `bench-mock` template; `--chaos-policy <file.json>` loads a policy;
  the listener binds with an explicit deep backlog.
- `benchmarks/load.ts` — raw-socket HTTP/1.1 driver: N in-flight ops, optional
  pipelining, source-IP rotation, O(1) live-set sampling, pre-seed mode,
  distinct-target probes, drain with completeness reporting, quantiles.
- `benchmarks/load-multi.sh` — shards one logical run across processes and
  merges the summaries.
- `benchmarks/chaos-policy.json` — the fault matrix from §3.1–§3.4 as weights.
- Hot-path fixes from §8.3: pagination default and partial selection,
  `Arc<SandboxMetadata>` in the store, lock-free catalog reads, resolved
  runnable cache, WAL durability with an explicit flush for paused records.

Still open:

- **Snapshot-publish metadata cost** (§8.4) — shard the parents that receive a
  create per publish, and reduce files created per publish. Measured, not yet
  attempted; it changes the durable on-disk layout, so it needs its own change
  with a legacy-read fallback.
- **Store-side pagination** — listing still scans and collects the whole table
  per request (~16% of server CPU in the mixed profile) before selecting a
  page. A `by_created` index would make list cost independent of table size.
- **Host-level faults** (§3.5–§3.7: disk full, cgroup pressure, blocked envd)
  are not mockable in-process and still need a host-level harness.
- The driver's metrics channel shares its event loop with the load loop.
