# Virtio-vsock transport

AgentENV's virtio-vsock transport is an opt-in KVM feature. It adds one
Firecracker vsock device to a newly booted sandbox and keeps independent
connections for each service; it does **not** add an application-level
multiplexer. The default is TCP and `vsock.enabled = false`.

## Topology and ports

```text
 guest relay                         Firecracker             host broker
 ┌─────────────────────┐       ┌────────────────┐       ┌──────────────────┐
 │ AF_VSOCK 49983 ─────┼──────▶│ guest CID 3    │       │ sandbox/vsock.sock│
 │ AF_VSOCK 5004  ─────┼──────▶│ one device     │──────▶│ endpoint + limits │
 │ UNIX publish 5000   │◀──────┤ host CID 2     │       │ service registry  │
 │ UNIX publish 5001   │       └────────────────┘       └──────────────────┘
 │ UNIX publish 5003   │
 └─────────────────────┘
```

The guest-to-host service allowlist is fixed:

| Port | Service | Direction |
| ---: | --- | --- |
| 5000 | Git mirror | guest → host |
| 5001 | Cache proxy | guest → host |
| 5002 | Reserved | never bound |
| 5003 | Host-services RPC | guest → host |
| 5004 | Shell/SSH relay to guest `127.0.0.1:22` | host → guest |
| `tools.control_plane_port` (normally 49983) | envd | host → guest |

Ports in Firecracker's host-only range (`2^30..2^31`) are never used. The
host registry has no generic port or host-path lookup: an attacker-controlled
guest can only reach a service explicitly registered by trusted host code.

