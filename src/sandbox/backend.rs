//! Abstractions for sandbox backends.
//!
//! [`SandboxBackend`] represents the lifecycle of a single sandbox instance.
//! [`SandboxBackendFactory`] is responsible for constructing new sandbox
//! instances (from scratch, from a committed snapshot, or from paused state).

use std::any::Any;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub use crate::cfg::MemoryControllerMode;

use anyhow::Result;
use async_trait::async_trait;
use serde_json::Value;

use super::{
    record_startup_pack, EnvdAccessToken, EnvdApi, Executor, FirecrackerCaptureArtifacts,
    FreshSandboxBuildSpec, ProcessHandle, ProcessOpts, ProcessOutput, SandboxLaunchConfig,
    SandboxNetworkPolicy,
};
use crate::repository::RepositoryResult;
use crate::sandbox::CustomExtensionParams;
use crate::snapshot::{
    RunnableSnapshot, SandboxSnapshotManifest, SnapshotManager, SnapshotPublishMetadata,
    SnapshotRecord, SnapshotRuntimeVersions, StartupRecording,
};
use crate::types::{RuntimeArtifactSet, SandboxId};

/// A concrete sandbox backend's paused state.
///
/// The Orchestrator treats this value as completely opaque: it stores it in
/// its `SandboxMetadata` after a `pause` call and passes it back to
/// [`SandboxBackendFactory::build_from_paused_state`] when a resume is requested.
/// Concrete implementations own their serialized form.
pub trait PausedSandboxState: Any + fmt::Debug + Send + Sync + 'static {
    fn encode(&self) -> Result<Value>;

    /// Local artifacts this paused sandbox will reopen on resume.
    /// The orchestrator only carries this value to the image-liveness layer; it
    /// does not interpret the backend-specific artifact identities inside it.
    fn runtime_artifacts(&self) -> RuntimeArtifactSet;
    /// Effective envd control-plane port persisted with the paused runtime, when available.
    fn control_plane_port(&self) -> Option<u16> {
        None
    }
    /// Reserved launch-time volume drive slots that are still free in this
    /// paused state. Resuming with new volume mounts requires one free slot per
    /// mounted volume; snapshots without reserved slots report zero.
    fn available_volume_drive_slots(&self) -> usize {
        0
    }
}

impl dyn PausedSandboxState {
    pub fn downcast_ref<T>(&self) -> Option<&T>
    where
        T: PausedSandboxState,
    {
        (self as &dyn Any).downcast_ref::<T>()
    }
}

