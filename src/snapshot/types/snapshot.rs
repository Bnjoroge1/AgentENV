use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(test)]
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::cfg::{AppConfig, SnapshotRepositoryBackendKind};
use crate::types::CustomExtensionParams;
use crate::types::VolumeMode;
use crate::virtualization::VirtualizationMode;
use shell_util::shell_quote;

use super::build_source::TemplateBuildSource;
use super::drive::{CommittedAttachedDrive, ResolvedAttachedDrive};
use super::version::SnapshotRuntimeVersions;
use crate::snapshot::SandboxSnapshotManifest;
use crate::types::{ImageConfigs, ManagedLayer, OverlaybdLayerRef, SandboxResources};
use crate::types::{SnapshotAlias, SnapshotId};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotVolume {
    pub mount_path: String,
    #[serde(default)]
    pub mode: VolumeMode,
    pub size_mb: u64,
    pub layers: Vec<OverlaybdLayerRef>,
}

#[derive(Clone, Debug)]
pub struct SnapshotPublishMetadata {
    pub id: SnapshotId,
    pub alias: Option<SnapshotAlias>,
    pub source: SnapshotPublishSource,
    pub context: CommandContext,
    pub startup: Option<StartupCommand>,
    pub resources: SandboxResources,
    pub runtime_versions: SnapshotRuntimeVersions,
    pub virtualization_mode: VirtualizationMode,
    pub image_configs: ImageConfigs,
    pub volume_snapshots: Vec<SnapshotVolume>,
    /// Opaque user-provided JSON passed through to the custom extension hooks.
    /// Template launches inherit it unless overridden at create time.
    pub custom_extension_params: Option<CustomExtensionParams>,
    /// How the template build that produces this snapshot was made. Sandbox
    /// captures inherit it from their source lineage.
    pub build_source: Option<TemplateBuildSource>,
}