Firecracker's host-side protocol is `CONNECT <port>\n`, followed by `OK
<host_port>\n` and the raw stream. `connect_guest` bounds the handshake and
retries transient `EAGAIN` errors caused by a full Firecracker AF_UNIX backlog.
Host listeners accept promptly and shed excess connections by closing them;
they never wait for a permit or handler before returning to `accept`.

The repository registers no guest-to-host handler by default. The reverse-proxy
envd consumer is the production host-to-guest vsock user. End-to-end flood
tests install shim handlers explicitly and must not be read as proof that the
git, cache, and host-services application services are wired in production.

## Host-service forwarding

`[vsock.forward]` wires the three guest-to-host service ports to host Unix
sockets owned by host services: `git` (5000), `cache` (5001), and `services`
(5003). Every entry is optional and must be an absolute path:

```toml
[vsock.forward]
git = "/run/preloop/host/git.sock"
cache = "/run/preloop/host/cache.sock"
services = "/run/preloop/host/services.sock"
```

`agentenv server` registers one `ForwardService`
(`src/sandbox/vsock/forward.rs`) per configured entry during startup, before
the API can launch any sandbox, so every launch (including one that reuses a
warm-pool Firecracker process) binds exactly the configured ports. The broker
therefore exposes exactly the ports the operator named and nothing else; unset
ports stay unbound and a guest dial to them is reset.

For each admitted guest connection the forwarder:

1. refuses a target that is a symlink or not a Unix socket, at connect time;
2. dials it within `connect_timeout_ms`;
3. writes `PRELOOP-HOST-SERVICE/1 <sandbox_id>\n` (at most 256 bytes); and
4. copies bytes full-duplex until either side closes.

The preamble is the host service's only identity input: the sandbox id comes
from the broker's own connection record, never from a guest-supplied value, so
one sandbox cannot address another sandbox's binding. A refused target, a
failed dial, or a failed preamble write closes the guest connection and is
counted in `agentenv_vsock_forward_total{service,outcome}`. The handler never
panics and never blocks the accept loop, so one failing host service cannot
stall the VMM thread or other sandboxes. Because the device does not preserve
half-close, the first observed close ends the forwarded session; HTTP/1.1
keepalive and Connect/gRPC streams are the supported protocols.

## Lifecycle and persistence

The broker binds service sockets in the sandbox work directory before
`InstanceStart` or snapshot restore. The Firecracker device uses the literal
relative `uds_path = "vsock.sock"`. Firecracker runs with that work directory
as its current directory, and the same literal is stored in snapshots. A
restore, pause/resume, or fork therefore binds a new socket in the new work
directory; it does not reuse a source sandbox's absolute path. The G0 gate
verified this on Firecracker 1.15.1-patch-v1 and 1.17.0-preloop.1: source and
two restored children had distinct sockets, both directions worked, and the
source remained usable while children ran.

`FirecrackerCommonConfig.vsock` and the snapshot manifest use optional serde
fields. Records created before this feature deserialize as `None` and retain
their TCP path forever: an old snapshot cannot gain a device after boot. A
snapshot that has a device but is resumed with `vsock.enabled = false` keeps
the recorded device state but does not start the host broker or proxy over
vsock; TCP remains the safe rollback path. Turning the flag back on only
helps launches whose persisted common/manifest config already contains the
device. PVM behavior is unchanged and this transport is **not validated on
PVM**.

Stopping or dropping a sandbox aborts broker tasks and unlinks its service
sockets. A failed bind is a launch failure when the feature is enabled; AgentENV
does not silently fall back to TCP for a requested vsock launch. Capturing a
running VM resets in-flight transport connections (Firecracker's virtio
`TRANSPORT_RESET`), while guest listeners survive. The relay consequently
dials a fresh connection for every request/session.

### Launch verification

Every launch that binds a broker probes the guest relay before publishing the
sandbox. After envd's TCP readiness and the init-then-reseal handshake,
`wait_for_ready` opens one envd connection through the broker and requires an
`HTTP/1.x 2xx` from `GET /health`, retrying within `[envd].init_timeout_secs` at
`[envd].poll_ms`. Failure fails the launch with a diagnostic that names the
tools drive version: a drive without the relay, or a guest kernel without
AF_VSOCK (where the relay parks), would otherwise leave every envd and
forwarded request answering 502. The same relay carries the guest -> host
forwards, so one envd probe covers both.

## Required mode

`vsock.required = true` turns the transport from optional into a boot-time
contract. It requires `vsock.enabled = true` and at least one consumer
(`vsock.proxy_envd` or a `[vsock.forward]` target), and it never enables the
transport implicitly. Required mode adds three gates and no runtime fallback.

### Bake gate

The guest kernel must be built with `CONFIG_VSOCKETS`,
`CONFIG_VIRTIO_VSOCKETS` and `CONFIG_VIRTIO_VSOCKETS_COMMON`. Both checked
fragments (`kernel/configs/preloop-base-x86_64.fragment` and
`kernel/configs/preloop-x86_64-6.18.fragment`) request them, and the
guest-kernel parity check in CI covers AF_VSOCK (`probe_vsock`) on main. A
release kernel without the transport therefore fails CI instead of reaching a
required-mode launch.

### Snapshot gate

Create-from-template and resume both restore through
`FirecrackerSnapshotConfig::from_runnable_snapshot`
(`src/sandbox/firecracker/config.rs`), which calls
`src/sandbox/vsock/policy.rs`. Required mode refuses a snapshot unless all of
the following hold:

- the manifest records a vsock device — Firecracker's device set is fixed at
  boot, so a device-less snapshot can never gain one;
- the recorded kernel version equals the node's supported kernel version from
  the deps manifest (`[kernel] version`, or the bundled entry for the active
  virtualization mode); empty and `unknown` are refused; and
- the recorded `runtime_versions.vsock_relay` is `true`. Capture sets it from a
  `test -x /agentenv/aenv-vsock-relay` probe inside the guest; a probe failure
  records `false`.

Each rejection names the condition, the snapshot's recorded value and the
value required mode supports. A snapshot recorded before this probe existed has
`vsock_relay = false` and is refused.

### Cold-boot fail-closed

When the transport is required, the host appends `aenv.vsock=required` to the
Firecracker kernel command line as an internal argument, not through the user
`extra_boot_args` allowlist. `pivot-init` reads that token from `/proc/cmdline`
before starting any supervisor and runs `aenv-vsock-relay --probe-only` (exit 0
when AF_VSOCK is supported, 75 when not). On failure it writes
`/run/aenv/vsock-status` with `unsupported`, prints one line to
`/dev/console`, and starts neither runsv nor the user init, so the host
readiness gate fails instead of running a TCP-only sandbox. On success the
relay is supervised with `--require-vsock`, which writes the same diagnostic to
stderr and `/dev/console` and exits 78 — never parks — if AF_VSOCK is
unavailable.

### Resume performs no probe

A resume restores the captured memory and kernel command line; it never boots a
guest and never runs the pivot-init gate. Required-mode resumes are decided
entirely by the snapshot metadata gate above. That is why relay availability is
recorded at capture: **there is no per-resume AF_VSOCK probe**. Adding one
would only duplicate the bake gate and could not repair a snapshot that was
captured without a device or with an unverified kernel.

## Connection accounting and hostile guests

Firecracker permits at most 1023 concurrent connections on one device, shared
by both directions. Defaults reserve this budget as follows:

- 768 guest-initiated connections per sandbox before the listener-backlog
  reservation (effective 741 with three registered services);
- 256 guest connections per service before the same reservation (effective 247);
- 192 host-initiated connections per sandbox;
- 8192 guest connections node-wide;
- guest idle policies: git/cache 60 seconds, host-services 300 seconds, and no
  host-broker idle cutoff for envd or shell;
- 5 seconds for a host CONNECT handshake. An optional hard guest lifetime
  backstop is disabled by default (`max_connection_lifetime_secs = 0`).

The caps are enforced on the host because a hostile guest can bypass the
relay and dial Firecracker directly. Host connections have a separate permit
pool, leaving headroom for exec/connect/shell even while a guest floods its own
ports. Every admitted guest connection owns service, sandbox and node permits
and two units of the process descriptor budget; task abort drops the stream and
releases them.

### Refuse at connect, not accept-and-close

Firecracker dials a host service socket with a blocking `connect`, creates a
connection-table entry only if that succeeds, and keeps a connection whose host
side closed in its 1023-entry table for up to 2 s (`CONN_SHUTDOWN_TIMEOUT_MS`)
unless the guest closes first. Accepting and closing excess connections would
therefore make the host do accept/close work at the guest's dial rate and, for a
guest that never closes, fill the table with lingering entries.

Each guest-to-host service of each sandbox is a small state machine instead:

- **Listening:** the socket is bound and accepts promptly.
- **Refusing:** entered as soon as any cap is exhausted (service, sandbox, node
  or process descriptor budget), or when a race sheds a connection. The broker
  closes the listener and unlinks the socket path immediately; queued connects
  are reset by the kernel and covered by the nine-entry backlog reservation
  (eight backlog slots plus Linux's extra queue slot) taken from the caps. It
  does not accept-drain a live listener, so the guest cannot refill the queue
  while the transition runs. A saturated sandbox total or node/descriptor budget
  signals the sandbox's sibling services so they stop too.
- **Reopen:** after a 2.5 s cool-down, and only once every cap is at or below
  80% used, the service rebinds through the same `bind_service` path. The gap
  between 100% (close) and 80% (reopen) prevents flapping.

A listener never stays bound with a full backlog, so Firecracker's VMM thread
cannot block on it. The sandbox permit of a finished guest connection is held
for 2.5 s after it ends (the table linger), so even a guest that opens and
drops connections at a high rate cannot push the sandbox's table share past its
cap. Counters and metrics: `agentenv_vsock_breaker_transitions_total{service,to}`,
`agentenv_vsock_breaker_refusing{service}`,
`agentenv_vsock_refusing_duration_seconds{service}`,
`agentenv_vsock_connections_total{outcome="shed_*"}` (only for the race path).

Measured on Firecracker 1.15.1-patch-v1 with a stock Linux guest kernel, a cap of
64 and the guest holding every descriptor, probing a host-initiated CONNECT every
50 ms: accept-and-close at ~14k connections/s (40k connections in 2.9 s) kept all
72 probes succeeding with p50 568 µs and p99 32.8 ms; refuse-at-connect over an
11 s flood kept all 234 probes succeeding with p50 574 µs, p99 1.09 ms and max
1.38 ms (4504 guest attempts refused, 64 accepted, drain 0.05 s). A stock guest
kernel answers a full shutdown with an immediate RST, so Firecracker's 2 s linger
does not pile up there; accept-and-close was already safe for host connects on a
stock guest. Refuse-at-connect is still used because it (1) cuts the control-path
tail ~30×, (2) removes the accept/close work a hostile guest could force on the
server process every sandbox shares, and (3) defends the worst case of a guest
that runs a vsock stack which never RSTs. The unit tests model that worst case
(`hostile_guest_that_never_closes_cannot_starve_host_connects`: the guest never
closes anything for 10 s while host connects must succeed with p99 < 250 ms and
the device table must drain within 5 s afterwards).

### Process descriptor budget and `LimitNOFILE`

Per-sandbox caps multiply with the number of sandboxes. The broker therefore
charges two descriptors per admitted guest connection (the accepted stream and
the handler's upstream) against one process-wide budget of
`process_fd_budget_percent` (default 40%) of the soft `RLIMIT_NOFILE`, minus
`process_fd_reserve` (default 128). When it is exhausted the affected services
refuse; host-initiated connections are not charged (they are capped per sandbox
and covered by the reserve). Metrics: `agentenv_vsock_fd_budget_total` and
`agentenv_vsock_fd_budget_in_use`. Server startup raises the soft limit to 65536
when the hard limit allows; run the service unit with `LimitNOFILE=65536` or
higher and size it for the expected sandbox count: at the default 40% a 65536
limit leaves a budget of 26,086 descriptors, i.e. about 13,000 concurrent guest
connections node-wide before refusal.

The per-service idle timer is reset by progress in either direction. The
optional hard lifetime backstop is not dependent on observing EOF. This matters
on Firecracker 1.15.1-patch-v1: its vsock transport does not preserve AF_VSOCK
half-close. A guest full close can appear as a host-side half-close while the
relay's upstream remains keep-alive-open. When the optional lifetime is enabled,
the sweep reclaims that slot and closes the upstream. The unit test
`fully_closed_guest_connection_is_reclaimed_when_upstream_stays_open` pins this
failure mode. EnvD/Connect and shell streams do not receive a default transport
idle or lifetime cutoff; application deadlines and keepalives govern them.
Protocols that need request → `shutdown(SHUT_WR)` → response are not supported
over this device; use full-duplex or length-delimited protocols (HTTP,
Connect/gRPC, SSE, and SSH sessions). The git service must be smart HTTP, not
`git://`.