#[derive(thiserror::Error, Debug)]
pub enum SandboxCaptureError {
    #[error("{0}")]
    Recoverable(#[source] anyhow::Error),
    /// A client-visible policy refusal. The sandbox was never mutated and
    /// remains running, so API layers can return a 4xx instead of a 500.
    #[error("{0}")]
    Refused(#[source] anyhow::Error),
    #[error("{0}")]
    Terminal(#[source] anyhow::Error),
}

impl SandboxCaptureError {
    pub fn recoverable(err: anyhow::Error) -> Self {
        Self::Recoverable(err)
    }

    /// Build a policy refusal that must not stop or reset the sandbox.
    pub fn refused(err: anyhow::Error) -> Self {
        Self::Refused(err)
    }

    pub fn terminal(err: anyhow::Error) -> Self {
        Self::Terminal(err)
    }

    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Terminal(_))
    }

    /// Whether this error is an explicit, non-terminal client refusal.
    pub fn is_refused(&self) -> bool {
        matches!(self, Self::Refused(_))
    }
}

impl From<anyhow::Error> for SandboxCaptureError {
    fn from(err: anyhow::Error) -> Self {
        match err.downcast::<Self>() {
            Ok(snapshot_err) => snapshot_err,
            Err(err) => Self::Recoverable(err),
        }
    }
}

pub type SandboxCaptureResult<T> = std::result::Result<T, SandboxCaptureError>;
pub type SandboxForkResult = anyhow::Result<Box<dyn SandboxBackend>>;

#[derive(Clone, Debug)]
pub struct SandboxForkSpec {
    pub sandbox_id: SandboxId,
    pub envd_access_token: Option<EnvdAccessToken>,
    pub extra_drives: Vec<super::ExtraDrive>,
    /// Pairs of `(source_drive_id, replacement_drive_id)`.
    pub replace_drive_ids: Vec<(String, String)>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SandboxRuntimeInfo {
    pub rootfs_virtual_size: Option<u64>,
    pub runtime_artifacts: RuntimeArtifactSet,
}

/// How a running sandbox's guest-usable memory is managed.
///
/// `Auto` lets the backend's memory controller keep guest-available memory
/// inside a configured band by inflating/deflating the virtio-balloon.
/// `Manual` pins guest-usable memory to `usable_mib` regardless of pressure;
/// the guest's own OOM relief valve (`deflate_on_oom`) stays armed either
/// way.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxMemoryPolicy {
    /// Continuously rightsize: reclaim unused guest memory to the host.
    Auto,
    /// Fixed guest-usable memory ceiling in MiB.
    Manual { usable_mib: u32 },
}

/// Point-in-time view of a sandbox's memory sizing state. Never lies: every
/// field reflects what the controller actually knows right now, including
/// staleness (`stats_age_ms`) and the last PATCH failure, if any.
#[derive(Clone, Debug)]
pub struct SandboxMemoryStatus {
    /// The policy currently in force.
    pub policy: SandboxMemoryPolicy,
    /// The controller's operating mode.
    pub mode: MemoryControllerMode,
    /// Guest memory size configured at launch, in MiB.
    pub total_mib: u32,
    /// Balloon inflation the backend last actually requested via PATCH, in
    /// MiB. In `Observe` mode this never changes once stats arrive.
    pub target_balloon_mib: u32,
    /// The target the controller currently computes from the band/pressure
    /// logic, regardless of mode — in `Observe` mode this is the only
    /// forward-looking signal an operator has before flipping to `Enforce`.
    pub observed_target_mib: u32,
    /// Balloon inflation the guest driver last reported, in MiB.
    pub actual_balloon_mib: Option<u32>,
    /// Guest free memory in bytes, as reported by the balloon stats queue.
    pub free_memory_bytes: Option<u64>,
    /// Guest estimate of memory available for new workloads, in bytes.
    pub available_memory_bytes: Option<u64>,
    /// Whether the guest balloon statistics queue is live for this VM.
    pub stats_available: bool,
    /// Age of the last stats sample in milliseconds, when available.
    pub stats_age_ms: Option<u64>,
    /// The most recent PATCH/stats-poll error, if any, for operator
    /// visibility.
    pub last_error: Option<String>,
}

/// Host-measured resource usage of one sandbox, as reported by
/// `GET /sandboxes/{sandboxID}/usage`.
///
/// Every counter is cumulative and monotonic within one `meterGeneration`, so
/// a consumer bills by differencing two readings taken at the boundaries of
/// the period it wants to charge. `residentByteSeconds` and
/// `privateByteSeconds` are decimal strings because the value can exceed 64
/// bits over a sandbox's lifetime; everything else is a JSON number.
///
/// Measurement is host-side only (the Firecracker VMM process read from
/// `/proc`). Guest-reported numbers never appear here: the guest is
/// untrusted, and balloon statistics are an estimate, not a meter.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SandboxUsage {
    /// Sandbox this reading belongs to.
    pub sandbox_id: String,
    /// Metering schema version (`1`).
    pub meter_version: u32,
    /// Meter incarnation. Counters are comparable only within one generation;
    /// a change means the node lost its counters (crash without a checkpoint)
    /// and the consumer must treat the period as discontinuous. Generation
    /// values are within the int64 wire range; the meter never repeats one
    /// after a loss (see `usage_meter.rs`).
    pub meter_generation: u64,
    /// `running`, `paused`, or `terminated`.
    pub state: String,
    /// RFC 3339, milliseconds, UTC: when metering of this sandbox began.
    pub started_at: String,
    /// RFC 3339, milliseconds, UTC: when this reading was taken.
    pub sampled_at: String,
    /// RFC 3339, milliseconds, UTC: when the sandbox terminated, if it has.
    pub terminated_at: Option<String>,
    /// Wall-clock milliseconds the sandbox has run; paused time is excluded.
    pub running_ms: u64,
    /// vCPUs the VM was configured with.
    pub vcpu_count: u32,
    /// Guest memory the VM was configured with, MiB.
    pub configured_memory_mib: u32,
    /// CPU counters in microseconds.
    pub cpu: SandboxUsageCpu,
    /// Memory gauges (bytes) and time integrals (byte-seconds, decimal
    /// strings).
    pub memory: SandboxUsageMemory,
    /// Sampler health, so a consumer can tell a clean reading from one that
    /// may undercount.
    pub sampling: SandboxUsageSampling,
}

