# Runtime Node Configuration

AgentENV reads configuration from a TOML file. The default path is `config/default.toml`. Override it with:

```bash
export AENV_CONFIG_PATH=/path/to/config.toml
# or
cargo run --bin server -- --config /path/to/config.toml
```

## Global Settings

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `home_path` | string | `"/var/lib/aenv"` | Base directory for local AgentENV state. Overridden by `AENV_HOME_PATH` |
| `runtime_path` | string | `"/run/aenv"` | Base directory for transient namespace and daemon-socket state. Overridden by `AENV_RUNTIME_PATH` |
| `deps_path` | string | `"$AENV_HOME/deps"` | Root directory for auto-downloaded runtime assets. Overridden by `AENV_DEPS_PATH` |
| `virtualization_mode` | `"kvm"` or `"pvm"` | `"kvm"` | Virtualization mode for this node. Keep the default unless following the [PVM Deployment](../deployment/pvm.md) guide. Overridden by `AENV_VIRTUALIZATION_MODE` |

Snapshots and paused sandboxes can only be restored in the mode in which they
were created.

`$AENV_HOME` is a literal placeholder in state-path values, not a shell
environment variable. AgentENV replaces it with the resolved `home_path` after
applying `AENV_HOME_PATH`; `ublk.daemon_socket_path` additionally supports
`$AENV_RUNTIME`, which resolves to `runtime_path`. Relative paths without these
placeholders are resolved against the directory containing the configuration
file.

Packaged runtime dependency versions and download URLs live in
`config/deps_manifest.toml`. Only the dependencies for the selected mode are
installed. User configuration should contain runtime behavior and explicit
local path overrides, not the default dependency catalog.

## `[firecracker]`

Firecracker VM binary and boot configuration.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `version` | string | manifest value | Optional Firecracker release override for auto-download. The archive is verified against the bundled manifest SHA-256 for this architecture, so a different release fails unless its archive has that digest. For another build, use `binary_path` with `runtime_id` and a `runtimes` entry |
| `url` | string | manifest value | Optional download URL template override with `{version}` and `{arch}` placeholders. The bundled manifest SHA-256 still verifies the downloaded archive |
| `binary_path` | string | derived from manifest/config version | Explicit path to the default `firecracker` executable. Setup skips the Firecracker download and requires a readable, non-empty, executable regular file. Requires `runtime_id` and a `runtimes` entry for that key naming the same path, with its SHA-256; a conflicting entry fails startup |
| `runtime_id` | string | manifest/`version` value | Immutable build key recorded in captured snapshots. Required with `binary_path`; for a managed default it must equal the install version. Keys are 1–128 ASCII letters, digits, `.`, `_`, or `-`, and not `.` or `..`; invalid keys fail at startup |
| `runtimes` | table | unset | Administrator-trusted builds keyed by `runtime_id`, each with `binary_path` and `sha256`. `sha256` is the SHA-256 of the executable bytes, not the archive. It is trimmed and lowercased at load; anything other than 64 hex digits fails startup. Entries are needed for custom binaries, non-default builds, and explicit legacy provenance |
| `legacy_runtime_id` | string | unset | Build key for captures created before runtime provenance was recorded. Such captures fail closed until this key has a verified `runtimes` entry, which is required at restore time. Never inferred from semver or a persisted executable path |
| `boot_args` | string | `"console=ttyS0 reboot=k panic=1 pci=off init=/init …"` | Complete kernel command line. The shipped default also includes DAMON memory-reclaim and free-page-reporting parameters; see `config/default.toml` for the full value. |
| `allowed_extra_boot_args_prefixes` | array of strings | `[]` | Allowed prefixes for `extraBootArgs` on cold-start sandboxes. If empty, no request-provided extra boot args are appended |
| `socket_timeout_secs` | integer | `3` | Max seconds to wait for the Firecracker API socket |
| `socket_poll_ms` | integer | `1` | Poll interval (ms) for checking socket availability |
| `work_dir` | string | `"$AENV_HOME/firecracker-work"` | Parent directory for per-sandbox Firecracker work directories. These dirs contain runtime sockets, symlinks, local logs, and writable OverlayBD upper layer data such as `overlaybd/upper.data` and `overlaybd/upper.index` |
| `serial_dir` | string | `"$AENV_HOME/logs/serial"` | Directory for persistent Firecracker logs when enabled (per-sandbox subdirectories). Setting this path alone does not enable logging |
| `log_level` | string | unset (disabled) | Optional Firecracker log level (`Error`, `Warning`, `Info`, `Debug`, `Trace`, case-insensitive). A non-empty value enables `firecracker.log` and stdout/stderr capture in each sandbox's log directory. Empty/unset discards stdout/stderr and creates no log files or per-sandbox log directories. Explicit Rust stdout/stderr destinations still enable the requested stream |
| `cpu_affinity` | string | unset | Optional cpuset for the Firecracker process, as ranges and lists (`0-15`, `0,2,4,6`, `0-3,8-11`). When set, the spawned process is pinned with `sched_setaffinity` and its vCPU threads inherit the mask, which keeps sandboxes on performance cores on a hybrid (P/E) host. Unset leaves scheduling to the kernel. An unparsable value is reported when a sandbox starts |

Runtime identity. Each capture records its build key and the SHA-256 of the
executable bytes that ran. Published snapshots and paused sandboxes resume only
with that build: a missing or mismatched executable fails before VM state loads,
and AgentENV never converts VM state to another build. Keep every build a capture
uses installed side by side, and never overwrite its directory. Setup does not
re-verify an executable or archive that is already present, but every launch
verifies the executable it resolves against its pin.

Pins. The managed default is pinned by the bundled release in
`config/deps_manifest.toml`: `sha256` verifies the downloaded archive, which also
covers the `cpu-template-helper` extracted beside the executable, and
`executable_sha256` pins the installed executable for the active architecture. A
managed default without an executable pin for the active architecture fails when
used. Every other build, including a custom `binary_path`, needs a `runtimes`
entry with the executable's SHA-256. Legacy entries are checked at restore time,
not at startup.

## `[kernel]`

Linux kernel image for microVMs.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `version` | string | manifest value | Optional kernel version override for auto-download. The downloaded image is verified against the bundled manifest SHA-256 for this architecture |
| `url` | string | manifest value | Optional download URL template override with `{version}` placeholder. The bundled manifest SHA-256 still verifies the downloaded image |
| `image_path` | string | derived from manifest/config version | Explicit path to a local `vmlinux.bin`. Setup skips the kernel download and requires this to be a readable, non-empty regular file |

Firecracker restore uses the kernel recorded in the memory snapshot, so
`image_path` and `version` only matter for cold boots and fresh template
builds, and for what the API's `kernelIsDefault` field compares a record's
kernel against. Changing them never invalidates existing snapshots or
templates.

## `[overlaybd]`

Optional override for the OverlayBD tools release that setup downloads. When the
section is omitted, the release in `config/deps_manifest.toml` is used.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `version` | string | manifest value | OverlayBD tools release; required when the section is set |
| `package_url` | string | manifest value | Download URL template for the tools archive, with `{version}` and `{arch}` placeholders |
| `url` | string | unset | Fallback for `package_url` |

## `[tools]`

Tools drive image used to boot the AgentENV control plane inside each microVM.
The default release is selected automatically; most deployments can leave this section unchanged.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `version` | string | manifest value | Immutable SemVer release of the complete tools drive; custom distributions should use a unique prerelease such as `0.1.0-custom.1` |
| `url` | string | manifest value | Optional OCI image URL template override with a `{version}` placeholder; requires an explicit `version` when set |
| `drive_path` | string | unset | Local tools ext4 source imported into the versioned dependency directory; requires an explicit `version` |
| `control_plane_port` | integer | `49983` | Port used by envd inside the guest |

Snapshots and paused sandboxes record only `tools_drive_version`. Launch and
restore fetch that version from the configured URL template when it is missing
locally. Releases must be immutable and retained for the lifetime of their
snapshots; changing the default version affects new sandboxes and templates.

OCI tools rootfs images carry `io.agentenv.tools-drive.format=oci-rootfs-v1`
(the tools Dockerfile adds it automatically). They are downloaded and converted
locally with a stable, pinned conversion contract. Converted layers live in the
versioned dependency directory, independently of image-cache eviction. Explicit
`--setup-only` prepares the default release for dependency bundles.

Native OverlayBD images keep lazy reads and automatically download tools layers
in the background after envd is ready, independently of memory and user disks.
Legacy images without the format label provide `tools.ext4`, which is downloaded
and mounted read-only. Tools are not uploaded into snapshot storage. A local
`drive_path` only identifies its declared version.

## Template Rootfs Images

User-visible rootfs images are selected at the template API layer.
`POST /v2/templates/{templateID}/builds/{buildID}` accepts an optional
`fromImage` field:

