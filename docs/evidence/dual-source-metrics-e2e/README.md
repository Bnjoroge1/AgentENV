# Dual-source metrics E2E results

Branch: `Bnjoroge/dual-source-metrics` (stacked on `Bnjoroge/active-metering`)
Commit: `a75e8a47` (feature commit `4a850822`)
Node: isolated `aenv-e2e` on cpane, `100.112.225.59:18080`, pools 10.21/10.22
Sandbox: 2 vCPU / 4096 MiB, `docker.io/library/python@sha256:0f086103...`
Runs: 2026-11-09 22:22 UTC (scenarios 1,2,3,5,6) and 22:42 UTC (scenario 4 retry)

All six scenarios ran against a real Firecracker node. The analyzer passes
**19/19** assertions:

```
$ python3 analyze.py
PASS  1 CPU busy hostCpuPct peak=51.4 (expected ~50, 25..75)
PASS  1 guestCpuPct peak=50.5 close to host peak=51.4 (delta<=25)
PASS  1 idle hostCpuPct max=1.8 (<10)
PASS  2 guestMemUsedPeak max=2.22 GiB (>=2 GiB)
PASS  2 hostMemResidentPeak max=2.27 GiB (>=2 GiB)
PASS  2 guestMemUsed after free min=0.20 GiB (<1 GiB)
PASS  2 hostMemResident during hold max=2.27 GiB (>=2 GiB)
INFO  2 hostMemResident after free max=0.29 GiB (free page reporting; peak preserved in hostMemResidentPeak)
PASS  win hostMemResidentPeak resets between metrics reads
PASS  win guestMemUsedPeak resets between metrics reads
PASS  3 guestMemCache max=1.01 GiB (>=1 GiB)
PASS  3 guestMemUsed stays low during cache fill max=0.31 GiB (<2 GiB)
PASS  4 host fields present in all 4 envd-stopped samples
PASS  4 guestDisk fields absent in all 4 envd-stopped samples (4/4)
PASS  4 guestDisk fields return after resume (3/3)
PASS  4 balloon fields present while envd stopped (4/4)
PASS  5 guestOomKills 0 -> 1 (incremented)
PASS  6 cpu.usageUsec monotonic 75720000 -> 75730000
PASS  6 peakResidentBytes not reset 2441027584 -> 2441027584
PASS  6 meterGeneration unchanged (1)
19/19 assertions passed
```

## Results per scenario

### 1. CPU — PASS

A guest busy loop (`while :; do :; done`) ran for 60 s on 1 of 2 vCPUs.
`hostCpuPct` and `guestCpuPct` both read ~51%, and idle returns near zero.

| Sample | hostCpuPct | guestCpuPct | hostCpuUsec |
|---|---|---|---|
| `cpu_idle_before` | absent (first sample of generation) | 0.0 | 0 |
| `cpu_busy_2` | 51.42 | 49.49 | 10,090,000 |
| `cpu_busy_3` | 50.79 | 50.33 | 20,250,000 |
| `cpu_busy_6` | 50.92 | 50.45 | 50,800,000 |
| `cpu_busy_7` | 50.88 | 50.48 | 60,970,000 |
| `cpu_idle_after` | 1.80 | 0.80 | 63,000,000 |

`hostCpuUsec` is cumulative and monotonic. `hostCpuPct` is omitted on the
first sample of a meter generation, as documented.

### 2. Memory — PASS (with one expectation not observed)

A guest allocated and touched ~2 GiB, held it 35 s, then freed it.

| Sample | guestMemUsed | guestMemUsedPeak | hostMemResident | hostMemResidentPeak |
|---|---|---|---|---|
| `mem_before` | 192,163,840 | 192,798,720 | 281,026,560 | 281,026,560 |
| `mem_window_2` (hold) | 2,381,422,592 | 2,381,422,592 | 2,439,008,256 | 2,441,027,584 |
| `mem_window_6` (free) | 222,232,576 | 224,419,840 | 311,414,784 | 1,825,284,096 |
| `mem_after_1` | 214,654,976 | 220,168,192 | 311,349,248 | 311,873,536 |

`guestMemUsedPeak` and `hostMemResidentPeak` both captured the ≥2 GiB spike,
and `guestMemUsed` drops to ~0.20 GiB after the free. The original expectation
that `hostMemResident` **stays** high (page retention) did not hold: this build
has free page reporting enabled, so the guest returned the freed pages and the
host gauge fell to ~0.29 GiB within one collection window. The window peak is
exactly what preserves the spike for rightsizing; scenario 3 shows the
host-retained-vs-guest-available divergence directly.

### 3. Page cache — PASS

Writing and reading a 1.5 GiB file raised `guestMemCache` to 1.01 GiB while
`guestMemUsed` stayed at 0.31 GiB, and `hostMemResidentPeak` reached 1.83 GiB.

