use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub(crate) mod image;
pub(crate) mod network;
use anyhow::{anyhow, bail, Context, Result};
use confique::Config;
pub use image::{
    ImageCacheConfig, ImageConfig, ImageRemoteBlocksCacheConfig, ImageResolverConfig,
    ResolvedImageCacheConfig, ResolvedImageCacheGcConfig,
};
pub use network::{NetworkConfig, NetworkEgressConfig, NetworkInternalConfig};
use overlaybd::config::UpperMode;
use serde::Deserialize;

#[cfg(test)]
use crate::path_identity::path_is_inside;
use crate::virtualization::VirtualizationMode;

const ENV_CONFIG_PATH: &str = "AENV_CONFIG_PATH";

/// Test-isolation knob: when set in a test build, `AENV_TEST_STATE_DIR` is the
/// root for the state paths unless the explicit per-path overrides are set.
/// Mirrors the Makefile's test targets.
#[cfg(test)]
const ENV_TEST_STATE_DIR: &str = "AENV_TEST_STATE_DIR";
#[cfg(test)]
const ENV_HOME_PATH: &str = "AENV_HOME_PATH";
#[cfg(test)]
const ENV_RUNTIME_PATH: &str = "AENV_RUNTIME_PATH";

/// State roots from `config/default.toml`'s bundled defaults. A test build
/// must never resolve here: an unisolated `cargo test` would otherwise open and
/// rewrite a live node's stores (eg. the image-cache RocksDB under
/// `<home>/image-cache/metadata`).
#[cfg(test)]
const PRODUCTION_STATE_ROOTS: [&str; 2] = ["/var/lib/aenv", "/run/aenv"];

#[cfg(test)]
const TEST_ACCESS_TOKEN_HASH_SEED: &str = "agentenv-unit-test-access-token-seed";

#[derive(Debug, Deserialize)]
struct SetupDependencyManifest {
    firecracker: ManifestVirtualizationDownloads,
    kernel: ManifestVirtualizationDownloads,
    tools: ManifestTools,
    overlaybd: ManifestDownload,
    #[serde(rename = "regclient")]
    regclient: ManifestDownload,
}

#[derive(Debug, Deserialize)]
struct ManifestDownload {
    version: String,
    /// SHA-256 of the executable installed from this release, per architecture.
    #[serde(default)]
    executable_sha256: std::collections::HashMap<String, String>,
}

impl ManifestDownload {
    fn executable_sha256_for(&self, arch: &str) -> Result<String> {
        let pinned = self.executable_sha256.get(arch).with_context(|| {
            format!(
                "bundled dependency '{}' has no executable_sha256 for architecture {arch}",
                self.version
            )
        })?;
        normalize_firecracker_sha256(pinned)
            .with_context(|| format!("bundled executable_sha256 for '{}' on {arch}", self.version))
    }
}

#[derive(Debug, Deserialize)]
struct ManifestVirtualizationDownloads {
    kvm: ManifestDownload,
    pvm: ManifestDownload,
}

impl ManifestVirtualizationDownloads {
    fn for_mode(&self, mode: VirtualizationMode) -> &ManifestDownload {
        match mode {
            VirtualizationMode::Kvm => &self.kvm,
            VirtualizationMode::Pvm => &self.pvm,
        }
    }
}

#[derive(Debug, Deserialize)]
struct ManifestTools {
    version: String,
}

impl SetupDependencyManifest {
    fn get() -> &'static Self {
        use std::sync::LazyLock;

        static MANIFEST: LazyLock<SetupDependencyManifest> = LazyLock::new(|| {
            toml::from_str(include_str!("../config/deps_manifest.toml"))
                .expect("bundled setup dependency manifest is valid")
        });
        &MANIFEST
    }
}

/// Build keys name immutable runtimes and become path components, so they are
/// restricted to ASCII letters, digits, `.`, `_`, and `-`.
pub(crate) fn validate_firecracker_build_id(build_id: &str) -> Result<()> {
    let safe = !build_id.is_empty()
        && build_id.len() <= 128
        && build_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
        && build_id != "."
        && build_id != "..";
    if !safe {
        bail!(
            "invalid Firecracker build key '{build_id}': use 1-128 ASCII letters, digits, '.', '_', or '-', and not '.' or '..'"
        );
    }
    Ok(())
}

/// Digests are SHA-256 hex of the executable bytes. Surrounding space and case
/// are normalized; anything else is rejected.
pub(crate) fn normalize_firecracker_sha256(value: &str) -> Result<String> {
    let normalized = value.trim().to_ascii_lowercase();
    if normalized.len() != 64 || !normalized.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!("invalid Firecracker executable SHA-256: expected 64 hexadecimal digits");
    }
    Ok(normalized)
}

/// A registry entry for the default build must name the same executable.
fn ensure_same_executable(build_id: &str, registered: &Path, default: &Path) -> Result<()> {
    if registered.components().eq(default.components()) {
        return Ok(());
    }
    bail!(
        "firecracker.runtimes.{build_id}.binary_path {} conflicts with the default executable {}; the registry entry for the default build must name the same file",
        registered.display(),
        default.display()
    );
}

impl AppConfig {
    /// The bundled Firecracker release for this node's virtualization mode.
    pub(crate) fn bundled_firecracker_version(&self) -> &str {
        &self.manifest_firecracker().version
    }

    /// The bundled release's executable digest for this architecture.
    pub(crate) fn bundled_firecracker_executable_sha256(&self) -> Result<String> {
        self.manifest_firecracker()
            .executable_sha256_for(std::env::consts::ARCH)
    }

    /// Canonical build keys and registry digests, so later comparisons are exact.
    fn normalize_firecracker_runtimes(&mut self) -> Result<()> {
        if let Some(build_id) = self.firecracker.runtime_id.as_deref() {
            validate_firecracker_build_id(build_id).context("firecracker.runtime_id")?;
        }
        if let Some(build_id) = self.firecracker.legacy_runtime_id.as_deref() {
            validate_firecracker_build_id(build_id).context("firecracker.legacy_runtime_id")?;
        }
        if let Some(runtimes) = self.firecracker.runtimes.as_mut() {
            for (build_id, runtime) in runtimes.iter_mut() {
                validate_firecracker_build_id(build_id)
                    .with_context(|| format!("firecracker.runtimes key '{build_id}'"))?;
                runtime.sha256 = normalize_firecracker_sha256(&runtime.sha256)
                    .with_context(|| format!("firecracker.runtimes.{build_id}.sha256"))?;
            }
        }
        Ok(())
    }

    /// Startup checks for the Firecracker build settings. A custom executable
    /// needs a registry entry for its build key, and so does a managed default
    /// that is not the bundled release. Either entry must name the same file.
    fn validate_firecracker_runtimes(&self) -> Result<()> {
        let firecracker = &self.firecracker;
        let default_path = self.resolved_firecracker_binary_path();
        let entries = firecracker.runtimes.as_ref();
        if firecracker.binary_path.is_some() {
            let build_id = firecracker
                .runtime_id
                .as_deref()
                .context("firecracker.binary_path requires firecracker.runtime_id")?;
            let entry = entries
                .and_then(|entries| entries.get(build_id))
                .with_context(|| {
                    format!(
                        "firecracker.binary_path requires firecracker.runtimes.{build_id} with the executable's sha256"
                    )
                })?;
            return ensure_same_executable(build_id, &entry.binary_path, &default_path);
        }
        let bundled = self.bundled_firecracker_version();
        let install = firecracker.version.as_deref().unwrap_or(bundled);
        if let Some(build_id) = firecracker.runtime_id.as_deref() {
            if build_id != install {
                bail!(
                    "firecracker.runtime_id '{build_id}' must match the managed install version '{install}' unless firecracker.binary_path is set"
                );
            }
        }
        match entries.and_then(|entries| entries.get(install)) {
            Some(entry) => ensure_same_executable(install, &entry.binary_path, &default_path),
            None if install == bundled => Ok(()),
            None => bail!(
                "managed Firecracker {install} needs firecracker.runtimes.{install} with binary_path and sha256"
            ),
        }
    }
}

pub(crate) fn regctl_path(deps_path: &Path) -> PathBuf {
    deps_path
        .join("regctl")
        .join(&SetupDependencyManifest::get().regclient.version)
        .join("regctl")
}

#[derive(Debug, Clone, Config)]
pub struct AppConfig {
    #[config(
        env = "AENV_HOME_PATH",
        parse_env = parse_required_path,
        default = "/var/lib/aenv"
    )]
    pub home_path: PathBuf,
    #[config(
        env = "AENV_RUNTIME_PATH",
        parse_env = parse_required_path,
        default = "/run/aenv"
    )]
    pub runtime_path: PathBuf,
    #[config(
        env = "AENV_DEPS_PATH",
        parse_env = parse_required_path,
        default = "$AENV_HOME/deps"
    )]
    pub deps_path: PathBuf,
    #[config(default = "kvm", env = "AENV_VIRTUALIZATION_MODE")]
    pub virtualization_mode: VirtualizationMode,
    #[config(nested)]
    pub firecracker: FirecrackerConfig,
    #[config(nested)]
    pub kernel: KernelConfig,
    #[config(nested)]
    pub tools: ToolsConfig,
    pub overlaybd: Option<OverlaybdDependencyConfig>,
    #[config(nested)]
    pub machine: MachineConfig,
    #[config(nested)]
    pub backend: BackendConfig,
    #[config(nested)]
    pub envd: EnvdConfig,
    #[config(nested)]
    pub sandbox: SandboxConfig,
    #[config(nested)]
    pub volume: VolumeConfig,
    #[config(nested)]
    pub drive: DriveConfig,
    #[config(nested)]
    pub orchestrator: OrchestratorConfig,
    #[config(nested)]
    pub snapshot: SnapshotConfig,
    #[config(nested)]
    pub ublk: UblkTomlConfig,
    #[config(nested)]
    pub observability: ObservabilityConfig,
    #[config(nested)]
    pub cluster: ClusterConfig,
    #[config(nested)]
    pub node_identity: NodeIdentityConfig,
    #[config(nested)]
    pub template_build: TemplateBuildConfig,
    #[config(nested)]
    pub memory_snapshot: MemorySnapshotConfig,
    #[config(nested)]
    pub pool: PoolTomlConfig,
    #[config(nested)]
    pub p2p: P2pConfig,
    #[config(nested)]
    pub image: ImageConfig,
    #[config(nested)]
    pub sandbox_proxy: SandboxProxyConfig,
    #[config(nested)]
    pub vsock: VsockConfig,
    #[config(nested)]
    pub network: NetworkConfig,
    #[config(nested)]
    pub custom_extension: CustomExtensionConfig,
    #[config(nested)]
    pub memory_autoscaling: MemoryAutoscalingConfig,
    #[config(nested)]
    pub usage_metering: UsageMeteringConfig,
}

/// Balloon controller operating mode for [`MemoryAutoscalingConfig::mode`].
/// `Observe` computes the same decisions
/// as `Enforce` but never issues a `PATCH /balloon` — it is the production
/// shadow mode operators run first to validate the controller's decisions
/// against real traffic before trusting it to move memory.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryControllerMode {
    /// Move the balloon (the default).
    #[default]
    Enforce,
    /// Compute and record the decision, never move the balloon.
    Observe,
}

/// Live per-sandbox memory rightsizing through the virtio-balloon device.
///
/// Disabled by default. Free page reporting (and DAMON reclaim inside the
/// guest) already return unused guest memory to the host without it; the
/// controller exists to impose a *ceiling* on guest-usable memory in `Auto`
/// mode, or a fixed cap in `Manual` mode. It is fail-safe by construction:
/// every target is clamped to `[0, total - min_usable_mib]` in `Auto` mode,
/// steps are bounded, and `deflate_on_oom` stays armed in the guest.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Config)]
pub struct MemoryAutoscalingConfig {
    /// Move the balloon at all. `false` still enables the statistics queue at
    /// boot (see `stats_interval_s`) so a later enable needs no rebake.
    #[config(default = false)]
    pub enabled: bool,
    /// `enforce` issues `PATCH /balloon`; `observe` computes and records the
    /// decision it would have made and never moves the balloon (production
    /// shadow mode).
    #[config(default = "enforce")]
    pub mode: MemoryControllerMode,
    /// Balloon statistics refresh interval, also the controller tick, in
    /// seconds. Applied to the device at boot even when `enabled = false`,
    /// because Firecracker cannot enable statistics after a VM starts. A VM
    /// restored from a snapshot baked with `0` never has statistics; the
    /// controller then degrades to `Manual`-only and logs once. `0` disables
    /// statistics permanently for newly booted VMs.
    #[config(default = 5u64)]
    pub stats_interval_s: u64,
    /// Inflate when guest-available memory exceeds this (MiB).
    #[config(default = 1024u32)]
    pub high_watermark_mib: u32,
    /// Deflate when guest-available memory drops below this (MiB).
    #[config(default = 256u32)]
    pub low_watermark_mib: u32,
    /// Maximum balloon growth per tick (MiB); bounds reclaim speed so a guest
    /// that just freed a large chunk is not shrunk in one step.
    #[config(default = 256u32)]
    pub inflate_step_mib: u32,
    /// Guest-usable floor the controller never crosses in `Auto` mode (MiB).
    #[config(default = 256u32)]
    pub min_usable_mib: u32,
    /// Ticks the controller holds off inflation after a guest memory-pressure
    /// signal (OOM kill or allocation stall in the balloon stats).
    #[config(default = 12u32)]
    pub pressure_cooldown_ticks: u32,
    /// Hard ceiling on reclaim speed (MiB per minute), applied on top of the
    /// per-tick `inflate_step_mib` cap.
    #[config(default = 1024u32)]
    pub max_reclaim_mib_per_minute: u32,
}

impl Default for MemoryAutoscalingConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: MemoryControllerMode::Enforce,
            stats_interval_s: 5,
            high_watermark_mib: 1024,
            low_watermark_mib: 256,
            inflate_step_mib: 256,
            min_usable_mib: 256,
            pressure_cooldown_ticks: 12,
            max_reclaim_mib_per_minute: 1024,
        }
    }
}

/// Host-side resource metering for billing (`GET /sandboxes/{id}/usage`).
///
/// Measures the Firecracker VMM process from `/proc`, never the guest: CPU
/// time from `/proc/<pid>/stat`, resident memory from `/proc/<pid>/status`,
/// integrated over time. Cumulative counters are monotonic per meter
/// generation, so a consumer bills by differencing two readings. Counters are
/// persisted with a paused sandbox; a node crash that loses them is visible as
/// a `meterGeneration` bump rather than a silent restart from zero.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Config)]
pub struct UsageMeteringConfig {
    #[config(default = true)]
    pub enabled: bool,
    /// Sampling interval in milliseconds (clamped to 100..=10000).
    #[config(default = 1000u64)]
    pub interval_ms: u64,
}

impl Default for UsageMeteringConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            interval_ms: 1000,
        }
    }
}

#[derive(Debug, Deserialize, Clone, Config)]
pub struct BackendConfig {
    pub posix_fs: Option<PosixFsBackendConfig>,
    pub oss: Option<OssBackendConfig>,
}

