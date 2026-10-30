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

## Connection accounting and hostile guests

Firecracker permits at most 1023 concurrent connections on one device, shared
by both directions. Defaults reserve this budget as follows:

- 768 guest-initiated connections per sandbox, all services combined;
- 256 guest connections per service;
- 192 host-initiated connections per sandbox;
- 8192 guest connections node-wide;
- guest idle policies: git/cache 60 seconds, host-services 300 seconds, and no
  host-broker idle cutoff for envd or shell;
- 5 seconds for a host CONNECT handshake. An optional hard guest lifetime
  backstop is disabled by default (`max_connection_lifetime_secs = 0`).

The caps are enforced on the host because a hostile guest can bypass the
relay and dial Firecracker directly. A service, sandbox, or node cap is shed
by closing the accepted stream immediately. Host connections have a separate
permit pool, leaving headroom for exec/connect/shell even while a guest floods
its own ports. Every admitted guest connection owns all three permits; task
abort drops the stream and releases them.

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

### Threat model and trust boundaries

The guest kernel, guest processes, relay, and every byte received on a vsock
stream are attacker-controlled. The host broker, Firecracker process, work
directory, service registry, authorization layer, and envd are trusted. The
boundary is enforced by:

- a private 0700 sandbox work directory and 0600 service socket files;
- relative per-sandbox UDS paths rather than a shared CID or global socket;
- fixed service ports and no arbitrary host-path/port API;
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
`agentenv_vsock_connect_duration_seconds`, and
`agentenv_vsock_proxy_requests_total`. Endpoint bind/shutdown and shedding are
traced with the sandbox ID and endpoint generation. These metrics make the
vsock path distinguishable from TCP during proxy and flood tests.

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