| Sample | guestMemCache | guestMemUsed | hostMemResidentPeak | guestDiskUsed |
|---|---|---|---|---|
| `cache_before` | 10,670,080 | 215,687,168 | 306,073,600 | 3,589,869,568 |
| `cache_window_2` | 1,086,554,112 | 332,996,608 | 1,961,566,208 | 5,200,486,400 |
| `cache_window_4` (file removed) | 9,285,632 | 231,702,528 | 339,886,080 | 3,589,869,568 |

The guest reports the file data as reclaimable cache (low `guestMemUsed`), while
the host peak shows the pages it actually held. This is the practical reason
both sources exist.

### 4. envd down — PASS (retried)

First attempt used `pgrep`, which the Python guest does not ship; envd was never
stopped. The retry enumerates `/proc/*/comm`, found `envd` as PID 1047
(`pid1=sh`), and `SIGSTOP` worked (`state_after_stop=T`, `mode=sigstop`).

| Sample | guestDiskUsed | guestCpuPct | guestMemUsed | hostCpuUsec |
|---|---|---|---|---|
| `envd_before` | 3,589,836,800 | 50.0 | absent | 0 |
| `envd_stopped_1` | absent | absent | 161,366,016 | 960,000 |
| `envd_stopped_3` | absent | absent | 203,071,488 | 1,190,000 |
| `envd_stopped_4` | absent | absent | 200,839,168 | 1,410,000 |
| `envd_restored_1` | 3,589,840,896 | 0.2 | 191,422,464 | 2,020,000 |

All four stopped-window samples keep host and balloon fields and omit both
guest disk and guest CPU. The fields return after `SIGCONT`.

### 5. OOM — PASS

Exceeding guest memory in the 4 GiB sandbox (ten 512 MiB touched blocks)
incremented `guestOomKills` from 0 to 1 while host peaks recorded the pressure.

| Sample | guestOomKills | guestMemUsed | hostMemResident | hostMemResidentPeak |
|---|---|---|---|---|
| `oom_before` | 0 | 231,100,416 | 330,354,688 | 330,354,688 |
| `oom_window_5` | 0 | 3,462,225,920 | 4,229,771,264 | 4,229,771,264 |
| `oom_window_6` | 1 | 218,546,176 | 1,296,371,712 | 4,229,771,264 |

The guest OOM kill happened without destabilizing the node; the sandbox
remained deletable and the run continued to cleanup.

### 6. Billing unchanged — PASS

Three metrics reads between two `/usage` readings did not disturb the meter.

```json
{"cpuBefore":75720000,"cpuAfter":75730000,
 "peakBefore":2441027584,"peakAfter":2441027584,
 "residentBefore":330354688,"residentAfter":330354688,
 "generationBefore":1,"generationAfter":1}
```

`cpu.usageUsec` is monotonic, the all-time `memory.peakResidentBytes` is
identical before/after the metrics reads, and the meter generation is
unchanged. The three `billing_mid_*` samples are byte-identical because they
read the same cached collection window.

## Evidence inventory

- `metrics.jsonl` — 51 merged samples (run 1 minus the failed scenario-4
  attempt, plus run 2's scenario 4).
- `latest_*.json` — raw API sample per label.
- `usage_before.json`, `usage_after.json`, `billing_compare.json` — billing.
- `summary.json` — merged aggregate.
- `analysis.txt` — analyzer output above.
- `run1/`, `run2/` — untouched per-run evidence, including `envd_probe.txt`
  and `envd_stop.txt` from the scenario-4 retry.
- `aenv-dsm-e2e.sh` — the script that produced these results.

## Checks that ran (cpane, this commit)

```
cargo fmt --all -- --check                                  # FMT_OK
cargo clippy -p agentenv -p agentenv_http_server --all-targets --locked -- -D warnings
cargo test -p agentenv --lib sandbox_metrics                 # 10 passed
cargo test -p agentenv --lib host_reading                    # 3 passed
cargo test -p agentenv --lib guest_memory                    # 4 passed
cargo test -p agentenv --lib guest_metric                    # 1 passed
cargo test -p agentenv --lib cpu_window                      # 1 passed
cargo test -p agentenv --lib disabled_autoscaling            # 1 passed
cargo test -p agentenv --lib metrics_parallelism             # 1 passed
cargo build --locked -p agentenv --bin server                # ok
cargo build --locked -p aenv --bin aenv                      # ok
```

## Cleanup

Both runs cleaned up: sandboxes deleted, `aenv-e2e` stopped, e2e home/run/key
and CLI home removed, no iptables rules referencing 10.21/10.22,
`aenv`/`preloop` active, and the 14 production 10.11/10.12 rules intact.
`~/.aenv-e2e-sudo` was deleted after the final run.