#[derive(Debug, Deserialize, Clone, Config)]
pub struct PosixFsBackendConfig {
    #[config(
        default = "$AENV_HOME/snapshot-store",
        env = "AENV_SNAPSHOT_STORE",
        parse_env = parse_required_path
    )]
    pub snapshot_store: PathBuf,
}

#[derive(Debug, Clone, Config)]
pub struct FirecrackerConfig {
    pub binary_path: Option<PathBuf>,
    /// Immutable build key; required for a custom binary_path.
    pub runtime_id: Option<String>,
    /// Administrator-trusted, side-by-side runtimes indexed by immutable build key.
    pub runtimes: Option<std::collections::HashMap<String, FirecrackerRuntimeConfig>>,
    /// Explicit provenance for snapshots created before runtime identity was recorded.
    pub legacy_runtime_id: Option<String>,
    pub boot_args: Option<String>,
    pub allowed_extra_boot_args_prefixes: Option<Vec<String>>,
    #[config(default = 3u64)]
    pub socket_timeout_secs: u64,
    #[config(default = 1u64)]
    pub socket_poll_ms: u64,
    pub version: Option<String>,
    pub url: Option<String>,
    /// Optional override for the per-sandbox Firecracker work root.
    /// Defaults to `$AENV_HOME/firecracker-work` after normalization.
    #[config(env = "AENV_FIRECRACKER_WORK_DIR", parse_env = parse_required_path)]
    pub work_dir: Option<PathBuf>,
    /// Optional override for the persistent Firecracker serial output directory.
    /// Defaults to `$AENV_HOME/logs/serial` after normalization.
    /// Files are grouped under `{serial_dir}/{sandbox_id}/` when logging is enabled.
    #[config(env = "AENV_FIRECRACKER_SERIAL_DIR", parse_env = parse_required_path)]
    pub serial_dir: Option<PathBuf>,
    /// Optional Firecracker log level (e.g. "Error", "Warning", "Info", "Debug", "Trace").
    /// When set (non-empty), enables stdout/stderr capture and Firecracker logging
    /// to `firecracker.log` in the same directory. Unset/empty disables all three.
    pub log_level: Option<String>,
    /// Optional host CPU affinity for Firecracker vCPU threads, as a cpuset
    /// string (e.g. "0-15" or "0,2,4,6"). When set, the Firecracker process is
    /// spawned with `sched_setaffinity`, which its vCPU threads inherit. Use to
    /// pin sandboxes to performance cores on hybrid hosts (e.g. Intel P/E).
    /// Unset leaves scheduling to the kernel across all cores.
    #[config(env = "AENV_FIRECRACKER_CPU_AFFINITY")]
    pub cpu_affinity: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FirecrackerRuntimeConfig {
    pub binary_path: PathBuf,
    pub sha256: String,
}

#[derive(Debug, Config, Clone)]
pub struct PoolTomlConfig {
    #[config(default = 2usize)]
    pub low_watermark: usize,
    #[config(default = 64usize)]
    pub high_watermark: usize,
    #[config(nested)]
    pub network: PoolComponentConfig,
    #[config(nested)]
    pub block: PoolComponentConfig,
    #[config(nested)]
    pub firecracker: FirecrackerProcessPoolConfig,
}

#[derive(Debug, Config, Clone)]
pub struct PoolComponentConfig {
    #[config(default = true)]
    pub enabled: bool,
    #[config(default = true)]
    pub maintenance_enabled: bool,
    #[config(default = true)]
    pub startup_prewarm: bool,
}

#[derive(Debug, Config, Clone)]
pub struct FirecrackerProcessPoolConfig {
    #[config(default = true)]
    pub enabled: bool,
    #[config(default = true)]
    pub maintenance_enabled: bool,
    #[config(default = true)]
    pub startup_prewarm: bool,
    #[config(default = 4usize)]
    pub fill_concurrency: usize,
}

#[derive(Debug, Clone)]
pub struct ResolvedFirecrackerPoolConfig {
    pub pool: warm_pool::PoolConfig,
    pub fill_concurrency: usize,
}

#[derive(Debug, Clone, Config)]
pub struct KernelConfig {
    pub image_path: Option<PathBuf>,
    pub version: Option<String>,
    pub url: Option<String>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct OverlaybdDependencyConfig {
    pub version: String,
    pub url: Option<String>,
    pub package_url: Option<String>,
}

#[derive(Debug, Clone, Config)]
pub struct ToolsConfig {
    /// Explicit source path for importing a local tools drive ext4 file.
    pub drive_path: Option<PathBuf>,
    /// Immutable tools drive release version (e.g. "0.1.0").
    pub version: Option<String>,
    /// Container registry URL template (e.g. "ghcr.io/org/agentenv-tools:{version}").
    pub url: Option<String>,
    /// Control plane port inside the VM (default: 49983).
    #[config(default = 49983u16)]
    pub control_plane_port: u16,
}

#[derive(Debug, Config, Clone)]
pub struct SandboxProxyConfig {
    #[config(
        default = [],
        env = "AENV_SANDBOX_PROXY_DOMAINS",
        parse_env = confique::env::parse::list_by_comma
    )]
    pub domains: Vec<String>,
}

#[derive(Debug, Config, Clone)]
pub struct EnvdConfig {
    #[config(default = "0.5.15")]
    pub version: String,
    #[config(default = 60u64)]
    pub init_timeout_secs: u64,
    #[config(default = 3u64)]
    pub poll_ms: u64,
}

/// Guest-to-host host-service forwarding targets (`[vsock.forward]`).
///
/// Each entry maps one fixed guest relay port to a host Unix socket owned by a
/// host service process. Every forwarded connection starts with the identity
/// line `PRELOOP-HOST-SERVICE/1 <sandbox_id>\n`. Entries are unused unless
/// `vsock.enabled = true`.
#[derive(Debug, Config, Clone, Default)]
pub struct VsockForwardConfig {
    /// Target for the git mirror port (5000).
    pub git: Option<PathBuf>,
    /// Target for the cache proxy port (5001).
    pub cache: Option<PathBuf>,
    /// Target for the host-services RPC port (5003).
    pub services: Option<PathBuf>,
}

/// Opt-in virtio-vsock transport. Every key defaults to the pre-vsock behavior.
#[derive(Debug, Config, Clone)]
pub struct VsockConfig {
    /// Attach one virtio-vsock device to each newly created sandbox and run the
    /// host-side broker for it. Existing snapshots and paused sandboxes never
    /// gain a device. KVM only; not validated on PVM.
    #[config(default = false)]
    pub enabled: bool,
    /// Require vsock to work rather than treating it as an optional transport.
    /// Requires `enabled`. Also requires at least one consumer: `proxy_envd` or
    /// a `[vsock.forward]` target. Required mode never auto-enables the
    /// transport; it fails closed instead:
    ///
    /// - cold boots add `aenv.vsock=required` to the kernel command line, and
    ///   the guest refuses to start runsv or the user init when AF_VSOCK is
    ///   unavailable;
    /// - snapshots are refused unless they record a vsock device, this node's
    ///   supported kernel version, and a capture-time relay probe; and
    /// - a resume performs no guest probe, so only recorded metadata gates it.
    #[config(default = false)]
    pub required: bool,
    /// Carry reverse-proxy traffic addressed to envd over vsock instead of the
    /// interaction network. Requires `enabled`; other proxied ports stay on TCP.
    #[config(default = false)]
    pub proxy_envd: bool,
    /// Per-sandbox cap on concurrent guest-initiated connections, all services
    /// combined. Firecracker allows 1023 connections per device in total, so this
    /// plus `max_host_connections` must stay within that budget.
    #[config(default = 768usize)]
    pub max_guest_connections: usize,
    /// Per-sandbox, per-service cap on concurrent guest-initiated connections.
    #[config(default = 256usize)]
    pub max_connections_per_service: usize,
    /// Per-sandbox cap on concurrent host-initiated connections (proxy, shell).
    #[config(default = 192usize)]
    pub max_host_connections: usize,
    /// Node-wide cap on concurrent guest-initiated connections across sandboxes.
    #[config(default = 8192usize)]
    pub max_node_guest_connections: usize,
    /// Per-service inactivity policies for guest-to-host streams. Git and
    /// cache are bounded HTTP request/response services; host-services has a
    /// longer RPC budget. Zero disables the idle cutoff for a service.
    #[config(default = 60u64)]
    pub git_idle_timeout_secs: u64,
    #[config(default = 60u64)]
    pub cache_idle_timeout_secs: u64,
    #[config(default = 300u64)]
    pub host_services_idle_timeout_secs: u64,
    /// Reserved for host-to-guest policy documentation and future relay-side
    /// enforcement; envd and shell are intentionally unbounded here.
    #[config(default = 0u64)]
    pub envd_idle_timeout_secs: u64,
    #[config(default = 0u64)]
    pub shell_idle_timeout_secs: u64,
    /// Optional hostile-guest backstop. Zero (the default) means no transport
    /// lifetime cutoff; application deadlines/keepalives govern long-lived
    /// envd/Connect/SSH sessions.
    #[config(default = 0u64)]
    pub max_connection_lifetime_secs: u64,
    /// Maximum time to connect to a guest service and receive Firecracker's
    /// `OK` acknowledgement, or to dial a `[vsock.forward]` host socket and
    /// write its identity preamble, in milliseconds.
    #[config(default = 5000u64)]
    pub connect_timeout_ms: u64,
    /// Fraction of the process soft RLIMIT_NOFILE reserved for vsock broker
    /// connections. Each connection consumes two budget units.
    #[config(default = 40usize)]
    pub process_fd_budget_percent: usize,
    /// File-descriptor units held back for the API, Firecracker, logs, and
    /// unrelated node work.
    #[config(default = 128usize)]
    pub process_fd_reserve: usize,
    /// Optional guest-to-host forwarding targets. Keyed by guest relay service:
    /// `git` (5000), `cache` (5001), `services` (5003). Each value is an
    /// absolute Unix socket path and is refused at connect time if it is a
    /// symlink or not a socket.
    #[config(nested)]
    pub forward: VsockForwardConfig,
}

impl VsockConfig {
    /// Firecracker's connection budget for one vsock device.
    pub const FIRECRACKER_MAX_CONNECTIONS: usize = 1023;

    fn validate(&self, control_plane_port: u16) -> Result<()> {
        if self.proxy_envd && !self.enabled {
            bail!("vsock.proxy_envd requires vsock.enabled = true");
        }
        if self.required && !self.enabled {
            bail!("vsock.required requires vsock.enabled = true; required mode never enables the transport implicitly");
        }
        if self.required
            && !self.proxy_envd
            && self.forward.git.is_none()
            && self.forward.cache.is_none()
            && self.forward.services.is_none()
        {
            bail!(
                "vsock.required needs a consumer: enable vsock.proxy_envd or set at least one [vsock.forward] target"
            );
        }
        for (name, target) in [
            ("git", self.forward.git.as_deref()),
            ("cache", self.forward.cache.as_deref()),
            ("services", self.forward.services.as_deref()),
        ] {
            let Some(target) = target else {
                continue;
            };
            if target.as_os_str().is_empty() || !target.is_absolute() {
                bail!(
                    "vsock.forward.{name} must be an absolute Unix socket path, got {}",
                    target.display()
                );
            }
        }
        if !self.enabled {
            return Ok(());
        }
        let limits = [
            ("max_guest_connections", self.max_guest_connections),
            (
                "max_connections_per_service",
                self.max_connections_per_service,
            ),
            ("max_host_connections", self.max_host_connections),
            (
                "max_node_guest_connections",
                self.max_node_guest_connections,
            ),
        ];
        for (name, value) in limits {
            if value == 0 {
                bail!("vsock.{name} must be greater than 0");
            }
        }
        if self.git_idle_timeout_secs == 0
            || self.cache_idle_timeout_secs == 0
            || self.host_services_idle_timeout_secs == 0
            || self.connect_timeout_ms == 0
        {
            bail!(
                "vsock git/cache/host_services idle timeouts and connect_timeout_ms must be greater than 0"
            );
        }
        if self.max_connections_per_service > self.max_guest_connections {
            bail!("vsock.max_connections_per_service must not exceed max_guest_connections");
        }
        if !(1..=90).contains(&self.process_fd_budget_percent) {
            bail!("vsock.process_fd_budget_percent must be between 1 and 90");
        }
        if self.max_guest_connections + self.max_host_connections
            > Self::FIRECRACKER_MAX_CONNECTIONS
        {
            bail!(
                "vsock.max_guest_connections + max_host_connections must not exceed {} (Firecracker's per-device limit)",
                Self::FIRECRACKER_MAX_CONNECTIONS
            );
        }
        if !crate::sandbox::vsock::envd_port_is_usable(control_plane_port) {
            bail!(
                "tools.control_plane_port {control_plane_port} collides with a reserved vsock service port"
            );
        }
        if self.proxy_envd && control_plane_port != 49_983 {
            bail!(
                "vsock.proxy_envd requires tools.control_plane_port = 49983 because the shipped guest relay is fixed to port 49983; configured {control_plane_port}"
            );
        }
        Ok(())
    }
}

#[derive(Clone, Config)]
pub struct SandboxConfig {
    #[config(
        env = "AENV_SANDBOX_ACCESS_TOKEN_HASH_SEED",
        parse_env = parse_trimmed_string
    )]
    pub access_token_hash_seed: Option<String>,
    /// Reseal every snapshot-restored guest (fresh CRNG entropy, machine-id,
    /// hostname, boot_id, clock) before it becomes reachable. Defaults to on;
    /// turning it off is a debugging switch, and every clone then inherits the
    /// captured entropy and identity.
    #[config(default = true, env = "AENV_SANDBOX_CLONE_RESEAL")]
    pub clone_reseal: bool,
    /// Hard deadline for one clone reseal, in seconds. The reseal runs inside
    /// sandbox readiness, which holds the drive-owner reconcile lock, so a
    /// wedged guest must fail rather than hang every launch and fork. Must be
    /// at least 1; zero would fail every snapshot start.
    #[config(default = 10, env = "AENV_SANDBOX_CLONE_RESEAL_TIMEOUT_SECS")]
    pub clone_reseal_timeout_secs: u64,
}

impl std::fmt::Debug for SandboxConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SandboxConfig")
            .field(
                "access_token_hash_seed",
                &self.access_token_hash_seed.as_ref().map(|_| "<redacted>"),
            )
            .field("clone_reseal", &self.clone_reseal)
            .field("clone_reseal_timeout_secs", &self.clone_reseal_timeout_secs)
            .finish()
    }
}

/// Firecracker exposes /dev/vdc through /dev/vdz for extra drives.
pub const MAX_VOLUME_MOUNTS: usize = 24;

