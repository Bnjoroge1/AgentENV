# vsock end-to-end harness

Re-runnable proof, on real Firecracker, of the opt-in virtio-vsock transport.
It runs the real `server` (proxy included) and the real `aenv` CLI inside an
isolated privileged container on the KVM test host and drives them through the
scenarios below. Product code is never modified.

## One command

```sh
scripts/tests/vsock-e2e/run.sh                         # everything, on cpane over ssh
scripts/tests/vsock-e2e/run.sh --commit <sha> --groups s1,s4 --repeat 1
make test-vsock-e2e                                    # on this machine; what CI runs
```

`ci-run.sh` (behind `make test-vsock-e2e`) builds the tools drive from this
checkout, provisions the dependencies the manifest names, and calls
`host/remote.sh` directly. `run.sh` stages a commit on a remote host and drives
`host/remote.sh` over ssh; `--local` runs it here.

Options: `--commit REF`, `--host USER@HOST` (or `$VSOCK_E2E_HOST`, default
`bnjoroge@cpane`), `--local`, `--groups baseline,s1..s9`, `--repeat N`,
`--fc 1.15.1-patch-v1|v1.17.0-preloop.1`, `--kernel default|bake`, `--keep`
(keep the state dir), `--rebuild`, `--run-id`, `--timeout`, `--results-dir`.

Output: `results/<run-id>/RESULTS.md` (verdict per scenario, every check with
evidence, perf tables), `results.json` (machine readable), `raw/` (driver log,
one log per scenario iteration, every server log and config, registry log),
`host.log`, `container.log`, `build.log`, `host-cleanup.txt` (leak report).

Default repeats: 3 per scenario group, 5 for S7 and S8. Total runtime for a
full run is roughly 2-3 hours (S2 has a 130 s stream and S6 is 30 create/delete
cycles, each repeated).

## What it does

1. `run.sh` stages `git archive <commit>` and this directory on the host
   (`~/vsock-impl/e2e/src-<sha>`, `runs/<run-id>/harness`).
2. `host/remote.sh` builds `server`, `aenv`, `uvm-ublk-daemon` and the
   *instrumented server* (see below) with `nice -n 10 cargo build --release -j 8`
   into `~/vsock-impl/e2e/target`, stages a private deps tree (Firecracker
   1.15.1-patch-v1 and v1.17.0-preloop.1, kernels, OverlayBD, regctl, tools
   0.1.0 and the vsock tools drive `0.1.0-vsock.2`, sha256 verified), builds the
   static guest helper with `gcc -static`, and starts the container.
3. The container (`--privileged --network none`, own netns, no host PID/net,
   unique name `vsock-e2e-<run-id>`, `--rm`, hard `timeout`, memory/CPU limits)
   mounts binaries read-only, deps and state under `runs/<run-id>/`, starts a
   loopback OCI registry seeded with `ubuntu:24.04` and runs
   `driver/run_scenarios.py`.
4. The driver starts the server with a generated config per *variant*,
   builds templates (cold boot + snapshot), runs scenario groups, and writes
   the report.

