# Environment Variables

## Deployment Helpers

These variables are consumed by the repository's Docker Compose and Kubernetes helpers, then passed to the server or gateway-specific variables listed below.

| Variable | Default | Description |
|----------|---------|-------------|
| `SANDBOX_PROXY_DOMAINS` | empty | Comma-separated DNS domains for host-based sandbox data-plane URLs. In multi-node deployments this single value is applied to both gateway routing and runtime sandbox response metadata. |

## Server

| Variable | Default | Description |
|----------|---------|-------------|
| `AENV_API_KEY` | generated under `$AENV_HOME/secrets/api-key` | Optional API-key override. Runtime nodes also check `/run/secrets/api-key` before creating a managed key. Use one shared value or secret in multi-node deployments. |
| `API_ADDR` | `0.0.0.0:8000` | Address and port the API server listens on |
| `AENV_CONFIG_PATH` | `config/default.toml` | Path to the TOML configuration file |
| `AENV_LOG_FORMAT` | `compact` | Server log output format: `compact`, `pretty`, or `json` |
| `AENV_LOG_SPAN_EVENTS` | `off` | Tracing span lifecycle events to emit: `off`, `new`, `enter`, `exit`, `close`, `active`, or `full` |
| `AENV_NODE_ID` | hostname-derived | Override the runtime node identifier used in observability/admin snapshots |
| `AENV_CLUSTER_ID` | nil UUID | Override the cluster UUID used for P2P peer discovery and scheduler grouping |
| `AENV_SERVICE_INSTANCE_ID` | random UUIDv7 | Override the per-process service instance UUID included in heartbeats |
| `AENV_OBSERVABILITY_SCHEDULER_REPORT_ENABLED` | from config | Enable scheduler heartbeat reporting |
| `AENV_OBSERVABILITY_SCHEDULER_ENDPOINT` | unset | Override scheduler heartbeat reporting endpoint |
| `AENV_OBSERVABILITY_REPORT_INTERVAL_SECS` | `5` | Override heartbeat reporting interval in seconds |
| `AENV_OBSERVABILITY_TRACING_ENABLED` | `false` | Enable OTLP export of sandbox lifecycle spans (`[observability.tracing].enabled`) |
| `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` | `[observability.tracing].otlp_endpoint` | Full OTLP/HTTP traces URL; overrides the config value |
| `OTEL_EXPORTER_OTLP_HEADERS` | unset | Extra `key=value,key=value` headers on trace export requests, merged over `[observability.tracing.headers]` |
| `OTEL_RESOURCE_ATTRIBUTES` | unset | Extra resource attributes on exported spans, such as `deployment.environment=prod` |
| `AENV_OBSERVABILITY_TRACING_ROOT_RATIO` | `0.0` | Share of root traces recorded when a request has no `traceparent` |
| `AENV_OBSERVABILITY_TRACING_SERVICE_NAME` | `agentenv` | Resource `service.name` on exported spans |
| `AENV_CUSTOM_EXTENSION_URL` | unset | Override `[custom_extension].url`, the HTTP base URL of the custom extension service |
| `AENV_SANDBOX_ACCESS_TOKEN_HASH_SEED` | auto-generated under `$AENV_HOME/secrets` | Optional runtime override for the secret used to derive sandbox envd and traffic access tokens. Configure the same value on every runtime node in clustered deployments. |
| `AENV_SANDBOX_PROXY_DOMAINS` | from config | Comma-separated DNS domains that enable server-side host-based sandbox proxy URLs like `{port}-{sandboxID}.{domain}` and populate the sandbox response `domain` field. Empty or unset keeps `[sandbox_proxy].domains`. |
| `AENV_SANDBOX_CLONE_RESEAL` | `true` | Override `[sandbox].clone_reseal`. Reseals every sandbox restored from a snapshot before it becomes reachable; `false` is a debugging switch that lets clones share the snapshot's entropy and identity. Read at startup. |
| `AENV_SANDBOX_CLONE_RESEAL_TIMEOUT_SECS` | `10` | Override `[sandbox].clone_reseal_timeout_secs`, the hard deadline for one clone reseal. |
| `AENV_HOME_PATH` | `/var/lib/aenv` | Override the base directory from which AgentENV derives local state, caches, logs, generated configs, and downloaded dependencies. Component-specific path settings remain available as advanced overrides. |
| `AENV_RUNTIME_PATH` | `/run/aenv` | Override the transient runtime directory used for network namespace mount points and the default ublk daemon socket. |
| `AENV_DEPS_PATH` | `$AENV_HOME/deps` | Override root directory for auto-downloaded runtime assets (Firecracker, kernel, tools drive). |
| `AENV_VIRTUALIZATION_MODE` | `kvm` | Select the node virtualization mode. Leave unset for normal installations; set to `pvm` only when following the [PVM Deployment](../deployment/pvm.md) guide. |
| `AENV_SNAPSHOT_LOCAL_CACHE_PATH` | `$AENV_HOME/snapshot-local-cache` | Override the snapshot manager's node-local artifact/cache root |
| `AENV_SNAPSHOT_STORE` | `$AENV_HOME/snapshot-store` | Override the posix_fs snapshot repository root directory |
| `AENV_UBLK_DAEMON_BINARY_PATH` | `$AENV_HOME/ublk/uvm-ublk-daemon` | Override path to the `uvm-ublk-daemon` binary |
| `AENV_UBLK_DAEMON_METRICS_LISTEN_ADDR` | `0.0.0.0:9103` | Override ublk daemon Prometheus metrics listen address; empty string disables it |
| `AENV_FORCE_SYSCTL_TUNING` | unset | Set to `1` to force sysctl tuning in a privileged container with writable host sysctls. Normally skipped automatically inside containers. |
| `AENV_FIRECRACKER_WORK_DIR` | `$AENV_HOME/firecracker-work` | Override the parent directory for per-sandbox Firecracker work directories. |
| `AENV_FIRECRACKER_SERIAL_DIR` | `$AENV_HOME/logs/serial` | Override the directory for persistent Firecracker serial output. Files are grouped under `{serial_dir}/{sandbox_id}/`. |
| `AENV_PERSISTED_SANDBOX_STORE_PATH` | `$AENV_HOME/persisted-sandboxes` | Override the directory where paused sandbox state is persisted across server restarts. |