#[derive(Debug, Config, Clone)]
pub struct VolumeConfig {
    /// Operator-configured maximum persistent volume size in MiB.
    #[config(default = 262144u64)]
    pub max_size_mb: u64,
    /// Maximum number of persistent volumes a sandbox may mount.
    #[config(default = 4usize)]
    pub max_volume_count: usize,
    /// Byte budget for node-local volume layer data under `<volumes>/data/`.
    /// `0` (default) disables eviction entirely, matching the previous
    /// behaviour of keeping every materialized backing on disk.
    #[config(default = 0u64)]
    pub max_local_data_bytes: u64,
    /// How often the node-local volume data evictor re-scans, in seconds.
    #[config(default = 60u64)]
    pub local_eviction_interval_secs: u64,
}

/// Managed scratch drive settings.
///
/// Managed drives allocate engine-owned block devices from an existing
/// dm-thin pool. They are disabled by default: both `enabled` and `thin_pool`
/// must be configured before the API or sandbox attachment paths accept drive
/// requests. There is no sparse-file or plaintext fallback.
#[derive(Debug, Config, Clone)]
pub struct DriveConfig {
    /// Master switch for the managed drive API and sandbox attachments.
    #[config(default = false, env = "AENV_DRIVE_ENABLED")]
    pub enabled: bool,
    /// Existing dm-thin pool name (for example `aenv-drives`). Empty or unset
    /// keeps managed drives unavailable even when `enabled` is true.
    #[config(env = "AENV_DRIVE_THIN_POOL")]
    pub thin_pool: Option<String>,
    /// Maximum size of a single managed drive in MiB.
    #[config(default = 262144u64, env = "AENV_DRIVE_MAX_SIZE_MB")]
    pub max_size_mb: u64,
    /// Maximum aggregate size of all persisted drives in MiB.
    #[config(default = 1048576u64, env = "AENV_DRIVE_MAX_TOTAL_SIZE_MB")]
    pub max_total_size_mb: u64,
    /// Maximum number of drives retained on this node.
    #[config(default = 256usize, env = "AENV_DRIVE_MAX_DRIVES")]
    pub max_drives: usize,
    /// Maximum number of managed drives a single sandbox may attach.
    #[config(default = 8usize, env = "AENV_DRIVE_MAX_DRIVES_PER_SANDBOX")]
    pub max_drives_per_sandbox: usize,
    /// Refuse new drives once the thin pool's data usage reaches this percent.
    #[config(default = 90u8, env = "AENV_DRIVE_DATA_USAGE_LIMIT_PERCENT")]
    pub data_usage_limit_percent: u8,
    /// Refuse new drives once the thin pool's metadata usage reaches this percent.
    #[config(default = 80u8, env = "AENV_DRIVE_METADATA_USAGE_LIMIT_PERCENT")]
    pub metadata_usage_limit_percent: u8,
    /// Free dm-thin metadata blocks kept in reserve for pool metadata growth.
    #[config(default = 16u64, env = "AENV_DRIVE_METADATA_RESERVE_BLOCKS")]
    pub metadata_reserve_blocks: u64,
    /// `cryptsetup --iter-time` for new LUKS2 headers, in milliseconds.
    ///
    /// Unset keeps cryptsetup's calibrated default (about two seconds of CPU).
    /// The integration harness lowers it so that formatting many volumes does
    /// not dominate the run; the header is still a real LUKS2 header.
    #[config(env = "AENV_DRIVE_LUKS_ITER_TIME_MS")]
    pub luks_iter_time_ms: Option<u64>,
    /// Refuse new drives while the drive state directory's filesystem has less
    /// free space than this many bytes.
    #[config(default = 10737418240u64, env = "AENV_DRIVE_MINIMUM_FREE_BYTES")]
    pub minimum_free_bytes: u64,
    /// Durable drive metadata, master-key directory, and per-drive secrets.
    #[config(
        default = "$AENV_HOME/drives",
        env = "AENV_DRIVE_STATE_DIR",
        parse_env = parse_required_path
    )]
    pub state_dir: PathBuf,
}

impl DriveConfig {
    /// Managed drives require both the master switch and a configured pool.
    pub fn enabled(&self) -> bool {
        self.enabled
            && self
                .thin_pool
                .as_deref()
                .is_some_and(|pool| !pool.trim().is_empty())
    }
}

#[derive(Debug, Config, Clone)]
pub struct MachineConfig {
    #[config(default = 2u32)]
    pub vcpu_count: u32,
    #[config(default = 1024u32)]
    pub mem_size_mib: u32,
    #[config(nested)]
    pub disk_rate_limit: DiskRateLimitConfig,
}

#[derive(Debug, Config, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct DiskRateLimitConfig {
    /// Enable per-sandbox disk I/O rate limiting via Firecracker's virtio-blk rate limiter.
    #[config(default = false)]
    pub enabled: bool,
    /// Sustained disk bandwidth limit in bytes per second (0 = unlimited).
    #[config(default = 0u64)]
    pub bandwidth_bytes_per_sec: u64,
    /// One-time bandwidth burst in bytes, granted once when the VM starts (maps
    /// to Firecracker's `one_time_burst`). It is a separate allowance consumed
    /// before the sustained bucket and is not replenished after use, so it only
    /// absorbs the initial I/O spike; it does not raise the steady-state rate.
    #[config(default = 0u64)]
    pub bandwidth_burst_bytes: u64,
    /// Sustained IOPS limit (0 = unlimited).
    #[config(default = 0u64)]
    pub iops: u64,
    /// One-time IOPS burst, granted once when the VM starts (maps to
    /// Firecracker's `one_time_burst`). Consumed before the sustained bucket and
    /// not replenished, so it only absorbs the initial spike, not steady state.
    #[config(default = 0u64)]
    pub iops_burst: u64,
}

#[derive(Debug, Config, Clone)]
pub struct SnapshotConfig {
    #[config(
        env = "AENV_SNAPSHOT_LOCAL_CACHE_PATH",
        parse_env = parse_required_path,
        default = "$AENV_HOME/snapshot-local-cache"
    )]
    pub local_cache_path: PathBuf,
    #[config(default = "posix_fs")]
    pub repository_backend: SnapshotRepositoryBackendKind,
    /// When true, snapshot artifacts are published to and fetched from the P2P
    /// transport after each commit. Has no effect unless `[p2p].enabled` is also true.
    #[config(default = true)]
    pub p2p_enabled: bool,
    #[config(nested)]
    pub image_publish: SnapshotImagePublishConfig,
    #[config(nested)]
    pub publish_compression: SnapshotPublishCompressionConfig,
    #[config(nested)]
    pub memory_startup_pack: SnapshotStartupPackConfig,
}

#[derive(Debug, Config, Clone)]
pub struct SnapshotImagePublishConfig {
    #[config(default = false)]
    pub enabled: bool,
}

/// Publish-time compression for snapshot layers uploaded to OSS/ACR. Local
/// layers always stay raw so local resume pays no decompression cost; when
/// enabled, memory layers and incremental read-write layers are compressed
/// once as they are uploaded, cutting network bytes for cross-node resume.
#[derive(Debug, Config, Clone)]
pub struct SnapshotPublishCompressionConfig {
    #[config(default = true)]
    pub enabled: bool,
    #[config(default = "lz4")]
    pub algorithm: OverlaybdCompressionAlgorithm,
    /// Number of blocking threads used to compress 4KiB blocks within a
    /// layer. 1 = sequential (identical output layout at any value).
    #[config(default = 1)]
    pub workers: usize,
}

/// Bucket addressing style for the S3-compatible snapshot backend.
///
/// When unset, the backend auto-detects the style: Alibaba OSS and
/// bucket-in-endpoint hosts use virtual-host addressing, and everything else
/// falls back to path style. Set this explicitly when a provider's required
/// or preferred style differs from that default.
#[derive(Debug, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OssAddressingStyle {
    Path,
    Virtual,
}

/// Publish-time startup memory manifest (OSS backend only). Records the
/// pages touched during a short local re-resume at capture, uploads a tiny
/// v3 page manifest in first-touch order, and prefetches the listed
/// positions concurrently on cold resume. Pages not yet prefetched fall back
/// to the normal OverlayBD demand path immediately.
#[derive(Debug, Config, Clone)]
pub struct SnapshotStartupPackConfig {
    #[config(default = false)]
    pub enabled: bool,
    /// Minimum observation window after the recording device's first read.
    #[config(default = 200u64)]
    pub record_min_window_ms: u64,
    /// Stop recording when no new page AND no in-flight read persists for
    /// this long (in-flight reads never count as quiet).
    #[config(default = 300u64)]
    pub record_quiet_ms: u64,
    /// Hard cap of the recording window.
    #[config(default = 2000u64)]
    pub record_max_window_ms: u64,
    /// Best-effort budget for prepare + record + package; aborts the pack
    /// (not the publish) when exceeded. Cleanup is NOT bounded by this.
    #[config(default = 10u64)]
    pub record_budget_secs: u64,
    /// Per-pack page-data cap (hard truncation in the pack writer).
    #[config(default = 1073741824u64)]
    pub max_pack_bytes: u64,
    /// Consume startup manifests at resume time (A/B switch, independent of
    /// recording): register the manifest's layers with the shared layer cache
    /// and prefetch their listed blocks. Legacy v1/v2 records and missing
    /// descriptors always fall back to plain on-demand resume.
    #[config(default = false)]
    pub consume_enabled: bool,
    /// Hard bound on a manifest's queueing plus download time; an overdue
    /// manifest fails and resume proceeds on-demand.
    #[config(default = 30u64)]
    pub consume_timeout_secs: u64,
}

#[derive(Debug, Deserialize, Clone)]
pub struct OssBackendConfig {
    pub endpoint: String,
    pub bucket: String,
    pub prefix: Option<String>,
    #[serde(alias = "credentialProcess", alias = "credential-process")]
    pub credential_process: Option<String>,
    pub access_key_id: Option<String>,
    pub access_key_secret: Option<String>,
    pub security_token: Option<String>,
    pub region: Option<String>,
    #[serde(alias = "addressingStyle", alias = "addressing-style")]
    pub addressing_style: Option<OssAddressingStyle>,
    pub cache_max_size_gb: Option<u64>,
    /// Optional read-only fallback endpoint (durable mirror). Absent means the
    /// backend behaves exactly as before.
    #[serde(alias = "fallback_endpoint")]
    pub fallback: Option<OssFallbackConfig>,
    /// Per-attempt deadline for one object-store write attempt.
    ///
    /// The default (4 s) is right for fast links; raise it on links where a
    /// multipart part legitimately takes longer, or large layer uploads fail
    /// with `write part timeout` while the upload is still making progress.
    pub write_attempt_timeout_secs: Option<u64>,
}

/// Read-only mirror for the OSS repository backend.
///
/// Reads fall back to this endpoint when the primary is unreachable. Writes and
/// conditional writes always stay on the primary. Immutable content-addressed
/// objects (managed layer blobs) also fall back on `NotFound`; mutable records
/// never do, so a stale mirror cannot resurrect deleted state.
#[derive(Debug, Deserialize, Clone)]
pub struct OssFallbackConfig {
    pub endpoint: String,
    pub bucket: String,
    pub prefix: Option<String>,
    #[serde(alias = "credentialProcess", alias = "credential-process")]
    pub credential_process: Option<String>,
    pub access_key_id: Option<String>,
    pub access_key_secret: Option<String>,
    pub security_token: Option<String>,
    pub region: Option<String>,
    #[serde(alias = "addressingStyle", alias = "addressing-style")]
    pub addressing_style: Option<OssAddressingStyle>,
    /// Seconds to keep routing reads to the mirror after the primary fails,
    /// before probing the primary again. Defaults to 30.
    #[serde(alias = "cooldownSecs")]
    pub cooldown_secs: Option<u64>,
    /// Per-request timeout in seconds for primary reads while a fallback is
    /// configured, so failover does not wait out the client's default timeout.
    /// Defaults to 5.
    #[serde(alias = "primaryTimeoutSecs")]
    pub primary_timeout_secs: Option<u64>,
}

#[derive(Debug, Deserialize, Clone, Copy, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotImageStoragePolicy {
    #[default]
    ObjectStorage,
    SourceRegistry,
}

#[derive(Debug, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotRepositoryBackendKind {
    PosixFs,
    Oss,
}

#[derive(Debug, Config, Clone)]
pub struct UblkTomlConfig {
    /// Path to the `uvm-ublk-daemon` binary.
    #[config(env = "AENV_UBLK_DAEMON_BINARY_PATH", parse_env = parse_required_path)]
    pub daemon_binary_path: Option<PathBuf>,
    /// Unix socket path for the ublk daemon.
    #[config(default = "$AENV_RUNTIME/ublk-daemon.sock")]
    pub daemon_socket_path: PathBuf,
    /// Optional override for the ublk daemon log file.
    /// Defaults to `$AENV_HOME/logs/ublk-daemon.log` after normalization.
    pub daemon_log_path: Option<PathBuf>,
    /// HTTP listen address for ublk daemon metrics. Empty string disables it.
    #[config(env = "AENV_UBLK_DAEMON_METRICS_LISTEN_ADDR", parse_env = parse_trimmed_string, default = "0.0.0.0:9103")]
    pub daemon_metrics_listen_addr: String,
    #[config(nested)]
    pub overlaybd: UblkOverlaybdTomlConfig,
}

#[derive(Debug, Config, Clone)]
pub struct UblkOverlaybdTomlConfig {
    #[config(default = "$AENV_HOME/overlaybd/overlaybd-global.json")]
    pub global_config_path: PathBuf,
    #[config(default = false)]
    pub read_only: bool,
    /// Runtime upper format for newly materialized writable OverlayBD images.
    /// Existing source uppers keep their own mode. Default: `hybridLogStructured`.
    #[config(default = "hybridLogStructured")]
    pub runtime_upper_mode: UpperMode,
    /// Permit shrinking a fresh cold-sandbox rootfs. Default: `false`.
    #[config(default = false)]
    pub allow_shrink: bool,
    /// Timeout for the OverlayBD resize tool. Default: `120`.
    #[config(default = 120u64)]
    pub resize_timeout_secs: u64,
    /// Worker threads of the overlaybd runtime's dedicated remote-I/O
    /// runtime (OSS/registry downloads); written as `remoteIoWorkers` into
    /// generated overlaybd global configs. Default: `4`.
    #[config(default = 4u64)]
    pub remote_io_workers: u64,
    /// Enable overlaybd layer-level background download. Default: `false`.
    #[config(default = false)]
    pub download_enable: bool,
    /// Timeout for overlaybd P2P provider lookup requests. Default: `300`.
    #[config(default = 300u64)]
    pub p2p_lookup_timeout_ms: u64,
    /// Timeout for overlaybd P2P foreground range fetches. Default: `2000`.
    #[config(default = 2000u64)]
    pub p2p_fetch_range_timeout_ms: u64,
}

#[derive(Debug, Deserialize, Clone, Copy, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OverlaybdCompressionAlgorithm {
    #[default]
    Lz4,
    Zstd,
}