/// CPU counters of one [`SandboxUsage`] reading, in microseconds.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SandboxUsageCpu {
    /// Host CPU time consumed by the VMM process: user + system, including
    /// guest execution, exit handling and device emulation.
    pub usage_usec: u64,
    /// User-mode host CPU time.
    pub user_usec: u64,
    /// Kernel-mode host CPU time.
    pub system_usec: u64,
    /// Time the guest itself spent executing (informational; the host VMM's
    /// counters above are the billable number because they include the work
    /// done on the guest's behalf).
    pub guest_usec: u64,
}

/// Memory gauges and integrals of one [`SandboxUsage`] reading.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SandboxUsageMemory {
    /// `VmRSS + VmSwap`: every resident byte of the VMM process, including
    /// clean file-backed pages shared with sibling clones of the same image.
    pub resident_bytes: u64,
    /// Pages the guest wrote (copy-on-write) or holds anonymously.
    pub anon_bytes: u64,
    /// Clean file-backed pages, mostly the shared snapshot image.
    pub file_bytes: u64,
    /// Shared-memory pages.
    pub shmem_bytes: u64,
    /// Bytes swapped out (their resident cost moved to swap).
    pub swap_bytes: u64,
    /// `anon + shmem + swap`: the marginal, non-shared host memory this
    /// sandbox holds. Prefer this for pricing when siblings share an image.
    pub private_bytes: u64,
    /// Largest `residentBytes` this meter has observed.
    pub peak_resident_bytes: u64,
    /// Raw `VmHWM` of the VMM process. Informational only: the process may be
    /// an older pre-boot stub, so its lifetime high-water mark can predate
    /// this sandbox.
    pub high_water_bytes: u64,
    /// Time integral of `residentBytes`, in byte-seconds, as a decimal
    /// string.
    pub resident_byte_seconds: String,
    /// Time integral of `privateBytes`, in byte-seconds, as a decimal
    /// string.
    pub private_byte_seconds: String,
    /// Balloon state at the reading, when the sandbox has a balloon device.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub balloon: Option<SandboxUsageBalloon>,
}

/// Balloon state included in a [`SandboxUsage`] reading.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SandboxUsageBalloon {
    /// `auto` or `manual`.
    pub policy: String,
    /// `enforce` or `observe`.
    pub mode: String,
    /// Balloon inflation last requested (`PATCH /balloon`), MiB.
    pub target_mib: u32,
    /// Target the controller would request right now, MiB. Differs from
    /// `targetMib` in `observe` mode or while a step is pending.
    pub observed_target_mib: u32,
    /// Inflation the guest driver reports, MiB, when statistics are live.
    pub actual_mib: Option<u32>,
    /// Whether the guest statistics queue is live for this VM.
    pub stats_available: bool,
    /// Age of the last statistics sample, milliseconds.
    pub stats_age_ms: Option<u64>,
}