## Managed Drives

| Variable | Default | Description |
|----------|---------|-------------|
| `AENV_DRIVE_ENABLED` | `false` | Enable the managed drive API and attachments. Also requires `AENV_DRIVE_THIN_POOL`. |
| `AENV_DRIVE_THIN_POOL` | unset | Existing dm-thin pool name used for managed drive volumes. |
| `AENV_DRIVE_STATE_DIR` | `$AENV_HOME/drives` | Drive catalog (`catalog.db`, RocksDB), pool-identity binding (`pool-id`), and `secrets/master.key`. Back up with the thin pool (which contains `aenv-drive-ledger`); stop the engine before copying the catalog. |
| `AENV_DRIVE_MAX_SIZE_MB` | `262144` | Maximum size of one drive in MiB. |
| `AENV_DRIVE_MAX_TOTAL_SIZE_MB` | `1048576` | Maximum aggregate retained drive size in MiB. |
| `AENV_DRIVE_MAX_DRIVES` | `256` | Maximum drive records on the node. |
| `AENV_DRIVE_MAX_DRIVES_PER_SANDBOX` | `8` | Maximum managed drives attached to one sandbox. |
| `AENV_DRIVE_DATA_USAGE_LIMIT_PERCENT` | `90` | Thin-pool data usage limit for new drives. |
| `AENV_DRIVE_METADATA_USAGE_LIMIT_PERCENT` | `80` | Thin-pool metadata usage limit for new drives. |
| `AENV_DRIVE_METADATA_RESERVE_BLOCKS` | `16` | Reserved free dm-thin metadata blocks. |
| `AENV_DRIVE_LUKS_ITER_TIME_MS` | unset | `cryptsetup --iter-time` (milliseconds) for new drives' LUKS2 headers. Unset uses cryptsetup's calibrated default (about two seconds). |
| `AENV_DRIVE_MINIMUM_FREE_BYTES` | `10737418240` | Minimum free bytes on the `AENV_DRIVE_STATE_DIR` filesystem required for a new drive. |