#[derive(Debug, Config, Clone)]
pub struct MemorySnapshotConfig {
    #[config(default = "$AENV_HOME/overlaybd/mem-overlaybd-global.json")]
    pub overlaybd_global_config_path: PathBuf,
    /// Enable Firecracker KVM dirty-page tracking for memory snapshots.
    /// Default: true; set the environment variable to false to use mincore.
    #[config(env = "AGENTENV_MEMORY_SNAPSHOT_TRACK_DIRTY_PAGES", default = true)]
    pub track_dirty_pages: bool,
    #[config(nested)]
    pub background_download: MemorySnapshotBackgroundDownloadConfig,
}

/// Resources for managed Dockerfile build workers.
#[derive(Debug, Config, Clone)]
pub struct TemplateBuildConfig {
    /// Maximum managed builds admitted per node, including publication and cleanup.
    #[config(default = 4usize)]
    pub max_concurrent_builds: usize,
    #[config(default = "docker.io/moby/buildkit:v0.33.0")]
    pub builder_image: String,
    #[config(default = 16u32)]
    pub builder_cpu_count: u32,
    #[config(default = 32768u32)]
    pub builder_memory_mb: u32,
    /// Capacity of each build's writable clone of the repository's shared cache seed.
    #[config(default = 65536u64)]
    pub cache_size_mb: u64,
}

#[derive(Debug, Config, Clone)]
pub struct MemorySnapshotBackgroundDownloadConfig {
    #[config(default = true)]
    pub enable: bool,
    #[config(default = 0i32)]
    pub delay: i32,
    #[config(default = 1i32)]
    pub delay_extra: i32,
    #[config(default = 5i32)]
    pub try_cnt: i32,
    #[config(default = 16_777_216u32)]
    pub block_size: u32,
    #[config(default = 4usize)]
    pub concurrency: usize,
    /// Cap on in-flight background download blocks enforced by the cache
    /// backend's download queue, shared by every layer download on the node
    /// (bounds total scratch memory). Fixed when the backend is created;
    /// per-image overrides never resize it.
    #[config(default = 16usize)]
    pub max_inflight_blocks: usize,
}

impl MemorySnapshotBackgroundDownloadConfig {
    pub(crate) fn to_overlaybd_download_config(&self) -> overlaybd::config::DownloadConfig {
        overlaybd::config::DownloadConfig {
            enable: self.enable,
            delay: self.delay,
            delay_extra: self.delay_extra,
            // Memory-snapshot background download is intentionally unthrottled;
            // OSS/registry image configs may still carry maxMBps and it keeps
            // working there via the shared throttle.
            max_mbps: 0,
            try_cnt: self.try_cnt,
            block_size: self.block_size,
            concurrency: self.concurrency,
            max_inflight_blocks: self.max_inflight_blocks,
            // Not a memory-snapshot knob: the cache scheduler default applies.
            max_concurrent_files: overlaybd::config::DownloadConfig::default().max_concurrent_files,
        }
    }
}

#[derive(Debug, Config, Clone)]
pub struct ObservabilityConfig {
    /// Enables the node/admin observability service exposed by the API layer.
    #[config(default = true)]
    pub enabled: bool,
    #[config(nested)]
    pub scheduler_report: ObservabilitySchedulerReportConfig,
    #[config(nested)]
    pub tracing: ObservabilityTracingConfig,
}

#[derive(Debug, Config, Clone)]
pub struct ObservabilitySchedulerReportConfig {
    /// Enables scheduler heartbeat reporting. The scheduler endpoint is read
    /// from `[cluster].scheduler_endpoint`.
    #[config(default = false, env = "AENV_OBSERVABILITY_SCHEDULER_REPORT_ENABLED")]
    pub enabled: bool,
    #[config(default = 5u64, env = "AENV_OBSERVABILITY_REPORT_INTERVAL_SECS")]
    pub interval_secs: u64,
}

/// OTLP trace export of sandbox lifecycle spans.
///
/// Spans continue the W3C `traceparent` the caller sends, so one job's trace
/// shows this node's stage breakdown. Off by default; when off no tracing
/// layer is installed.
#[derive(Debug, Config, Clone)]
pub struct ObservabilityTracingConfig {
    /// Exports lifecycle spans over OTLP/HTTP protobuf.
    #[config(default = false, env = "AENV_OBSERVABILITY_TRACING_ENABLED")]
    pub enabled: bool,
    /// Full OTLP/HTTP traces URL, for example `http://127.0.0.1:4318/v1/traces`.
    /// The standard `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` overrides it. Unset
    /// falls back to `OTEL_EXPORTER_OTLP_ENDPOINT`, then the OTLP default.
    #[config(env = "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT", parse_env = parse_trimmed_string)]
    pub otlp_endpoint: Option<String>,
    /// Share of root traces recorded when a request carries no sampled
    /// `traceparent`, from 0 to 1. A request with a sampled parent is always
    /// exported and one with an unsampled parent never is.
    #[config(default = 0.0f64, env = "AENV_OBSERVABILITY_TRACING_ROOT_RATIO")]
    pub root_ratio: f64,
    /// Resource `service.name` on exported spans.
    #[config(default = "agentenv", env = "AENV_OBSERVABILITY_TRACING_SERVICE_NAME")]
    pub service_name: String,
    /// Extra HTTP headers on every export request. The standard
    /// `OTEL_EXPORTER_OTLP_HEADERS` adds to them, which keeps tokens out of
    /// the config file.
    pub headers: Option<std::collections::BTreeMap<String, String>>,
}

impl ObservabilityTracingConfig {
    /// What the exporter needs, with `host_id` as the resource `host.id`.
    pub fn settings(
        &self,
        host_id: Option<String>,
    ) -> agentenv_observability::otel::TracingSettings {
        agentenv_observability::otel::TracingSettings {
            otlp_endpoint: self
                .otlp_endpoint
                .clone()
                .filter(|endpoint| !endpoint.is_empty()),
            headers: self.headers.clone().unwrap_or_default(),
            root_ratio: self.root_ratio,
            service_name: self.service_name.clone(),
            host_id,
        }
    }

    fn validate(&self) -> Result<()> {
        if !(0.0..=1.0).contains(&self.root_ratio) {
            bail!(
                "invalid observability.tracing config: root_ratio must be between 0 and 1, got {}",
                self.root_ratio
            );
        }
        if self.service_name.trim().is_empty() {
            bail!("invalid observability.tracing config: service_name must not be empty");
        }
        Ok(())
    }
}

#[derive(Debug, Config, Clone)]
pub struct ClusterConfig {
    /// Shared gRPC scheduler endpoint for cluster-level services.
    #[config(
        env = "AENV_OBSERVABILITY_SCHEDULER_ENDPOINT",
        parse_env = parse_trimmed_string
    )]
    pub scheduler_endpoint: Option<String>,
}

#[derive(Debug, Config, Clone)]
pub struct NodeIdentityConfig {
    #[config(env = "AENV_NODE_ID")]
    pub node_id: Option<String>,
    #[config(env = "AENV_CLUSTER_ID")]
    pub cluster_id: Option<String>,
    #[config(env = "AENV_SERVICE_INSTANCE_ID")]
    pub service_instance_id: Option<String>,
}

#[derive(Debug, Config, Clone)]
pub struct OrchestratorConfig {
    #[config(default = 15u64)]
    pub metrics_interval_secs: u64,
    #[config(default = 3600u64)]
    pub metrics_retention_secs: u64,

    #[config(default = 1000u64)]
    pub auto_evict_interval_ms: u64,
    #[config(default = 15u64)]
    pub default_sandbox_timeout_secs: u64,
    #[config(default = 300u64)]
    pub auto_resume_min_sandbox_timeout_secs: u64,
    #[config(
        default = "$AENV_HOME/persisted-sandboxes",
        env = "AENV_PERSISTED_SANDBOX_STORE_PATH",
        parse_env = parse_required_path
    )]
    pub persisted_sandbox_store_path: PathBuf,
}

/// Custom extension service integration.
///
/// The custom extension is an external HTTP service that extends node
/// behavior. Its only current capability is sandbox lifecycle hooks
/// (`/sandbox-hook/*`), but more may be added in the future.
#[derive(Debug, Config, Clone)]
pub struct CustomExtensionConfig {
    /// Optional HTTP base URL of the custom extension service.
    /// When unset, the custom extension integration is fully disabled.
    #[config(env = "AENV_CUSTOM_EXTENSION_URL", parse_env = parse_trimmed_string)]
    pub url: Option<String>,
    /// Timeout for custom extension HTTP calls, in milliseconds.
    #[config(default = 5000u64)]
    pub timeout_ms: u64,
}

#[derive(Debug, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum P2pTransportKind {
    Disabled,
    Iroh,
}

#[derive(Debug, Config, Clone)]
pub struct P2pConfig {
    #[config(default = false)]
    pub enabled: bool,
    #[config(default = "iroh")]
    pub transport: P2pTransportKind,
    #[config(default = "$AENV_HOME/p2p/store")]
    pub store_dir: PathBuf,
    #[config(default = "0.0.0.0:0")]
    pub listen_addr: String,
    #[config(default = 5000u64)]
    pub lookup_timeout_ms: u64,
    #[config(default = 30000u64)]
    pub fetch_timeout_ms: u64,
    #[config(default = 5u64)]
    pub peer_discovery_refresh_interval_secs: u64,
    /// Seconds between best-effort re-announcements of every locally published
    /// artifact key to the scheduler. `0` disables periodic re-announcement;
    /// publishes and remote fetches still announce immediately.
    #[config(default = 21600u64)]
    pub reannounce_interval_secs: u64,
}

macro_rules! impl_config_default {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl Default for $ty {
                fn default() -> Self {
                    <$ty as confique::Config>::builder()
                        .load()
                        .expect(concat!(stringify!($ty), " defaults are complete"))
                }
            }
        )+
    };
}
pub(crate) use impl_config_default;

impl_config_default!(
    AppConfig,
    BackendConfig,
    PosixFsBackendConfig,
    FirecrackerConfig,
    PoolTomlConfig,
    PoolComponentConfig,
    FirecrackerProcessPoolConfig,
    KernelConfig,
    ToolsConfig,
    SandboxProxyConfig,
    EnvdConfig,
    SandboxConfig,
    VolumeConfig,
    DriveConfig,
    MachineConfig,
    SnapshotConfig,
    SnapshotImagePublishConfig,
    SnapshotPublishCompressionConfig,
    UblkTomlConfig,
    UblkOverlaybdTomlConfig,
    MemorySnapshotConfig,
    TemplateBuildConfig,
    MemorySnapshotBackgroundDownloadConfig,
    ObservabilityConfig,
    ObservabilitySchedulerReportConfig,
    ClusterConfig,
    NodeIdentityConfig,
    OrchestratorConfig,
    P2pConfig,
    CustomExtensionConfig,
);

impl AppConfig {
    fn manifest_firecracker(&self) -> &ManifestDownload {
        SetupDependencyManifest::get()
            .firecracker
            .for_mode(self.virtualization_mode)
    }

    fn manifest_kernel(&self) -> &ManifestDownload {
        SetupDependencyManifest::get()
            .kernel
            .for_mode(self.virtualization_mode)
    }

    pub fn resolved_firecracker_binary_path(&self) -> PathBuf {
        self.firecracker.binary_path.clone().unwrap_or_else(|| {
            let version = self
                .firecracker
                .version
                .as_deref()
                .unwrap_or(&self.manifest_firecracker().version);
            self.deps_path
                .join("firecracker")
                .join(version)
                .join("firecracker")
        })
    }

    pub(crate) fn resolved_firecracker_runtime_id(&self) -> Result<&str> {
        if self.firecracker.binary_path.is_some() && self.firecracker.runtime_id.is_none() {
            bail!("firecracker.binary_path requires an immutable firecracker.runtime_id");
        }
        Ok(self.firecracker.runtime_id.as_deref().unwrap_or_else(|| {
            self.firecracker
                .version
                .as_deref()
                .unwrap_or(&self.manifest_firecracker().version)
        }))
    }

    /// Kernel version this node supports: an explicit `[kernel] version`, or
    /// the bundled deps manifest entry for the active virtualization mode.
    /// Used by required-mode snapshot admission, which cannot accept an
    /// empty or `unknown` answer.
    pub fn resolved_kernel_version(&self) -> &str {
        self.kernel
            .version
            .as_deref()
            .unwrap_or(&self.manifest_kernel().version)
    }

    pub fn resolved_kernel_image_path(&self) -> PathBuf {
        self.kernel.image_path.clone().unwrap_or_else(|| {
            let version = self
                .kernel
                .version
                .as_deref()
                .unwrap_or(&self.manifest_kernel().version);
            self.deps_path
                .join("kernel")
                .join(version)
                .join("vmlinux.bin")
        })
    }

    /// Installed-kernel key of the default guest kernel. `None` when
    /// `[kernel] image_path` points outside the managed deps tree, because such
    /// kernels have no stable key and are identified by digest alone.
    pub fn resolved_kernel_deps_version(&self) -> Option<String> {
        if self.kernel.image_path.is_some() {
            return None;
        }
        Some(
            self.kernel
                .version
                .clone()
                .unwrap_or_else(|| self.manifest_kernel().version.clone()),
        )
    }

    pub fn resolved_tools_version(&self) -> &str {
        self.tools
            .version
            .as_deref()
            .unwrap_or(&SetupDependencyManifest::get().tools.version)
    }

    pub fn resolved_tools_drive_path_for_version(&self, version: &str) -> Result<PathBuf> {
        let version = semver::Version::parse(version).with_context(|| {
            format!(
                "invalid tools drive version '{version}': expected SemVer without build metadata"
            )
        })?;
        if !version.build.is_empty() {
            bail!("invalid tools drive version '{version}': build metadata is not supported");
        }
        Ok(self
            .deps_path
            .join("tools")
            .join(version.to_string())
            .join("tools.ext4"))
    }

    pub fn resolved_tools_drive_path(&self) -> Result<PathBuf> {
        self.resolved_tools_drive_path_for_version(self.resolved_tools_version())
    }

    pub(crate) fn resolved_overlaybd_oci_converter_id(&self) -> String {
        let version = self
            .overlaybd
            .as_ref()
            .map(|overlaybd| overlaybd.version.as_str())
            .unwrap_or(&SetupDependencyManifest::get().overlaybd.version);
        format!("overlaybd-oci:{version}:agentenv-cache-v1")
    }

    /// Path of the generated overlaybd global config dedicated to the offline
    /// C++ conversion tools (`overlaybd-apply`). It mirrors the runtime global
    /// config but points at an isolated cacheDir: the C++ file cache manages
    /// cacheDir as flat files and evicts (truncate+unlink) whatever it finds,
    /// which would destroy the Rust runtime cache's per-entry directories if
    /// both shared `remote-blocks`.
    pub(crate) fn resolved_overlaybd_convert_global_config_path(&self) -> PathBuf {
        self.ublk
            .overlaybd
            .global_config_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("convert-overlaybd-global.json")
    }