#[cfg(test)]
impl SnapshotPublishMetadata {
    pub fn mock() -> Self {
        Self {
            id: SnapshotId::generate(),
            alias: None,
            source: SnapshotPublishSource::Template,
            context: CommandContext::default(),
            startup: None,
            resources: SandboxResources::default(),
            runtime_versions: SnapshotRuntimeVersions {
                kernel_version: "kernel".to_string(),
                firecracker_version: "firecracker".to_string(),
                envd_version: "envd".to_string(),
                tools_drive_version: "0.1.0".to_string(),
                kernel_deps_version: None,
                kernel_image_digest: None,
                vsock_relay: false,
            },
            virtualization_mode: crate::cfg::ConfigManager::global_config().virtualization_mode,
            image_configs: ImageConfigs::new(),
            volume_snapshots: Vec::new(),
            custom_extension_params: None,
            build_source: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum SnapshotPublishSource {
    Template,
    Sandbox {
        source_sandbox_id: String,
        /// User metadata of the source sandbox at capture time. Informational
        /// provenance only; it is persisted into the snapshot record but never
        /// affects launching.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_sandbox_metadata: Option<HashMap<String, String>>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SnapshotSourceKind {
    Template,
    Sandbox,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TemplateBuildStatus {
    Waiting,
    Building,
    Ready,
    Error,
}

#[derive(Clone, Debug, Serialize)]
pub struct TemplateBuildErrorReason {
    pub message: String,
    pub step: Option<String>,
}

impl<'de> Deserialize<'de> for TemplateBuildErrorReason {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Reason {
            Structured {
                message: String,
                #[serde(default)]
                step: Option<String>,
            },
            LegacyString(String),
        }

        match Reason::deserialize(deserializer)? {
            Reason::Structured { message, step } => Ok(Self { message, step }),
            Reason::LegacyString(message) => Ok(Self::new(message)),
        }
    }
}

impl TemplateBuildErrorReason {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            step: None,
        }
    }

    pub fn with_step(message: impl Into<String>, step: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            step: Some(step.into()),
        }
    }
}

impl fmt::Display for TemplateBuildErrorReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TemplateBuildInfo {
    pub status: TemplateBuildStatus,
    pub started_at_unix_ms: Option<i64>,
    pub finished_at_unix_ms: Option<i64>,
    pub error_reason: Option<TemplateBuildErrorReason>,
}

impl TemplateBuildInfo {
    pub fn waiting() -> Self {
        Self {
            status: TemplateBuildStatus::Waiting,
            started_at_unix_ms: None,
            finished_at_unix_ms: None,
            error_reason: None,
        }
    }
}

/// Publication state of a sandbox-captured snapshot. A snapshot record is
/// created with `Publishing` before its layers exist in the repository and
/// moves to `Ready` at commit or `Failed` when publication cannot complete.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SnapshotPublicationStatus {
    Publishing,
    Ready,
    Failed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SnapshotPublicationInfo {
    pub status: SnapshotPublicationStatus,
    /// Stable identity of the node that owns this publication. A restart
    /// sweep only interrupts records whose publisher identity is missing or
    /// matches this node, so one node never cancels another's live publish.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publisher_node_id: Option<String>,
    pub started_at_unix_ms: Option<i64>,
    pub finished_at_unix_ms: Option<i64>,
    /// Why publication failed; set exactly when `status` is `Failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl SnapshotPublicationInfo {
    pub fn publishing(publisher_node_id: Option<String>, now_unix_ms: i64) -> Self {
        Self {
            status: SnapshotPublicationStatus::Publishing,
            publisher_node_id,
            started_at_unix_ms: Some(now_unix_ms),
            finished_at_unix_ms: None,
            error: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum SnapshotSource {
    Template {
        build: TemplateBuildInfo,
    },
    Sandbox {
        source_sandbox_id: String,
        /// User metadata of the source sandbox at capture time. Informational
        /// provenance only; it never affects launching.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_sandbox_metadata: Option<HashMap<String, String>>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandContext {
    pub env_vars: HashMap<String, String>,
    pub workdir: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exposed_ports: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entrypoint: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cmd: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub volumes: Vec<String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub labels: HashMap<String, String>,
}

impl Default for CommandContext {
    fn default() -> Self {
        Self {
            env_vars: HashMap::new(),
            workdir: "/".to_string(),
            user: None,
            exposed_ports: Vec::new(),
            entrypoint: None,
            cmd: None,
            volumes: Vec::new(),
            labels: HashMap::new(),
        }
    }
}

impl CommandContext {
    pub fn new(env_vars: HashMap<String, String>, workdir: impl Into<String>) -> Self {
        Self {
            env_vars,
            workdir: normalize_workdir(workdir.into()),
            ..Self::default()
        }
    }

    pub fn from_env_and_workdir(
        env_vars: HashMap<String, String>,
        workdir: Option<String>,
    ) -> Self {
        Self::new(env_vars, workdir.unwrap_or_default())
    }

    pub fn with_env_var(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env_vars.insert(key.into(), value.into());
        self
    }

    pub fn with_env_overrides(mut self, overrides: HashMap<String, String>) -> Self {
        self.env_vars.extend(overrides);
        self
    }

    pub fn with_workdir(mut self, workdir: impl Into<String>) -> Self {
        self.workdir = normalize_workdir(workdir.into());
        self
    }

    pub fn with_user(mut self, user: Option<String>) -> Self {
        self.user = user;
        self
    }

    pub fn with_exposed_ports(mut self, ports: Vec<String>) -> Self {
        self.exposed_ports = ports;
        self
    }

    pub fn with_entrypoint(mut self, entrypoint: Option<Vec<String>>) -> Self {
        self.entrypoint = entrypoint;
        self
    }

    pub fn with_cmd(mut self, cmd: Option<Vec<String>>) -> Self {
        self.cmd = cmd;
        self
    }

    pub fn with_volumes(mut self, volumes: Vec<String>) -> Self {
        self.volumes = volumes;
        self
    }

    pub fn with_labels(mut self, labels: HashMap<String, String>) -> Self {
        self.labels = labels;
        self
    }

    /// Returns a shell-safe command string combining entrypoint and cmd, or `None` if both are
    /// absent or empty. The result is suitable for passing to `bash -lc`.
    pub fn effective_start_cmd(&self) -> Option<String> {
        let entrypoint = self.entrypoint.as_deref().unwrap_or(&[]);
        let cmd = self.cmd.as_deref().unwrap_or(&[]);
        let parts: Vec<_> = entrypoint.iter().chain(cmd.iter()).collect();
        if parts.is_empty() {
            return None;
        }
        Some(
            parts
                .iter()
                .map(|s| shell_quote(s))
                .collect::<Vec<_>>()
                .join(" "),
        )
    }
}

impl From<crate::image::ImageBaseContext> for CommandContext {
    fn from(base: crate::image::ImageBaseContext) -> Self {
        Self::from_env_and_workdir(base.env_vars, base.workdir)
            .with_user(base.user)
            .with_exposed_ports(base.exposed_ports)
            .with_entrypoint(base.entrypoint)
            .with_cmd(base.cmd)
            .with_volumes(base.volumes)
            .with_labels(base.labels)
    }
}

fn normalize_workdir(workdir: String) -> String {
    if workdir.trim().is_empty() {
        "/".to_string()
    } else {
        workdir
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartupCommand {
    pub start_cmd: String,
    pub ready_cmd: String,
    pub context: CommandContext,
    /// Absent for legacy templates, which use a Bash login shell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<String>,
}

impl StartupCommand {
    pub(crate) fn shell_command(&self) -> (&str, &str) {
        match self.shell.as_deref() {
            Some(shell) => (shell, "-c"),
            None => ("/bin/bash", "-lc"),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CommittedSnapshot {
    pub context: CommandContext,
    pub startup: Option<StartupCommand>,
    pub runtime_versions: SnapshotRuntimeVersions,
    /// Node virtualization ABI used to capture this snapshot.
    #[serde(default)]
    pub virtualization_mode: VirtualizationMode,
    #[serde(default, skip_serializing_if = "ImageConfigs::is_empty")]
    pub image_configs: ImageConfigs,
    pub rootfs_layers: Vec<OverlaybdLayerRef>,
    pub attached_drives: Vec<CommittedAttachedDrive>,
    /// Logical volume snapshots captured with the sandbox, without local
    /// snapshot artifact paths.
    #[serde(default)]
    pub volume_snapshots: Vec<SnapshotVolume>,
    /// Managed overlaybd layers for the memory snapshot image, ordered bottom-up.
    pub memory_layers: Vec<ManagedLayer>,
    #[serde(default)]
    pub disk_publications: Vec<PersistedDiskImagePublication>,
    /// Opaque user-provided JSON passed through to the custom extension hooks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_extension_params: Option<CustomExtensionParams>,
    /// Optional startup memory pack descriptor. Present only when the recording succeeded and its
    /// repository backend persisted the manifest; absent on older snapshots and best-effort
    /// recording failures.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_startup: Option<crate::snapshot::MemoryStartupPackInfo>,
    /// How the template build that produced this snapshot was made. Absent on
    /// legacy records and on sandbox snapshots whose lineage has no template build.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_source: Option<TemplateBuildSource>,
}

#[cfg(test)]
impl CommittedSnapshot {
    pub fn mock() -> Self {
        Self {
            context: CommandContext::default(),
            startup: None,
            runtime_versions: SnapshotRuntimeVersions {
                kernel_version: "kernel".to_string(),
                firecracker_version: "firecracker".to_string(),
                envd_version: "envd".to_string(),
                tools_drive_version: "0.1.0".to_string(),
                kernel_deps_version: None,
                kernel_image_digest: None,
                vsock_relay: false,
            },
            virtualization_mode: crate::cfg::ConfigManager::global_config().virtualization_mode,
            image_configs: ImageConfigs::new(),
            rootfs_layers: Vec::new(),
            attached_drives: Vec::new(),
            volume_snapshots: Vec::new(),
            memory_layers: Vec::new(),
            disk_publications: Vec::new(),
            custom_extension_params: None,
            memory_startup: None,
            build_source: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SnapshotRecord {
    pub id: SnapshotId,
    pub alias: Option<SnapshotAlias>,
    pub source: SnapshotSource,
    pub resources: SandboxResources,
    pub created_at_unix_ms: i64,
    pub updated_at_unix_ms: i64,
    /// Monotonic write counter, bumped by the catalog on every record write.
    ///
    /// `updated_at_unix_ms` has millisecond granularity, so two mutations in
    /// the same millisecond can leave it unchanged; readers that validate
    /// derived state (such as the runnable cache) compare `revision` instead.
    #[serde(default)]
    pub revision: u64,
    pub committed: Option<CommittedSnapshot>,
    /// Progress of a sandbox capture's publication into the repository;
    /// `None` on template records and sandbox snapshots committed before
    /// publications were tracked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publication: Option<SnapshotPublicationInfo>,
    /// Set when a delete starts, so nothing is attached to the snapshot after.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deleting: bool,
    /// Set on a template build that a rebuild replaced under the same name.
    /// Such a record stays readable by ID and is hidden from template listings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<SnapshotId>,
}

impl SnapshotRecord {
    pub fn template_waiting(
        id: SnapshotId,
        alias: Option<SnapshotAlias>,
        resources: SandboxResources,
    ) -> Self {
        let now_unix_ms = now_unix_ms();
        Self {
            id,
            alias,
            source: SnapshotSource::Template {
                build: TemplateBuildInfo::waiting(),
            },
            resources,
            created_at_unix_ms: now_unix_ms,
            updated_at_unix_ms: now_unix_ms,
            revision: 0,
            committed: None,
            publication: None,
            deleting: false,
            superseded_by: None,
        }
    }

    /// Record written when a sandbox-capture publication begins, before its
    /// layers exist in the repository. A poll can answer from this record
    /// while the detached publication is still running, and a restart sweep
    /// can fail it when the publication was lost with the process.
    pub fn sandbox_publishing(
        metadata: &SnapshotPublishMetadata,
        publisher_node_id: Option<String>,
    ) -> Self {
        let now_unix_ms = now_unix_ms();
        let SnapshotPublishSource::Sandbox {
            source_sandbox_id,
            source_sandbox_metadata,
        } = metadata.source.clone()
        else {
            unreachable!("sandbox_publishing requires a sandbox publish source");
        };
        Self {
            id: metadata.id.clone(),
            alias: metadata.alias.clone(),
            source: SnapshotSource::Sandbox {
                source_sandbox_id,
                source_sandbox_metadata,
            },
            resources: metadata.resources,
            created_at_unix_ms: now_unix_ms,
            updated_at_unix_ms: now_unix_ms,
            revision: 0,
            committed: None,
            publication: Some(SnapshotPublicationInfo::publishing(
                publisher_node_id,
                now_unix_ms,
            )),
            deleting: false,
            superseded_by: None,
        }
    }

    pub fn mark_committed(
        &mut self,
        alias: Option<SnapshotAlias>,
        resources: SandboxResources,
        committed: CommittedSnapshot,
        source: SnapshotPublishSource,
        now_unix_ms: i64,
    ) {
        if let SnapshotPublishSource::Sandbox {
            source_sandbox_id,
            source_sandbox_metadata,
        } = source
        {
            self.source = SnapshotSource::Sandbox {
                source_sandbox_id,
                source_sandbox_metadata,
            };
        }
        if let SnapshotSource::Template { build } = &mut self.source {
            build.status = TemplateBuildStatus::Ready;
            build.finished_at_unix_ms = Some(now_unix_ms);
            build.error_reason = None;
        }
        if let Some(publication) = &mut self.publication {
            publication.status = SnapshotPublicationStatus::Ready;
            publication.finished_at_unix_ms = Some(now_unix_ms);
            publication.error = None;
        }
        self.alias = alias;
        self.resources = resources;
        self.updated_at_unix_ms = now_unix_ms;
        self.committed = Some(committed);
    }

    /// Stable identity of the snapshot repository configured in `config`.
    ///
    /// Rendered as `<backend>:<locator>` so a portable snapshot reference can
    /// be compared against the store this node would actually read:
    /// `posix:<snapshot store>` or `oss:<bucket>[/<prefix>]`. Returns `None`
    /// when the configured backend has no locator in `config`.
    pub(crate) fn configured_repository_identity(config: &AppConfig) -> Option<String> {
        match config.snapshot.repository_backend {
            SnapshotRepositoryBackendKind::PosixFs => {
                let backend = config.backend.posix_fs.as_ref()?;
                let store = backend.snapshot_store.to_string_lossy();
                let store = store.trim_end_matches('/');
                let store = if store.is_empty() { "/" } else { store };
                Some(format!("posix:{store}"))
            }
            SnapshotRepositoryBackendKind::Oss => {
                let backend = config.backend.oss.as_ref()?;
                let bucket = backend.bucket.trim();
                let prefix = backend
                    .prefix
                    .as_deref()
                    .unwrap_or_default()
                    .trim()
                    .trim_matches('/');
                if prefix.is_empty() {
                    Some(format!("oss:{bucket}"))
                } else {
                    Some(format!("oss:{bucket}/{prefix}"))
                }
            }
        }
    }

    /// Returns the published rootfs OCI image reference, if source-registry
    /// image publication produced one for this snapshot.
    pub(crate) fn published_rootfs_image_ref(&self) -> Option<&str> {
        let committed = self.committed.as_ref()?;
        let expected_tag = rootfs_snapshot_image_tag(&self.id);
        committed
            .disk_publications
            .iter()
            .find(|publication| publication.tag == expected_tag)
            .map(|publication| publication.image_ref.as_str())
    }

    #[cfg(test)]
    pub fn mock_ready(committed: CommittedSnapshot) -> Self {
        Self {
            id: SnapshotId::generate(),
            alias: None,
            source: SnapshotSource::Template {
                build: TemplateBuildInfo {
                    status: TemplateBuildStatus::Ready,
                    started_at_unix_ms: None,
                    finished_at_unix_ms: Some(0),
                    error_reason: None,
                },
            },
            resources: SandboxResources::default(),
            created_at_unix_ms: 0,
            updated_at_unix_ms: 0,
            revision: 0,
            committed: Some(committed),
            publication: None,
            deleting: false,
            superseded_by: None,
        }
    }
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedDiskImagePublication {
    pub image_ref: String,
    pub tag: String,
    pub manifest_digest: String,
    pub repo_blob_url: String,
}

const SNAPSHOT_IMAGE_TAG_PREFIX: &str = "agentenv-snapshot-";

/// OCI tag used when publishing a snapshot rootfs image to its source registry.
pub(crate) fn rootfs_snapshot_image_tag(snapshot_id: &SnapshotId) -> String {
    format!("{SNAPSHOT_IMAGE_TAG_PREFIX}{snapshot_id}")
}

pub(crate) trait RuntimeArtifactLease: Send + Sync {
    /// Bytes of node-local cache files this lease pins.
    ///
    /// Leases that hold no cache files (tests, in-place backends) report 0.
    fn pinned_bytes(&self) -> u64 {
        0
    }
}

#[derive(Clone, Default)]
#[cfg(test)]
struct EmptyRuntimeArtifactLease;

#[cfg(test)]
impl RuntimeArtifactLease for EmptyRuntimeArtifactLease {}

#[cfg(test)]
fn default_runtime_artifact_lease() -> Arc<dyn RuntimeArtifactLease> {
    static INSTANCE: OnceLock<Arc<dyn RuntimeArtifactLease>> = OnceLock::new();
    INSTANCE
        .get_or_init(|| Arc::new(EmptyRuntimeArtifactLease))
        .clone()
}

#[derive(Clone)]
/// Runtime-ready snapshot with node-local artifact paths.
pub struct RunnableSnapshot {
    record: SnapshotRecord,
    manifest: SandboxSnapshotManifest,
    _lease: Arc<dyn RuntimeArtifactLease>,
}

impl RunnableSnapshot {
    pub(crate) fn new(
        record: SnapshotRecord,
        manifest: SandboxSnapshotManifest,
        lease: Arc<dyn RuntimeArtifactLease>,
    ) -> Self {
        Self {
            record,
            manifest,
            _lease: lease,
        }
    }

    /// Returns the runtime-resolved attached drives for this snapshot.
    pub fn attached_drives(&self) -> Vec<ResolvedAttachedDrive> {
        self.manifest
            .attached_drives
            .iter()
            .map(|drive| ResolvedAttachedDrive::Overlaybd {
                drive_id: drive.drive_id.clone(),
                image_config_path: drive.image_config_path.clone(),
                read_only: drive.read_only,
                virtual_size: drive.virtual_size,
                mount_path: crate::types::normalize_mount_path_for_drive(
                    &drive.drive_id,
                    drive.mount_path.clone(),
                )
                .unwrap_or_else(|_| crate::types::ExtraDrive::default_mount_path(&drive.drive_id)),
                sub_path: drive.sub_path.clone(),
            })
            .collect()
    }

    pub fn manifest(&self) -> &SandboxSnapshotManifest {
        &self.manifest
    }

    /// Returns the committed snapshot record backing this runnable snapshot.
    pub fn record(&self) -> &SnapshotRecord {
        &self.record
    }

    /// Bytes of node-local artifact cache files pinned by this runnable's lease.
    pub(crate) fn pinned_bytes(&self) -> u64 {
        self._lease.pinned_bytes()
    }

    /// Returns the committed snapshot artifact payload backing this runnable snapshot.
    pub fn committed(&self) -> &CommittedSnapshot {
        self.record
            .committed
            .as_ref()
            .expect("runnable snapshots always have committed artifact payloads")
    }

    /// Returns the CPU and memory settings for this runnable snapshot.
    pub fn resources(&self) -> &SandboxResources {
        &self.record.resources
    }

    #[cfg(test)]
    pub fn mock() -> Self {
        Self::from_test_manifest(
            SnapshotRecord::mock_ready(CommittedSnapshot::mock()),
            Vec::new(),
        )
    }

    #[cfg(test)]
    pub(crate) fn from_test_manifest(
        record: SnapshotRecord,
        attached_drives: Vec<ResolvedAttachedDrive>,
    ) -> Self {
        let extra_drives: Vec<crate::types::ExtraDrive> = attached_drives
            .iter()
            .map(ResolvedAttachedDrive::to_extra_drive)
            .collect();

        Self {
            record,
            manifest: SandboxSnapshotManifest::for_test(0, &extra_drives),
            _lease: default_runtime_artifact_lease(),
        }
    }

    #[cfg(test)]
    pub(crate) fn from_test_legacy_manifest(
        record: SnapshotRecord,
        attached_drives: Vec<ResolvedAttachedDrive>,
    ) -> Self {
        let mut snapshot = Self::from_test_manifest(record, attached_drives);
        snapshot.manifest.volume_drive_slots = 0;
        snapshot
    }

    /// Snapshot whose attached drives all occupy reserved slots.
    #[cfg(test)]
    pub(crate) fn from_test_slot_drive_manifest(
        record: SnapshotRecord,
        attached_drives: Vec<ResolvedAttachedDrive>,
    ) -> Self {
        let mut snapshot = Self::from_test_manifest(record, attached_drives);
        snapshot.manifest.physical_extra_drive_count = 0;
        snapshot
    }
}

impl fmt::Debug for RunnableSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RunnableSnapshot")
            .field("record", &self.record)
            .field("manifest", &self.manifest)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use crate::types::VolumeMode;

    use super::{
        rootfs_snapshot_image_tag, CommandContext, CommittedSnapshot, ManagedLayer,
        OverlaybdLayerRef, PersistedDiskImagePublication, SnapshotRecord, SnapshotSource,
        SnapshotVolume, TemplateBuildErrorReason,
    };
    use std::collections::HashMap;

    fn publication(
        image_ref: impl Into<String>,
        tag: impl Into<String>,
    ) -> PersistedDiskImagePublication {
        PersistedDiskImagePublication {
            image_ref: image_ref.into(),
            tag: tag.into(),
            manifest_digest: "sha256:manifest".to_string(),
            repo_blob_url: "https://registry.example/v2/ns/app/blobs".to_string(),
        }
    }

    #[test]
    fn sandbox_source_metadata_serde_is_backward_compatible() {
        let legacy = r#"{"Sandbox":{"source_sandbox_id":"sandbox-1"}}"#;
        let source: SnapshotSource = serde_json::from_str(legacy).expect("parse legacy source");
        let SnapshotSource::Sandbox {
            ref source_sandbox_id,
            ref source_sandbox_metadata,
        } = source
        else {
            panic!("expected sandbox source");
        };
        assert_eq!(source_sandbox_id, "sandbox-1");
        assert_eq!(*source_sandbox_metadata, None);
        // Serializing a metadata-less source keeps the legacy shape.
        assert_eq!(serde_json::to_string(&source).unwrap(), legacy);

        let with_metadata = r#"{"Sandbox":{"source_sandbox_id":"sandbox-1","source_sandbox_metadata":{"team":"alpha"}}}"#;
        let source: SnapshotSource =
            serde_json::from_str(with_metadata).expect("parse metadata source");
        let SnapshotSource::Sandbox {
            source_sandbox_metadata,
            ..
        } = source
        else {
            panic!("expected sandbox source");
        };
        assert_eq!(
            source_sandbox_metadata.as_ref().and_then(|m| m.get("team")),
            Some(&"alpha".to_string()),
        );
    }

    #[test]
    fn snapshot_record_without_tools_drive_version_remains_readable() {
        let record = SnapshotRecord::mock_ready(CommittedSnapshot::mock());
        let mut value = serde_json::to_value(record).expect("serialize snapshot record");
        value["committed"]["runtime_versions"]
            .as_object_mut()
            .expect("runtime versions must be an object")
            .remove("tools_drive_version");

        let record: SnapshotRecord =
            serde_json::from_value(value).expect("deserialize legacy snapshot record");

        assert!(record
            .committed
            .expect("snapshot must remain committed")
            .runtime_versions
            .tools_drive_version
            .is_empty());
    }

    #[test]
    fn snapshot_volume_is_logical() {
        let mut record = SnapshotRecord::mock_ready(CommittedSnapshot::mock());
        record
            .committed
            .as_mut()
            .unwrap()
            .volume_snapshots
            .push(SnapshotVolume {
                mount_path: "/mnt/data".to_string(),
                mode: VolumeMode::ReadOnly,
                size_mb: 1024,
                layers: vec![OverlaybdLayerRef::Managed(ManagedLayer {
                    digest: "sha256:abc".to_string(),
                    size: 123,
                    uuid: None,
                })],
            });

        let value = serde_json::to_value(&record).expect("serialize snapshot record");
        assert_eq!(
            value["committed"]["volume_snapshots"][0]["layers"][0]["Managed"]["digest"],
            "sha256:abc"
        );
        assert_eq!(
            value["committed"]["volume_snapshots"][0]["mode"],
            "ReadOnly"
        );
        assert!(!value.to_string().contains("snapshot_dir"));
        let decoded: SnapshotRecord =
            serde_json::from_value(value.clone()).expect("deserialize record");
        assert_eq!(
            decoded.committed.as_ref().unwrap().volume_snapshots[0].mount_path,
            "/mnt/data"
        );
        assert_eq!(
            decoded.committed.unwrap().volume_snapshots[0].mode,
            VolumeMode::ReadOnly
        );

        let mut legacy = value;
        legacy["committed"]["volume_snapshots"][0]
            .as_object_mut()
            .expect("volume snapshot must be an object")
            .remove("mode");
        let decoded: SnapshotRecord =
            serde_json::from_value(legacy).expect("deserialize legacy record");
        assert_eq!(
            decoded.committed.unwrap().volume_snapshots[0].mode,
            VolumeMode::Exclusive
        );
    }

    #[test]
    fn managed_layer_uuid_serde_is_backward_compatible() {
        let legacy = r#"{"digest":"sha256:abc","size":123}"#;
        let layer: ManagedLayer = serde_json::from_str(legacy).expect("parse legacy layer");
        assert_eq!(layer.uuid, None);

        let with_uuid =
            r#"{"digest":"sha256:abc","size":123,"uuid":"11111111-2222-3333-4444-555555555555"}"#;
        let layer: ManagedLayer = serde_json::from_str(with_uuid).expect("parse uuid layer");
        assert_eq!(
            layer.uuid.as_deref(),
            Some("11111111-2222-3333-4444-555555555555")
        );
        let value = serde_json::to_value(&layer).expect("serialize uuid layer");
        assert_eq!(value["uuid"], "11111111-2222-3333-4444-555555555555");
    }

    #[test]
    fn returns_published_rootfs_image_ref_by_exact_tag() {
        let mut record = SnapshotRecord::mock_ready(CommittedSnapshot::mock());
        let rootfs_tag = rootfs_snapshot_image_tag(&record.id);
        let expected = format!("registry.example/ns/app:{rootfs_tag}");
        record.committed.as_mut().unwrap().disk_publications = vec![
            publication(
                "registry.example/ns/app:drive",
                format!("{rootfs_tag}-drive-data-0123456789ab"),
            ),
            publication(expected.clone(), rootfs_tag),
        ];

        assert_eq!(record.published_rootfs_image_ref(), Some(expected.as_str()));
    }

    #[test]
    fn drive_only_publication_has_no_rootfs_image_ref() {
        let mut record = SnapshotRecord::mock_ready(CommittedSnapshot::mock());
        let rootfs_tag = rootfs_snapshot_image_tag(&record.id);
        record.committed.as_mut().unwrap().disk_publications = vec![publication(
            "registry.example/ns/app:drive",
            format!("{rootfs_tag}-drive-data-0123456789ab"),
        )];

        assert_eq!(record.published_rootfs_image_ref(), None);
    }

    #[test]
    fn command_context_normalizes_workdir_and_applies_env_overrides() {
        let context = CommandContext::from_env_and_workdir(
            HashMap::from([
                ("BASE".to_string(), "1".to_string()),
                ("SHARED".to_string(), "base".to_string()),
            ]),
            Some("  ".to_string()),
        )
        .with_env_overrides(HashMap::from([
            ("SHARED".to_string(), "override".to_string()),
            ("ADDED".to_string(), "2".to_string()),
        ]))
        .with_workdir("/workspace");

        assert_eq!(context.workdir, "/workspace");
        assert_eq!(context.env_vars.get("BASE").map(String::as_str), Some("1"));
        assert_eq!(
            context.env_vars.get("SHARED").map(String::as_str),
            Some("override")
        );
        assert_eq!(context.env_vars.get("ADDED").map(String::as_str), Some("2"));
    }

    #[test]
    fn effective_start_cmd_combines_entrypoint_and_cmd() {
        let ctx = CommandContext::default()
            .with_entrypoint(Some(vec!["/docker-entrypoint.sh".to_string()]))
            .with_cmd(Some(vec![
                "nginx".to_string(),
                "-g".to_string(),
                "daemon off;".to_string(),
            ]));
        assert_eq!(
            ctx.effective_start_cmd().as_deref(),
            Some("/docker-entrypoint.sh nginx -g 'daemon off;'"),
        );
    }

    #[test]
    fn effective_start_cmd_entrypoint_only() {
        let ctx = CommandContext::default().with_entrypoint(Some(vec!["node".to_string()]));
        assert_eq!(ctx.effective_start_cmd().as_deref(), Some("node"));
    }

    #[test]
    fn effective_start_cmd_cmd_only() {
        let ctx = CommandContext::default()
            .with_cmd(Some(vec!["python3".to_string(), "app.py".to_string()]));
        assert_eq!(ctx.effective_start_cmd().as_deref(), Some("python3 app.py"),);
    }

    #[test]
    fn effective_start_cmd_absent_returns_none() {
        assert_eq!(CommandContext::default().effective_start_cmd(), None);
    }

    #[test]
    fn startup_shell_is_backward_compatible() {
        let legacy = serde_json::json!({"start_cmd": "true", "ready_cmd": "true", "context": CommandContext::default()});
        let mut startup: super::StartupCommand = serde_json::from_value(legacy).unwrap();
        assert_eq!(startup.shell_command(), ("/bin/bash", "-lc"));
        assert!(serde_json::to_value(&startup)
            .unwrap()
            .get("shell")
            .is_none());
        startup.shell = Some("/bin/sh".to_owned());
        let restored: super::StartupCommand =
            serde_json::from_value(serde_json::to_value(&startup).unwrap()).unwrap();
        assert_eq!(restored.shell_command(), ("/bin/sh", "-c"));
    }

    #[test]
    fn legacy_snapshot_startup_roundtrips_without_format_changes() {
        let mut legacy =
            serde_json::to_value(SnapshotRecord::mock_ready(CommittedSnapshot::mock())).unwrap();
        legacy["committed"]["startup"] = serde_json::json!({
            "start_cmd": "[[ -n $HOME ]] && exec /app/server",
            "ready_cmd": "test -f /app/ready",
            "context": CommandContext::new(
                HashMap::from([("HOME".into(), "/app".into())]),
                "/app",
            ),
        });
        let record: SnapshotRecord = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(
            record
                .committed
                .as_ref()
                .unwrap()
                .startup
                .as_ref()
                .unwrap()
                .shell_command(),
            ("/bin/bash", "-lc"),
        );
        assert_eq!(serde_json::to_value(record).unwrap(), legacy);
    }

    #[test]
    fn effective_start_cmd_empty_vecs_return_none() {
        let ctx = CommandContext::default()
            .with_entrypoint(Some(vec![]))
            .with_cmd(Some(vec![]));
        assert_eq!(ctx.effective_start_cmd(), None);
    }

    #[test]
    fn template_build_error_reason_reads_legacy_string() {
        let reason: TemplateBuildErrorReason =
            serde_json::from_str(r#""legacy failure""#).expect("deserialize legacy reason");

        assert_eq!(reason.message, "legacy failure");
        assert_eq!(reason.step, None);
    }

    #[test]
    fn template_build_error_reason_reads_structured_reason() {
        let reason: TemplateBuildErrorReason =
            serde_json::from_str(r#"{"message":"boom","step":"resolve image"}"#)
                .expect("deserialize structured reason");

        assert_eq!(reason.message, "boom");
        assert_eq!(reason.step.as_deref(), Some("resolve image"));
    }

    #[test]
    fn repository_identity_renders_posix_store() {
        let mut config = crate::cfg::AppConfig::default();
        config.snapshot.repository_backend = crate::cfg::SnapshotRepositoryBackendKind::PosixFs;
        config.backend.posix_fs = Some(crate::cfg::PosixFsBackendConfig {
            snapshot_store: "/srv/snapshots/".into(),
        });

        assert_eq!(
            SnapshotRecord::configured_repository_identity(&config).as_deref(),
            Some("posix:/srv/snapshots")
        );
    }

    #[test]
    fn repository_identity_renders_oss_bucket_and_prefix() {
        let mut config = crate::cfg::AppConfig::default();
        config.snapshot.repository_backend = crate::cfg::SnapshotRepositoryBackendKind::Oss;
        config.backend.oss = Some(crate::cfg::OssBackendConfig {
            endpoint: "https://oss.example".to_string(),
            bucket: "bucket".to_string(),
            prefix: Some("/snapshots/prefix/".to_string()),
            credential_process: None,
            access_key_id: None,
            access_key_secret: None,
            security_token: None,
            region: None,
            addressing_style: None,
            cache_max_size_gb: None,
            fallback: None,
            write_attempt_timeout_secs: None,
        });

        assert_eq!(
            SnapshotRecord::configured_repository_identity(&config).as_deref(),
            Some("oss:bucket/snapshots/prefix")
        );

        config.backend.oss.as_mut().unwrap().prefix = None;
        assert_eq!(
            SnapshotRecord::configured_repository_identity(&config).as_deref(),
            Some("oss:bucket")
        );
    }

    #[test]
    fn repository_identity_is_absent_without_locator() {
        let mut config = crate::cfg::AppConfig::default();
        config.snapshot.repository_backend = crate::cfg::SnapshotRepositoryBackendKind::PosixFs;
        config.backend.posix_fs = None;

        assert_eq!(
            SnapshotRecord::configured_repository_identity(&config),
            None
        );

        config.snapshot.repository_backend = crate::cfg::SnapshotRepositoryBackendKind::Oss;
        config.backend.oss = None;
        assert_eq!(
            SnapshotRecord::configured_repository_identity(&config),
            None
        );
    }
}