/// Sampler health of one [`SandboxUsage`] reading.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SandboxUsageSampling {
    /// Configured sampling interval, milliseconds.
    pub interval_ms: u32,
    /// Scheduled samples folded in.
    pub samples: u64,
    /// Scheduled samples that failed (process busy, socket gone).
    pub failed_samples: u64,
    /// Samples later than 1.5 intervals; their gaps are integrated with real
    /// elapsed time.
    pub late_samples: u64,
    /// Largest observed gap between samples, milliseconds.
    pub max_gap_ms: u64,
    /// True when a gap exceeded five intervals: counters stay monotonic but
    /// may undercount the sandbox's real usage.
    pub degraded: bool,
}
/// Live VMM-process memory reading for `GET /sandboxes/{sandboxID}`.
///
/// Unlike [`SandboxUsage`], this is a point-in-time gauge, not a billing
/// counter: it exists so a consumer holding a sandbox detail can see the
/// Firecracker process's real resident footprint without a second request.
/// `vmm_rss_bytes` includes the pages backing guest RAM, so
/// `vmm_rss_bytes - guest_memory_bytes` lower-bounds the VMM's own
/// (non-guest) overhead once the guest has touched most of its memory.
#[derive(Clone, Copy, Debug)]
pub struct SandboxVmmMemory {
    /// `VmRSS` of the VMM process, in bytes.
    pub vmm_rss_bytes: u64,
    /// Guest memory configured for the VM, in bytes.
    pub guest_memory_bytes: u64,
}

/// Opaque captured snapshot artifacts produced from a running sandbox.
///
/// Unlike [`PausedSandboxState`], this value is intended for one-shot
/// consumption by snapshot publication code. Concrete backends may use it to
/// keep temporary artifact directories alive until publication finishes.
pub struct CapturedSandboxSnapshot {
    manifest: SandboxSnapshotManifest,
    artifacts: Box<dyn Any + Send>,
}

impl CapturedSandboxSnapshot {
    /// Take a capture, with whatever the backend has to hold on to until
    /// publication is over. A backend which writes its artifacts under a
    /// temporary root passes the guard of that root as `artifacts`, and one
    /// which writes them somewhere durable passes `()`.
    pub fn new<T>(manifest: SandboxSnapshotManifest, artifacts: T) -> Self
    where
        T: Send + 'static,
    {
        Self {
            manifest,
            artifacts: Box::new(artifacts),
        }
    }

    /// What was captured, in the form the snapshot layer publishes.
    pub fn manifest(&self) -> &SandboxSnapshotManifest {
        &self.manifest
    }

    /// The backend which took the capture.
    pub fn backend(&self) -> &str {
        &self.manifest.backend
    }

    pub fn downcast_artifacts_ref<T>(&self) -> Option<&T>
    where
        T: Send + 'static,
    {
        self.artifacts.downcast_ref::<T>()
    }
}

impl fmt::Debug for CapturedSandboxSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CapturedSandboxSnapshot")
            .field("backend", &self.manifest.backend)
            .finish_non_exhaustive()
    }
}

/// Publishes `captured_snapshot` through `snapshots`. Its artifacts stay
/// alive until publication is over.
#[tracing::instrument(skip(snapshots, metadata), fields(snapshot_id = %metadata.id))]
pub async fn publish_captured(
    snapshots: &SnapshotManager,
    metadata: SnapshotPublishMetadata,
    captured_snapshot: CapturedSandboxSnapshot,
) -> RepositoryResult<SnapshotRecord> {
    let manifest = captured_snapshot.manifest().clone();

    // Spawn the startup-manifest recording up front (a no-op task when
    // the feature is disabled): the throwaway recording VM overlaps the
    // backend's layer uploads, and a detached continuation uploads the
    // manifest once the trace lands — publish never waits on it. The
    // capture root guard travels with the task so the artifacts outlive
    // the whole continuation.
    let recording = captured_snapshot
        .downcast_artifacts_ref::<FirecrackerCaptureArtifacts>()
        .map(|artifacts| {
            let snapshot_config = artifacts.snapshot_config().clone();
            let snapshot_dir = artifacts.snapshot_dir().to_path_buf();
            StartupRecording::spawn_with_capture_lease(
                record_startup_pack(snapshot_config, snapshot_dir),
                artifacts.snapshot_root_guard(),
            )
        });

    snapshots.publish(metadata, manifest, recording).await
}