    /// Path of the generated overlaybd global config dedicated to the offline
    /// C++ resize tool (`overlaybd-resize`). It mirrors the runtime global
    /// config but points at an isolated cacheDir: the C++ file cache manages
    /// cacheDir as flat files and evicts (truncate+unlink) whatever it finds,
    /// which would destroy the Rust runtime cache's per-entry directories if
    /// both shared `remote-blocks`.
    pub(crate) fn resolved_overlaybd_resize_global_config_path(&self) -> PathBuf {
        self.ublk
            .overlaybd
            .global_config_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("resize-overlaybd-global.json")
    }

    /// Resolve the cpu-template-helper binary path derived from deps_path + version.
    /// Returns `None` if the binary does not exist on disk.
    pub fn resolved_cpu_template_helper(&self) -> Option<PathBuf> {
        let version = self
            .firecracker
            .version
            .as_deref()
            .unwrap_or(&self.manifest_firecracker().version);
        let path = self
            .deps_path
            .join("firecracker")
            .join(version)
            .join("cpu-template-helper");
        path.exists().then_some(path)
    }

    pub fn resolved_regctl_binary(&self) -> PathBuf {
        regctl_path(&self.deps_path)
    }

    pub(crate) fn image_cache_layout(&self) -> ResolvedImageCacheConfig {
        self.image.cache.layout()
    }

    pub fn network_pool_config(&self) -> warm_pool::PoolConfig {
        let pool = &self.pool.network;

        warm_pool::PoolConfig {
            low_watermark: self.pool.low_watermark,
            high_watermark: self.pool.high_watermark,
            maintenance_enabled: pool.enabled && pool.maintenance_enabled,
            startup_prewarm: pool.startup_prewarm,
        }
    }

    pub fn block_pool_config(&self) -> Option<warm_pool::PoolConfig> {
        let pool = &self.pool.block;

        if !pool.enabled {
            return None;
        }

        Some(warm_pool::PoolConfig {
            low_watermark: self.pool.low_watermark,
            high_watermark: self.pool.high_watermark,
            // The ublk daemon uses async request-time refill because the
            // reusable device shape is image/size dependent.
            maintenance_enabled: false,
            startup_prewarm: pool.startup_prewarm,
        })
    }

    pub fn firecracker_pool_config(&self) -> Option<ResolvedFirecrackerPoolConfig> {
        let pool = &self.pool.firecracker;

        if !pool.enabled {
            return None;
        }

        Some(ResolvedFirecrackerPoolConfig {
            pool: warm_pool::PoolConfig {
                low_watermark: self.pool.low_watermark,
                high_watermark: self.pool.high_watermark,
                maintenance_enabled: pool.maintenance_enabled,
                startup_prewarm: pool.startup_prewarm,
            },
            fill_concurrency: pool.fill_concurrency,
        })
    }

    fn normalize(&mut self, config_dir: &Path) -> Result<()> {
        // Resolve config-owned filesystem paths relative to the active config file.
        // This preserves existing mounted-config behavior while letting confique own
        // layered value selection.
        self.home_path = resolve_relative_to(config_dir, &self.home_path);
        self.runtime_path = resolve_path(&self.home_path, config_dir, &self.runtime_path);
        self.deps_path = resolve_path(&self.home_path, config_dir, &self.deps_path);

        self.normalize_dependency_override_paths(config_dir);
        self.normalize_firecracker_runtimes()?;
        resolve_optional_config_path_or(
            &mut self.firecracker.work_dir,
            &self.home_path,
            config_dir,
            "firecracker-work",
        );
        resolve_optional_config_path_or(
            &mut self.firecracker.serial_dir,
            &self.home_path,
            config_dir,
            "logs/serial",
        );

        resolve_optional_config_path_or(
            &mut self.ublk.daemon_binary_path,
            &self.home_path,
            config_dir,
            "ublk/uvm-ublk-daemon",
        );
        self.ublk.daemon_socket_path = resolve_runtime_path(
            &self.home_path,
            &self.runtime_path,
            config_dir,
            &self.ublk.daemon_socket_path,
        );
        resolve_optional_config_path_or(
            &mut self.ublk.daemon_log_path,
            &self.home_path,
            config_dir,
            "logs/ublk-daemon.log",
        );

        self.ublk.overlaybd.global_config_path = resolve_path(
            &self.home_path,
            config_dir,
            &self.ublk.overlaybd.global_config_path,
        );

        ImageConfig::normalize(&mut self.image, config_dir, &self.home_path);

        self.memory_snapshot.overlaybd_global_config_path = resolve_path(
            &self.home_path,
            config_dir,
            &self.memory_snapshot.overlaybd_global_config_path,
        );
        self.orchestrator.persisted_sandbox_store_path = resolve_path(
            &self.home_path,
            config_dir,
            &self.orchestrator.persisted_sandbox_store_path,
        );

        self.snapshot.local_cache_path =
            resolve_path(&self.home_path, config_dir, &self.snapshot.local_cache_path);
        self.drive.state_dir = resolve_path(&self.home_path, config_dir, &self.drive.state_dir);

        if self.snapshot.repository_backend == SnapshotRepositoryBackendKind::PosixFs {
            let posix_fs = self
                .backend
                .posix_fs
                .get_or_insert_with(PosixFsBackendConfig::default);
            posix_fs.snapshot_store =
                resolve_path(&self.home_path, config_dir, &posix_fs.snapshot_store);
        }

        self.p2p.store_dir = resolve_path(&self.home_path, config_dir, &self.p2p.store_dir);

        // Dirty-page tracking is a KVM-only default. Disable it before
        // validation so an existing PVM configuration needs no new override.
        if self.virtualization_mode == VirtualizationMode::Pvm {
            self.memory_snapshot.track_dirty_pages = false;
        }

        self.cluster.normalize();
        self.sandbox_proxy.normalize()?;

        Ok(())
    }

    fn normalize_dependency_override_paths(&mut self, config_dir: &Path) {
        let home_path = self.home_path.clone();

        if let Some(binary_path) = self.firecracker.binary_path.as_mut() {
            *binary_path = resolve_path(&home_path, config_dir, binary_path);
        }
        if let Some(runtimes) = self.firecracker.runtimes.as_mut() {
            for runtime in runtimes.values_mut() {
                runtime.binary_path = resolve_path(&home_path, config_dir, &runtime.binary_path);
            }
        }

        if let Some(image_path) = self.kernel.image_path.as_mut() {
            *image_path = resolve_path(&home_path, config_dir, image_path);
        }

        if let Some(drive_path) = self.tools.drive_path.as_mut() {
            *drive_path = resolve_path(&home_path, config_dir, drive_path);
        }
    }

    fn validate(&self) -> Result<()> {
        self.validate_pool_config()?;
        self.validate_firecracker_runtimes()?;
        self.image.cache.gc.validate()?;
        NetworkConfig::validate(&self.network)?;
        if self.ublk.overlaybd.resize_timeout_secs == 0 {
            bail!("invalid ublk.overlaybd config: resize_timeout_secs must be > 0");
        }
        self.validate_memory_snapshot_options()?;
        if self.ublk.overlaybd.remote_io_workers == 0 {
            bail!("invalid ublk.overlaybd config: remote_io_workers must be > 0");
        }
        self.validate_memory_snapshot_background_download()?;
        self.validate_overlaybd_global_config_paths()?;
        self.validate_disk_rate_limit()?;
        self.validate_volume_limits()?;
        self.validate_drive_limits()?;
        self.validate_template_builder()?;
        self.observability.tracing.validate()?;
        if self.sandbox.clone_reseal_timeout_secs == 0 {
            bail!("sandbox.clone_reseal_timeout_secs must be greater than 0");
        }
        self.vsock.validate(self.tools.control_plane_port)?;
        Ok(())
    }

    fn validate_drive_limits(&self) -> Result<()> {
        let drive = &self.drive;
        if drive.enabled
            && drive
                .thin_pool
                .as_deref()
                .is_none_or(|pool| pool.trim().is_empty())
        {
            bail!("drive.thin_pool must be set when drive.enabled is true");
        }
        if drive.max_size_mb == 0 {
            bail!("drive.max_size_mb must be greater than 0");
        }
        if drive.max_size_mb > u64::MAX / (1024 * 1024) {
            bail!(
                "drive.max_size_mb must be at most {}",
                u64::MAX / (1024 * 1024)
            );
        }
        if drive.max_total_size_mb == 0 {
            bail!("drive.max_total_size_mb must be greater than 0");
        }
        if drive.max_total_size_mb < drive.max_size_mb {
            bail!("drive.max_total_size_mb must be at least drive.max_size_mb");
        }
        if drive.max_drives == 0 {
            bail!("drive.max_drives must be greater than 0");
        }
        if drive.max_drives_per_sandbox == 0 || drive.max_drives_per_sandbox > drive.max_drives {
            bail!("drive.max_drives_per_sandbox must be between 1 and drive.max_drives");
        }
        if !(1..=100).contains(&drive.data_usage_limit_percent) {
            bail!("drive.data_usage_limit_percent must be between 1 and 100");
        }
        if !(1..=100).contains(&drive.metadata_usage_limit_percent) {
            bail!("drive.metadata_usage_limit_percent must be between 1 and 100");
        }
        if drive.metadata_reserve_blocks == 0 {
            bail!("drive.metadata_reserve_blocks must be greater than 0");
        }
        if drive.luks_iter_time_ms == Some(0) {
            bail!("drive.luks_iter_time_ms must be greater than 0 when set");
        }
        Ok(())
    }

    fn validate_template_builder(&self) -> Result<()> {
        let builder = &self.template_build;
        if builder.max_concurrent_builds == 0 {
            bail!("template_build.max_concurrent_builds must be greater than 0");
        }
        if builder.builder_image.trim().is_empty() {
            bail!("template_build.builder_image must not be empty");
        }
        if !(1..=255).contains(&builder.builder_cpu_count) {
            bail!("template_build.builder_cpu_count must be between 1 and 255");
        }
        if !(256..=i32::MAX as u32).contains(&builder.builder_memory_mb) {
            bail!(
                "template_build.builder_memory_mb must be between 256 and {} MiB",
                i32::MAX
            );
        }
        if builder.cache_size_mb < 1024 {
            bail!("template_build.cache_size_mb must be at least 1024 MiB");
        }
        Ok(())
    }

    fn validate_volume_limits(&self) -> Result<()> {
        if self.volume.max_size_mb == 0 {
            bail!("volume.max_size_mb must be greater than 0");
        }
        if self.volume.max_size_mb > u64::MAX / (1024 * 1024) {
            bail!(
                "volume.max_size_mb must be at most {}",
                u64::MAX / (1024 * 1024)
            );
        }
        if self.volume.max_volume_count == 0 || self.volume.max_volume_count > MAX_VOLUME_MOUNTS {
            bail!(
                "volume.max_volume_count must be between 1 and {}",
                MAX_VOLUME_MOUNTS
            );
        }
        Ok(())
    }

    /// Reject internally inconsistent or out-of-range disk rate limit configs so
    /// operator mistakes fail at load time. Disabled sections are skipped: both
    /// the fresh-boot and snapshot-resume paths ignore all configured values when
    /// disabled, so dormant/pre-staged values must not block startup.
    ///
    /// When enabled: a one-time burst is meaningless without a nonzero sustained
    /// limit (`build_disk_rate_limiter` only creates a bucket when the sustained
    /// value is > 0, so a burst paired with a zero sustained limit is silently
    /// ignored), and every value must fit Firecracker's signed `i64` token-bucket
    /// fields (the consumer converts with `i64::try_from`, so an out-of-range
    /// value would otherwise only fail later at sandbox start).
    fn validate_disk_rate_limit(&self) -> Result<()> {
        let cfg = &self.machine.disk_rate_limit;
        if !cfg.enabled {
            return Ok(());
        }
        if cfg.bandwidth_burst_bytes > 0 && cfg.bandwidth_bytes_per_sec == 0 {
            bail!(
                "machine.disk_rate_limit: bandwidth_burst_bytes is set but \
                 bandwidth_bytes_per_sec is 0; a burst requires a nonzero sustained limit"
            );
        }
        if cfg.iops_burst > 0 && cfg.iops == 0 {
            bail!(
                "machine.disk_rate_limit: iops_burst is set but iops is 0; \
                 a burst requires a nonzero sustained limit"
            );
        }
        for (name, value) in [
            ("bandwidth_bytes_per_sec", cfg.bandwidth_bytes_per_sec),
            ("bandwidth_burst_bytes", cfg.bandwidth_burst_bytes),
            ("iops", cfg.iops),
            ("iops_burst", cfg.iops_burst),
        ] {
            if value > i64::MAX as u64 {
                bail!(
                    "machine.disk_rate_limit.{name} ({value}) exceeds the maximum \
                     supported value {}",
                    i64::MAX
                );
            }
        }
        Ok(())
    }

    fn validate_memory_snapshot_options(&self) -> Result<()> {
        let memory = &self.memory_snapshot;
        if !memory.track_dirty_pages {
            return Ok(());
        }
        if self.virtualization_mode == VirtualizationMode::Pvm {
            bail!(
                "memory_snapshot.track_dirty_pages=true is disabled in PVM mode because this combination has not been tested"
            );
        }
        Ok(())
    }

    /// Sanity-bound the memory-snapshot background download knobs so a legal
    /// config cannot allocate unbounded scratch or fan out unbounded requests.
    /// Peak scratch per active layer download is `block_size × concurrency`
    /// (the download chunk is `block_size` cache blocks fetched per request),
    /// and `max_inflight_blocks × block_size` node-wide.
    fn validate_memory_snapshot_background_download(&self) -> Result<()> {
        const MAX_BLOCK_SIZE: u64 = 64 * 1024 * 1024;
        const MAX_CONCURRENCY: usize = 16;
        const MAX_SCRATCH_BYTES: u64 = 256 * 1024 * 1024;
        let cfg = &self.memory_snapshot.background_download;
        if cfg.concurrency == 0 {
            bail!("memory_snapshot.background_download.concurrency must be > 0");
        }
        if cfg.concurrency > MAX_CONCURRENCY {
            bail!("memory_snapshot.background_download.concurrency must be <= {MAX_CONCURRENCY}");
        }
        if u64::from(cfg.block_size) > MAX_BLOCK_SIZE {
            bail!("memory_snapshot.background_download.block_size must be <= {MAX_BLOCK_SIZE}");
        }
        if u64::from(cfg.block_size) * cfg.concurrency as u64 > MAX_SCRATCH_BYTES {
            bail!(
                "memory_snapshot.background_download block_size * concurrency must be <= \
                 {MAX_SCRATCH_BYTES} bytes"
            );
        }
        const MAX_INFLIGHT_BLOCKS: usize = 128;
        if cfg.max_inflight_blocks == 0 {
            bail!("memory_snapshot.background_download.max_inflight_blocks must be > 0");
        }
        if cfg.max_inflight_blocks > MAX_INFLIGHT_BLOCKS {
            bail!(
                "memory_snapshot.background_download.max_inflight_blocks must be <= \
                 {MAX_INFLIGHT_BLOCKS}"
            );
        }
        // Backend-wide scratch budget: every in-flight chunk may allocate one
        // block_size buffer, so the global product must stay bounded too.
        const MAX_GLOBAL_SCRATCH_BYTES: u64 = 2 * 1024 * 1024 * 1024;
        let global_scratch = u64::from(cfg.block_size)
            .checked_mul(cfg.max_inflight_blocks as u64)
            .ok_or_else(|| {
                anyhow::anyhow!("memory_snapshot.background_download scratch overflow")
            })?;
        if global_scratch > MAX_GLOBAL_SCRATCH_BYTES {
            bail!(
                "memory_snapshot.background_download block_size * max_inflight_blocks must be <= \
                 {MAX_GLOBAL_SCRATCH_BYTES} bytes"
            );
        }
        if cfg.delay < 0 {
            bail!("memory_snapshot.background_download.delay must be >= 0");
        }
        if cfg.try_cnt < 1 {
            bail!("memory_snapshot.background_download.try_cnt must be >= 1");
        }
        Ok(())
    }

