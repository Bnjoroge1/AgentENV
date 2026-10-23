# AgentENV live-server benchmarks

Drivers that mirror `computesdk/benchmarks` semantics against a running
`aenv` server. No ComputeSDK platform account — hits the local REST + `aenv`
CLI directly.

## Requirements

- Linux host with KVM + ublk + device-mapper thin provisioning.
- `aenv` binary installed and an API key (`E2B_API_KEY` env).
- [`bun`](https://bun.sh) on PATH.
- A `bench-node` template: `aenv pull node:20 --name bench-node --cpu 4 --memory 8192`.
- For `thin` variants: run `sudo benchmarks/aenv-thindisk provision` once per
  boot (device-mapper state does not survive a reboot; the backing files under
  `/var/lib/aenv/thinpool` do).

## Files

| File | Purpose |
|---|---|
| `bench.ts` | Main driver: TTI, DAX, snapfork across OverlayBD and dm-thin variants |
| `load.ts` | Load/chaos driver: N in-flight ops over raw sockets against a mock-backend server |
| `chaos-policy.json` | Fault matrix (weights, delays, terminal vs recoverable) consumed by `--chaos-policy` |
| `dax-benchmark.sh` | The OpenCode cold-build DAX workload (clone → bun install → typecheck), run inside the sandbox |
| `aenv-thindisk` | Host-side helper: allocate/snapshot/remove dm-thin LVs on `aenv-thinpool` |
| `package.json` | Bun dep manifest |

## Load + chaos

Server (no VMs, no KVM — runs anywhere). Mock mode is a load/chaos tool, not
a production backend, so it also needs an explicit opt-in env var and binds
to loopback in this example:

```bash
ulimit -n 500000                      # 10k sockets need headroom
AGENTENV_ALLOW_MOCK_BACKEND=1 \
AENV_API_KEY=$(openssl rand -hex 24) \
AENV_HOME_PATH=/var/tmp/aenv-mock API_ADDR=127.0.0.1:8001 \
  ./target/release/server --backend mock --chaos-policy benchmarks/chaos-policy.json
```

Driver:

```bash
export E2B_API_KEY=<same key>
bun benchmarks/load.ts --port 8001 --concurrency 10000 --duration 60 \
    --template bench-mock --seed 42 --drain 30
```

`--shape` picks the load profile (`steady`, `ramp`, `sawtooth`); `--shard k/N`
splits one logical run across N driver processes. The driver prints per-op
quantiles and asserts no leaks on exit.

Host tuning for 10k burst-connect (see the load-testing doc for the measured
before/after): `net.core.somaxconn=65535`,
`net.ipv4.tcp_max_syn_backlog=65535`, `net.ipv4.tcp_tw_reuse=1`.

## Usage

```bash
export E2B_API_KEY=<aenv api key>

bun bench.ts tti cold 8        # cold create → node -v → destroy
bun bench.ts tti snap 8        # launch-from-snapshot TTI
bun bench.ts tti snap-thin 8   # launch-from-snapshot + thin job disk
bun bench.ts dax overlaybd 3   # OpenCode build on OverlayBD rootfs (/tmp)
bun bench.ts dax thin 3        # same on dm-thin /mnt/work
bun bench.ts snapfork overlaybd 3   # seed → snapshot → launch → verify md5 → fork
bun bench.ts snapfork thin 3        # same with per-fork thin drives
```

`dax-benchmark.sh` is invoked by `bench.ts dax` and uploaded to the sandbox
via `aenv exec` + stdin — no local Node needed inside the guest beyond the
`bench-node` image.

Latest results: [`docs/src/internals/computesdk-benchmarks.md`](../docs/src/internals/computesdk-benchmarks.md).