- omitted: use `[image.resolver].default_image`
- full OCI reference: use the supplied image
- short name: normalize standard Docker Hub forms such as `ubuntu:24.04`
  and `node:20`

## `[image.resolver]`

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `default_image` | string | `ubuntu:24.04` | Image used when template builds omit `fromImage` |
| `convert_standard_oci` | boolean | `true` | Convert standard OCI tar layers into local OverlayBD commits. Set `false` to require OverlayBD-native images or referrers and fail fast otherwise |
| `search_registries` | array of strings | `["docker.io", "ghcr.io"]` | Registries tried when resolving short image references |
| `allowed_registries` | array of strings | unset (no restriction) | Whitelist of registry hosts (e.g. `docker.io`, `registry.example.com:5000`). **Omitting the key** imposes no restriction; an **explicit empty list `[]`** denies every registry. When set to a non-empty list, only references whose registry host is in the list resolve; any other host is rejected as a client (4xx, `ImageReferenceError`) error. See *How the three registry settings interact* below. |
| `try_referrers_overlaybd_prefixes` | array of strings | `[]` | Image reference prefixes for which AgentENV tries OCI Referrers API via `regctl` for an overlaybd-native artifact before converting a standard OCI image locally. Prefixes are matched with simple `starts_with`; include the trailing slash yourself, for example `registry.example.com/` or `registry.example.com/team/`. Requires `regctl` on `PATH`; lookup failures fall back to the source image. |

### How the three registry settings interact

Image resolution runs in two phases, and the three keys act at different points:

1. **`search_registries` — completion.** Only used for *short / unqualified*
   references (e.g. `ubuntu`). Each entry is prefixed to the name to build a
   list of fully-qualified candidates (`docker.io/library/ubuntu:latest`,
   `ghcr.io/ubuntu:latest`, …). Fully-qualified references skip this step.
2. **`allowed_registries` — gating.** Applied right after candidates are built,
   to *both* fully-qualified references and the candidates expanded from
   `search_registries`. Candidates whose registry host is not whitelisted are
   dropped; if none remain, the reference is rejected with a 4xx error. In
   effect the resolvable set of short-name hosts is the **intersection** of
   `search_registries` and `allowed_registries` — e.g. searching `docker.io`
   and `ghcr.io` while only allowing `ghcr.io` resolves short names to
   `ghcr.io` only.
3. **`try_referrers_overlaybd_prefixes` — per-candidate optimization.** Runs
   later, while resolving an *already-permitted* candidate: after its manifest
   is fetched, AgentENV may query the OCI Referrers API on the **same**
   registry/repository for an overlaybd-native artifact. Because referrer
   lookups never leave the source image's own host, they are implicitly
   covered by `allowed_registries` — no separate whitelist entry is needed for
   referrers.

   Two referrer `artifactType`s are recognized, in this order:

   | `artifactType` | Produced by |
   |-----|-----|
   | `application/vnd.containerd.overlaybd.native.v1+json` | accelerated-container-image (`obdconv`) |
   | `application/vnd.azure.artifact.streaming.v1` | Azure Container Registry artifact streaming (`az acr artifact-streaming create`) |

   Both point at an overlaybd-native manifest; only the discovery label
   differs. The referrer manifest is re-validated after it is fetched, so a
   referrer that is not actually overlaybd-native is rejected rather than
   used. Turbo-OCI referrers
   (`application/vnd.containerd.overlaybd.turbo.v1+json`) are never selected —
   AgentENV's overlaybd runtime does not implement the turbo read path.

   To stream from ACR, add your registry (with the trailing slash) to the
   list, e.g. `try_referrers_overlaybd_prefixes = ["myregistry.azurecr.io/"]`.

## `[image.cache]`

Node-local cache root for resolved and converted user images.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `root_dir` | string | `"$AENV_HOME/image-cache"` | Root directory for AgentENV image-cache artifacts |
| `capacity_gb` | integer | `100` | Budget for capacity-driven eviction of converted commits and persistent source OCI blobs. Enforced only when `[image.cache.gc].enabled` is `true`: background GC evicts least-recently-used source configs and verified source blobs once combined usage crosses the high watermark, down to the low watermark. Unset = no capacity cap. |

## `[image.cache.gc]`

Background hard-commit garbage collection for the image cache. When enabled,
each pass reconciles metadata from the on-disk source configs and then deletes
hard-commit objects that are no longer rooted by source configs, held by
image-cache leases, or referenced by the in-process running set. Committed
snapshots are durable repository state and do not pin ImageCache
commits. With `capacity_gb` set, GC evicts least-recently-used source configs
and verified source OCI blobs over the combined high watermark so hard-commit
and source-blob GC can reclaim space.

In-flight image and template builds are image-cache leases. A build holds every
cache-owned commit its resolved image config references from the moment it
starts using the config until it publishes or fails, so a maintenance pass that
capacity-evicts the source config mid-build cannot delete the commits the build
still needs to publish. The hold lives in the transient `operation` namespace.
A failed build's hold is released asynchronously and best-effort, and a hold
stranded by a crash is cleared by the startup reconcile when GC is enabled and
that reconcile succeeds (the maintenance task only starts after it succeeds).
The conversion hold and the build hold are separate records taken under
different locks, so their hand-off is not atomic; a resolve that just touched
its source config cannot be evicted inside that gap under the default
`min_age_secs = 600` floor, while `min_age_secs = 0` reopens that pre-existing
race.

Rollout: the protection starts with the process that runs the build, so
replacing the binary does not retrofit a hold into builds already running under
the old process. Let in-flight builds finish (or fail) before restarting. The
maintenance task's first tick is immediate, so a restarted node can reclaim
entries the old process left unrooted within seconds of startup. Rolling back
restores the mid-build eviction behaviour.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `enabled` | bool | `true` | Enable the background image-cache GC task |
| `interval_secs` | integer | `1800` | Seconds between GC passes (a value `<= 0` falls back to the default) |
| `min_age_secs` | integer | `600` | Minimum time since last use before a source config **or a verified source OCI blob** is eligible for capacity eviction (the LRU floor); both eviction passes in `run_maintenance` share the same floor |
| `high_watermark_ratio` | float | `0.95` | Begin capacity eviction once combined converted-commit and persistent source-blob bytes exceed `capacity_gb` × this ratio. Clamped to `(0, 1]` |
| `low_watermark_ratio` | float | `0.70` | Evict down to `capacity_gb` × this ratio once the high watermark trips. Clamped to `(0, high_watermark_ratio]` |

Capacity-driven eviction runs only when `[image.cache].capacity_gb` is set;
otherwise the GC still reclaims unreachable commits but performs no watermark
eviction.

## `[image.cache.remote_blocks]`

Overlaybd registryfs_v2 remote block cache settings. The directory is always
`<image.cache.root_dir>/remote-blocks`.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `max_size_gb` | integer | `100` | Maximum size of the overlaybd remote block cache in GiB. This value is written to generated overlaybd `cacheConfig.cacheSizeGB` |
| `open_evict_idle_secs` | integer | `600` | Idle age in seconds after which a cache entry held open by a running sandbox may have its cached blocks reclaimed under capacity pressure. The entry is kept and refills on demand; `0` disables open-entry eviction. Written to generated overlaybd `cacheConfig.openEvictIdleSecs` and applies to both `remote-blocks` and `memory-blocks` caches |

Block-cache lifecycle is logged at INFO under the `overlaybd::backend::cache`
target, which the daemon and server default log filters admit:

- `loaded cache entry from disk` at daemon start, one line per entry on disk
  with its cached bytes, so a restart shows whether the cache survived.
- `cache entry opened` on the first open of each entry per process, with
  `kind=created` (no cache state existed, a cold fill follows) or
  `kind=attached` (reuses an entry loaded from disk or opened earlier).
  `cache entry first source fill since process start` marks the start of a fill.
- `cache entry evicted` and `cache entry blocks reclaimed`, each with `reason`
  (`disk_pressure`, `size_cap`, `mmap_gc`, `idle_reclaim`, `explicit_delete`,
  `explicit_size`, `global_reset`, `rename`), the released bytes, the entry's
  idle age, and `fs_free_bytes` as sampled by the latest eviction pass.
- `file cache disk pressure changed` when cache-filesystem free space crosses
  the 128 MiB eviction threshold; rate-limited to one line per 10 seconds.

Counters on the daemon metrics endpoint (`daemon_metrics_listen_addr`):
`agentenv_overlaybd_cache_evictions_total{reason}`,
`agentenv_overlaybd_cache_evicted_bytes_total{reason}`,
`agentenv_overlaybd_cache_entry_opens_total{kind}`, and
`agentenv_overlaybd_cache_source_fills_started_total`.

Resolved image data is cached under:

```text
<image.cache.root_dir>/
  commits/
    <sha256-commit-digest>/
      overlaybd.commit
                  # full overlaybd commit store shared by OCI conversion and download
  indexes/        # OCI layer + conversion context -> overlaybd commit descriptor
  remote-blocks/  # overlaybd-native remote block cache
  configs/         # resolved image configs
    <slug>-<hash>-image.json
```