    pub(crate) fn validate_overlaybd_global_config_paths(&self) -> Result<()> {
        let paths = [
            (
                "ublk.overlaybd.global_config_path",
                &self.ublk.overlaybd.global_config_path,
            ),
            (
                "memory_snapshot.overlaybd_global_config_path",
                &self.memory_snapshot.overlaybd_global_config_path,
            ),
            (
                "derived convert overlaybd global config path",
                &self.resolved_overlaybd_convert_global_config_path(),
            ),
            (
                "derived resize overlaybd global config path",
                &self.resolved_overlaybd_resize_global_config_path(),
            ),
        ];
        let normalized =
            paths.map(|(name, path)| (name, overlaybd::config::lexically_normalize_path(path)));
        let canonical = normalized
            .clone()
            .map(|(name, path)| (name, std::fs::canonicalize(&path).ok()));

        for left in 0..normalized.len() {
            for right in (left + 1)..normalized.len() {
                let lexical_alias = normalized[left].1 == normalized[right].1;
                let canonical_alias =
                    canonical[left].1.is_some() && canonical[left].1 == canonical[right].1;
                if lexical_alias || canonical_alias {
                    bail!(
                        "{} ({:?}) and {} ({:?}) must be different",
                        normalized[left].0,
                        normalized[left].1,
                        normalized[right].0,
                        normalized[right].1,
                    );
                }
            }
        }
        Ok(())
    }

    fn validate_pool_config(&self) -> Result<()> {
        let network = self.network_pool_config();
        if network.maintenance_enabled {
            PoolTomlConfig::validate("network", &network)?;
        }
        if let Some(block) = self.block_pool_config() {
            PoolTomlConfig::validate("block", &block)?;
        }
        if let Some(firecracker) = self.firecracker_pool_config() {
            PoolTomlConfig::validate("firecracker", &firecracker.pool)?;
            if firecracker.fill_concurrency == 0 {
                bail!("invalid firecracker pool config: fill_concurrency must be > 0");
            }
        }
        Ok(())
    }
}

#[derive(Debug)]
pub struct ConfigManager {
    config: AppConfig,
    config_path: Option<PathBuf>,
}

static GLOBAL_CONFIG_MANAGER: OnceLock<ConfigManager> = OnceLock::new();

impl ConfigManager {
    pub fn global() -> &'static Self {
        if let Some(manager) = GLOBAL_CONFIG_MANAGER.get() {
            return manager;
        }

        #[cfg(test)]
        {
            Self::init_global().expect("test ConfigManager initialization failed")
        }

        #[cfg(not(test))]
        {
            GLOBAL_CONFIG_MANAGER
                .get()
                .expect("ConfigManager must be initialized before use")
        }
    }

    pub fn init_global() -> Result<&'static Self> {
        if let Some(manager) = GLOBAL_CONFIG_MANAGER.get() {
            return Ok(manager);
        }
        Self::set_global(Self::new()?)
    }

    pub fn init_global_from_path(path: &Path) -> Result<&'static Self> {
        if let Some(manager) = GLOBAL_CONFIG_MANAGER.get() {
            return Ok(manager);
        }
        Self::set_global(Self::new_from_path(path)?)
    }

    fn set_global(manager: Self) -> Result<&'static Self> {
        #[cfg(test)]
        let manager = {
            let mut manager = manager;
            assert_test_state_is_isolated(&manager.config);
            manager
                .config
                .sandbox
                .access_token_hash_seed
                .get_or_insert_with(|| TEST_ACCESS_TOKEN_HASH_SEED.to_string());
            manager
        };
        let _ = GLOBAL_CONFIG_MANAGER.set(manager);
        GLOBAL_CONFIG_MANAGER
            .get()
            .ok_or_else(|| anyhow!("failed to initialize global sandbox config manager"))
    }

    pub fn new() -> Result<Self> {
        let config_path = Self::env_path(ENV_CONFIG_PATH).unwrap_or_else(Self::default_config_path);
        let config = Self::load_config_file(&config_path)?;
        Ok(Self {
            config,
            config_path: Some(config_path),
        })
    }

    pub fn new_from_path(path: &Path) -> Result<Self> {
        let config = Self::load_config_file(path)?;
        Ok(Self {
            config,
            config_path: Some(path.to_path_buf()),
        })
    }

    pub fn config(&self) -> &AppConfig {
        &self.config
    }

    pub fn global_config() -> &'static AppConfig {
        Self::global().config()
    }

    pub fn config_path(&self) -> Option<&Path> {
        self.config_path.as_deref()
    }

    fn default_config_path() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("config")
            .join("default.toml")
    }

    fn load_config_file(path: &Path) -> Result<AppConfig> {
        let config_dir = path.parent().unwrap_or_else(|| Path::new("."));
        let mut config = AppConfig::builder()
            .env()
            .file(path)
            .load()
            .with_context(|| format!("load config {}", path.display()))?;
        #[cfg(test)]
        apply_test_state_dir_override(&mut config);
        config.normalize(config_dir)?;
        config.validate()?;

        Ok(config)
    }

    fn env_path(name: &str) -> Option<PathBuf> {
        std::env::var(name)
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    }
}

/// In test builds, `AENV_TEST_STATE_DIR` redirects the state roots to an
/// isolated directory (mirroring the Makefile test targets). Explicit
/// `AENV_HOME_PATH` / `AENV_RUNTIME_PATH` overrides win; the resolved values
/// are then checked by [`assert_test_state_is_isolated`].
#[cfg(test)]
fn apply_test_state_dir_override(config: &mut AppConfig) {
    let Some(root) = ConfigManager::env_path(ENV_TEST_STATE_DIR) else {
        return;
    };
    if ConfigManager::env_path(ENV_HOME_PATH).is_none() {
        config.home_path = root.join("home");
    }
    if ConfigManager::env_path(ENV_RUNTIME_PATH).is_none() {
        config.runtime_path = root.join("run");
    }
}

/// Test builds panic instead of resolving to a production state root.
#[cfg(test)]
pub(crate) fn assert_state_path_is_isolated(path: &Path, variable: &str) {
    // Compare stable filesystem identities, not lexical prefixes: `/var/run`
    // aliases `/run` on Linux and a symlink can point into a protected root.
    // `path_is_inside` resolves symlinks through the nearest existing ancestor,
    // so protected roots that do not exist yet are still normalized.
    if PRODUCTION_STATE_ROOTS
        .iter()
        .any(|root| path_is_inside(path, Path::new(*root)))
    {
        panic!(
            "refusing to use the production state path {} ({variable}) in a test build; \
             set AENV_TEST_STATE_DIR to an isolated directory before running tests",
            path.display()
        );
    }
}

/// Every state root a test build is about to use must be isolated.
#[cfg(test)]
pub(crate) fn assert_test_state_is_isolated(config: &AppConfig) {
    assert_state_path_is_isolated(&config.home_path, ENV_HOME_PATH);
    assert_state_path_is_isolated(&config.runtime_path, ENV_RUNTIME_PATH);
}

fn resolve_relative_to(base_dir: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        base_dir.join(path)
    }
}

const HOME_PATH_PLACEHOLDER: &str = "$AENV_HOME";
const RUNTIME_PATH_PLACEHOLDER: &str = "$AENV_RUNTIME";

fn resolve_path(home_path: &Path, config_dir: &Path, raw: &Path) -> PathBuf {
    let expanded = match raw.to_str() {
        Some(s) if s.contains(HOME_PATH_PLACEHOLDER) => {
            PathBuf::from(s.replace(HOME_PATH_PLACEHOLDER, &home_path.to_string_lossy()))
        }
        _ => raw.to_path_buf(),
    };
    resolve_relative_to(config_dir, &expanded)
}

fn resolve_runtime_path(
    home_path: &Path,
    runtime_path: &Path,
    config_dir: &Path,
    raw: &Path,
) -> PathBuf {
    let expanded = match raw.to_str() {
        Some(s) => PathBuf::from(
            s.replace(HOME_PATH_PLACEHOLDER, &home_path.to_string_lossy())
                .replace(RUNTIME_PATH_PLACEHOLDER, &runtime_path.to_string_lossy()),
        ),
        None => raw.to_path_buf(),
    };
    resolve_relative_to(config_dir, &expanded)
}

fn resolve_optional_config_path_or(
    path: &mut Option<PathBuf>,
    home_path: &Path,
    config_dir: &Path,
    default_relative_path: &str,
) {
    let resolved = match path.take() {
        Some(raw) => resolve_path(home_path, config_dir, &raw),
        None => home_path.join(default_relative_path),
    };
    *path = Some(resolved);
}

fn parse_required_path(raw: &str) -> std::result::Result<PathBuf, std::convert::Infallible> {
    Ok(PathBuf::from(raw.trim()))
}

fn parse_trimmed_string(raw: &str) -> std::result::Result<String, std::convert::Infallible> {
    Ok(raw.trim().to_string())
}

impl PoolTomlConfig {
    fn validate(name: &str, pool: &warm_pool::PoolConfig) -> Result<()> {
        if pool.low_watermark > pool.high_watermark {
            bail!(
                "invalid {name} pool config: low_watermark ({}) must be <= high_watermark ({})",
                pool.low_watermark,
                pool.high_watermark
            );
        }

        Ok(())
    }
}

impl ClusterConfig {
    fn normalize(&mut self) {
        self.scheduler_endpoint = self
            .scheduler_endpoint
            .as_deref()
            .map(str::trim)
            .filter(|endpoint| !endpoint.is_empty())
            .map(ToOwned::to_owned);
    }
}

impl SandboxProxyConfig {
    fn normalize(&mut self) -> Result<()> {
        let domains = &self.domains;
        let mut normalized = Vec::with_capacity(domains.len());
        for domain in domains {
            let domain = domain.trim().trim_end_matches('.');
            if domain.is_empty() {
                continue;
            }
            let Some(domain) = network::normalize_dns_name(domain) else {
                bail!("sandbox_proxy.domains contains invalid domain {domain:?}");
            };
            if !normalized.iter().any(|seen| seen == &domain) {
                normalized.push(domain);
            }
        }
        // Keep user order: domains[0] is the advertised sandbox response domain.
        self.domains = normalized;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use tempfile::tempdir;

    #[test]
    fn bundled_default_config_loads() -> Result<()> {
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR"));
        ConfigManager::new_from_path(&workspace.join("config/default.toml"))?;
        Ok(())
    }

    #[test]
    #[should_panic(expected = "AENV_TEST_STATE_DIR")]
    fn production_state_paths_are_rejected_in_test_builds() {
        assert_test_state_is_isolated(&AppConfig::default());
    }

    #[test]
    fn production_state_roots_cover_the_bundled_defaults() {
        let config = AppConfig::default();
        let home = config.home_path.to_str().expect("home path is utf8");
        let runtime = config.runtime_path.to_str().expect("runtime path is utf8");
        assert!(
            PRODUCTION_STATE_ROOTS.contains(&home),
            "guard is missing the home default {home}"
        );
        assert!(
            PRODUCTION_STATE_ROOTS.contains(&runtime),
            "guard is missing the runtime default {runtime}"
        );
    }

    #[test]
    #[should_panic(expected = "AENV_TEST_STATE_DIR")]
    fn var_run_alias_of_the_runtime_root_is_rejected() {
        // /var/run is a symlink to /run on common Linux layouts, so this path
        // resolves into the protected runtime root.
        let var_run_is_symlink = std::fs::symlink_metadata("/var/run")
            .map(|metadata| metadata.file_type().is_symlink())
            .unwrap_or(false);
        if !var_run_is_symlink {
            eprintln!("skipping: /var/run is not a symlink on this host");
            return;
        }
        assert_state_path_is_isolated(Path::new("/var/run/aenv"), "AENV_RUNTIME_PATH");
    }

    #[test]
    fn symlinked_path_into_a_protected_root_is_detected() {
        // Hermetic alias case: the symlink and the protected root both live in
        // a temp dir, so this does not depend on /run or /var/lib/aenv.
        let temp = tempdir().expect("temp dir");
        let protected = temp.path().join("protected");
        std::fs::create_dir_all(protected.join("home")).expect("create protected root");
        let alias = temp.path().join("alias");
        std::os::unix::fs::symlink(&protected, &alias).expect("create alias symlink");

        assert!(path_is_inside(&alias.join("home"), &protected));
        assert!(!path_is_inside(
            &temp.path().join("somewhere-else"),
            &protected
        ));
    }

    /// Dotted paths of every leaf key in the configuration schema.
    fn config_keys(meta: &confique::meta::Meta, prefix: &str, keys: &mut BTreeSet<String>) {
        for field in meta.fields {
            let path = if prefix.is_empty() {
                field.name.to_string()
            } else {
                format!("{prefix}.{}", field.name)
            };
            match field.kind {
                confique::meta::FieldKind::Leaf { .. } => {
                    keys.insert(path);
                }
                confique::meta::FieldKind::Nested { meta } => config_keys(meta, &path, keys),
            }
        }
    }

    /// Keys in the reference's tables. A `` ## `[section]` `` heading sets the
    /// table prefix, `## Global Settings` selects top-level keys, and any
    /// other `##` heading ends the current section. A row may name a
    /// subsection in its first column, as in `` | `[pool.block]` | `enabled` | ``.
    fn documented_config_keys(reference: &str) -> BTreeSet<String> {
        // Documents config/deps_manifest.toml, not the runtime configuration.
        const OTHER_FILE_SECTIONS: &[&str] = &["protoc"];

        let mut keys = BTreeSet::new();
        let mut section = None;
        for line in reference.lines() {
            if let Some(heading) = line.strip_prefix("## ") {
                section = match heading {
                    "Global Settings" => Some(String::new()),
                    _ => heading
                        .strip_prefix("`[")
                        .and_then(|rest| rest.strip_suffix("]`"))
                        .filter(|name| !OTHER_FILE_SECTIONS.contains(name))
                        .map(|name| format!("{name}.")),
                };
                continue;
            }
            let (Some(section), Some(row)) = (&section, line.strip_prefix("| `")) else {
                continue;
            };
            let Some((first, rest)) = row.split_once("` |") else {
                continue;
            };
            let key = match first.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                Some(subsection) => match rest.trim_start().strip_prefix('`') {
                    Some(rest) => match rest.split_once('`') {
                        Some((key, _)) => format!("{subsection}.{key}"),
                        None => continue,
                    },
                    None => continue,
                },
                None => format!("{section}{first}"),
            };
            keys.insert(key);
        }
        keys
    }

