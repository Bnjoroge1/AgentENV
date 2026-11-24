# Usage metering

AgentENV bills nothing itself. It measures, per sandbox, the host resources its
Firecracker VMM process actually consumes, and exposes cumulative counters that
a billing system differences at the boundaries of whatever period it charges
(a Preloop lease, a CI job, a run).

`GET /sandboxes/{sandboxID}/usage` returns one reading. `aenv usage <sandbox>`
prints it; `--output json` prints the raw document.

## Batch readings

A host agent settling many leases at once uses
`GET /sandboxes/usage?sandbox_ids=a,b,c`: up to 256 distinct ids in one
comma-separated list, answered with
`{"usage": [...], "missing": [...], "missingReasons": {...}}`.
`usage` holds one entry per sandbox a reading was produced for, each exactly
the document the single route returns and in request order. `missing` names
every requested id without a reading, and `missingReasons` maps each of those
ids to why:

| Reason | Meaning |
|---|---|
| `not_found` | Unknown or already-deleted sandbox id. |
| `not_running` | The sandbox exists but is not running (paused, pausing, killing). Paused time is not billable. |
| `unmetered` | Running, but no live meter: metering is disabled, the meter failed to attach, or a capture has it frozen. |
| `error` | An unexpected read failure; the node logs it at warn. |

One such id never fails the batch, so a caller can settle everything it asked
about and treat the missing ids as no longer metered. The batch takes a fresh
sample per id, just like the single route. It reads each live meter through
the meter's own lock, never the sandbox lock, so one sandbox pausing or
snapshotting for seconds cannot delay readings for every other tenant.

## Why host-side only

The guest is untrusted. A guest can under-report its own CPU, free a page it
told the balloon about, or lie outright, and it costs nothing to do so. The
only number a customer cannot game is what the host kernel observed for the
sandbox's process, so the meter reads `/proc/<firecracker-pid>/stat` (CPU) and
`/proc/<firecracker-pid>/status` (memory) and nothing else. Guest sources —
envd metrics, balloon statistics, `/sandboxes/{id}/metrics` — are deliberately
excluded from the billing path.

## What is measured

| Field | Source | Meaning |
|---|---|---|
| `cpu.usageUsec` | `stat` fields 14+15 | Host CPU time the VMM consumed: guest execution, VM exits, device emulation |
| `cpu.guestUsec` | `stat` field 43 | Time the guest itself executed (informational) |
| `memory.residentBytes` | `status` `VmRSS + VmSwap` | Every resident byte of the VMM, including clean pages shared with sibling clones |
| `memory.privateBytes` | `RssAnon + RssShmem + VmSwap` | Bytes only this sandbox holds: the marginal host cost |
| `memory.residentByteSeconds` | integral of resident | The quantity a per-GiB-second price multiplies |
| `memory.privateByteSeconds` | integral of private | Same, for pricing that does not charge shared image pages |
| `runningMs` | lifecycle | Wall-clock time running; paused time is excluded |
| `sampling.*` | sampler | Health, so a consumer can tell a clean reading from a degraded one |

Two memory integrals exist because a sandbox restored from a snapshot shares
clean file-backed pages with every sibling clone of the same image. Charging
those pages to each clone overstates the host's marginal cost; ignoring them
understates the sandbox's footprint. Both are reported; the pricing policy
chooses, not the meter.

Counters are **cumulative** and monotonic inside one `meterGeneration`, so a
consumer bills a period as `reading(end) − reading(start)`. A lost or
duplicated API call can therefore never inflate or deflate usage.

## Sandbox metrics are dual-source, and never billing

`GET /sandboxes/{sandboxID}/metrics` (and the batch
`GET /sandboxes/metrics?sandbox_ids=...`) returns samples built from up to
three sources. A sample is never dropped because a guest source is missing:
the host half always exists for a running sandbox.

| Field group | Source | Present |
|---|---|---|
| `hostCpuUsec`, `hostMemResident`, `hostMemPrivate`, `hostMemResidentPeak`, `hostCpuPct` | The same 1 Hz `/proc` meter that feeds `/usage` | Always, while the sandbox runs |
| `guestMemUsed`, `guestMemUsedPeak`, `guestMemCache`, `guestOomKills`, `guestAllocStalls` | Firecracker balloon statistics (`total_memory - available_memory`, `disk_caches`, counters) | Only when the statistics queue is live and its last sample is younger than `2 * stats_interval_s` |
| `guestCpuPct`, `guestDiskUsed`, `guestDiskTotal` | envd inside the guest | Only when envd answers within the 200 ms metrics timeout |