The proxy connector also uses a zero-idle Hyper pool. Each vsock envd request
gets a fresh connection. If an optional lifetime backstop is configured, it
also bounds the host stream; otherwise the sandbox lifetime and application
deadlines govern it. A handshake failure on a running sandbox maps to `502 Bad
Gateway`; there is no silent TCP fallback that could mask a vsock failure.
Non-envd proxy ports, readiness/init traffic, volume sync, and all traffic when
the flags are off remain TCP.

The endpoint owns accept loops, guest-handler tasks, and a reset handle for
every live host-side `VsockStream`. `VsockEndpoint::shutdown()` and the capture
path (`reset_connections()`, which binds a fresh endpoint afterwards and whose
route the orchestrator republishes) shut those host sockets down, so in-flight
reads and writes on a returned stream fail promptly instead of waiting for the
guest. A connect that completes after a reset is rejected. A dropped stream
releases its reset handle and the next connect prunes the stale entry, so
tracking is bounded by live connections. Callers still own their streams and
should drop or time them out on request cancellation.

### Threat model and trust boundaries

The guest kernel, guest processes, relay, and every byte received on a vsock
stream are attacker-controlled. The host broker, Firecracker process, work
directory, service registry, authorization layer, and envd are trusted. The
boundary is enforced by:

- a private 0700 sandbox work directory and 0600 service socket files;
- relative per-sandbox UDS paths rather than a shared CID or global socket;
- fixed service ports and no arbitrary host-path/port API;
- `[vsock.forward]` targets are host configuration only, validated as absolute
  paths and re-checked as a socket that is not a symlink on every connect;
- host-side per-service, per-sandbox, and node-wide admission caps;
- handshake, idle, and hard-lifetime deadlines;
- prompt accept loops that shed instead of blocking Firecracker's VMM thread;
- full endpoint teardown on stop/drop and no cross-sandbox listener reuse.

The broker rejects symlinks, non-socket path occupants, invalid/reserved
ports, malformed or oversized handshakes, stale/live socket confusion, and
connections after endpoint shutdown. Socket ownership and mode are asserted
by unit tests. A guest cannot open another sandbox's UDS path unless the host
has already violated the work-directory permission boundary.

## Observability

The broker emits `agentenv_vsock_connections_total` labelled by direction,
service, and outcome; `agentenv_vsock_active_connections`,
`agentenv_vsock_endpoints`, `agentenv_vsock_accept_errors_total`,
`agentenv_vsock_connect_duration_seconds`,
`agentenv_vsock_proxy_requests_total`, and
`agentenv_vsock_forward_total` (service, outcome: `accepted`, `connect_error`,
`target_refused`, `invalid_preamble`) for `[vsock.forward]` traffic. Endpoint
bind/shutdown and shedding are traced with the sandbox ID and endpoint
generation. These metrics make the vsock path distinguishable from TCP during
proxy and flood tests.