## `[sandbox_proxy]`

Optional host-based data-plane routing for sandbox services.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `domains` | array of strings | `[]` | DNS domains accepted by the server for host-based proxy URLs shaped like `{port}-{sandboxID}.{domain}`. The first configured domain is returned in sandbox create/detail responses as `domain`. |

When `domains` is empty, the server still supports `/proxy` and routing-header
proxy requests, but does not classify requests by `Host`. Domains are normalized
to lowercase, deduplicated, and must be valid DNS names. The configured order is
preserved because `domains[0]` is the advertised sandbox domain.

Environment variable override:

- `AENV_SANDBOX_PROXY_DOMAINS`

## `[network.egress]`

Node-level sandbox egress guardrails. These rules are installed before
per-sandbox `allowOut` / `denyOut` rules, so sandbox API requests cannot
override them.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `always_denied_cidrs` | array of IPv4 CIDR strings | `["10.0.0.0/8", "100.64.0.0/10", "127.0.0.0/8", "169.254.0.0/16", "172.16.0.0/12", "192.168.0.0/16"]` | Destination CIDRs that are always rejected from sandboxes before user egress policy is evaluated. Deployments can remove selected RFC1918 ranges when sandbox egress to those destinations is required. |

## `[network.internal]`

AgentENV-internal sandbox address plan. Change these only when the defaults
overlap with host or deployment network ranges.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `host_interaction_cidr` | IPv4 CIDR | `10.11.0.0/16` | Per-slot host interaction address pool. Must contain at least 32768 addresses. |
| `veth_cidr` | IPv4 CIDR | `10.12.0.0/16` | Per-slot namespace veth pair pool. Must contain at least 65536 addresses. |

The two configured CIDRs must not overlap each other or AgentENV's fixed VM tap
link `169.254.0.20/30`. These networks are also treated as reserved sandbox
egress destinations regardless of `always_denied_cidrs`.

## `[machine]`

Default VM resources for sandboxes.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `mem_size_mib` | integer | `1024` | Guest RAM in MiB |
| `vcpu_count` | integer | `2` | Number of virtual CPUs |

## `[machine.disk_rate_limit]`