`cpuCount` and `memTotal` are the configured vCPU count and guest memory.

`hostCpuPct` is the average over the window since the previous sample:
`ΔcpuUsec / Δwall / cpuCount * 100`, so one fully busy vCPU on a 2-vCPU
sandbox reads about 50%. The first sample of a meter generation omits it,
because there is no previous reading to difference against.

`hostMemResidentPeak` and `guestMemUsedPeak` are **window** peaks: the largest
value observed since the previous metrics read (1 s resolution for the host
peak, `stats_interval_s` for the guest peak), drained by that read. The
all-time `peakResidentBytes` of `/usage` is a separate billing field and is
never reset by a metrics read. The two memory sources answer different
questions: guest page cache and free pages explain why the guest thinks it
uses little memory, while `hostMemResident` shows the host pages the VMM still
retains; a guest that frees 2 GiB can report low `guestMemUsed` while
`hostMemResident` stays high until the guest returns the pages.

Metrics never move the balloon: the controller's statistics-only loop runs
even when `[memory_autoscaling] enabled = false`, but it only `PATCH`es
`/balloon` in `enforce` mode. Nothing in the metrics path is a billing input:
billing reads only `/usage`, whose counters are host-observed and
guest-untrusted by construction. Host fields come from the same sampler that
feeds `/usage`; a node that disables `[usage_metering]` has no host fields to
report, so it emits no metrics samples either.

## Per-sandbox VMM memory on the detail route

`GET /sandboxes/{sandboxID}` additionally reports two live gauges for a
running sandbox: `vmmRssBytes`, the `VmRSS` of that sandbox's Firecracker VMM
process measured from `/proc`, and `guestMemoryBytes`, the guest memory the
VM was configured with. Both are absent for paused, stopped, or deleted
sandboxes, so a consumer never mistakes a dead process's footprint for a live
one.

`vmmRssBytes` includes the resident pages backing guest RAM, so
`vmmRssBytes - guestMemoryBytes` lower-bounds the VMM's own (non-guest)
overhead once the guest has touched most of its memory. Attribution is
deterministic — the node's pid for the sandbox's own VMM, verified against
the `--api-sock` argument in `/proc/<pid>/cmdline` — never a process-table
scan, so two sandboxes can never report each other's memory. For billing use
`/usage`; these gauges exist so a detail read alone can attribute real VMM
memory to a sandbox instead of assuming a constant.

## Lifecycle rules

- The meter starts when the sandbox starts and takes its CPU baseline at that
  first sample, so guest boot and snapshot-restore work — which happens before
  the baseline — is platform overhead, not billed. A consumer that bills
  periods still starts from the reading it takes after the sandbox is created
  (the baseline), which keeps create-time work out of the lease.
- Pause takes a final sample and freezes the counters only **after the VM has
  paused**: the guest keeps being billed through the volume flush and until
  the pause succeeds, because that is real guest work. If the pause fails, the
  meter keeps running. Resume continues the same totals and the same
  `meterGeneration` — pause/resume never resets a bill.
- A volume-only snapshot pauses the VM for the drive capture; the meter is
  frozen for the same window, so the paused time is not added to `runningMs`.
- A forked child is a new VM: its meter starts at zero in generation 1 and
  never inherits its parent's counters. A template/snapshot create likewise
  starts at generation 1.