Losing `$AENV_HOME/drives/secrets/master.key` makes every encrypted managed
drive on the node unrecoverable; AgentENV does not regenerate it while
encrypted drive records exist. See
[Managed Drives](../concepts/drives/index.md#encryption-and-key-recovery).

## E2B SDK / CLI

These variables configure the E2B SDK and CLI to point at an AgentENV server. Values depend on your deployment mode.

| Variable | Description |
|----------|-------------|
| `E2B_API_URL` | AgentENV server API base URL |
| `E2B_SANDBOX_URL` | Sandbox proxy URL (for WebSocket and process interaction) |
| `E2B_API_KEY` | Set to the deployment's `AENV_API_KEY` |

### Values by Deployment Mode

**Manual compile (single node)**:

```bash
export E2B_API_URL=http://127.0.0.1:8000
export E2B_SANDBOX_URL=${E2B_API_URL}
export E2B_API_KEY=${AENV_API_KEY}
```

**Docker Compose / Kubernetes (multi-node)**:

```bash
export E2B_API_URL=http://127.0.0.1:8080
export E2B_SANDBOX_URL=${E2B_API_URL}
export E2B_API_KEY=${AENV_API_KEY}
```

> In both modes, sandbox data-plane requests can use routing headers with
> `E2B_SANDBOX_URL=${E2B_API_URL}`. The explicit `/proxy` prefix
> (`${E2B_API_URL}/proxy`) is still accepted for back-compat.

See [API Authentication](../concepts/authentication/api-authentication.md) for key generation and storage.

## Gateway and Scheduler

These variables apply to both the gateway and scheduler processes.

| Variable | Default | Description |
|----------|---------|-------------|
| `LOG_LEVEL` | `info` | Log level: `debug`, `info`, `warn`, or `error` |
| `LOG_FORMAT` | `auto` | Log output format: `auto`, `console`, or `json` |

## Gateway

| Variable | Default | Description |
|----------|---------|-------------|
| `AENV_API_KEY` | unset | Shared single-tenant API key. The gateway uses the environment value when set, otherwise it reads `/run/secrets/api-key`. |
| `GATEWAY_HTTP_LISTEN_ADDR` | `:8080` | HTTP listen address |
| `GATEWAY_METRICS_LISTEN_ADDR` | `:9102` | Prometheus metrics listen address |
| `GATEWAY_SCHEDULER_ADDR` | `127.0.0.1:9090` | Scheduler gRPC address for routing and node lookup |
| `GATEWAY_QUERY_ONLY_SCHEDULER_ADDR` | unset | Optional secondary scheduler gRPC address used only for sandbox data-plane `LookupNode` queries. When set, creation and control-plane calls still go to `GATEWAY_SCHEDULER_ADDR`. |
| `GATEWAY_REQUEST_TIMEOUT` | `30s` | Override the gateway's HTTP request timeout (for example, `1m30s`) |
| `GATEWAY_SANDBOX_PROXY_DOMAINS` | from config | Comma-separated DNS domains that enable gateway host-based sandbox proxy URLs like `{port}-{sandboxID}.{domain}`. Empty or unset keeps `gateway.sandbox_proxy_domains`. |
| `GATEWAY_DEBUG_MODE` | `false` | Enable gateway debug mode |

## Scheduler

| Variable | Default | Description |
|----------|---------|-------------|
| `SCHEDULER_GRPC_LISTEN_ADDR` | `:9090` | gRPC listen address |
| `SCHEDULER_METRICS_LISTEN_ADDR` | `:9101` | Prometheus metrics listen address |
| `SCHEDULER_STRATEGY` | `round_robin` | Node selection strategy for new sandboxes: `round_robin` or `random` |
| `SCHEDULER_REDIS_ADDR` | unset | Redis address for persistent sandbox-to-node bindings (for example, `redis:6379`). Unset = in-memory bindings, lost on scheduler restart. |
| `SCHEDULER_BINDING_TTL` | `30s` | How long a sandbox-to-node binding is kept without a confirming heartbeat. Accepts Go duration strings (for example, `1m`). |
| `SCHEDULER_ARTIFACT_STORE_CAPACITY` | `1000000` | Maximum number of P2P artifact entries held in the scheduler's in-memory index |
| `SCHEDULER_ARTIFACT_LOOKUP_NODE_LIMIT` | `0` | Maximum number of nodes checked per P2P artifact lookup. `0` means no limit. |