/// Lifecycle interface for a single sandbox instance.
///
/// Implementors must be `Send + 'static` so that they can be stored inside
/// `Arc<Mutex<Box<dyn SandboxBackend>>>` handles managed by the Orchestrator.
#[async_trait]
pub trait SandboxBackend: Send + 'static {
    /// The guest's envd API, or None while no guest agent is connected. Take
    /// it under the runtime lock and call it after releasing the lock, so
    /// guest I/O never blocks lifecycle operations.
    fn envd(&self) -> Option<Arc<dyn EnvdApi>>;

    /// Start the sandbox and block until readiness.
    async fn start(&mut self) -> Result<()>;

    /// Start the sandbox without waiting for the sandbox to become ready.
    async fn start_nowait(&mut self) -> Result<()>;

    /// Block until the sandbox signals readiness.
    ///
    /// Should be called after [`start_nowait`][Self::start_nowait] before any
    /// workload is submitted.
    async fn wait_for_ready(&self) -> Result<()>;

    /// Pause the sandbox and capture its state for later resume.
    ///
    /// After this call the caller is expected to invoke [`stop`][Self::stop]
    /// to release system resources; the paused state encapsulates everything
    /// needed to resume the sandbox later via
    /// [`SandboxBackendFactory::build_from_paused_state`].
    ///
    /// [`SandboxCaptureError::Terminal`] indicates snapshot capture mutated the live
    /// runtime before failing, so callers must not keep treating the sandbox
    /// as safely runnable.
    ///
    /// For simplicity, [`SandboxCaptureError::Recoverable`] must guarantee the sandbox
    /// has already been restored to a running state before the error is returned.
    async fn pause(
        &mut self,
        artifact_root: Option<&Path>,
    ) -> SandboxCaptureResult<Arc<dyn PausedSandboxState>>;

    /// Resume a paused but not-yet-stopped sandbox from its snapshot.
    ///
    /// Idempotent: calling `resume` more than once must not return an error.
    async fn resume(&mut self) -> Result<()>;

    /// Capture a persistent snapshot from a running sandbox.
    ///
    /// After this call the sandbox is expected to continue running.
    ///
    /// [`SandboxCaptureError::Terminal`] indicates snapshot capture mutated the live
    /// runtime before failing, so callers must not keep treating the sandbox
    /// as safely runnable.
    async fn snapshot(&mut self) -> SandboxCaptureResult<CapturedSandboxSnapshot>;

    /// Probe the running guest for facts that must be recorded at capture but
    /// cannot be recovered on resume: the running kernel version, the VMM and
    /// envd versions, the tools drive version, and whether the tools drive
    /// ships `/agentenv/aenv-vsock-relay`.
    ///
    /// The caller invokes this on the running sandbox immediately before
    /// [`snapshot`][Self::snapshot] and replaces the configured capture
    /// metadata with the result. Returning `None` (a probe failure, or a
    /// backend that cannot probe) keeps the configured metadata; required-mode
    /// snapshot admission then fails closed rather than trusting a guess.
    ///
    /// Default: no probe.
    async fn probe_capture_runtime_versions(&mut self) -> Option<SnapshotRuntimeVersions> {
        None
    }

    /// Flush and seal writable persistent-volume upper layers while keeping
    /// the sandbox running.
    ///
    /// The sealed layers are node-local until the volume catalog publishes
    /// them. This operation provides the runtime half of that publication
    /// barrier without capturing rootfs, memory, or VM state.
    async fn snapshot_volumes(&mut self) -> SandboxCaptureResult<()>;

    /// Fork this running sandbox into ready child backends.
    ///
    /// The outer error is reserved for failures before child startup begins.
    /// After the source has been restored, implementations must attempt every
    /// child concurrently and return one result per `spec` entry in the
    /// same order. Successful children stay running when a sibling fails.
    ///
    /// [`SandboxCaptureError::Terminal`] indicates the fork attempt mutated the
    /// source runtime past safe resume, so callers must stop treating the
    /// source as runnable. Child construction/start failures after source
    /// recovery belong in the corresponding [`SandboxForkResult`].
    async fn fork(
        &mut self,
        spec: &[SandboxForkSpec],
    ) -> SandboxCaptureResult<Vec<SandboxForkResult>>;

    /// Capture the guest into `at` and describe what was written.
    ///
    /// The guest is left held. A template build takes its snapshot this way
    /// and stops the sandbox afterwards, so unlike [`snapshot`][Self::snapshot]
    /// nothing is resumed and the directory is the caller's to keep. The
    /// optional second tuple element carries the backend's opaque capture
    /// payload for consumers that need backend-specific capture state (e.g.
    /// startup-manifest recording re-booting from the capture); `None` for
    /// backends without one.
    async fn capture_to_dir(
        &mut self,
        at: &Path,
    ) -> SandboxCaptureResult<(SandboxSnapshotManifest, Option<Box<dyn Any + Send>>)>;

    /// Stop the sandbox and release all associated system resources.
    ///
    /// Idempotent: calling `stop` more than once must not return an error.
    async fn stop(&mut self) -> Result<()>;

    /// Freeze writable persistent filesystems and seal their volume layers,
    /// without capturing memory, rootfs, or VM state. On success, writes remain
    /// frozen until `stop` or `thaw_volumes`. Recoverable errors guarantee that
    /// writes have resumed; terminal errors require runtime teardown.
    /// Callers must keep ownership through completion and thaw/stop; dropping
    /// this future does not cancel guest I/O. The orchestrator shields deletion
    /// from request cancellation with an owned task.
    async fn freeze_and_snapshot_volumes(&mut self) -> SandboxCaptureResult<()>;

    /// Resume writes after abandoning a deletion that froze the volumes.
    async fn thaw_volumes(&mut self) -> Result<()>;

    /// Obtain the IP address that the sandbox can use to interact with the host.
    fn host_interaction_ip(&self) -> Option<std::net::Ipv4Addr>;

    /// vsock broker handle for this sandbox. `None` unless the sandbox booted
    /// with a vsock device and the host runs the broker for it.
    fn vsock_endpoint(&self) -> Option<crate::sandbox::vsock::VsockEndpoint> {
        None
    }

    /// Return runtime facts that are only known after the backend has started.
    fn runtime_info(&self) -> SandboxRuntimeInfo;

    /// Local runtime artifacts this sandbox opens on start.
    fn startup_artifacts(&self) -> RuntimeArtifactSet;

    /// Update the sandbox network policy at runtime.
    async fn update_network_policy(&mut self, policy: Option<SandboxNetworkPolicy>) -> Result<()>;

    /// Update the custom extension params held by the sandbox runtime.
    ///
    /// Plain assignment of an already-approved value: the custom extension
    /// patch-params hook is invoked by the caller (orchestrator layer), not
    /// by the backend. Cannot fail.
    fn update_custom_extension_params(&mut self, params: Option<CustomExtensionParams>);

    /// Change how guest-usable memory is managed for this sandbox.
    ///
    /// `Manual { usable_mib }` pins the guest to `usable_mib` MiB; `Auto`
    /// hands control to the backend's memory controller. Implementations
    /// without a memory device may return an error.
    async fn set_memory_policy(&mut self, policy: SandboxMemoryPolicy) -> Result<()> {
        let _ = policy;
        anyhow::bail!("memory resizing is not supported by this backend")
    }

    /// Current memory sizing state, or `None` when the backend has no memory
    /// device to report on.
    fn memory_status(&self) -> Option<SandboxMemoryStatus> {
        None
    }

    /// Host process ID whose CPU and RSS represent this sandbox's billable
    /// resource usage (the Firecracker VMM process, measured via
    /// `/proc/<pid>`). `None` when the sandbox currently has no live host
    /// process to meter (e.g. paused).
    ///
    /// Billing-grade: ONLY this host-observed number may be used for
    /// metering — never a guest/envd-reported figure, because the guest is
    /// untrusted.
    fn host_pid(&self) -> Option<nix::unistd::Pid> {
        None
    }

    /// Host-measured resource usage of this sandbox, or `None` when the
    /// backend has no meter (paused and terminated sandboxes keep their last
    /// reading in the paused state / tombstone instead).
    ///
    /// Implementations take a fresh sample before answering, so two calls
    /// bracket a period exactly. Only host-observed counters may be returned
    /// here; metering never trusts the guest.
    fn usage_snapshot(&self) -> Option<SandboxUsage> {
        None
    }

    /// Point-in-time VMM-process memory reading for the sandbox-detail
    /// route. `None` when the sandbox has no measurable host process right
    /// now (paused, stopped, or a backend without a host-process mapping).
    ///
    /// Implementations read `/proc` for the same process [`Self::host_pid`]
    /// reports; metering and billing never consult this path.
    fn vmm_memory_stats(&self) -> Option<SandboxVmmMemory> {
        None
    }
}

