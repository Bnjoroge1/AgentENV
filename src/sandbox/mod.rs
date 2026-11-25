mod access;
mod backend;
pub(crate) mod custom_extension;
mod envd;
mod extra_drive;
mod firecracker;
mod guest_volumes;
mod kernel;
pub(crate) mod logs;
mod metrics;
pub mod mock;
mod network;
mod process;
mod reseal;
mod runtime_versions;
mod tools_image;
mod ublk;
pub mod vsock;

use std::{collections::HashMap, path::PathBuf};

pub(crate) use custom_extension::{custom_extension_params_is_empty, CustomExtensionClient};

pub(crate) use crate::types::CustomExtensionParams;
pub use crate::types::RuntimeArtifactSet;
use crate::types::{ImageConfigs, SandboxId};

pub use crate::snapshot::{SandboxSnapshotManifest, FIRECRACKER_BACKEND};
pub use crate::types::{managed_fc_drive_id, validate_managed_drive_ids};
pub use crate::types::{
    normalize_mount_path, normalize_mount_path_for_drive, validate_drive_id, validate_mount_path,
    validate_sub_path, ExtraDrive, ExtraDriveKind,
};
pub use ::envd::process::Signal;
pub use access::{EnvdAccessToken, SandboxAccessTokenGenerator};
pub use backend::{
    publish_captured, CapturedSandboxSnapshot, MemoryControllerMode, PausedSandboxState,
    SandboxBackend, SandboxBackendFactory, SandboxCaptureError, SandboxCaptureResult,
    SandboxExecutor, SandboxForkResult, SandboxForkSpec, SandboxMemoryPolicy, SandboxMemoryStatus,
    SandboxRuntimeInfo, SandboxUsage, SandboxUsageCpu, SandboxUsageMemory, SandboxUsageSampling,
    SandboxVmmMemory,
};
pub use envd::EnvdApi;
pub(crate) use firecracker::{record_startup_pack, usage_source};
#[cfg(test)]
pub(crate) use firecracker::{
    register_usage_source, MeterStart, SandboxUsageMeter, UsageReadSource,
};
pub use firecracker::{
    FirecrackerCaptureArtifacts, FirecrackerCommonConfig, FirecrackerPausedState, FirecrackerPool,
    FirecrackerRuntimeIdentity, FirecrackerRuntimePolicy, FirecrackerSandbox,
    FirecrackerSandboxConfig, FirecrackerSandboxFactory, FirecrackerSnapshotConfig,
};
pub use kernel::{kernel_is_default, DefaultKernel};
pub use logs::SandboxLogEntry;
pub(crate) use metrics::{
    metrics_source, register_metrics_source, GuestMemoryReading, GuestMemorySource,
    HostMetricReading, HostMetricSource, MetricsSource, MetricsSourceRegistration,
    MetricsSourceSample,
};
pub use metrics::{GuestMetric, SandboxMetric};
pub use mock::{
    ChaosActionKind, ChaosActionSpec, ChaosPolicy, MockAction, MockBackendFactory, MockBehavior,
    MockOperation, MockSandboxBackend,
};
pub(crate) use network::{prepare_runtime as prepare_network_runtime, NetworkManager};
pub use network::{
    BaseSandboxNetworkPolicy, SandboxNetworkEgressPolicy, SandboxNetworkPolicy,
    ALL_INTERNET_TRAFFIC_CIDR,
};
pub use process::{Executor, ProcessHandle, ProcessOpts, ProcessOutput};
pub use runtime_versions::probe_runtime_versions;
pub(crate) use tools_image::resolve_tools_image;
pub use ublk::{OverlaybdConfig, UblkBackend, UblkConfig, UblkDaemonConfig, UblkDeviceManager};

#[derive(Clone, Debug)]
pub struct FreshSandboxBuildSpec {
    pub image_config_path: PathBuf,
    pub context: crate::snapshot::CommandContext,
    pub resources: crate::types::SandboxResources,
    pub extra_drives: Vec<ExtraDrive>,
    pub extra_boot_args: Option<String>,
}

/// High-level launch request consumed by sandbox backend factories.
///
/// Carries launch-time inputs from upper layers (for example orchestrator)
/// into backend construction.
#[derive(Clone, Debug, Default)]
pub struct SandboxLaunchConfig {
    /// Stable sandbox identity
    pub sandbox_id: SandboxId,
    /// Snapshot/template identity
    pub snapshot_id: String,
    /// One-off environment variable overrides to apply on top of snapshot defaults.
    pub env_vars: Option<HashMap<String, String>>,
    /// Per-sandbox egress policy.
    pub network: Option<SandboxNetworkPolicy>,
    /// Opaque extra key-value pairs merged into the MMDS metadata JSON.
    /// The sandbox layer does not interpret these; they are passed through
    /// as-is to the VM via the Firecracker MMDS interface.
    pub extra_mmds: serde_json::Map<String, serde_json::Value>,
    /// Additional drives supplied for this launch, such as persistent volume
    /// mounts and newly attached managed drives.
    pub extra_drives: Vec<ExtraDrive>,
    /// How many leading `extra_drives` already occupy reserved slots in the
    /// source Firecracker state. These can be bound before snapshot load;
    /// every remaining drive needs a placeholder, a post-load path patch, and
    /// a guest-side mount.
    pub captured_extra_drives: usize,
    /// Opaque user-provided JSON passed through to the custom extension hooks.
    /// Takes precedence over any value persisted in the source snapshot.
    pub custom_extension_params: Option<CustomExtensionParams>,
    /// Runtime-only credential used by envd. The token is never serialized and
    /// its Debug representation is redacted.
    pub envd_access_token: Option<EnvdAccessToken>,
    /// Token the restored guest's envd still holds from the snapshot's source
    /// sandbox. A snapshot captures envd's memory, so a clone wakes up
    /// accepting only this token; `init` must authenticate with it to install
    /// `envd_access_token`. `None` when the source is unknown (template builds).
    pub source_envd_access_token: Option<EnvdAccessToken>,
}

impl SandboxLaunchConfig {
    pub(crate) fn new(sandbox_id: SandboxId, snapshot_id: impl Into<String>) -> Self {
        Self {
            sandbox_id,
            snapshot_id: snapshot_id.into(),
            env_vars: None,
            network: None,
            extra_mmds: serde_json::Map::new(),
            extra_drives: Vec::new(),
            captured_extra_drives: 0,
            custom_extension_params: None,
            envd_access_token: None,
            source_envd_access_token: None,
        }
    }

    pub(crate) fn with_image_configs(mut self, image_configs: &ImageConfigs) -> Self {
        if !image_configs.is_empty() {
            self.extra_mmds
                .insert("imageConfigs".to_string(), image_configs.to_value());
        }
        self
    }
}