Server variants (all under one isolated state dir, API on 127.0.0.1:18080 in the
container's own netns, unique ublk socket under the run dir):

| variant | `[vsock]` | tools drive | binary |
| --- | --- | --- | --- |
| `off` | disabled | default 0.1.0 | stock `server` |
| `vsock_instr` | enabled + proxy_envd | vsock.2 | instrumented |
| `vsock_lownode_instr` | as above, `max_node_guest_connections=200` | vsock.2 | instrumented |
| `devtcp_stock` | enabled, proxy_envd=false (device present, envd over TCP) | vsock.2 | stock |
| `vsock_stock` | enabled + proxy_envd | vsock.2 | stock |

The stock-binary variants are used for the TCP-vs-vsock performance arms.

### Instrumented server

The product registers no guest-to-host service on ports 5000/5001/5003. To exercise
the broker's caps, idle sweeper and cross-sandbox isolation end to end,
`server-shim/gen.sh` copies `src/bin/server.rs` into the BUILD COPY as
`src/bin/vsock_e2e_server.rs`, renames its `main`, and registers three test
handlers (5000 and 5003: banner `e2e:<sandbox-id>:<port>` then echo; 5001: silent
sink) on `VsockServices::global()` before calling the unchanged server main.
Nothing in the repository changes. Scenarios S5-S8 use it; its limits are the
product's.

### Guest helper

`guest/vsockhelper.c` (static) is uploaded into sandboxes with `aenv upload`.
It dials AF_VSOCK directly (bypassing the relay) or the relay's published unix
sockets and implements `probe`, `echo`, `flood`, `hostile` (garbage, oversize,
partial, slowloris, rst, halfclose, silent, churn) and `ports` (port 0, >=2^30,
reserved, wrong-direction ports, foreign CIDs). The flooder can hold every
connection open, including ones the host closed, and can dial continuously.

## Scenarios

| id | what is proven |
| --- | --- |
| baseline | flag off: build template, create, exec, connect (PTY), upload/download, timings |
| S1 | exec + connect over vsock; proof by broker metrics, bind log, and a decisive iptables test: DROP host->guest TCP 49983 inside the sandbox netns; works with the flag on, fails with it off; rule removed on every exit path |
| S2 | 130 s streaming exec, idle PTY older than the 60 s idle timeout, 128 MiB exec stdout by checksum, 256 MiB upload/download both ways, TCP vs vsock throughput |
| S3 | vsock-less template with flags on stays on TCP (also pause/resume and fork); template with a device and flag off stays on TCP |
| S4 | pause -> resume: new endpoint, exec ok, stream reset, `aenv connect` behaviour, sockets/work dir gone then recreated |
| S5 | capture/fork: parent + 2 children, distinct `vsock.sock` inodes/paths, parent unaffected, banner proves a child reaches only its own broker, stream behaviour during capture |
| S6 | 30 create/exec/delete cycles: fd/thread/socket/netns/veth/vsock.sock counters return to baseline |
| S7 | 10 sandboxes x 3 exec loops, then a hold-everything-open guest flood on one sandbox while exec and PTY probes run every 100 ms on it and on the others; server CPU/fd/permits sampled |
| S8 | hostile guest: unusual ports/CIDs, garbage/oversize/partial/slowloris/RST/half-close/silent patterns direct and via relay, idle policy, per-service (256), per-sandbox (768) and node-wide caps; host-services 300 s is mapped to 10 s in the isolated S8 config and reported as such |
| S9 | `aenv exec echo` p50/p99 (N=200) TCP vs vsock, file throughput, control latency while bulk transfers run |
| S10 | product `[vsock.forward]`: guest reaches a host Unix socket and the host receives `PRELOOP-HOST-SERVICE/1 <sandbox-id>`; a second sandbox gets only its own id; a non-socket target is refused |

Raw-vsock reference numbers (device level, from the G0 bench): 22-25 us echo p50,
p99 about 116 us under guest->host bulk and about 750 us under host->guest bulk,
4.1 GiB/s guest->host, 2.3 GiB/s host->guest. exec/files add proxy and HTTP
overhead on top.

## Safety rules enforced by the scripts

- The server never runs in the host network namespace: it runs in the container
  with `--network none` (own netns for veth/tap/iptables), never `--network=host`.
- The container has its own PID namespace unless `VSOCK_E2E_PID_HOST=1` (CI sets
  it: before kernel 7.0 ublk accepts `START_DEV` only from the pid that opened the
  device in the init namespace). With a shared namespace every kill pattern is
  scoped to this run's mounts (`/bin-e2e`, `/assets`, `--api-sock /state/`), so a
  host process that is not this run's cannot match.
- Everything lives under `~/vsock-impl/e2e` on the host. Nothing is written to
  `/var/lib/aenv`, `/var/lib/preloop`, other users' directories or containers.
- Disk: refuses to start below 38 GiB free; a watchdog kills the container and
  the run aborts (exit 75) if free space falls below 35 GiB.
- Cleanup on every exit path (`trap EXIT INT TERM`): container removed, state
  handed back to the host user and deleted (unless `--keep`), then
  `host-cleanup.txt` lists leftover processes, mounts, ublk devices.
  The iptables DROP rules live in sandbox netns inside the container and are also
  removed explicitly (`finally` + `atexit`).
- Seed image provenance: the `ubuntu:24.04` OCI layout is fetched once into
  `assets/seed-oci` with the staged regctl (a `docker save` on a containerd
  image store does not produce a complete layout). `$VSOCK_E2E_SEED_OCI` supplies
  a prebuilt layout instead.

## Continuous integration

`.github/workflows/vsock-tests.yml` runs, on every change under `src/sandbox/`,
`tools-image/` or this directory (and on dispatch):

1. `make test-vsock-host`: `tests/vsock_fixture.rs` and `tests/vsock_fd_limit.rs`,
   the two host-only vsock tests that no other CI job runs.
2. `make test-vsock-e2e`: `ci-run.sh` with the default groups
   (`s1,s3,s4,s5,s10,s11`) at one repeat, about three minutes of driver time.

The job builds its tools drive from this checkout rather than pulling the
published image, so a relay change is exercised before it is published. It sets
`VSOCK_E2E_PID_HOST=1`, builds the harness image from the managed-drive
harness's `docker/Dockerfile` when `aenv-drive-e2e:ci` is absent, and provisions
Firecracker, the guest kernel, regctl and OverlayBD from
`config/deps_manifest.toml`, so a manifest pin that cannot be downloaded fails
here, in seconds, with the reason. Results (including `RESULTS.md` and the raw
logs) are uploaded as an artifact.

A deps tree that is already populated skips provisioning:
`VSOCK_E2E_UPSTREAM_DEPS=/var/lib/aenv/deps make test-vsock-e2e`.

Not covered by the default groups: `baseline`, `s2`, `s6`-`s9` (bulk transfers,
30-cycle churn, floods, hostile guests, latency). Dispatch the workflow with
`groups` set to run them; S2 alone adds about 2 minutes per repeat.


## Reading a failure

Every check carries a detail string; evidence blocks in `RESULTS.md` contain
the underlying numbers (iptables counters, metric deltas, flood JSON, sampler
series). `raw/<group>-iter<N>.log` has the timeline and `raw/server-*.log` the
server's own log. A scenario that raises is recorded as a failed iteration with
its traceback; the run continues with the next group.