/// Factory interface for creating and restoring sandbox backend instances.
///
/// A single factory instance is stored inside the `Orchestrator` and is
/// used for every `create_sandbox` and `resume_sandbox` request.
pub trait SandboxBackendFactory: Send + Sync + 'static {
    /// Build a brand-new sandbox backend from a high-level launch request.
    fn build(
        &self,
        build_spec: FreshSandboxBuildSpec,
        launch_config: SandboxLaunchConfig,
    ) -> Result<Box<dyn SandboxBackend>>;

    /// Build a sandbox backend from a runnable committed snapshot plus launch request.
    fn build_from_snapshot(
        &self,
        snapshot: &RunnableSnapshot,
        launch_config: SandboxLaunchConfig,
    ) -> Result<Box<dyn SandboxBackend>>;

    /// Decode backend-specific paused state loaded from persistence.
    fn decode_paused_state(
        &self,
        artifact_root: PathBuf,
        state: Value,
    ) -> Result<Arc<dyn PausedSandboxState>>;

    /// Build a sandbox backend from backend-specific paused state captured by `pause`.
    ///
    /// `launch_config` carries launch-time additions on top of the paused
    /// state, such as volume drives requested for this resume.
    fn build_from_paused_state(
        &self,
        sandbox_id: crate::types::SandboxId,
        state: &dyn PausedSandboxState,
        launch_config: SandboxLaunchConfig,
    ) -> Result<Box<dyn SandboxBackend>>;
}