Per-sandbox disk I/O limits, applied through Firecracker's virtio-blk rate limiter.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `enabled` | boolean | `false` | Enable per-sandbox disk I/O rate limiting |
| `bandwidth_bytes_per_sec` | integer | `0` | Sustained disk bandwidth limit in bytes per second; `0` means unlimited |
| `bandwidth_burst_bytes` | integer | `0` | One-time bandwidth burst in bytes, granted once when the VM starts (Firecracker's `one_time_burst`). It is consumed before the sustained bucket and never replenished, so it only absorbs the initial I/O spike. Requires `bandwidth_bytes_per_sec` |
| `iops` | integer | `0` | Sustained IOPS limit; `0` means unlimited |
| `iops_burst` | integer | `0` | One-time IOPS burst, granted once when the VM starts. Consumed before the sustained bucket and never replenished. Requires `iops` |

## `[envd]`

In-guest `envd` daemon settings.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `version` | string | `"0.5.15"` | Expected envd version baked into the tools drive image |
| `init_timeout_secs` | integer | `60` | Max seconds to wait for envd to become ready after VM start |
| `poll_ms` | integer | `3` | Poll interval (ms) for envd health check retries |

## `[sandbox]`

Sandbox control communication settings.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `access_token_hash_seed` | string | auto-generated | Optional override for the secret used to derive sandbox envd and traffic access tokens. When unset, normal server startup creates and reuses `$AENV_HOME/secrets/sandbox-access-token-hash-seed`. Configure an explicit shared value for clustered deployments. |
| `clone_reseal` | boolean | `true` | Reseal every sandbox restored from a snapshot before it becomes reachable: fresh host entropy for the guest CRNG, a new machine-id, hostname and boot_id, and the host clock. Environment variable: `AENV_SANDBOX_CLONE_RESEAL`. Read at startup: changing it needs a server restart. |
| `clone_reseal_timeout_secs` | integer | `10` | Hard deadline for one clone reseal (seconds, must be at least 1). The reseal runs inside sandbox readiness, which holds the drive-owner reconcile lock, so a wedged guest fails the start instead of stalling launches. Environment variable: `AENV_SANDBOX_CLONE_RESEAL_TIMEOUT_SECS`. |

`clone_reseal` is a debugging switch. With it off, every sandbox restored from one snapshot shares that snapshot's CRNG stream, machine-id, hostname and boot_id; see [Clone Reseal](../concepts/snapshots/clone-reseal.md). It does not change the snapshot format. In-server latency is not benchmarked yet; the development numbers are guest round trips measured through the CLI.

The managed seed is node-local persistent state and must be included in backups of `$AENV_HOME`. AgentENV refuses to generate a replacement when persisted secure or private-ingress sandboxes exist. An explicit environment or TOML value takes precedence over the managed file; changing that effective value invalidates existing sandbox access tokens.

Configure `AENV_SANDBOX_ACCESS_TOKEN_HASH_SEED` with the same value on every runtime node in a clustered deployment. Standalone runtime nodes use their managed seed when it is unset.

## `[vsock]`

Opt-in virtio-vsock transport for KVM sandboxes. All traffic remains on TCP
when `enabled = false` (the default). This feature is not validated on PVM.
Only newly booted sandboxes whose common config records a vsock device use it;
existing snapshots and paused states without that field remain TCP-only.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `enabled` | boolean | `false` | Attach one Firecracker vsock device and start the host broker for newly booted sandboxes. A setup failure fails the launch closed. |
| `required` | boolean | `false` | Require vsock instead of treating it as an optional transport. Requires `enabled` and at least one consumer (`proxy_envd` or a `[vsock.forward]` target); it never enables the transport implicitly and fails closed. Cold boots add `aenv.vsock=required` and the guest refuses to start when AF_VSOCK is unavailable. A snapshot launched from a template is refused unless it records a vsock device, this node's supported kernel version and a capture-time relay probe; that check reads recorded metadata only. |
| `proxy_envd` | boolean | `false` | Use vsock only for reverse-proxy requests whose target is the sandbox control-plane port. Requires `enabled` and `tools.control_plane_port = 49983` because the shipped relay is fixed to 49983; other proxy traffic remains TCP. |
| `max_guest_connections` | integer | `768` | Per-sandbox cap for guest-initiated connections across all registered services. Leaves headroom below Firecracker's 1023-device limit. |
| `max_connections_per_service` | integer | `256` | Per-sandbox cap for one guest-to-host service. Excess connections are closed immediately; accept loops never wait. |
| `max_host_connections` | integer | `192` | Per-sandbox cap for host-initiated envd and shell connections, reserved from guest floods. |
| `max_node_guest_connections` | integer | `8192` | Node-wide cap for guest-initiated connections. |
| `git_idle_timeout_secs` | integer | `60` | Inactivity cutoff for smart-HTTP git connections. |
| `cache_idle_timeout_secs` | integer | `60` | Inactivity cutoff for cache HTTP connections. |
| `host_services_idle_timeout_secs` | integer | `300` | Inactivity cutoff for host-services RPC connections. |
| `envd_idle_timeout_secs` | integer | `0` | Reserved for relay-side policy; envd/Connect streams are not transport-idle-cut off by the host broker. |
| `shell_idle_timeout_secs` | integer | `0` | Reserved for relay-side policy; shell/SSH sessions are not transport-idle-cut off by the host broker. |
| `max_connection_lifetime_secs` | integer | `0` | Optional hostile-guest backstop. Zero keeps long-lived envd/Connect/SSH streams governed by application deadlines and keepalives. |
| `connect_timeout_ms` | integer | `5000` | Deadline for a host-to-guest Firecracker CONNECT handshake, and for dialing a `[vsock.forward]` target and writing its preamble. |
| `process_fd_budget_percent` | integer | `40` | Percent (1-90) of the process soft `RLIMIT_NOFILE` available to guest-initiated broker connections, two descriptors each. Exhaustion sheds by closing; host-initiated connections are not charged. |
| `process_fd_reserve` | integer | `128` | Descriptors subtracted from the budget for the API, Firecracker, logs and other node work. |

The guest relay's fixed ports are 5000 (git mirror), 5001 (cache), and 5003
(host services); 5002 is reserved, 5004 is shell/SSH, and envd uses
`tools.control_plane_port` (normally 49983). Ports at or above `2^30` are
never accepted. Guest services are a fixed allowlist; the guest cannot select
an arbitrary host path or port.

## `[vsock.forward]`

Optional guest-to-host host-service forwarding. Each entry is the absolute
path of a host Unix socket owned by a host service; the broker dials it for
connections arriving on that guest relay port and writes the identity preamble
`PRELOOP-HOST-SERVICE/1 <sandbox id>\n` before copying bytes full-duplex.
Entries are unused while `vsock.enabled = false`. A target that is a symlink or
not a Unix socket is refused at connect time, and a failed dial closes the
guest connection (the sandbox itself keeps running).

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `git` | string | unset | Host Unix socket for the git mirror port (5000). |
| `cache` | string | unset | Host Unix socket for the cache proxy port (5001). |
| `services` | string | unset | Host Unix socket for the host-services RPC port (5003). |

Paths must be absolute. A guest dial to a port without a configured target is
reset because no host listener is bound for it.

## `[volume]`

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `max_size_mb` | integer | `262144` | Maximum persistent volume size in MiB (256 GiB). |
| `max_volume_count` | integer | `4` | Maximum number of persistent volumes that one sandbox may mount. Must be between 1 and the Firecracker extra-drive limit. |
| `max_local_data_bytes` | integer | `0` | Byte budget for node-local volume layer data under `<volumes>/data/`. `0` disables eviction. When greater than zero, a background sweep evicts least-recently-modified backings until the directory fits the budget; committed backings are re-materialized from the repository on their next mount. Volumes that are reserved, mounted read-only, uploading, or unpublished, and volumes named by a `pending/*.json` publication record together with their parent, and any data directory holding a layer file named by a pending record, are pinned and never evicted; their bytes still count against the budget, so the budget is soft. |
| `local_eviction_interval_secs` | integer | `60` | Seconds between node-local volume data eviction sweeps. Only used when `max_local_data_bytes` is greater than zero; values below 1 are clamped to 1. |

## `[drive]`

Managed scratch drive allocation from an existing dm-thin pool. Drives stay
disabled unless `enabled = true` and `thin_pool` names a pool. When a request
cannot be served the drive API returns `503` (disabled) or `409` (capacity),
and AgentENV never falls back to sparse files or plaintext. See
[Managed Drives](../concepts/drives/index.md) for lifecycle, encryption, and
host prerequisites.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `enabled` | boolean | `false` | Master switch for `POST /drives`, drive reads/deletes, and managed attachments. |
| `thin_pool` | string | unset | Existing dm-thin pool name used for drive volumes. No-op while `enabled` is false. |
| `max_size_mb` | integer | `262144` | Maximum size of one drive in MiB (256 GiB). |
| `max_total_size_mb` | integer | `1048576` | Maximum aggregate size of retained drives in MiB (1 TiB). |
| `max_drives` | integer | `256` | Maximum number of drive records on the node. |
| `max_drives_per_sandbox` | integer | `8` | Maximum managed drives one sandbox may attach. Must be at most `max_drives`. |
| `data_usage_limit_percent` | integer | `90` | Refuse new drives when thin-pool data usage reaches this percentage. |
| `metadata_usage_limit_percent` | integer | `80` | Refuse new drives when thin-pool metadata usage reaches this percentage. |
| `metadata_reserve_blocks` | integer | `16` | Free dm-thin metadata blocks kept in reserve. |
| `luks_iter_time_ms` | integer | unset | `cryptsetup --iter-time` for the LUKS2 header of each new drive, in milliseconds. Unset keeps cryptsetup's calibrated default (about two seconds of CPU per drive creation). Only the key-derivation cost changes: the header is still LUKS2 with AES-XTS, and I/O speed after the drive is open is unaffected. Lowering it trades brute-force resistance of a stolen wrapped key for faster drive creation; the integration tests set it to 50. Must be greater than 0 when set. |
| `minimum_free_bytes` | integer | `10737418240` | Refuse new drives below this much free space on the `state_dir` filesystem (10 GiB). |
| `state_dir` | string | `"$AENV_HOME/drives"` | Durable drive catalog (`catalog.db`, RocksDB), pool-identity binding (`pool-id`), and `secrets/master.key`. Back up this directory together with the thin pool, which contains the `aenv-drive-ledger` device; never delete that ledger while drives exist. Stop the engine before copying `catalog.db`. Losing the master key makes every encrypted drive unrecoverable. |

The service user needs DAC access to `/dev/mapper/control` (a private
device-mapper namespace or owned device nodes). `CAP_SYS_ADMIN` alone is not
sufficient, and the host's global `/dev/mapper` permissions must not be
loosened. The runtime image provides `cryptsetup-bin` (`cryptsetup`) and `lvm2`
(`dmsetup`); `mkfs.ext4` comes from `e2fsprogs`. All three must be resolvable
when the drive manager initializes, even for `filesystem = "none"`. Resolution
checks fixed, root-owned locations in order (`/usr/sbin`, `/sbin`, `/usr/bin`,
`/bin`) before permitting a trusted `PATH` fallback. Child commands clear the
inherited environment and use the same fixed system `PATH`. AgentENV never
creates the thin pool.

## `[orchestrator]`

Sandbox lifecycle management.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `auto_evict_interval_ms` | integer | `1000` | Poll interval (ms) for background timeout eviction |
| `metrics_interval_secs` | integer | `15` | Guest metrics scan interval; 0 disables collection |
| `metrics_retention_secs` | integer | `3600` | Node-local in-memory guest sample retention (seconds) |
| `default_sandbox_timeout_secs` | integer | `15` | Default keep-alive timeout for sandboxes |
| `auto_resume_min_sandbox_timeout_secs` | integer | `300` | When a data-plane request targets a non-running sandbox, automatically resume it (if auto-resume is enabled) and refresh its timeout for no-less than this duration |
| `persisted_sandbox_store_path` | string | `"$AENV_HOME/persisted-sandboxes"` | Directory for persisted sandbox state |

## `[pool]`

Shared process-wide warm-pool defaults used by network slots, block devices, and pre-spawned Firecracker processes. Pools prewarm to the low watermark, then grow the refill target geometrically toward the high watermark when real acquisitions drain the pool.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `low_watermark` | integer | `2` | Initial lower bound for all enabled warm-resource pools |
| `high_watermark` | integer | `64` | Maximum idle target for all enabled warm-resource pools |

Component sections:

| Section | Key | Type | Default | Description |
|---------|-----|------|---------|-------------|
| `[pool.network]` | `enabled` | boolean | `true` | When `false`, disables the network-slot maintenance worker; slots are still created on demand |
| `[pool.network]` | `maintenance_enabled` | boolean | `true` | Enable the background network-slot maintenance worker |
| `[pool.network]` | `startup_prewarm` | boolean | `true` | Accepted but currently unused |
| `[pool.block]` | `enabled` | boolean | `true` | Enable the ublk overlaybd warm-device pool |
| `[pool.block]` | `maintenance_enabled` | boolean | `true` | Ignored: the block pool always refills at request time, because the reusable device shape depends on the image and size |
| `[pool.block]` | `startup_prewarm` | boolean | capability-based | Prewarm block devices after the first reusable image shape is known. When omitted, it is enabled only if the kernel supports `UBLK_F_UPDATE_SIZE`; an explicit value overrides detection |
| `[pool.firecracker]` | `enabled` | boolean | `true` | Enable pre-spawned Firecracker processes for snapshot resume |
| `[pool.firecracker]` | `maintenance_enabled` | boolean | `true` | Enable the background Firecracker process maintenance worker |
| `[pool.firecracker]` | `startup_prewarm` | boolean | `true` | Spawn warm Firecracker entries up to the low watermark during server startup |
| `[pool.firecracker]` | `fill_concurrency` | integer | `4` | Maximum number of warm Firecracker processes created concurrently by one maintenance refill batch |

Validation rules:

- `low_watermark <= high_watermark`
- `[pool.firecracker].fill_concurrency > 0`

### Warm pool metrics

Each warm pool exports Prometheus metrics labelled `pool="network"`, `pool="firecracker"`, or `pool="block"`. The network and Firecracker pools run in the main server process and appear on its `/metrics` endpoint; the block pool runs in `uvm-ublk-daemon` and appears on its metrics listener (`[ublk].daemon_metrics_listen_addr`, default `0.0.0.0:9103`).

| Metric | Type | Labels | Description |
|--------|------|--------|-------------|
| `agentenv_warm_pool_ready` | gauge | `pool` | Idle entries ready to hand out |
| `agentenv_warm_pool_target` | gauge | `pool` | Current refill target: starts at `low_watermark` and grows toward `high_watermark` under acquisition pressure, never shrinking within a process lifetime |
| `agentenv_warm_pool_inflight_refills` | gauge | `pool` | Refill attempts currently creating an entry |
| `agentenv_warm_pool_acquire_total` | counter | `pool`, `result` (`hit`, `miss`) | Acquire attempts. `hit` returned a warm entry; `miss` found none usable and the caller fell back to the cold path (including a Firecracker request whose runtime identity or log capture differs from the pooled processes) |
| `agentenv_warm_pool_refill_total` | counter | `pool`, `outcome` (`ok`, `failed`) | Refill attempts: one per entry created, plus the shared placeholder build of a block-pool batch. `failed` covers any error creating the entry, including a block-pool placeholder build failure |
| `agentenv_warm_pool_refill_duration_seconds` | histogram | `pool` | Time to create one entry, for both outcomes |
| `agentenv_warm_pool_entry_age_seconds` | histogram | `pool` | Time the handed-out entry spent idle in the pool, recorded on each hit (buckets from 1s to 1 day) |

The network pool is also drawn on by Firecracker pool refills, so Firecracker warm-up shows up in `pool="network"` acquire counts. Fill ratio is `ready / target`; it is undefined when `target` is zero, which happens when `low_watermark` is zero — the target only grows under acquisition pressure *below* the low watermark, so a zero watermark keeps it at zero. Sustained `miss` growth with `ready` at 0 means the pool is undersized for the launch rate, or that refills are not keeping up: check `agentenv_warm_pool_refill_total{outcome="failed"}` for refill failures and `agentenv_warm_pool_inflight_refills` / `agentenv_warm_pool_target` to tell disabled or stalled refills apart from undersizing.

## `[node_identity]`

Stable identity fields for this node. These values appear in node API responses
and scheduler heartbeats.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `node_id` | string | hostname-derived | Stable node identifier returned by the admin/node APIs |
| `cluster_id` | string (UUID) | nil UUID | Logical cluster identifier included in node snapshots |
| `service_instance_id` | string | generated UUID | Unique process/service instance identifier for the current node runtime |

## `[observability]`

Node-level observability and host metrics collection.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `enabled` | boolean | `true` | Enable the node/admin observability service. When disabled, `/nodes` returns an empty list and `/nodes/{nodeID}` returns `404` |

When observability is enabled, host CPU/memory/disk metrics are collected at request time. CPU percent is computed from two samples; the first node metrics request waits about 100ms to return a measured value.

## `[observability.scheduler_report]`

Optional scheduler heartbeat reporting for multi-node control plane integration.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `enabled` | boolean | `false` | Enable periodic scheduler heartbeat reporting. Requires `[cluster].scheduler_endpoint` |
| `interval_secs` | integer | `5` | Heartbeat report interval in seconds |

Environment variable overrides:

- `AENV_OBSERVABILITY_SCHEDULER_REPORT_ENABLED`
- `AENV_OBSERVABILITY_SCHEDULER_ENDPOINT`
- `AENV_OBSERVABILITY_REPORT_INTERVAL_SECS`

`AENV_OBSERVABILITY_SCHEDULER_ENDPOINT` overrides `[cluster].scheduler_endpoint` for the reporter process only.

## `[observability.tracing]`

OTLP trace export of sandbox lifecycle spans. Callers such as a job driver send a W3C `traceparent` (and optionally `tracestate`) with each create, resume, pause, snapshot, delete or metadata request. The node continues that trace, so one job's trace shows this node's stage breakdown: image and layer fetch (P2P or object storage), overlaybd stack, ublk attach, network slot, Firecracker spawn and restore, memory restore, and guest agent readiness. Disabled by default; when disabled no tracing layer is installed.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `enabled` | boolean | `false` | Export lifecycle spans over OTLP/HTTP protobuf |
| `otlp_endpoint` | string | `"http://127.0.0.1:4318/v1/traces"` | Full OTLP/HTTP traces URL. `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` overrides it. The node never holds a backend token: point it at a local relay that adds authentication and forwards |
| `root_ratio` | float | `0.0` | Share of root traces recorded when a request has no `traceparent`, from `0` to `1` |
| `service_name` | string | `"agentenv"` | Resource `service.name` on exported spans |
| `headers` | table | unset | Extra HTTP headers on every export request. `OTEL_EXPORTER_OTLP_HEADERS` adds to them, which keeps tokens out of the config file |

Sampling is `ParentBased(root = TraceIdRatio(root_ratio))`: a request whose `traceparent` has the sampled flag is exported, one whose parent is unsampled is not, and one with no parent follows `root_ratio`. The caller decides sampling, so the default `0.0` exports only traces a caller already sampled.

Only spans from `agentenv*` targets at INFO and above are exported (events at WARN and above attach to their span as span events). Spans carry `sandbox_id`, `template_id` and the sandbox's `preloop.attr.*` metadata labels as attributes, never as metric labels. The resource carries `service.name`, `host.id` (from `/etc/machine-id` when readable, otherwise the node id), and anything in `OTEL_RESOURCE_ATTRIBUTES`.

A lifecycle request produces an HTTP request span named `METHOD /route`, the generated handler span below it, the orchestrator's lifecycle span (`create_sandbox`, `resume_sandbox`, `pause_sandbox`, `capture_snapshot`, ...) and a child span per stage with the stage's name, for example `load_snapshot`, `attach_rootfs`, `setup_network`, `start_firecracker`, `load_vm_state` and `resume_vcpus`.

For real Firecracker create/resume/snapshot lifecycles, the ublk daemon must have its warm-device pool enabled. Set `[pool.block].enabled = true` and `[pool.block].startup_prewarm = true` explicitly when tracing or restoring snapshots in a deployment-specific configuration; otherwise a resume can fail with `daemon: acquire overlaybd failed: warm pool not enabled` before the lifecycle stages run. This is not needed by `--backend mock`.

Environment variable overrides:

- `AENV_OBSERVABILITY_TRACING_ENABLED`
- `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`
- `AENV_OBSERVABILITY_TRACING_ROOT_RATIO`
- `AENV_OBSERVABILITY_TRACING_SERVICE_NAME`

The exporter also honors the standard `OTEL_EXPORTER_OTLP_HEADERS`, `OTEL_RESOURCE_ATTRIBUTES`, `OTEL_EXPORTER_OTLP_TIMEOUT` and `OTEL_BSP_*` variables. Export failures are logged by the OpenTelemetry SDK at the `opentelemetry` log target and never affect requests; spans queue in a bounded buffer and drop when it is full.

## `[cluster]`

Shared cluster-level service endpoints.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `scheduler_endpoint` | string | unset | gRPC endpoint for the scheduler, for example `"http://127.0.0.1:9090"`. Used by scheduler heartbeat reporting and P2P peer discovery. |

## `[p2p]`

> **Experimental:** P2P has not been tested in production. Keep it disabled in
> production unless the deployment accepts that operational risk.

Project-wide artifact transport configuration. The transport is disabled by
default. When enabled, it is used by the overlaybd P2P HTTP facade and by
snapshot publication/runtime resolution as an optional acceleration path.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `enabled` | boolean | `false` | Enable the P2P artifact transport. When false, AgentENV uses `DisabledP2pTransport`, so lookups miss and publishes are no-ops. |
| `transport` | string | `"iroh"` | Transport backend. Supported values are `"disabled"` and `"iroh"`. Ignored while `enabled = false`. |
| `store_dir` | string | `"$AENV_HOME/p2p/store"` | Local store used by the transport backend. Relative explicit paths are resolved against the config file directory. |
| `listen_addr` | string | `"0.0.0.0:0"` | Optional local listen address for the embedded transport endpoint. Port `0` lets the OS choose a free port. |
| `lookup_timeout_ms` | integer | `5000` | Timeout for one artifact catalog lookup against a peer. |
| `fetch_timeout_ms` | integer | `30000` | Timeout for fetching one artifact from a peer. |
| `peer_discovery_refresh_interval_secs` | integer | `5` | Interval for refreshing peer endpoints from scheduler. Values below one second are clamped to one second. |
| `reannounce_interval_secs` | integer | `21600` | Interval for best-effort re-announcement of every locally published artifact key to the scheduler. `0` disables the periodic loop; publish and remote-fetch announcements still happen immediately. |

Schedulers that index artifacts expire a key some time after its last `RecordP2pArtifact`
call, so an artifact that is never published or fetched again would silently drop out of the
index while it is still on disk. The re-announce loop records every key in the local published
catalog on this interval (with jitter up to 10% to spread nodes that start together), and runs
one pass as soon as the catalog loads at startup so a scheduler that restarted or lost its
index relearns the node's artifacts without waiting a full interval. The default of six hours
gives a 24-hour expiry window at least three announcements and tolerates two missed rounds.
Re-announcement is best-effort: failures and timeouts are logged and the pass continues, and
shutdown stops the loop after the pass in flight. Schedulers may cap the number of indexed
rows per node; re-announcement walks the catalog in store order, so a node above the cap keeps
its most recently announced keys indexed.

## `[custom_extension]`

Custom extension service configuration. When `url` is unset, the integration is fully disabled. See [Custom Extension](../concepts/custom-extension/index.md).

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `url` | string | unset | HTTP base URL of the custom extension service. When set, AgentENV invokes sandbox lifecycle hooks under `POST {url}/sandbox-hook/*`. |
| `timeout_ms` | integer | `5000` | Timeout for each custom extension HTTP call, in milliseconds. |

## `[snapshot]`

Snapshot storage/build configuration.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `local_cache_path` | string | `"$AENV_HOME/snapshot-local-cache"` | Manager-owned node-local snapshot artifact/cache root. Relative explicit paths are resolved against the config file directory. |
| `repository_backend` | string | `"posix_fs"` | Snapshot repository backend. Supported values: `"posix_fs"` and `"oss"` |
| `p2p_enabled` | boolean | `true` | When enabled, the snapshot manager publishes committed snapshots to the P2P transport and attempts to resolve from it before falling back to the repository backend. |

Environment variable overrides:

- `AENV_SNAPSHOT_LOCAL_CACHE_PATH`

## `[snapshot.image_publish]`

Source-registry image publication. Only takes effect when `snapshot.repository_backend = "oss"`.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `enabled` | boolean | `false` | When enabled, publishing a snapshot also pushes its rootfs as an OverlayBD-native OCI image tag `agentenv-snapshot-{snapshot_id}` to the original source registry. Requires source images to be OverlayBD-native in that registry and push credentials in the Docker config (`~/.docker/config.json`). Existing remote layers are referenced by digest; only new delta layers are uploaded. The published reference is exposed as `imageRef` in snapshot APIs. Memory and VM-state artifacts always remain in the snapshot repository. |

## `[snapshot.publish_compression]`

Publish-time compression for snapshot layers uploaded to OSS/ACR. Local layers
always stay raw, so local resume pays no decompression cost; enabled by default,
memory layers and incremental read-write layers are compressed once as they
are uploaded, cutting network bytes for cross-node resume. This is the only
compression switch; the legacy capture-time knobs under `[memory_snapshot]`
and `[template_build]` were removed from the configuration schema.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `enabled` | boolean | `true` | Compress memory layers and incremental read-write layers when uploading them to OSS/ACR. |
| `algorithm` | string | `"lz4"` | Compression algorithm. Valid values are only `lz4` and `zstd`. |
| `workers` | integer | `1` | Number of blocking threads used to compress 4 KiB blocks within a layer. `1` is sequential; higher values run in parallel without changing the output layout. Clamped to 64. |

Known impact: compressed layers are recorded without a layer uuid (ZFile
layers carry no LSMT uuid), so P2P uuid-keyed acceleration does not apply to
them. Snapshot P2P publication also skips digest-keyed advertisements for
local raw layers whose digest is absent from the committed record — the
record names the compressed bytes, so the raw digest key would never be
looked up by consumers.


## `[snapshot.memory_startup_pack]`

Optional startup-memory trace recording and best-effort prefetch for both
`oss` and `posix_fs` repositories. It is disabled by default. Publishing never
waits for recording: a completed trace is encoded as a SHA-256-verified
manifest and attached to the already committed snapshot. Snapshots without a
descriptor, with a missing/corrupt manifest, or with a failed prefetch always
resume through the ordinary on-demand path.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `enabled` | boolean | `false` | Record a first-touch trace after capture and persist a manifest when recording succeeds. |
| `record_min_window_ms` | integer | `200` | Minimum recorder observation window after its first read. |
| `record_quiet_ms` | integer | `300` | Stop recording after this quiet interval. |
| `record_max_window_ms` | integer | `2000` | Hard recorder observation-window cap. |
| `record_budget_secs` | integer | `10` | Best-effort recording budget; it never blocks the snapshot publish. |
| `max_pack_bytes` | integer | `1073741824` | Maximum recorded page-data budget and POSIX logical prefetch budget. |
| `consume_enabled` | boolean | `false` | Enable resume-time prefetch; leave disabled for rollout and A/B comparisons. |
| `consume_timeout_secs` | integer | `30` | Deadline for queueing and dispatching further prefetch reads; an in-kernel read may outlive it. |

For POSIX, the resolver hands the normal sandbox start path a `LocalPath`
manifest. After acquiring the actual shared memory ublk device, the executor
reads its logical manifest ranges through a buffered device handle, concurrently
with recovery. This warms the device page cache used by Firecracker, rather
than the separate cache of lower-layer files. Each run uses one reader and a
1 MiB buffer; at most four readers run process-wide. In-flight sharing includes
the manifest digest and live device generation.

Cancellation and the time budget stop dispatch of subsequent reads. An already
executing kernel read cannot be interrupted. Stop and retry wait up to the sandbox
socket timeout for prefetch cleanup; after that it continues in the background,
retaining the device lease until the read finishes. `O_DIRECT`
(`io_engine = 2`) remains explicitly skipped pending validation of that lower-I/O
configuration with device prefetch; this is not a claim that device page cache
is bypassed. The configured I/O engine is never changed. OSS retains its existing
physical-range planner and executor. Prefetch is not a correctness dependency.

## `[backend.posix_fs]`

POSIX filesystem-backed snapshot repository configuration. This section is used when `snapshot.repository_backend = "posix_fs"`.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `snapshot_store` | string | `"$AENV_HOME/snapshot-store"` | Root directory for durable committed snapshot repository state. Relative explicit paths are resolved against the config file directory. |

Environment variable overrides:

- `AENV_SNAPSHOT_STORE`

## `[backend.oss]`

OSS-backed snapshot repository configuration. This section is required when `snapshot.repository_backend = "oss"`.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `endpoint` | string | none | OSS endpoint URL, for example `"https://oss-cn-hangzhou.aliyuncs.com"` |
| `bucket` | string | none | OSS bucket name used for committed snapshot state |
| `prefix` | string | empty | Optional object key prefix under the bucket |
| `credential_process` | string | unset | External command used to fetch OSS credentials. Use a plain executable-plus-args form without shell expansion, pipes, or command substitution so it behaves consistently across AgentENV and overlaybd credential consumers |
| `access_key_id` | string | unset | Static OSS access key ID. Required when `credential_process` is not set |
| `access_key_secret` | string | unset | Static OSS access key secret. Required when `credential_process` is not set |
| `security_token` | string | unset | Optional session token paired with static access key credentials |
| `region` | string | none | Region passed to the S3-compatible object-store client; required for current OSS backend |
| `addressing_style` | string | auto-detect | Bucket addressing style, `"virtual"` or `"path"`. When unset, the backend auto-detects: Alibaba OSS and bucket-in-endpoint hosts use virtual-host style, other endpoints default to path style. Set either value when a provider's required or preferred style differs from the detected default |
| `cache_max_size_gb` | integer | `10` | Maximum size of the node-local OSS artifact cache in GiB |

Notes:

- `credential_process` and static access key settings are mutually exclusive in practice; when `credential_process` is set, the backend ignores static credential fields.
- `credential_process` should be written as a portable argv-style command line. Avoid `$VAR`, backticks, `$(...)`, pipes, and shell builtins.
- Although the config section is still named `oss`, the runtime path is implemented via a shared S3-compatible client, so `region` must be configured.
- Leave `addressing_style` unset when endpoint-based detection is correct. Set it to `"virtual"` or `"path"` when the provider's required or preferred style differs from the detected default; for example, some Tigris or Cloudflare R2 deployments use virtual-host addressing.
- The setting covers both halves of the data path: the snapshot repository client (metadata and artifact upload/download) and the generated OverlayBD runtime config (`ossConfig.defaultAddressingStyle`), which the runtime uses when reading remote managed snapshot layers during sandbox restore.

For an S3-compatible provider where virtual-host addressing is required or preferred — for example [Tigris](https://www.tigrisdata.com/docs/) — set `addressing_style` explicitly:

```toml
[backend.oss]
endpoint = "https://t3.storage.dev"
bucket = "agentenv-snapshots"
region = "auto"
addressing_style = "virtual"
```

### Durability requirement for the primary store

AgentENV assumes the primary object store fsyncs acknowledged writes. A
single-node RustFS 1.0.x deployment must therefore run with:

```bash
RUSTFS_DURABILITY_MODE=strict
RUSTFS_NEW_BUCKET_DURABILITY_MODE=inherit
```

Without `strict`, small objects such as volume alias and volume record JSON are
acknowledged before they reach disk, so an acknowledged alias move or record
write can be lost when the node crashes. Managed layer blobs are
content-addressed and re-uploadable, but catalog objects (aliases, records,
catalog heads, GC tracking state, and the GC lease) are not.

### `[backend.oss.fallback]` (read-only mirror)

Optional read-only mirror for the OSS backend. A site that runs a single
RustFS (or other S3-compatible) store as its primary object store can replicate
its bucket asynchronously to a durable mirror and point AgentENV here. When the
primary is unreachable, reads are served from the mirror; when it is absent, the
backend behaves exactly as before.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `endpoint` | string | none | Mirror endpoint URL. Required when the section is present |
| `bucket` | string | none | Mirror bucket name. Required |
| `prefix` | string | empty | Object key prefix under the mirror bucket. Defaults to the same key layout when empty |
| `region` | string | none | Region for the mirror, same rules as the primary |
| `credential_process` | string | unset | Credential command for the mirror. When no mirror credential is configured, the primary credentials are reused |
| `access_key_id` | string | unset | Static mirror access key ID |
| `access_key_secret` | string | unset | Static mirror access key secret |
| `security_token` | string | unset | Optional session token paired with static mirror credentials |
| `addressing_style` | string | auto-detect | Bucket addressing style for the mirror, `"virtual"` or `"path"` |
| `cooldown_secs` | integer | `30` | Seconds to keep routing reads to the mirror after the primary fails, before probing the primary again |
| `primary_timeout_secs` | integer | `5` | Per-request timeout for primary reads while a fallback is configured, so failover does not wait out the client's default timeout |

Read/write semantics:

- **Reads** (`GET`, ranged `GET`, `HEAD`/`stat`, and `LIST` used for catalog
  discovery) try the primary first and fall back to the mirror when the primary
  is unavailable: connection refused/reset, DNS failure, timeout, HTTP 5xx, or
  OpenDAL errors classified as unexpected/transient. Auth failures (`403`) and
  precondition failures never fall back.
- **`NotFound`** on the primary falls back **only** for immutable,
  content-addressed managed layer blobs (`managed-layers/<digest>`). Mutable
  objects — snapshot records, volume records and aliases, catalog heads, and
  per-snapshot artifacts — never fall back on `NotFound`, so a stale mirror
  cannot resurrect deleted or garbage-collected state or roll back a head.
- **Writes and deletes** (`PUT`, conditional `PUT`, multipart `PUT`, `DELETE`)
  always go to the primary. Conditional-write correctness (`If-Match` /
  `If-None-Match` compare-and-swap) is evaluated against the primary only. When
  the primary is down, writes fail exactly as they did before this feature.
- **Circuit breaker**: reads route to the mirror for `cooldown_secs` after a
  primary read fails with an availability error, so a burst of reads does not
  each pay a connect timeout. While the breaker is open, primary-bound calls —
  including the compare-and-swap reads behind catalog updates — fail fast with
  an availability error instead of parking behind retries × timeout. A
  successful primary call closes the breaker again.
- Data-integrity checks the primary path performs (sizes, digests, ETags) also
  apply to mirror reads.
- Every failover transition (primary → mirror and mirror → primary) is logged at
  `warn`/`info` with the error cause, and mirror reads are counted under
  `agentenv_snapshot_oss_fallback_reads_total`.

Storage health:

- `GET /storage/health` reports the store's current posture:
  `{"primary": "up"|"degraded"|"down"|null, "fallbackConfigured": bool,
  "breakerOpenUntil": <unix ms|null>, "lastError": "..."|null,
  "pendingPublishes": n}`. `primary` is `down` while the read breaker is open,
  `degraded` when reads still succeed but a recent conditional write failed
  with an availability error, `up` otherwise, and `null` when the repository
  backend has no remote object store (`posix_fs`). `pendingPublishes` counts
  host-local `*.json` records under `<volumes root>/pending/` — volume
  publications queued while the primary was unavailable.
- The same report is available on the CLI as `aenv storage health`
  (`--output json` for the raw payload).

Mirror maintenance:

- The mirror is a versioned bucket and replication preserves versions. Every
  overwritten catalog object — a volume alias move, a rewritten volume or
  snapshot record, the GC tracking state — leaves its previous version behind
  forever unless the bucket expires it. Configure a lifecycle rule on the
  mirror bucket that expires **noncurrent versions** (for example after 7
  days). Without it, mirror storage grows with every alias move even when no
  new layers are written.
- Garbage collection is per store: AgentENV never orchestrates across the
  primary and the mirror. Mirror-side GC is the same code pointed at the
  mirror endpoint, run as a second AgentENV/CLI invocation at the mirror (for
  example `aenv storage gc` with the OSS backend pointed at the mirror). Run
  it rarely; the mirror only needs space reclamation after the primary has
  deleted layers and replication has deleted them there too.

### Volume outage durability

Cache-volume outage mode uses the versioned mirror to select the newest
complete alias/record chain. The mirror must preserve S3 object versions; if
version listing is unavailable, AgentENV only accepts the current chain when
every managed layer is present. While the primary is down, volume reservations
and sealed layers are kept under `<home>/volumes/pending/` and published later
with a primary-only alias CAS.

The primary RustFS deployment MUST use strict durability so acknowledged alias,
record, and pending-publication objects survive a process or host failure:

```text
RUSTFS_DURABILITY_MODE=strict
RUSTFS_NEW_BUCKET_DURABILITY_MODE=inherit
```

Example:

```toml
[backend.oss]
endpoint = "http://rustfs.site-a.lan:9000"
bucket = "agentenv-snapshots"
region = "us-east-1"
prefix = "snapshots"
access_key_id = "..."
access_key_secret = "..."

[backend.oss.fallback]
endpoint = "https://s3.durable-mirror.example"
bucket = "agentenv-mirror-site-a"
region = "us-east-1"
prefix = "snapshots"
access_key_id = "..."
access_key_secret = "..."
cooldown_secs = 30
primary_timeout_secs = 5
```

**Known limitations**

- The mirror lags the primary because replication is asynchronous. A mirror may
  hold a volume or snapshot record whose newest layer has not replicated yet; a
  read of that missing layer then fails cleanly with an
  `ArtifactNotFound`-style error rather than hanging or returning partial data.
- The mirror is a replication of the primary bucket. When the primary is
  rebuilt empty, reads of mutable records correctly report `NotFound` (they are
  not served from the mirror), while immutable managed layers are still readable
  from the mirror. Rebuilding a site therefore restores read-only access to
  layer bytes, not to the mutable catalog.
- OverlayBD reads the managed layer **blobs** directly from an
  S3 endpoint, not through this repository client. The generated OverlayBD
  runtime config (`ossConfig.fallback`) mirrors these semantics: it reads from
  the primary endpoint and, on unavailability, from the fallback endpoint
  (`ossConfig.fallback.endpoint`), while its uploads and existence probes stay
  on the primary. See the note on `global_config_path` below.

Other path override:

- `AENV_DEPS_PATH`

Setup sysctl tuning is host-level setup. It is skipped before reading `/proc/sys`
when the server detects that it is running inside a container. Set
`AENV_FORCE_SYSCTL_TUNING=1` only for a privileged container with writable
host sysctls; otherwise configure these kernel parameters on the host.

## `[protoc]`

Protobuf compiler metadata for code generation lives in
`config/deps_manifest.toml`, not `config.toml`.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `version` | string | `"33.4"` | protoc release version |
| `url` | string | GitHub release URL | Download URL template with `{version}` and `{platform}` placeholders |

## `[ublk]`

Userspace block device configuration. Rootfs is served through an OverlayBD-backed ublk device managed by `uvm-ublk-daemon`.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `daemon_binary_path` | string | `"$AENV_HOME/ublk/uvm-ublk-daemon"` | Path to the `uvm-ublk-daemon` binary |
| `daemon_socket_path` | string | `"$AENV_RUNTIME/ublk-daemon.sock"` | Unix socket path used by the daemon |
| `daemon_log_path` | string | `"$AENV_HOME/logs/ublk-daemon.log"` | File path for daemon logs; deployments are responsible for rotation and retention |
| `daemon_metrics_listen_addr` | string | `"0.0.0.0:9103"` | HTTP listen address for daemon Prometheus metrics; empty string disables it |

Environment variable override:

- `AENV_UBLK_DAEMON_BINARY_PATH`
- `AENV_UBLK_DAEMON_METRICS_LISTEN_ADDR`

## `[ublk.overlaybd]`

OverlayBD configuration for ublk. Legacy `enabled` and `device_type` keys are ignored.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `global_config_path` | string | `"$AENV_HOME/overlaybd/overlaybd-global.json"` | Path to overlaybd global config JSON (see note below). Relative explicit paths are resolved against the config file directory. |
| `read_only` | boolean | `false` | When set to `true`, materializes the rootfs without a writable upper |
| `runtime_upper_mode` | string | `"hybridLogStructured"` | Runtime upper format for newly materialized writable rootfs OverlayBD images. Supported values are `"logStructured"`, `"hybridLogStructured"`, and `"sparse"`. Existing source uppers keep their own mode |
| `allow_shrink` | boolean | `false` | Allows an explicit cold-start `diskSizeMB` smaller than the source rootfs. Explicit sizes use MiB and must be divisible by 1024. Growth is always allowed; snapshot resume never resizes. |
| `resize_timeout_secs` | integer | `120` | Timeout in seconds for the cold-start OverlayBD resize tool. Must be greater than zero. |
| `remote_io_workers` | integer | `4` | Worker threads of the overlaybd runtime's dedicated remote-I/O runtime (OSS and registry downloads), written as `remoteIoWorkers` into generated overlaybd global configs. Must be greater than zero. |
| `download_enable` | boolean | `false` | Enables overlaybd layer-level background download for remote layers |
| `p2p_lookup_timeout_ms` | integer | `300` | Timeout for one foreground Overlaybd descriptor lookup through the localhost P2P HTTP facade. Timeout is treated as a cacheable miss. |
| `p2p_fetch_range_timeout_ms` | integer | `2000` | Timeout for one foreground Overlaybd range fetch through the localhost P2P HTTP facade before falling back to the origin registry. |

### `global_config_path` and auto-generated config

The file at the configured default path
`$AENV_HOME/overlaybd/overlaybd-global.json` is **auto-generated** by the server
at startup. The generated JSON incorporates several TOML settings —
`[image.cache].root_dir`, `[image.cache.remote_blocks].max_size_gb`,
`download_enable`, `[backend.oss]` credentials (including
`[backend.oss.fallback]`), and Docker registry credentials
detected from `~/.docker/config.json` — into a single overlaybd runtime config
file.

The server regenerates the file at `global_config_path` on every startup, so
these TOML settings always take effect automatically — any manual edits to the
generated file are overwritten on the next startup. To keep customizations,
make them through the TOML settings, not by editing the generated JSON.

## `[memory_snapshot]`

Memory snapshot overlaybd configuration. The server auto-generates the file at
the default path on every startup.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `overlaybd_global_config_path` | string | `"$AENV_HOME/overlaybd/mem-overlaybd-global.json"` | Path to the overlaybd global config used for the memory-snapshot ublk backend. Regenerated at startup (manual edits are overwritten); change only to relocate the generated file. |
| `track_dirty_pages` | bool | `true` | Enable Firecracker KVM dirty-page tracking for memory snapshots. PVM automatically disables it because this combination has not been tested. Memory snapshot packaging always uses the direct OverlayBD path. Set `AGENTENV_MEMORY_SNAPSHOT_TRACK_DIRTY_PAGES=false` to disable it. |

## `[memory_snapshot.background_download]`

Background download settings dedicated to remote memory-snapshot OverlayBD layers.
They do not change the general rootfs or attached-drive defaults. All fields are
serialized into the generated memory OverlayBD global config. Each remote layer
is filled block by block into the node-local remote file cache: the cache-owned
background-download scheduler registers one task per remote layer (deduplicated
by blob, shared across sandboxes) and downloads only chunks still missing
from the entry bitmap — each source request fetches `block_size` bytes
(aligned to whole cache blocks) and publishes the chunk's cache blocks as
soon as they land. Submission is never rejected under load — tasks run as
scheduler capacity allows, with at most `maxConcurrentFiles` layer tasks
concurrently per file-cache backend (from the generated overlaybd download
config, default 8)
and at most `concurrency` chunk reads in parallel per layer, subject to the
scheduler's `max_inflight_blocks` cap. Downloads of a
sandbox-bound device start only after envd is ready (plus `delay`), with a 20s
fallback if the ready signal is lost; while foreground remote reads are in
flight, background block reads yield to a small guaranteed floor instead of
competing at full speed. The generated memory
config leaves throttling off (`maxMBps = 0`); image configs that carry a positive
`maxMBps` keep their historical shared rate limit across the block tasks.
A completed cache block becomes visible to foreground reads as soon as it is
committed to the cache bitmap; there is no staging file, no full-file digest
check, and no switch-to-local, so a failed or canceled block simply stays
uncached and is fetched on demand by foreground reads or a later retry. The
cache is a bounded working set: blocks may be evicted under capacity pressure
and are then re-fetched on demand.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `enable` | boolean | `true` | Enables background download for remote memory-snapshot layers. |
| `delay` | integer | `0` | Delay in seconds after envd is ready before background download begins (downloads never start before envd readiness; a 20s fallback applies if the ready signal is lost). |
| `delay_extra` | integer | `1` | Exclusive upper bound for random extra delay. The default `1` ensures `delay = 0` adds no jitter. |
| `try_cnt` | integer | `5` | Retry count, with the same semantics as OverlayBD `DownloadConfig.tryCnt`. |
| `block_size` | integer | `16777216` | Background download chunk size in bytes (16 MiB): one source request fetches a chunk of this size, aligned down to whole cache blocks. The cache keeps its own smaller block size for foreground reads, so background downloads keep large-request throughput while foreground keeps fine-grained on-demand reads. Peak scratch per active layer download is `block_size × concurrency`. |
| `concurrency` | integer | `4` | Maximum number of in-flight block remote reads within a single remote layer. `1` keeps the historical serial behavior. Must be greater than zero. |
| `max_inflight_blocks` | integer | `16` | Cap on concurrently downloading chunks enforced by each file-cache backend's download scheduler, shared by every concurrent layer download on that backend; bounds total scratch memory to `max_inflight_blocks` × the download chunk size (`block_size`). The value is fixed when the backend is created from the global config; a per-image `download` override never resizes the scheduler-owned cap (the first mismatch per scheduler is logged as `max_inflight_blocks_override_ignored`). Must be greater than zero. |

## `[memory_autoscaling]`

Live per-sandbox memory rightsizing through the virtio-balloon device. Disabled
by default; free page reporting (and DAMON reclaim inside the guest) already
return unused guest memory to the host without it. The controller is fail-safe:
every target is clamped to `[0, total - min_usable_mib]` in `Auto` mode, steps
are bounded, and `deflate_on_oom` stays armed in the guest. See
[Memory Autoscaling](../concepts/sandboxes/working.md).

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `enabled` | boolean | `false` | Move the balloon at all. `false` still enables the statistics queue at boot (see `stats_interval_s`) so a later enable needs no rebake. |
| `mode` | string | `"enforce"` | `enforce` issues `PATCH /balloon`; `observe` computes and records the decision it would have made and never moves the balloon (production shadow mode). |
| `stats_interval_s` | integer | `5` | Balloon statistics refresh interval, also the controller tick, in seconds. Applied at boot even when `enabled = false`, because Firecracker cannot enable statistics after a VM starts. A VM restored from a snapshot baked with `0` never has statistics; the controller then degrades to `Manual`-only and logs once. `0` disables statistics permanently for newly booted VMs. |
| `high_watermark_mib` | integer | `1024` | Inflate when guest-available memory exceeds this (MiB). |
| `low_watermark_mib` | integer | `256` | Deflate when guest-available memory drops below this (MiB). |
| `inflate_step_mib` | integer | `256` | Maximum balloon growth per tick (MiB); bounds reclaim speed so a guest that just freed a large chunk is not shrunk in one step. |
| `min_usable_mib` | integer | `256` | Guest-usable floor the controller never crosses in `Auto` mode (MiB). |
| `pressure_cooldown_ticks` | integer | `12` | Ticks the controller holds off inflation after a guest memory-pressure signal (OOM kill or allocation stall in the balloon stats). |
| `max_reclaim_mib_per_minute` | integer | `1024` | Hard ceiling on reclaim speed (MiB per minute), applied on top of the per-tick `inflate_step_mib` cap. |

## `[usage_metering]`

Host-side resource metering for billing (`GET /sandboxes/{id}/usage`). Measures
the Firecracker VMM process from `/proc`, never the guest: CPU time from
`/proc/<pid>/stat`, resident memory from `/proc/<pid>/status`, integrated over
time. Cumulative counters are monotonic per meter generation, so a consumer
bills by differencing two readings. Counters are persisted with a paused
sandbox; a node crash that loses them is visible as a `meterGeneration` bump
rather than a silent restart from zero. See
[Usage Metering](../concepts/usage-metering.md).

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `enabled` | boolean | `true` | Enable the per-sandbox usage meter. Sandboxes on a node with metering disabled answer the usage API with `unmetered`. |
| `interval_ms` | integer | `1000` | Sampling interval in milliseconds (clamped to 100..=10000). |

## `[template_build]`

Managed Dockerfile builder resources. The first Dockerfile
build on a node prepares a reusable internal builder template. Each build mounts
a separate clone of the repository's shared cache seed; concurrent builds do not
queue for cache ownership. The last successfully published cache becomes the next
seed, with best-effort reuse of concurrent branches.
Builder resources do not change the resulting template's CPU or memory.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `max_concurrent_builds` | integer | `4` | Per-node limit for managed builds, including preparation, publication, and cleanup. Must be greater than zero. Excess builder PUT requests return HTTP 429 and leave the build waiting for retry. |
| `builder_image` | string | `"docker.io/moby/buildkit:v0.33.0"` | Image containing the managed BuildKit daemon, client, and OCI runtime. |
| `builder_cpu_count` | integer | `16` | Builder vCPUs, from 1 to 255. |
| `builder_memory_mb` | integer | `32768` | Builder memory in MiB, from 256 to 2147483647. |
| `cache_size_mb` | integer | `65536` | Capacity in MiB for new persistent BuildKit data disks. At least 1024 and at most `volume.max_size_mb`; changing it does not resize existing caches. |