## Performance reference

The cpane reference harness measured Firecracker 1.17.0-preloop.1, 4 vCPUs,
one device, and four 512 MiB flows at approximately 4.1 GiB/s guest→host and
2.3 GiB/s host→guest. Control echo latency was 22–25 µs p50 while idle, about
116 µs p99 during guest→host bulk, and about 750 µs p99 during host→guest bulk.
These are transport baselines, not promises for the full HTTP proxy; proxy
benchmarks must record p50/p99 separately for TCP and vsock and retain a
regression threshold with enough margin for shared-host noise.

The isolated G0 snapshot/restore proof and the relay's fake-muxer tests cover
transport reset, concurrency, shedding, malformed handshakes, idle handling,
and host-flood headroom. Full server-level `aenv exec`/`aenv connect` validation
requires a privileged container with its own network namespace on cpane; it
must not run a second AgentENV server in cpane's production host namespace.

## Continuous integration

`.github/workflows/vsock-tests.yml` runs on changes to the transport, the guest
tools image and the harness, and on dispatch. It runs the two host-only tests
(`tests/vsock_fixture.rs`, `tests/vsock_fd_limit.rs`) that no other job covers,
then `make test-vsock-e2e`: the harness in its privileged container on a runner
that already has KVM, ublk and tun, with the default groups `s1,s3,s4,s5,s10,s11`
at one repeat.

The job builds the guest tools drive from `tools-image/` at the change under
test, so a relay change is exercised before a version is published, and it
provisions Firecracker, the guest kernel, regctl and OverlayBD from
`config/deps_manifest.toml`. That makes the manifest's downloadable pins part of
CI: a kernel or runtime that cannot be fetched, or whose digest does not match,
fails here. The container shares the runner's PID namespace
(`VSOCK_E2E_PID_HOST=1`), which ublk needs before kernel 7.0; its kill patterns
are scoped to the run's own mounts.