/// Blanket impl so `Arc<dyn SandboxBackendFactory>` satisfies `F` — lets the
/// server swap between the real and mock backend at runtime without making
/// `Orchestrator`/`ApiImpl` generic over the backend.
impl SandboxBackendFactory for Arc<dyn SandboxBackendFactory> {
    fn build(
        &self,
        build_spec: FreshSandboxBuildSpec,
        launch_config: SandboxLaunchConfig,
    ) -> Result<Box<dyn SandboxBackend>> {
        (**self).build(build_spec, launch_config)
    }

    fn build_from_snapshot(
        &self,
        snapshot: &RunnableSnapshot,
        launch_config: SandboxLaunchConfig,
    ) -> Result<Box<dyn SandboxBackend>> {
        (**self).build_from_snapshot(snapshot, launch_config)
    }

    fn decode_paused_state(
        &self,
        artifact_root: PathBuf,
        state: Value,
    ) -> Result<Arc<dyn PausedSandboxState>> {
        (**self).decode_paused_state(artifact_root, state)
    }

    fn build_from_paused_state(
        &self,
        sandbox_id: crate::types::SandboxId,
        state: &dyn PausedSandboxState,
        launch_config: SandboxLaunchConfig,
    ) -> Result<Box<dyn SandboxBackend>> {
        (**self).build_from_paused_state(sandbox_id, state, launch_config)
    }
}