    #[test]
    fn configuration_reference_documents_every_key() {
        let mut keys = BTreeSet::new();
        config_keys(&AppConfig::META, "", &mut keys);
        let documented =
            documented_config_keys(include_str!("../docs/src/configuration/reference.md"));

        // A leaf such as `backend.oss` deserializes a whole table that the
        // schema cannot list, so its documented subkeys stand for it.
        let within_leaf = |key: &String| {
            keys.iter()
                .any(|leaf| key.starts_with(leaf) && key[leaf.len()..].starts_with('.'))
        };
        let undocumented: Vec<_> = keys
            .iter()
            .filter(|key| {
                !documented.contains(*key)
                    && !documented.iter().any(|doc| {
                        doc.starts_with(key.as_str()) && doc[key.len()..].starts_with('.')
                    })
            })
            .collect();
        let unknown: Vec<_> = documented
            .iter()
            .filter(|key| !keys.contains(*key) && !within_leaf(key))
            .collect();
        assert!(
            undocumented.is_empty() && unknown.is_empty(),
            "docs/src/configuration/reference.md is out of date\n\
             missing keys: {undocumented:?}\n\
             keys not in src/cfg.rs: {unknown:?}"
        );
    }

    #[test]
    fn bundled_default_config_sets_only_known_keys() {
        fn walk(
            table: &toml::Table,
            prefix: &str,
            keys: &BTreeSet<String>,
            unknown: &mut Vec<String>,
        ) {
            for (name, value) in table {
                let path = if prefix.is_empty() {
                    name.clone()
                } else {
                    format!("{prefix}.{name}")
                };
                if keys.contains(&path) {
                    continue;
                }
                match value {
                    toml::Value::Table(table) => walk(table, &path, keys, unknown),
                    _ => unknown.push(path),
                }
            }
        }

        let mut keys = BTreeSet::new();
        config_keys(&AppConfig::META, "", &mut keys);
        let bundled: toml::Table = toml::from_str(include_str!("../config/default.toml")).unwrap();
        let mut unknown = Vec::new();
        walk(&bundled, "", &keys, &mut unknown);
        assert!(
            unknown.is_empty(),
            "config/default.toml sets keys that src/cfg.rs does not read: {unknown:?}"
        );
    }

    #[test]
    fn vsock_forward_targets_must_be_absolute() {
        let mut config = AppConfig::default();
        config.vsock.forward.cache = Some(PathBuf::from("relative/cache.sock"));
        assert!(config.validate().is_err());
        config.vsock.forward.cache = Some(PathBuf::from("/run/preloop/host/cache.sock"));
        config.validate().unwrap();

        // The check does not depend on the transport being enabled, so a typo
        // is caught before the feature is turned on.
        config.vsock.forward.git = Some(PathBuf::from(""));
        assert!(config.validate().is_err());
    }

    #[test]
    fn vsock_required_needs_enabled_and_a_consumer() {
        let mut config = AppConfig::default();
        config.vsock.required = true;
        let error = config.validate().unwrap_err();
        assert!(
            error
                .to_string()
                .contains("vsock.required requires vsock.enabled"),
            "{error}"
        );

        // Required mode never flips enabled on by itself.
        config.vsock.enabled = true;
        let error = config.validate().unwrap_err();
        assert!(
            error
                .to_string()
                .contains("vsock.required needs a consumer"),
            "{error}"
        );

        config.vsock.proxy_envd = true;
        config.validate().unwrap();

        // A forward target is an alternative consumer.
        config.vsock.proxy_envd = false;
        config.vsock.forward.services = Some(PathBuf::from("/run/preloop/host/services.sock"));
        config.validate().unwrap();
    }

    #[test]
    fn pvm_config_disables_dirty_page_tracking() -> Result<()> {
        let temp = tempdir()?;
        let path = temp.path().join("pvm.toml");
        std::fs::write(&path, "virtualization_mode = \"pvm\"")?;

        let config = ConfigManager::new_from_path(&path)?;
        assert_eq!(config.config().virtualization_mode, VirtualizationMode::Pvm);
        assert!(!config.config().memory_snapshot.track_dirty_pages);
        Ok(())
    }

    #[test]
    fn sandbox_access_token_seed_is_redacted() {
        let config = SandboxConfig {
            access_token_hash_seed: Some("cluster-secret".to_string()),
            clone_reseal: true,
            clone_reseal_timeout_secs: 10,
        };
        assert!(!format!("{config:?}").contains("cluster-secret"));
    }

    #[test]
    fn clone_reseal_timeout_must_be_at_least_one_second() {
        // A zero deadline would make every snapshot start fail: the reseal
        // checks the remaining budget before the first attempt.
        let mut config = AppConfig::default();
        config.sandbox.clone_reseal_timeout_secs = 1;
        config.validate().unwrap();
        config.sandbox.clone_reseal_timeout_secs = 0;
        let error = config.validate().unwrap_err();
        assert!(error
            .to_string()
            .contains("clone_reseal_timeout_secs must be greater than 0"));
    }

    #[test]
    fn template_builder_defaults_and_validation() {
        let mut config = AppConfig::default();
        assert_eq!(config.template_build.builder_cpu_count, 16);
        assert_eq!(config.template_build.builder_memory_mb, 32768);
        assert_eq!(config.template_build.max_concurrent_builds, 4);
        assert_eq!(config.template_build.cache_size_mb, 65536);
        assert_eq!(
            config.template_build.builder_image,
            format!(
                "docker.io/moby/buildkit:{}",
                include_str!("../config/buildkit-version").trim()
            )
        );
        config.validate_template_builder().unwrap();
        config.template_build.max_concurrent_builds = 0;
        assert!(config.validate_template_builder().is_err());
        config.template_build.max_concurrent_builds = 1;
        config.validate_template_builder().unwrap();
        config.template_build.builder_cpu_count = 0;
        assert!(config.validate_template_builder().is_err());
        config.template_build.builder_cpu_count = 16;
        config.template_build.builder_memory_mb = 255;
        assert!(config.validate_template_builder().is_err());
        config.template_build.builder_memory_mb = i32::MAX as u32;
        config.validate_template_builder().unwrap();
        config.template_build.builder_memory_mb += 1;
        assert!(config.validate_template_builder().is_err());
        config.template_build.builder_memory_mb = 32768;
        config.volume.max_size_mb = 8192;
        config.validate().unwrap();
        config.template_build.cache_size_mb = 1023;
        assert!(config.validate_template_builder().is_err());
        config.template_build.cache_size_mb = 65536;
        config.template_build.builder_image = " ".into();
        assert!(config.validate_template_builder().is_err());
    }

    #[test]
    fn validate_memory_snapshot_options_enforces_dirty_page_requirements() {
        let cases = [
            (VirtualizationMode::Kvm, false, None),
            (VirtualizationMode::Kvm, true, None),
            (
                VirtualizationMode::Pvm,
                true,
                Some("is disabled in PVM mode"),
            ),
        ];

        for (virtualization_mode, track_dirty_pages, expected_error) in cases {
            let config = AppConfig {
                virtualization_mode,
                memory_snapshot: MemorySnapshotConfig {
                    track_dirty_pages,
                    ..Default::default()
                },
                ..Default::default()
            };

            let result = config.validate_memory_snapshot_options();
            match expected_error {
                Some(expected_error) => {
                    let error = result.unwrap_err();
                    assert!(
                        error.to_string().contains(expected_error),
                        "expected error containing {expected_error:?}, got: {error}"
                    );
                }
                None => result.expect("supported memory snapshot options should be valid"),
            }
        }
    }

    #[test]
    fn validate_drive_requires_pool_when_enabled() {
        let mut config = AppConfig::default();
        config.drive.enabled = true;
        config.drive.thin_pool = None;
        let err = config.validate_drive_limits().unwrap_err();
        assert!(
            err.to_string().contains("drive.thin_pool must be set"),
            "unexpected error: {err}"
        );

        config.drive.thin_pool = Some("  ".to_owned());
        assert!(config.validate_drive_limits().is_err());

        config.drive.thin_pool = Some("aenv-drives".to_owned());
        config.validate_drive_limits().unwrap();
        assert!(config.drive.enabled());
    }

    #[test]
    fn validate_drive_rejects_inconsistent_limits() {
        let mut config = AppConfig::default();
        config.drive.max_size_mb = 0;
        assert!(config.validate_drive_limits().is_err());

        let mut config = AppConfig::default();
        config.drive.max_total_size_mb = config.drive.max_size_mb - 1;
        assert!(config.validate_drive_limits().is_err());

        let mut config = AppConfig::default();
        config.drive.max_drives_per_sandbox = config.drive.max_drives + 1;
        assert!(config.validate_drive_limits().is_err());

        let mut config = AppConfig::default();
        config.drive.data_usage_limit_percent = 0;
        assert!(config.validate_drive_limits().is_err());

        let mut config = AppConfig::default();
        config.drive.metadata_usage_limit_percent = 101;
        assert!(config.validate_drive_limits().is_err());

        let mut config = AppConfig::default();
        config.drive.metadata_reserve_blocks = 0;
        assert!(config.validate_drive_limits().is_err());
    }

    #[test]
    fn validate_drive_is_optional_when_disabled() {
        let mut config = AppConfig::default();
        config.drive.enabled = false;
        config.drive.thin_pool = None;
        config.validate_drive_limits().unwrap();
    }