- Stop takes a final sample before the VMM is signalled.
- `meterGeneration` is a signed-64-bit-safe value (`≤ i64::MAX`). Its
  consumer contract is **strictly increasing within one sandbox's lifetime**:
  the billing ledger stores the highest generation it has seen and drops any
  reading with a lower one as stale, so a restarted meter must outrank every
  value the sandbox has ever reported.
  A meter that must restart because its saved counters are gone — an
  unreadable `usageMeter` record, or a resumed sandbox whose record carries
  none — reports
  `max(previous_generation + 1, durable_high_water_mark + 1, process_last + 1)`
  and never consults the wall clock. The previous generation is the checkpoint
  value when it could be read; the durable term is a small RocksDB record
  (`usage-generation.db` under the node's home directory) written with `Sync`
  durability, together with a format marker, **before** the meter reports the
  value. Because that record survives process restarts and does not depend on
  the clock, a lost-counter restart outranks every generation the node has
  previously handed out even after a restart or a backward clock jump.
  A recreated database has no marker and is deliberately treated as absent,
  not as a fresh node.
  If neither a checkpoint generation nor a durable record exists — the ledger
  was lost/recreated and the checkpoint carries no counters — no value can be
  proven above the consumer's stored generation, so the meter refuses to start
  and the sandbox reports no reading (a missing id). This fail-closed boundary
  is closed on the consumer side: the billing ledger must treat a **changed
  opaque generation** (and a same-generation counter regression) as a
  discontinuity that bills the unmeasured gap at full allocation, and a lease
  with no reading at all as non-comparable (also full allocation, never a
  zero/estimate-low settlement). Verifying those semantics against the actual
  ledger is part of the rollout, not something AgentENV asserts. Fresh, template and
  fork launches still start at generation 1, and pause/resume keeps the same
  generation because it is not a new meter. The ledger is node-local, matching
  paused sandboxes; moving a paused sandbox to another node would need its
  generation to move with the paused record.
- A checkpoint is validated before it is trusted: the meter schema version
  must match, the interval must be in the configured range (the restored meter
  uses the configured interval, not the saved one), a `terminated` checkpoint
  is refused, and `running_ms` may not exceed the wall time since metering
  began. Any rejection restarts the counters in a new generation and is
  logged.
- A running sandbox whose meter failed to attach reports **no reading** (a
  missing id in a batch) instead of serving its previous paused checkpoint: a
  stale reading must never look live.
- The endpoint answers **409** once a sandbox is not running (paused, stopped,
  deleted): the meter is attached to the live VMM process. A billing reader
  collects the final reading while the sandbox still runs — the Preloop host
  agent reads the sandbox just before it destroys it.
- A PID whose `/proc/<pid>/stat` start time no longer matches is treated as
  gone: another process's counters are never attributed to this sandbox.
- A failed sample adds no integration point; the next good sample spans the
  gap with real elapsed time. `sampling.degraded` says when a gap exceeded five
  intervals.

## Metering overhead

The sampler reads two small `/proc` files per second per sandbox. It never
walks page tables (`smaps`), holds no sandbox lock, and is independent of the
balloon controller. A usage read samples through the meter's own mutex from a
registry, so it also holds no sandbox lock. For an idle host the cost is
microseconds per sandbox per tick.

## What is deliberately not metered

- Host CPU spent in the shared ublk/overlaybd daemon or the network stack on
  a sandbox's behalf, and `softirq` on its veth. These are real platform costs
  but are not separable per sandbox without cgroups per VM, which this build
  does not use. Accepted risk: a small guest doing constant random disk I/O
  can make the host burn CPU in overlaybd while being billed at the CPU floor.
  Treat that overhead as platform overhead in the pricing model (or add
  per-VM cgroups that include the ublk worker, and price the overhead into the
  per-class rates, in a later build).
- Page cache charged to the VMM by host-side I/O. `memory.current` in cgroup
  v2 would include it; `/proc` does not, and that is the cheaper, more
  conservative choice.
- Proportional set size. It would split shared pages exactly, but requires a
  page-table walk per sample; not worth the cost at 1 Hz per sandbox.

## Configuration

```toml
[usage_metering]
enabled = true            # independent of the balloon controller
interval_ms = 1000        # clamped to 100..=10000

[memory_autoscaling]
enabled = false           # controller off; free page reporting still runs
mode = "enforce"          # or "observe" (shadow mode)
stats_interval_s = 5      # applies at boot even when disabled
```

**Upgrade trap.** Older node configs may already carry
`[memory_autoscaling] enabled = true` from an earlier experiment; the old
binary ignored it. The controller defaults to `observe` semantics whenever
`enabled = false`, and to `enforce` when it is true, so audit that key before
upgrading a node. Free page reporting and the guest statistics queue are
enabled at boot regardless of `enabled`, because Firecracker cannot enable
statistics after a VM starts: a golden baked with an interval needs no rebake
when the controller is switched on later, while a VM restored from a snapshot
baked with `0` can never have statistics and the controller degrades to
`Manual`-only.