/// Process execution capability of a running sandbox.
///
/// Implement [`executor`][Self::executor] to provide a [`ProcessClient`][envd::process::ProcessClient]-backed
/// [`Executor`]. The three convenience methods (`run_command`,
/// `run_command_with_opts`, `start_process`) have default implementations that
/// simply call `self.executor()?` and delegate, so callers can continue using
/// the familiar `sandbox.run_command(...)` pattern without boilerplate.
///
/// # Note on `Send`
/// `&Self` may be `!Send` (e.g. `FirecrackerSandbox` holds tonic clients that
/// are `!Sync`), so the generated futures are not required to be `Send`.
#[async_trait(?Send)]
pub trait SandboxExecutor: Send {
    /// Obtain a process executor backed by this sandbox's envd connection.
    ///
    /// Returns an error if the sandbox is not running.
    fn executor(&self) -> Result<Executor>;

    /// Run a command inside the sandbox and wait for it to complete.
    ///
    /// Returns the captured stdout, stderr, and exit code.
    ///
    /// # Example
    /// ```no_run
    /// use agentenv::sandbox::SandboxExecutor;
    /// # async fn example(sandbox: &impl SandboxExecutor) -> anyhow::Result<()> {
    /// let output = sandbox.run_command("echo", &["hello", "world"]).await?;
    /// assert_eq!(output.exit_code, 0);
    /// println!("{}", output.stdout);
    /// # Ok(())
    /// # }
    /// ```
    async fn run_command(&self, cmd: &str, args: &[&str]) -> Result<ProcessOutput> {
        self.executor()?.run_command(cmd, args).await
    }

    /// Run a command with custom options and wait for it to complete.
    ///
    /// # Example
    /// ```no_run
    /// use agentenv::sandbox::{ProcessOpts, SandboxExecutor};
    /// use std::collections::HashMap;
    /// # async fn example(sandbox: &impl SandboxExecutor) -> anyhow::Result<()> {
    /// let opts = ProcessOpts::new().with_cwd("/tmp");
    /// let output = sandbox.run_command_with_opts("ls", &["-la"], &opts).await?;
    /// # Ok(())
    /// # }
    /// ```
    async fn run_command_with_opts(
        &self,
        cmd: &str,
        args: &[&str],
        opts: &ProcessOpts,
    ) -> Result<ProcessOutput> {
        self.executor()?
            .run_command_with_opts(cmd, args, opts)
            .await
    }

    /// Create a directory (and any missing parents) inside the sandbox.
    ///
    /// Goes through envd's filesystem service rather than exec'ing a binary,
    /// so it works in images that ship no userland (scratch, distroless).
    /// An already-existing directory is not an error.
    ///
    /// # Example
    /// ```no_run
    /// use agentenv::sandbox::SandboxExecutor;
    /// # async fn example(sandbox: &impl SandboxExecutor) -> anyhow::Result<()> {
    /// sandbox.create_dir_all("/home/user/work").await?;
    /// # Ok(())
    /// # }
    /// ```
    async fn create_dir_all(&self, path: &str) -> Result<()> {
        self.executor()?.create_dir_all(path).await
    }

    /// Start a long-running process and return a handle.
    ///
    /// # Example
    /// ```no_run
    /// use agentenv::sandbox::{ProcessOpts, SandboxExecutor};
    /// # async fn example(sandbox: &impl SandboxExecutor) -> anyhow::Result<()> {
    /// let mut handle = sandbox.start_process("cat", &[], &ProcessOpts::default()).await?;
    /// handle.send_stdin(b"hello\n").await?;
    /// handle.kill().await?;
    /// # Ok(())
    /// # }
    /// ```
    async fn start_process(
        &self,
        cmd: &str,
        args: &[&str],
        opts: &ProcessOpts,
    ) -> Result<ProcessHandle> {
        self.executor()?.start_process(cmd, args, opts).await
    }
}