    #[test]
    fn validate_rejects_zero_memory_snapshot_download_concurrency() {
        let mut config = AppConfig::default();
        config.memory_snapshot.background_download.concurrency = 0;

        let err = config.validate().unwrap_err();
        assert!(
            err.to_string()
                .contains("memory_snapshot.background_download.concurrency must be > 0"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn validate_rejects_invalid_disk_rate_limit() {
        let cases = [
            (
                DiskRateLimitConfig {
                    enabled: true,
                    bandwidth_burst_bytes: 1024,
                    ..Default::default()
                },
                "bandwidth_burst_bytes is set but",
            ),
            (
                DiskRateLimitConfig {
                    enabled: true,
                    iops_burst: 500,
                    ..Default::default()
                },
                "iops_burst is set but",
            ),
            (
                DiskRateLimitConfig {
                    enabled: true,
                    bandwidth_bytes_per_sec: i64::MAX as u64 + 1,
                    ..Default::default()
                },
                "machine.disk_rate_limit.bandwidth_bytes_per_sec",
            ),
        ];

        for (disk_rate_limit, expected_error) in cases {
            let mut config = AppConfig::default();
            config.machine.disk_rate_limit = disk_rate_limit;

            let err = config.validate().unwrap_err();
            assert!(
                err.to_string().contains(expected_error),
                "expected error containing {expected_error:?}, got: {err}"
            );
        }
    }

    #[test]
    fn validate_skips_disabled_disk_rate_limit() {
        // A disabled section is ignored at runtime, so even internally
        // inconsistent or out-of-range values must not block startup.
        let mut config = AppConfig::default();
        config.machine.disk_rate_limit.enabled = false;
        config.machine.disk_rate_limit.bandwidth_bytes_per_sec = 0;
        config.machine.disk_rate_limit.bandwidth_burst_bytes = 1024;
        config.machine.disk_rate_limit.iops = u64::MAX;
        config
            .validate()
            .expect("disabled disk rate limit config is not validated");
    }

    #[test]
    fn validate_accepts_consistent_disk_rate_limit() {
        let mut config = AppConfig::default();
        config.machine.disk_rate_limit.enabled = true;
        config.machine.disk_rate_limit.bandwidth_bytes_per_sec = 104_857_600;
        config.machine.disk_rate_limit.bandwidth_burst_bytes = 10_485_760;
        config.machine.disk_rate_limit.iops = 3000;
        config.machine.disk_rate_limit.iops_burst = 500;
        config
            .validate()
            .expect("consistent disk rate limit config passes");
    }

    #[test]
    fn validate_rejects_invalid_volume_limits() {
        let mut config = AppConfig::default();
        config.volume.max_size_mb = 0;
        let error = config.validate().unwrap_err();
        assert!(error.to_string().contains("volume.max_size_mb"));

        let mut config = AppConfig::default();
        config.volume.max_volume_count = 0;
        let error = config.validate().unwrap_err();
        assert!(error.to_string().contains("volume.max_volume_count"));

        let mut config = AppConfig::default();
        config.volume.max_size_mb = u64::MAX;
        let error = config.validate().unwrap_err();
        assert!(error.to_string().contains("volume.max_size_mb"));

        let mut config = AppConfig::default();
        config.volume.max_volume_count = MAX_VOLUME_MOUNTS + 1;
        let error = config.validate().unwrap_err();
        assert!(error.to_string().contains("volume.max_volume_count"));
    }

    #[test]
    fn validate_rejects_colliding_overlaybd_global_config_paths() {
        let cases = [
            (
                "/tmp/shared-overlaybd-global.json",
                "/tmp/shared-overlaybd-global.json",
                "ublk.overlaybd.global_config_path",
                "memory_snapshot.overlaybd_global_config_path",
            ),
            (
                "/tmp/aenv/x/../global.json",
                "/tmp/aenv/global.json",
                "ublk.overlaybd.global_config_path",
                "memory_snapshot.overlaybd_global_config_path",
            ),
            (
                "/tmp/overlaybd/resize-overlaybd-global.json",
                "/var/lib/aenv/overlaybd/mem-overlaybd-global.json",
                "ublk.overlaybd.global_config_path",
                "derived resize",
            ),
            (
                "/tmp/overlaybd/overlaybd-global.json",
                "/tmp/overlaybd/convert-overlaybd-global.json",
                "memory_snapshot.overlaybd_global_config_path",
                "derived convert",
            ),
        ];

        for (runtime_path, memory_path, left_name, right_name) in cases {
            let mut config = AppConfig::default();
            config.ublk.overlaybd.global_config_path = runtime_path.into();
            config.memory_snapshot.overlaybd_global_config_path = memory_path.into();

            let err = config.validate().unwrap_err();
            let message = err.to_string();
            assert!(message.contains(left_name), "unexpected error: {err}");
            assert!(message.contains(right_name), "unexpected error: {err}");
            assert!(
                message.contains("must be different"),
                "unexpected error: {err}"
            );
        }
    }

    #[test]
    fn validate_bounds_memory_snapshot_background_download() {
        let mut config = AppConfig::default();
        config.memory_snapshot.background_download.concurrency = 17;
        assert!(config.validate().is_err());

        let mut config = AppConfig::default();
        config.memory_snapshot.background_download.block_size = 65 * 1024 * 1024;
        config.memory_snapshot.background_download.concurrency = 1;
        assert!(config.validate().is_err());

        let mut config = AppConfig::default();
        config.memory_snapshot.background_download.block_size = 64 * 1024 * 1024;
        config.memory_snapshot.background_download.concurrency = 8;
        assert!(config.validate().is_err());

        let mut config = AppConfig::default();
        config.memory_snapshot.background_download.block_size = 32 * 1024 * 1024;
        config.memory_snapshot.background_download.concurrency = 8;
        config.validate().expect("defaults-shaped config passes");

        let mut config = AppConfig::default();
        config.memory_snapshot.background_download.delay = -1;
        assert!(config.validate().is_err());

        let mut config = AppConfig::default();
        config.memory_snapshot.background_download.try_cnt = 0;
        assert!(config.validate().is_err());
    }

    #[test]
    fn overlaybd_converter_cache_id_includes_configured_tool_version() {
        let config = AppConfig {
            overlaybd: Some(OverlaybdDependencyConfig {
                version: "test-version".to_string(),
                url: None,
                package_url: None,
            }),
            ..Default::default()
        };
        assert_eq!(
            config.resolved_overlaybd_oci_converter_id(),
            "overlaybd-oci:test-version:agentenv-cache-v1"
        );
    }

    #[test]
    fn resolve_path_joins_relative_paths_against_config_dir() -> Result<()> {
        let temp = tempdir()?;
        let config_dir = temp.path();
        let home_path = temp.path().join("home");

        assert_eq!(
            resolve_path(&home_path, config_dir, Path::new("bin/firecracker")),
            config_dir.join("bin/firecracker")
        );
        assert_eq!(
            resolve_path(&home_path, config_dir, Path::new("$AENV_HOME/image-cache")),
            home_path.join("image-cache")
        );

        Ok(())
    }

    #[test]
    fn normalize_paths_relative_to_config_dir() -> Result<()> {
        let temp = tempdir()?;
        let config_dir = temp.path().join("configs");
        let mut config = AppConfig {
            deps_path: "./env".into(),
            ..Default::default()
        };
        config.firecracker.binary_path = Some("./bin/firecracker".into());
        config.firecracker.work_dir = Some("./firecracker-work".into());
        config.firecracker.serial_dir = Some("./firecracker-serial".into());
        config.kernel.image_path = Some("./kernel/vmlinux.bin".into());
        config.tools.drive_path = Some("./tools.ext4".into());
        config.image.cache.root_dir = "./custom-image-cache".into();
        config.snapshot.local_cache_path = "./snapshot-local-cache".into();
        config.backend.posix_fs = Some(PosixFsBackendConfig {
            snapshot_store: "./snapshot-store".into(),
        });
        config.p2p.store_dir = "./p2p-store".into();
        config.ublk.daemon_binary_path = Some("./bin/uvm-ublk-daemon".into());
        config.ublk.daemon_socket_path = "./run/uvm-ublk-daemon.sock".into();
        config.ublk.daemon_log_path = Some("./logs/uvm-ublk-daemon.log".into());
        config.ublk.overlaybd.global_config_path = "./overlaybd-global.json".into();
        config.memory_snapshot.overlaybd_global_config_path = "./mem-overlaybd-global.json".into();
        config.orchestrator.persisted_sandbox_store_path = "./persisted-sandboxes".into();
        config.normalize(&config_dir)?;

        assert_eq!(config.deps_path, config_dir.join("env"));
        assert_eq!(
            config.firecracker.binary_path,
            Some(config_dir.join("bin/firecracker"))
        );
        assert_eq!(
            config.firecracker.work_dir,
            Some(config_dir.join("firecracker-work"))
        );
        assert_eq!(
            config.firecracker.serial_dir,
            Some(config_dir.join("firecracker-serial"))
        );
        assert_eq!(
            config.kernel.image_path,
            Some(config_dir.join("kernel/vmlinux.bin"))
        );
        assert_eq!(config.tools.drive_path, Some(config_dir.join("tools.ext4")));
        assert_eq!(
            config.image.cache.root_dir,
            config_dir.join("custom-image-cache")
        );
        assert_eq!(
            config.snapshot.local_cache_path,
            config_dir.join("snapshot-local-cache")
        );
        assert_eq!(config.p2p.store_dir, config_dir.join("p2p-store"));
        assert_eq!(
            config.backend.posix_fs.as_ref().unwrap().snapshot_store,
            config_dir.join("snapshot-store")
        );
        assert_eq!(
            config.ublk.daemon_binary_path,
            Some(config_dir.join("bin/uvm-ublk-daemon"))
        );
        assert_eq!(
            config.ublk.daemon_socket_path,
            config_dir.join("run/uvm-ublk-daemon.sock")
        );
        assert_eq!(
            config.ublk.daemon_log_path,
            Some(config_dir.join("logs/uvm-ublk-daemon.log"))
        );
        assert_eq!(
            config.ublk.overlaybd.global_config_path,
            config_dir.join("overlaybd-global.json")
        );
        assert_eq!(
            config.memory_snapshot.overlaybd_global_config_path,
            config_dir.join("mem-overlaybd-global.json")
        );
        assert_eq!(
            config.orchestrator.persisted_sandbox_store_path,
            config_dir.join("persisted-sandboxes")
        );

        Ok(())
    }

    #[test]
    fn managed_dependency_paths_remain_implicit_and_resolve_from_deps_path() -> Result<()> {
        let temp = tempdir()?;
        let config_dir = temp.path().join("configs");
        let mut config = AppConfig {
            deps_path: "./deps".into(),
            ..Default::default()
        };
        config.firecracker.version = Some("fc-test".to_string());
        config.kernel.version = Some("kernel-test".to_string());
        config.tools.version = Some("1.2.3-custom.1".to_string());

        config.normalize(&config_dir)?;

        let deps_path = config_dir.join("deps");
        assert_eq!(config.deps_path, deps_path);
        assert_eq!(config.firecracker.binary_path, None);
        assert_eq!(config.kernel.image_path, None);
        assert_eq!(config.tools.drive_path, None);
        assert_eq!(
            config.resolved_firecracker_binary_path(),
            deps_path.join("firecracker/fc-test/firecracker")
        );
        assert_eq!(
            config.resolved_kernel_image_path(),
            deps_path.join("kernel/kernel-test/vmlinux.bin")
        );
        assert_eq!(
            config.resolved_tools_drive_path()?,
            deps_path.join("tools/1.2.3-custom.1/tools.ext4")
        );
        assert!(config
            .resolved_tools_drive_path_for_version("../escape")
            .is_err());
        assert!(config
            .resolved_tools_drive_path_for_version("1.2.3+rebuilt")
            .is_err());

        Ok(())
    }

    #[test]
    fn managed_dependency_paths_select_the_active_mode_versions() {
        let manifest = SetupDependencyManifest::get();
        let mut config = AppConfig {
            deps_path: PathBuf::from("/deps"),
            virtualization_mode: VirtualizationMode::Kvm,
            ..Default::default()
        };
        assert_eq!(
            config.resolved_firecracker_binary_path(),
            PathBuf::from("/deps/firecracker")
                .join(&manifest.firecracker.kvm.version)
                .join("firecracker")
        );
        assert_eq!(
            config.resolved_kernel_image_path(),
            PathBuf::from("/deps/kernel")
                .join(&manifest.kernel.kvm.version)
                .join("vmlinux.bin")
        );

        config.virtualization_mode = VirtualizationMode::Pvm;
        assert_eq!(
            config.resolved_firecracker_binary_path(),
            PathBuf::from("/deps/firecracker")
                .join(&manifest.firecracker.pvm.version)
                .join("firecracker")
        );
        assert_eq!(
            config.resolved_kernel_image_path(),
            PathBuf::from("/deps/kernel")
                .join(&manifest.kernel.pvm.version)
                .join("vmlinux.bin")
        );
    }

    #[test]
    fn home_relative_toml_values_derive_from_home_path() -> Result<()> {
        let temp = tempdir()?;
        let config_dir = temp.path().join("configs");
        let mut config = AppConfig {
            home_path: "./env".into(),
            runtime_path: "$AENV_HOME/run".into(),
            deps_path: "$AENV_HOME/deps".into(),
            ..Default::default()
        };
        config.ublk.daemon_socket_path = "$AENV_RUNTIME/ublk-daemon.sock".into();
        config.firecracker.serial_dir = Some("$AENV_HOME/logs/serial".into());
        config.image.cache.root_dir = "$AENV_HOME/image-cache".into();
        config.snapshot.local_cache_path = "$AENV_HOME/snapshot-local-cache".into();
        config.p2p.store_dir = "$AENV_HOME/p2p/store".into();
        config.ublk.overlaybd.global_config_path =
            "$AENV_HOME/overlaybd/overlaybd-global.json".into();
        config.memory_snapshot.overlaybd_global_config_path =
            "$AENV_HOME/overlaybd/mem-overlaybd-global.json".into();
        config.normalize(&config_dir)?;

        let home_path = config_dir.join("env");
        assert_eq!(config.runtime_path, home_path.join("run"));
        assert_eq!(
            config.ublk.daemon_socket_path,
            home_path.join("run/ublk-daemon.sock")
        );
        assert_eq!(
            config.firecracker.serial_dir,
            Some(home_path.join("logs/serial"))
        );
        assert_eq!(config.deps_path, home_path.join("deps"));
        assert_eq!(config.image.cache.root_dir, home_path.join("image-cache"));
        assert_eq!(
            config.snapshot.local_cache_path,
            home_path.join("snapshot-local-cache")
        );
        assert_eq!(config.p2p.store_dir, home_path.join("p2p").join("store"));
        assert_eq!(
            config.ublk.overlaybd.global_config_path,
            home_path.join("overlaybd").join("overlaybd-global.json")
        );
        assert_eq!(
            config.memory_snapshot.overlaybd_global_config_path,
            home_path
                .join("overlaybd")
                .join("mem-overlaybd-global.json")
        );

        Ok(())
    }

    #[test]
    fn compile_time_defaults_derive_from_home_path() -> Result<()> {
        let temp = tempdir()?;
        let config_dir = temp.path().join("configs");
        let mut config = AppConfig {
            home_path: "./env".into(),
            ..Default::default()
        };
        config.normalize(&config_dir)?;

        let home_path = config_dir.join("env");
        assert_eq!(config.runtime_path, PathBuf::from("/run/aenv"));
        assert_eq!(config.deps_path, home_path.join("deps"));
        assert_eq!(
            config.firecracker.work_dir,
            Some(home_path.join("firecracker-work"))
        );
        assert_eq!(
            config.firecracker.serial_dir,
            Some(home_path.join("logs/serial"))
        );
        assert_eq!(config.image.cache.root_dir, home_path.join("image-cache"));
        assert_eq!(
            config.snapshot.local_cache_path,
            home_path.join("snapshot-local-cache")
        );
        assert_eq!(config.p2p.store_dir, home_path.join("p2p/store"));
        assert_eq!(
            config.ublk.overlaybd.global_config_path,
            home_path.join("overlaybd/overlaybd-global.json")
        );
        assert_eq!(
            config.memory_snapshot.overlaybd_global_config_path,
            home_path.join("overlaybd/mem-overlaybd-global.json")
        );
        assert_eq!(
            config.orchestrator.persisted_sandbox_store_path,
            home_path.join("persisted-sandboxes")
        );
        assert_eq!(
            config.backend.posix_fs.as_ref().unwrap().snapshot_store,
            home_path.join("snapshot-store")
        );
        assert_eq!(
            config.ublk.daemon_binary_path,
            Some(home_path.join("ublk/uvm-ublk-daemon"))
        );
        assert_eq!(
            config.ublk.daemon_socket_path,
            PathBuf::from("/run/aenv/ublk-daemon.sock")
        );
        assert_eq!(
            config.ublk.daemon_log_path,
            Some(home_path.join("logs/ublk-daemon.log"))
        );

        Ok(())
    }

    #[test]
    fn sandbox_proxy_domains_are_normalized() -> Result<()> {
        let mut config = SandboxProxyConfig {
            domains: vec![
                " Sandbox.Example.Invalid. ".to_string(),
                "sandbox.example.invalid".to_string(),
                "".to_string(),
                "old.example.invalid".to_string(),
            ],
        };
        config.normalize()?;

        assert_eq!(
            config.domains,
            vec!["sandbox.example.invalid", "old.example.invalid"]
        );

        Ok(())
    }

    #[test]
    fn sandbox_proxy_domains_reject_invalid_domain() {
        let mut config = SandboxProxyConfig {
            domains: vec!["not a domain".to_string()],
        };
        let err = config.normalize().unwrap_err();
        assert!(
            err.to_string()
                .contains("sandbox_proxy.domains contains invalid domain"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn cluster_normalize_trims_and_drops_blank_scheduler_endpoint() {
        let mut config = ClusterConfig {
            scheduler_endpoint: Some("  ".to_string()),
        };
        config.normalize();
        assert_eq!(config.scheduler_endpoint, None);

        let mut config = ClusterConfig {
            scheduler_endpoint: Some("  http://scheduler:9090  ".to_string()),
        };
        config.normalize();
        assert_eq!(
            config.scheduler_endpoint.as_deref(),
            Some("http://scheduler:9090")
        );
    }

    #[test]
    fn resolve_config_path_keeps_absolute_paths_unchanged() {
        let absolute = PathBuf::from("/tmp/agentenv-absolute");
        assert_eq!(
            resolve_path(Path::new("/ignored-home"), Path::new("/ignored"), &absolute),
            absolute
        );
    }

    #[test]
    fn validate_pool_config_rejects_invalid_values() {
        let config = AppConfig {
            pool: PoolTomlConfig {
                low_watermark: 64,
                high_watermark: 32,
                ..PoolTomlConfig::default()
            },
            ..AppConfig::default()
        };
        let err = config.validate_pool_config().unwrap_err();
        assert!(
            err.to_string().contains("low_watermark"),
            "unexpected error: {err}"
        );

        let config = AppConfig {
            pool: PoolTomlConfig {
                low_watermark: 64,
                high_watermark: 32,
                network: PoolComponentConfig {
                    maintenance_enabled: false,
                    ..PoolComponentConfig::default()
                },
                block: PoolComponentConfig {
                    enabled: false,
                    ..PoolComponentConfig::default()
                },
                firecracker: FirecrackerProcessPoolConfig {
                    enabled: false,
                    ..FirecrackerProcessPoolConfig::default()
                },
            },
            ..AppConfig::default()
        };
        assert!(config.validate_pool_config().is_ok());
    }

    #[test]
    fn firecracker_pool_fill_concurrency_rejects_zero() {
        let config = AppConfig {
            pool: PoolTomlConfig {
                firecracker: FirecrackerProcessPoolConfig {
                    enabled: true,
                    fill_concurrency: 0,
                    ..FirecrackerProcessPoolConfig::default()
                },
                ..PoolTomlConfig::default()
            },
            ..AppConfig::default()
        };

        let err = config.validate_pool_config().unwrap_err();
        assert!(
            err.to_string().contains("fill_concurrency"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn validate_rejects_zero_overlaybd_resize_timeout() {
        let mut config = AppConfig::default();
        config.ublk.overlaybd.resize_timeout_secs = 0;
        let err = config.validate().unwrap_err();
        assert!(
            err.to_string().contains("resize_timeout_secs must be > 0"),
            "unexpected error: {err}"
        );
    }
}
