use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use async_trait::async_trait;
use firecracker_client::models::drive::IoEngine;
use nix::libc;
use tempfile::TempDir;
use tracing::{debug, info, trace, warn};
use uuid::Uuid;
use uvm_ublk_daemon::CreateOverlaybdRuntimeDeviceRequest;

use super::config::{
    create_firecracker_work_dir, logging_enabled, FirecrackerCommonConfig,
    FirecrackerRuntimePolicy, FirecrackerSandboxConfig, FirecrackerSnapshotConfig,
    PersistentSnapshotRootGuard, MAX_EXTRA_DRIVES,
};
use super::memory_controller::MemoryController;
use super::mmds::MmdsMetadata;
use super::overlaybd_snapshot::{
    build_mem_snapshot_image_config, convert_dirty_memory_to_overlaybd,
    restack_snapshot_overlaybd_device, restack_snapshot_overlaybd_rootfs,
};
use super::pool::{warm_stdio_paths, FirecrackerPool};
use super::resources::SandboxResources;
use super::usage::{
    register_usage_source, MeterStart, SandboxUsageMeter, UsageReadSource, UsageSourceRegistration,
};
use super::usage_meter::{UsageMeter, UsageMeterCheckpoint, UsageSnapshot};
use super::FirecrackerInstance;
use crate::sandbox::custom_extension::{
    CustomExtensionClient, CustomExtensionHookGuard, CustomExtensionParams,
};
use crate::snapshot::SandboxSnapshotManifest;

use crate::cfg::ConfigManager;
use crate::drive::DriveManager;
use crate::overlaybd::OverlaybdCompactOutput;
use crate::sandbox::access::EnvdAccessToken;
use crate::sandbox::backend::{
    CapturedSandboxSnapshot, MemoryControllerMode, PausedSandboxState, SandboxBackend,
    SandboxCaptureError, SandboxCaptureResult, SandboxExecutor, SandboxForkResult, SandboxForkSpec,
    SandboxMemoryPolicy, SandboxMemoryStatus, SandboxRuntimeInfo, SandboxUsage,
    SandboxUsageBalloon, SandboxUsageCpu, SandboxUsageMemory, SandboxUsageSampling,
};
use crate::sandbox::envd::EnvdInstance;
use crate::sandbox::extra_drive::{prepare_extra_drives, DriveMount, ExtraDrivePrepareMode};
use crate::sandbox::guest_volumes;
use crate::sandbox::network::{NetworkManager, SandboxNetworkPolicy, Slot};
use crate::sandbox::process::Executor;
use crate::sandbox::reseal::{self, ResealMode};
use crate::sandbox::ublk::{
    OverlaybdConfig, OverlaybdRuntimeHandle, PackRecordingWindow, UblkBackend, UblkCreateSpec,
    UblkDeviceManager,
};
use crate::sandbox::vsock::{VsockEndpoint, VsockLimits, VsockServices};
use crate::sandbox::SandboxLaunchConfig;
use crate::sandbox::{MetricsSource, MetricsSourceRegistration};
use crate::snapshot::RunnableSnapshot;
use crate::types::{
    ExtraDrive, ExtraDriveKind, RuntimeArtifactSet, SandboxId, ROOTFS_DRIVE_ID,
    USER_ROOTFS_DRIVE_ID, VOLUME_DRIVE_SLOT_PREFIX,
};

// ── Constants ────────────────────────────────────────────────────────────────

const VM_STATE_FILE_NAME: &str = "vm_state.bin";
const ROOTFS_DRIVE_PATH: &str = "rootfs.ext4";
const USER_ROOTFS_DRIVE_PATH: &str = "user-rootfs";
/// Guest userspace (e.g. systemd-udevd's `MACAddressPolicy=`) may change eth0's
/// MAC after boot; without a gratuitous ARP the tap0 neighbour entry goes stale.
const GUEST_ARP_NOTIFY_BOOT_ARG: &str = "sysctl.net.ipv4.conf.all.arp_notify=1";

/// Firecracker's `TokenBucket::size` is the number of tokens replenished every
/// `refill_time`, not a per-second rate. Pinning the refill period to 1000 ms
/// makes the configured `*_per_sec` values equal the sustained per-second rate.
const RATE_LIMIT_REFILL_TIME_MS: i64 = 1000;

/// [`SandboxExecutor`] over one envd connection, used by the capture probe.
///
/// `SandboxExecutor` futures are `!Send` (it is an `#[async_trait(?Send)]`
/// trait because a Firecracker sandbox holds `!Sync` tonic clients), while
/// `SandboxBackend`'s async methods must be `Send`. The probe therefore drives
/// this adapter on a dedicated current-thread runtime inside
/// `spawn_blocking`, the same shape a template build uses.
struct CaptureProbe {
    envd: EnvdInstance,
}

#[async_trait(?Send)]
impl SandboxExecutor for CaptureProbe {
    fn executor(&self) -> Result<Executor> {
        Ok(Executor::new(self.envd.clone()))
    }
}

fn bandwidth_bucket(
    cfg: &crate::cfg::DiskRateLimitConfig,
) -> Result<Option<Box<firecracker_client::models::TokenBucket>>> {
    if cfg.bandwidth_bytes_per_sec == 0 {
        return Ok(None);
    }
    let size = i64::try_from(cfg.bandwidth_bytes_per_sec)
        .context("disk bandwidth_bytes_per_sec exceeds Firecracker's i64 range")?;
    let mut bw = firecracker_client::models::TokenBucket::new(RATE_LIMIT_REFILL_TIME_MS, size);
    if cfg.bandwidth_burst_bytes > 0 {
        bw.one_time_burst = Some(
            i64::try_from(cfg.bandwidth_burst_bytes)
                .context("disk bandwidth_burst_bytes exceeds Firecracker's i64 range")?,
        );
    }
    Ok(Some(Box::new(bw)))
}

fn ops_bucket(
    cfg: &crate::cfg::DiskRateLimitConfig,
) -> Result<Option<Box<firecracker_client::models::TokenBucket>>> {
    if cfg.iops == 0 {
        return Ok(None);
    }
    let size = i64::try_from(cfg.iops).context("disk iops exceeds Firecracker's i64 range")?;
    let mut ops = firecracker_client::models::TokenBucket::new(RATE_LIMIT_REFILL_TIME_MS, size);
    if cfg.iops_burst > 0 {
        ops.one_time_burst = Some(
            i64::try_from(cfg.iops_burst)
                .context("disk iops_burst exceeds Firecracker's i64 range")?,
        );
    }
    Ok(Some(Box::new(ops)))
}

/// Build the limiter attached to the user rootfs drive at fresh boot (pre-boot
/// `PUT /drives`). Returns `None` when limiting is disabled or no dimension is
/// configured, in which case the drive is added with no limiter.
fn build_disk_rate_limiter(
    cfg: &crate::cfg::DiskRateLimitConfig,
) -> Result<Option<Box<firecracker_client::models::RateLimiter>>> {
    if !cfg.enabled {
        return Ok(None);
    }
    let bandwidth = bandwidth_bucket(cfg)?;
    let ops = ops_bucket(cfg)?;
    if bandwidth.is_none() && ops.is_none() {
        return Ok(None);
    }
    let mut rl = firecracker_client::models::RateLimiter::new();
    rl.bandwidth = bandwidth;
    rl.ops = ops;
    Ok(Some(Box::new(rl)))
}

/// A token bucket Firecracker interprets as "disable this dimension".
///
/// Firecracker's `PATCH /drives` maps an *absent* token bucket to
/// `BucketUpdate::None` (leave unchanged), so a snapshot-inherited limit cannot
/// be removed by omission. The explicit disable sentinel is a bucket with both
/// `size == 0` and `refill_time == 0`; a mixed bucket (e.g. `size == 0`,
/// `refill_time == 1`) is not the sentinel and can be rejected as an invalid
/// token bucket, failing the resume PATCH. Send both fields as zero.
fn disabled_bucket() -> Box<firecracker_client::models::TokenBucket> {
    Box::new(firecracker_client::models::TokenBucket::new(0, 0))
}

/// Build the limiter to PATCH on resume, reconciling a snapshot-inherited
/// limiter against the node's current config. BOTH buckets are always present:
/// a configured dimension uses its own bucket, an unset dimension is overwritten
/// with a disabled (`size == 0`) bucket so any inherited limit on that dimension
/// is cleared (an omitted bucket would instead be left unchanged; see
/// [`disabled_bucket`]).
fn reconcile_disk_rate_limiter(
    cfg: &crate::cfg::DiskRateLimitConfig,
) -> Result<Box<firecracker_client::models::RateLimiter>> {
    let (bandwidth, ops) = if cfg.enabled {
        (bandwidth_bucket(cfg)?, ops_bucket(cfg)?)
    } else {
        (None, None)
    };
    let mut rl = firecracker_client::models::RateLimiter::new();
    rl.bandwidth = Some(bandwidth.unwrap_or_else(disabled_bucket));
    rl.ops = Some(ops.unwrap_or_else(disabled_bucket));
    Ok(Box::new(rl))
}

pub(super) fn managed_snapshot_base() -> PathBuf {
    ConfigManager::global_config()
        .firecracker
        .work_dir
        .clone()
        .unwrap_or_else(|| std::env::temp_dir().join("aenv"))
        .join("managed-snapshots")
}

const VOLUME_DRIVE_PLACEHOLDER_SIZE: u64 = 4096;

fn volume_drive_slot_id(index: usize) -> String {
    format!("{VOLUME_DRIVE_SLOT_PREFIX}{index}")
}

// ── FirecrackerSandbox ───────────────────────────────────────────────────────

/// A Firecracker microVM-backed sandbox instance.
///
/// Internal state is managed via the high-level lifecycle methods.
/// Implements [`SandboxBackend`] for use by the Orchestrator.
pub struct FirecrackerSandbox {
    id: SandboxId,
    launch: LaunchMode,
    work_dir: TempDir,
    fc_instance: FirecrackerInstance,
    runtime_policy: FirecrackerRuntimePolicy,
    resources: SandboxResources,
    current_network_policy: Option<SandboxNetworkPolicy>,
    /// Current guest-usable memory policy. Initialized from the launch
    /// config (or the backend default) and updated via `set_memory_policy`;
    /// persisted into snapshots on pause.
    current_memory_policy: Option<SandboxMemoryPolicy>,
    /// Live balloon controller task handle. `None` while paused/stopped;
    /// spawned after `start()`, aborted (via `Drop`) before pause/snapshot.
    memory_controller: Option<MemoryController>,
    /// Live host-side usage meter for this sandbox's VMM process. `None`
    /// before start and after a terminal state.
    usage_meter: Option<SandboxUsageMeter>,
    /// Counters carried across a pause: present while paused/stopped so the
    /// sandbox keeps reporting its last reading and a resume continues the
    /// same cumulative totals.
    usage_checkpoint: Option<UsageMeterCheckpoint>,
    /// Whether this handle is a brand-new VM or the continuation of a paused
    /// one. Only matters when a meter starts without a checkpoint: a new VM
    /// starts at generation 1, while a paused continuation whose counters are
    /// missing must announce a new generation instead of pretending to be
    /// fresh.
    usage_origin: UsageOrigin,
    /// True while the sandbox should have a live meter (running). A running
    /// sandbox whose meter failed to attach reports no reading at all rather
    /// than serving its stale paused checkpoint as if it were current.
    usage_meter_expected: bool,
    /// Registry entry that lets a usage read sample through the meter's own
    /// lock without taking the sandbox lock (which pause/snapshot/fork hold
    /// for seconds).
    usage_source: Arc<UsageReadSource>,
    /// Removes [`Self::usage_source`] from the registry when the sandbox
    /// handle is dropped.
    _usage_source_registration: UsageSourceRegistration,
    /// Window source the metrics collector reads without this sandbox's lock.
    /// The sandbox owner swaps the attached meter/controller handles as they
    /// are (re)started; the registry keeps one clone.
    metrics_source: MetricsSource,
    /// Registry entry for `metrics_source`; dropped with the sandbox.
    metrics_registration: Option<MetricsSourceRegistration>,
    /// vCPUs the VM was last known to run with (from the launch config or a
    /// resumed machine's `/machine-config`).
    vcpu_count: u32,
    /// Guest memory in MiB the VM was last known to run with.
    mem_size_mib: u32,
    /// Current custom extension params. Initialized from the launch config and
    /// updated via `update_custom_extension_params`; persisted into snapshots
    /// on pause.
    current_custom_extension_params: Option<CustomExtensionParams>,
    envd_instance: Option<EnvdInstance>,
    frozen_volume_mounts: Vec<(PathBuf, String)>,
    /// Drives added to a committed snapshot at launch time are not represented
    /// in its guest mount namespace, and fresh read-only volumes must not be
    /// mounted by init. Mount only those drives after envd is ready;
    /// paused-state resumes must preserve the captured mount state.
    initial_guest_drive_mounts: Vec<(usize, ExtraDrive)>,
    /// Number of leading launch-time extra drives that the source snapshot
    /// already captured. The remaining launch-time drives are new: they get
    /// placeholders before load, a host path patch after load, and a guest
    /// mount once envd is ready. This count is the topology contract that
    /// keeps captured device slots and new child disks from colliding.
    captured_extra_drives: usize,
    current_rootfs_virtual_size: Option<u64>,
    live_snapshot_root: Option<Arc<PersistentSnapshotRootGuard>>,
    /// Whether this launch restores a snapshot (a clone) or continues a paused
    /// VM. Clone launches reseal the guest before it becomes reachable.
    reseal_mode: ResealMode,
    /// Token the restored guest's envd still holds from the source of the
    /// snapshot or fork. Readiness hands the guest over to this sandbox's
    /// token with it before `init`; `None` for fresh boots and launches whose
    /// source token is unknown.
    restored_guest_envd_token: Option<EnvdAccessToken>,
    /// Host-side vsock broker, present only while the sandbox has a vsock
    /// device and the operator enabled the feature. Bound before the VM starts
    /// or a snapshot loads; shut down (tasks aborted, sockets unlinked) on
    /// stop and drop.
    vsock: Option<VsockEndpoint>,
}

// ── SandboxBackend impl ──────────────────────────────────────────────────────

/// Firecracker-specific capture payload carried as [`CapturedSandboxSnapshot`]
/// artifacts: what startup-pack recording needs to re-boot from the capture
/// while the layers are still node-local, plus the lease keeping the capture
/// directory alive for the detached recording/upload continuation.
#[derive(Debug)]
pub struct FirecrackerCaptureArtifacts {
    snapshot_config: FirecrackerSnapshotConfig,
    snapshot_dir: PathBuf,
    snapshot_root: Arc<PersistentSnapshotRootGuard>,
}

#[derive(Clone, Debug)]
pub struct FirecrackerPausedState {
    snapshot_config: FirecrackerSnapshotConfig,
    /// Cumulative usage counters frozen at pause. Persisted beside the
    /// snapshot config so a resume continues the same meters instead of
    /// restarting them from zero, and so a pause/resume cycle can never erase
    /// usage a caller will be billed for.
    usage: Option<UsageMeterCheckpoint>,
}

impl FirecrackerPausedState {
    pub fn new(snapshot_config: FirecrackerSnapshotConfig) -> Self {
        Self {
            snapshot_config,
            usage: None,
        }
    }

    pub(crate) fn with_usage(
        snapshot_config: FirecrackerSnapshotConfig,
        usage: Option<UsageMeterCheckpoint>,
    ) -> Self {
        Self {
            snapshot_config,
            usage,
        }
    }

    pub fn decode(_artifact_root: PathBuf, state: serde_json::Value) -> Result<Self> {
        // The usage checkpoint rides as a sibling key; serde ignores unknown
        // fields when reading the snapshot config, so older records (and
        // records written by older builds) keep decoding. A record that is
        // present but unreadable is NOT silently the same as an absent one:
        // it starts the resumed meter in a new generation, and the operator
        // must be able to see why.
        let usage = match state.get("usageMeter").cloned() {
            Some(value) => match serde_json::from_value(value) {
                Ok(usage) => Some(usage),
                Err(error) => {
                    warn!(
                        %error,
                        "paused sandbox usage checkpoint is unreadable; the resumed meter will start a new generation"
                    );
                    None
                }
            },
            None => None,
        };
        let snapshot_config: FirecrackerSnapshotConfig =
            serde_json::from_value(state).context("deserialize Firecracker paused state")?;
        snapshot_config
            .validate_persisted()
            .context("validate Firecracker paused state artifacts")?;
        Ok(Self::with_usage(snapshot_config, usage))
    }

    pub fn snapshot_config(&self) -> &FirecrackerSnapshotConfig {
        &self.snapshot_config
    }

    /// Usage counters frozen when this sandbox was paused, if it was metered.
    pub(crate) fn usage(&self) -> Option<UsageMeterCheckpoint> {
        self.usage.clone()
    }
}

impl PausedSandboxState for FirecrackerPausedState {
    fn control_plane_port(&self) -> Option<u16> {
        let port = self.snapshot_config.common.control_plane_port;
        (port != 0).then_some(port)
    }

    fn available_volume_drive_slots(&self) -> usize {
        let common = &self.snapshot_config.common;
        let occupied = common
            .extra_drives
            .len()
            .saturating_sub(common.physical_extra_drive_count);
        common.volume_drive_slots.saturating_sub(occupied)
    }

    fn encode(&self) -> Result<serde_json::Value> {
        let mut value = serde_json::to_value(&self.snapshot_config)
            .context("serialize Firecracker paused state")?;
        if let Some(object) = value.as_object_mut() {
            if let Some(usage) = &self.usage {
                object.insert(
                    "usageMeter".to_string(),
                    serde_json::to_value(usage).context("serialize paused usage checkpoint")?,
                );
            }
        }
        Ok(value)
    }

    fn runtime_artifacts(&self) -> RuntimeArtifactSet {
        RuntimeArtifactSet::from_overlaybd_image_configs(rootfs_and_extra_drive_image_config_paths(
            &self.snapshot_config.common,
        ))
    }
}

impl FirecrackerCaptureArtifacts {
    pub(crate) fn new(
        snapshot_config: FirecrackerSnapshotConfig,
        snapshot_dir: PathBuf,
        snapshot_root: Arc<PersistentSnapshotRootGuard>,
    ) -> Self {
        Self {
            snapshot_config,
            snapshot_dir,
            snapshot_root,
        }
    }

    /// The snapshot config produced at capture time (identical memory/rootfs
    /// layout to what publish exports). Startup-pack recording re-boots from
    /// it while the layers are still node-local.
    pub fn snapshot_config(&self) -> &FirecrackerSnapshotConfig {
        &self.snapshot_config
    }

    /// Directory holding this capture's artifacts (vm_state.bin's parent).
    pub fn snapshot_dir(&self) -> &Path {
        &self.snapshot_dir
    }

    /// Clone of the lease keeping the capture directory alive. Moved into
    /// the detached startup-manifest recording/upload task, which can
    /// outlive the synchronous publish flow.
    pub(crate) fn snapshot_root_guard(&self) -> Arc<PersistentSnapshotRootGuard> {
        Arc::clone(&self.snapshot_root)
    }
}

fn snapshot_config_for_fork(
    source: &FirecrackerSnapshotConfig,
    child: &SandboxForkSpec,
) -> Result<(FirecrackerSnapshotConfig, usize)> {
    let mut snapshot = source.clone();
    // Drives already present in the captured VM state occupy the physical
    // prefix plus the first `captured_tail` reserved slots. New fork drives are
    // appended after them and patched into the remaining placeholders.
    let physical = snapshot.common.physical_extra_drive_count;
    let captured_tail = snapshot.common.extra_drives.len().saturating_sub(physical);
    if child.replace_drive_ids.is_empty() && child.extra_drives.is_empty() {
        return Ok((snapshot, captured_tail));
    }

    let mut replacement_ids = std::collections::HashSet::new();
    for (drive_id, replacement_id) in &child.replace_drive_ids {
        anyhow::ensure!(
            replacement_ids.insert(replacement_id.clone()),
            "duplicate fork replacement drive {replacement_id}"
        );
        let replacement = child
            .extra_drives
            .iter()
            .find(|drive| drive.drive_id() == replacement_id)
            .ok_or_else(|| anyhow::anyhow!("missing fork replacement drive {replacement_id}"))?;
        let index = snapshot
            .common
            .extra_drives
            .iter()
            .position(|drive| drive.drive_id() == drive_id)
            .ok_or_else(|| anyhow::anyhow!("fork source drive {drive_id} does not exist"))?;
        snapshot.common.extra_drives[index] = replacement.clone();
    }

    let mut appended = 0usize;
    for drive in &child.extra_drives {
        if replacement_ids.contains(drive.drive_id()) {
            continue;
        }
        anyhow::ensure!(
            !snapshot
                .common
                .extra_drives
                .iter()
                .any(|existing| existing.drive_id() == drive.drive_id()),
            "duplicate fork child drive {}",
            drive.drive_id()
        );
        // A fork cannot add a new virtio-block device to an already captured
        // Firecracker state. Only managed drives are supported as new fork
        // drives because they can be attached through a reserved placeholder
        // slot with a post-load path patch.
        anyhow::ensure!(
            drive.is_managed(),
            "fork cannot append drive '{}': only managed drives can occupy reserved slots",
            drive.drive_id()
        );
        snapshot.common.extra_drives.push(drive.clone());
        appended += 1;
    }
    anyhow::ensure!(
        captured_tail + appended <= snapshot.common.volume_drive_slots,
        "fork needs {} reserved drive slots but the snapshot has {}",
        captured_tail + appended,
        snapshot.common.volume_drive_slots
    );
    Ok((snapshot, captured_tail))
}

#[async_trait]
impl SandboxBackend for FirecrackerSandbox {
    fn envd(&self) -> Option<Arc<dyn crate::sandbox::EnvdApi>> {
        let envd = self.envd_instance.clone()?;
        Some(Arc::new(envd))
    }

    async fn start(&mut self) -> Result<()> {
        FirecrackerSandbox::start(self).await
    }

    async fn start_nowait(&mut self) -> Result<()> {
        FirecrackerSandbox::start_nowait(self).await
    }

    async fn wait_for_ready(&self) -> Result<()> {
        FirecrackerSandbox::wait_for_ready(self).await
    }

    /// Pauses the VM and returns the paused state wrapped as a [`PausedSandboxState`].
    async fn pause(
        &mut self,
        artifact_root: Option<&Path>,
    ) -> SandboxCaptureResult<Arc<dyn PausedSandboxState>> {
        let pause_started = Instant::now();
        let pause_result = match artifact_root {
            Some(artifact_root) => FirecrackerSandbox::pause_to_dir(self, artifact_root)
                .await
                .map(|(snapshot_config, _)| snapshot_config),
            None => FirecrackerSandbox::pause(self).await,
        };
        let pause_ms = pause_started.elapsed().as_millis() as u64;
        let snapshot_config = match pause_result {
            Ok(snapshot_config) => snapshot_config,
            Err(error) => {
                warn!(sandbox_id = %self.id, pause_ms, "sandbox pause failed");
                return self.recover_capture_failure("pause", error).await;
            }
        };
        info!(sandbox_id = %self.id, pause_ms, "sandbox paused");
        let usage = self.take_usage_checkpoint();
        Ok(Arc::new(FirecrackerPausedState::with_usage(
            snapshot_config,
            usage,
        )))
    }

    async fn probe_capture_runtime_versions(
        &mut self,
    ) -> Option<crate::snapshot::SnapshotRuntimeVersions> {
        let envd = self.envd_instance.clone()?;
        let vmm_binary = self.firecracker_binary_path().to_path_buf();
        let tools_drive_version = self.tools_drive_version().to_string();
        tokio::task::spawn_blocking(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .ok()?;
            runtime.block_on(async move {
                crate::sandbox::probe_runtime_versions(
                    &CaptureProbe { envd },
                    vmm_binary,
                    tools_drive_version,
                )
                .await
                .ok()
            })
        })
        .await
        .ok()
        .flatten()
    }

    async fn snapshot(&mut self) -> SandboxCaptureResult<CapturedSandboxSnapshot> {
        self.reject_managed_drive_snapshot()?;
        let live_snapshot_root = self
            .live_snapshot_root()
            .await
            .map_err(SandboxCaptureError::from)?;
        let snapshot_dir = live_snapshot_root.path().join(Uuid::now_v7().to_string());

        let (snapshot_config, manifest) = match self.pause_to_dir(&snapshot_dir).await {
            Ok(snapshot) => snapshot,
            Err(error) => {
                return self
                    .recover_capture_failure("snapshot capture", error)
                    .await
            }
        };
        self.resume_with_metering()
            .await
            .map_err(SandboxCaptureError::terminal)?;

        Ok(CapturedSandboxSnapshot::new(
            manifest,
            FirecrackerCaptureArtifacts::new(snapshot_config, snapshot_dir, live_snapshot_root),
        ))
    }

    async fn capture_to_dir(
        &mut self,
        at: &Path,
    ) -> SandboxCaptureResult<(
        SandboxSnapshotManifest,
        Option<Box<dyn std::any::Any + Send>>,
    )> {
        match self.pause_to_dir(at).await {
            Ok((snapshot_config, manifest)) => Ok((manifest, Some(Box::new(snapshot_config)))),
            Err(error) => self.recover_capture_failure("capture", error).await,
        }
    }

    async fn snapshot_volumes(&mut self) -> SandboxCaptureResult<()> {
        if !self.has_writable_persistent_volumes() {
            return Ok(());
        }

        let envd = self
            .envd_instance
            .clone()
            .context("cannot flush writable volumes because envd is not running")
            .map_err(SandboxCaptureError::recoverable)?;
        guest_volumes::sync_writable_volume_filesystems(envd)
            .await
            .map_err(SandboxCaptureError::recoverable)?;

        // The VM must stay paused while its drives are snapshotted. Freeze
        // the meter for the same window (after the pause succeeds) so paused
        // time is never added to `runningMs`.
        if let Err(error) = Self::flush_pause_and_freeze(
            std::future::ready(Ok(())),
            self.fc_instance.pause(),
            &mut self.usage_meter_expected,
            &mut self.usage_meter,
            &mut self.usage_checkpoint,
            &self.usage_source,
            &self.metrics_source,
        )
        .await
        {
            return self.recover_capture_failure("volume snapshot", error).await;
        }

        if let Err(error) = self.snapshot_persistent_volume_drives().await {
            return self.recover_capture_failure("volume snapshot", error).await;
        }

        self.resume_with_metering()
            .await
            .map_err(SandboxCaptureError::terminal)
    }

    async fn fork(
        &mut self,
        spec: &[SandboxForkSpec],
    ) -> SandboxCaptureResult<Vec<SandboxForkResult>> {
        self.reject_managed_drive_snapshot()?;
        let snapshot_config = match FirecrackerSandbox::pause(self).await {
            Ok(snapshot_config) => snapshot_config,
            Err(error) => return self.recover_capture_failure("fork snapshot", error).await,
        };

        self.resume_with_metering()
            .await
            .map_err(SandboxCaptureError::terminal)?;

        let children = spec
            .iter()
            .map(|child| {
                let physical_count = snapshot_config.common.physical_extra_drive_count;
                if child.replace_drive_ids.iter().any(|(drive_id, _)| {
                    snapshot_config
                        .common
                        .extra_drives
                        .iter()
                        .take(physical_count)
                        .any(|drive| drive.drive_id() == drive_id)
                }) {
                    return Err(anyhow::anyhow!(
                        "fork replacement drives must refer to launch-time volume drives"
                    ));
                }
                let (child_snapshot_config, captured_tail) =
                    snapshot_config_for_fork(&snapshot_config, child)?;
                let mut child_sandbox = Self::from_snapshot_config_with_override(
                    child_snapshot_config,
                    child.sandbox_id,
                    child.envd_access_token.clone(),
                )?;
                child_sandbox.captured_extra_drives = captured_tail;
                // New fork drives occupy placeholder slots and need a
                // guest-side mount once envd is ready; captured drives keep
                // their mount state from the source VM.
                let new_guest_mounts = {
                    let common = child_sandbox.launch.common();
                    let first_new_slot = common
                        .physical_extra_drive_count
                        .saturating_add(captured_tail);
                    common
                        .extra_drives
                        .iter()
                        .skip(first_new_slot)
                        .cloned()
                        .enumerate()
                        .map(|(index, drive)| (first_new_slot + index, drive))
                        .collect::<Vec<_>>()
                };
                child_sandbox.initial_guest_drive_mounts = new_guest_mounts;
                Ok::<_, anyhow::Error>((
                    child.sandbox_id,
                    Box::new(child_sandbox) as Box<dyn SandboxBackend>,
                ))
                .context("build forked sandbox")
            })
            .collect::<Vec<_>>();

        let start_results = futures::future::join_all(children.into_iter().map(|child| {
            async move {
                let (child_id, mut child) = child?;
                match child.start().await {
                    Ok(()) => Ok(child),
                    Err(err) => {
                        if let Err(stop_err) = child.stop().await {
                            warn!(error = ?stop_err, "failed to stop fork child after start failure");
                        }
                        // The failed child never becomes a stored sandbox, so
                        // its managed drive reservations are released here.
                        Self::release_fork_child_drives(child_id).await;
                        Err(err.context("start forked sandbox"))
                    }
                }
            }
        }))
        .await;
        Ok(start_results)
    }

    async fn resume(&mut self) -> Result<()> {
        // Resuming in place after a failed pause leaves a VM that the capture
        // path stopped metering; restart it with everything else.
        self.resume_with_metering().await
    }

    async fn stop(&mut self) -> Result<()> {
        FirecrackerSandbox::stop(self).await
    }

    async fn freeze_and_snapshot_volumes(&mut self) -> SandboxCaptureResult<()> {
        let started = std::time::Instant::now();
        let result = async {
            let mounts = self
                .launch
                .common()
                .extra_drives
                .iter()
                .filter(|drive| !drive.read_only() && drive.snapshot_output_dir().is_some())
                .map(|drive| drive.mount_path().to_path_buf())
                .collect::<Vec<_>>();
            for mount in mounts {
                // An RPC failure leaves the ioctl's outcome unknown, so the VM
                // cannot safely be returned to service in that case.
                // Record the mount before awaiting so cancellation leaves a
                // thaw obligation on the owned sandbox handle.
                self.frozen_volume_mounts
                    .push((mount.clone(), String::new()));
                let output = self
                    .set_volume_freeze(&mount, None)
                    .await
                    .map_err(SandboxCaptureError::terminal)?;
                if output.exit_code != 0 {
                    self.frozen_volume_mounts.pop();
                    anyhow::bail!(
                        "freeze volume {} failed: {}",
                        mount.display(),
                        output.stderr.trim()
                    );
                }
                self.frozen_volume_mounts.last_mut().unwrap().1 = output.stdout.trim().to_owned();
            }
            self.snapshot_persistent_volume_drives().await?;
            Ok::<(), anyhow::Error>(())
        }
        .await;
        if let Err(error) = result {
            let error = SandboxCaptureError::from(error);
            if !error.is_terminal() {
                self.thaw_volumes().await.map_err(|thaw_error| {
                    SandboxCaptureError::terminal(anyhow::anyhow!(
                        "volume capture failed: {error}; thaw failed: {thaw_error:#}"
                    ))
                })?;
            }
            return Err(error);
        }
        debug!(
            elapsed_ms = started.elapsed().as_millis(),
            "volume filesystems frozen and sealed"
        );
        Ok(())
    }

    async fn thaw_volumes(&mut self) -> Result<()> {
        while let Some((mount, device)) = self.frozen_volume_mounts.last().cloned() {
            let output = self.set_volume_freeze(&mount, Some(&device)).await?;
            anyhow::ensure!(
                output.exit_code == 0,
                "thaw volume {} failed: {}",
                mount.display(),
                output.stderr.trim()
            );
            self.frozen_volume_mounts.pop();
        }
        Ok(())
    }

    fn host_interaction_ip(&self) -> Option<std::net::Ipv4Addr> {
        FirecrackerSandbox::host_interaction_ip(self)
    }

    fn vsock_endpoint(&self) -> Option<VsockEndpoint> {
        self.vsock.clone()
    }

    fn runtime_info(&self) -> SandboxRuntimeInfo {
        SandboxRuntimeInfo {
            rootfs_virtual_size: self.current_rootfs_virtual_size,
            runtime_artifacts: RuntimeArtifactSet::from_overlaybd_image_configs(
                self.runtime_image_config_paths(),
            ),
        }
    }

    fn startup_artifacts(&self) -> RuntimeArtifactSet {
        let common = match &self.launch {
            LaunchMode::Fresh(config) => &config.common,
            LaunchMode::Resume(config) => &config.common,
        };
        RuntimeArtifactSet::from_overlaybd_image_configs(rootfs_and_extra_drive_image_config_paths(
            common,
        ))
    }

    async fn update_network_policy(&mut self, policy: Option<SandboxNetworkPolicy>) -> Result<()> {
        if let Some(slot) = self.resources.network_slot.as_mut() {
            slot.set_egress_policy(policy.as_ref())
                .context("configure sandbox network policy")?;
            self.current_network_policy = policy;
            Ok(())
        } else if policy.is_none() {
            self.current_network_policy = policy;
            Ok(())
        } else {
            bail!("sandbox has no active network slot")
        }
    }

    fn update_custom_extension_params(&mut self, params: Option<CustomExtensionParams>) {
        self.current_custom_extension_params = params;
    }

    async fn set_memory_policy(&mut self, policy: SandboxMemoryPolicy) -> Result<()> {
        if let SandboxMemoryPolicy::Manual { usable_mib } = policy {
            anyhow::ensure!(
                usable_mib >= 1 && usable_mib <= self.mem_size_mib,
                "usable_mib must be between 1 and the configured guest memory ({} MiB)",
                self.mem_size_mib
            );
        }
        if self.memory_controller.is_none() {
            anyhow::bail!("sandbox has no live memory device; start it first");
        }
        self.current_memory_policy = Some(policy);
        if let Some(controller) = &self.memory_controller {
            controller.set_policy(policy);
        }
        Ok(())
    }

    fn memory_status(&self) -> Option<SandboxMemoryStatus> {
        let policy = self.current_memory_policy?;
        let mode = self.memory_controller.as_ref()?.mode();
        self.memory_controller
            .as_ref()
            .map(|controller| controller.status(self.mem_size_mib, policy, mode))
    }

    fn host_pid(&self) -> Option<nix::unistd::Pid> {
        self.fc_instance.pid().ok()
    }

    fn usage_snapshot(&self) -> Option<SandboxUsage> {
        // A running sandbox whose meter could not attach must not answer from
        // its paused checkpoint: a frozen reading timestamped at the pause
        // looks stale to the consumer and hides the metering failure. Report
        // no reading instead, so the caller settles it as missing.
        if self.usage_meter.is_none() && self.usage_meter_expected {
            return None;
        }
        let snapshot = match (&self.usage_meter, &self.usage_checkpoint) {
            (Some(meter), _) => meter.snapshot(),
            (None, Some(checkpoint)) => {
                let meter = UsageMeter::restore_from_checkpoint(
                    checkpoint,
                    SandboxUsageMeter::configured_interval(),
                )
                .ok()?;
                meter.snapshot(Instant::now())
            }
            (None, None) => return None,
        };
        Some(usage_from_snapshot(
            self.id,
            self.vcpu_count,
            self.mem_size_mib,
            snapshot,
            self.memory_status(),
        ))
    }

    /// Fallback for the detail route when no usage meter is attached
    /// (metering disabled, or an attach that failed). The registered usage
    /// source answers first whenever it has a live meter; this path exists
    /// so a build with metering off still reports the real VMM footprint.
    fn vmm_memory_stats(&self) -> Option<crate::sandbox::SandboxVmmMemory> {
        self.fc_instance
            .vmm_rss_bytes()
            .map(|rss| crate::sandbox::SandboxVmmMemory {
                vmm_rss_bytes: rss,
                guest_memory_bytes: u64::from(self.mem_size_mib) * 1024 * 1024,
            })
    }
}

// ── SandboxExecutor impl ──────────────────────────────────────────────────────

#[async_trait(?Send)]
impl SandboxExecutor for FirecrackerSandbox {
    fn executor(&self) -> Result<Executor> {
        let envd = self
            .envd_instance
            .as_ref()
            .context("Sandbox is not running")?;
        Ok(Executor::new(envd.clone()))
    }
}

// ── FirecrackerSandbox public API ────────────────────────────────────────────

impl FirecrackerSandbox {
    /// Refuse snapshot/fork while a managed drive is attached.
    ///
    /// Firecracker serializes every attached virtio-block slot into
    /// `vm_state.bin`, and its backing path cannot be removed from that state
    /// after boot. Excluding the disk from the manifest while leaving the slot
    /// in the VM state would restore a guest with an unreachable mounted
    /// filesystem, so the only safe behavior is an explicit refusal. Pause is
    /// still supported: its reservation is retained and its device path is
    /// stable, so the same sandbox resumes with the same disk.
    fn reject_managed_drive_snapshot(&self) -> SandboxCaptureResult<()> {
        if !self.has_managed_drives() {
            return Ok(());
        }
        let drive_ids = self.managed_drive_ids().join(", ");
        Err(SandboxCaptureError::refused(anyhow::anyhow!(
            "cannot snapshot or fork a sandbox with managed drives attached ({drive_ids}): \
             managed drives are never captured and Firecracker's captured device slots \
             cannot be rewritten safely; delete this sandbox or start the snapshot/fork \
             without managed drives"
        )))
    }

    /// Managed-drive resource ids attached to this sandbox, in launch order.
    fn managed_drive_ids(&self) -> Vec<String> {
        self.launch
            .common()
            .extra_drives
            .iter()
            .filter_map(|drive| drive.managed_drive_id().map(str::to_owned))
            .collect()
    }

    fn has_managed_drives(&self) -> bool {
        self.launch
            .common()
            .extra_drives
            .iter()
            .any(ExtraDrive::is_managed)
    }

    /// Mark every reserved managed drive as attached after the VM is running.
    ///
    /// Idempotent for an already-attached reservation, so pause/resume can
    /// call it without releasing the lease.
    async fn activate_managed_drives(&self) -> Result<()> {
        let drive_ids = self.managed_drive_ids();
        if drive_ids.is_empty() {
            return Ok(());
        }
        let manager = DriveManager::global()
            .map_err(|error| anyhow::anyhow!("managed drives are unavailable: {error}"))?;
        let sandbox_id = self.id.to_string();
        for drive_id in drive_ids {
            manager
                .activate(&drive_id, &sandbox_id)
                .await
                .map_err(|error| anyhow::anyhow!("activate managed drive '{drive_id}': {error}"))?;
        }
        Ok(())
    }

    /// Release reservations for a fork child that never became a sandbox.
    async fn release_fork_child_drives(child_id: SandboxId) {
        let owner = child_id.to_string();
        match DriveManager::global() {
            Ok(manager) => {
                if let Err(error) = manager.release(&owner).await {
                    warn!(%child_id, error = %error, "failed to release failed fork child drives");
                }
            }
            Err(error) => debug!(
                %child_id,
                error = %error,
                "managed drives unavailable while releasing failed fork child"
            ),
        }
    }

    /// Release every managed-drive reservation owned by this sandbox.
    ///
    /// Used on fresh-start failure and on every terminal path. Release is
    /// idempotent, so orchestrator-level terminal cleanup can call it too.
    async fn release_managed_drive_reservations(&self) {
        if !self.has_managed_drives() {
            return;
        }
        let sandbox_id = self.id.to_string();
        match DriveManager::global() {
            Ok(manager) => match manager.release(&sandbox_id).await {
                Ok(released) if !released.is_empty() => {
                    debug!(
                        released = released.len(),
                        "released managed drive reservations"
                    );
                }
                Ok(_) => {}
                Err(error) => warn!(
                    error = %error,
                    "failed to release managed drive reservations"
                ),
            },
            Err(error) => debug!(
                error = %error,
                "managed drives unavailable while releasing reservations"
            ),
        }
    }

    /// Identity of this sandbox, including for capture provenance.
    pub fn sandbox_id(&self) -> SandboxId {
        self.id
    }

    async fn recover_capture_failure<T>(
        &mut self,
        operation: &'static str,
        error: anyhow::Error,
    ) -> SandboxCaptureResult<T> {
        let capture_error = SandboxCaptureError::from(error);
        if capture_error.is_terminal() {
            return Err(capture_error);
        }
        if let Err(resume_error) = self.resume_with_metering().await {
            return Err(SandboxCaptureError::terminal(anyhow::anyhow!(
                "{operation} failed and sandbox could not be resumed: {capture_error}; resume error: {resume_error:#}"
            )));
        }
        Err(capture_error)
    }

    fn snapshot_rootfs_virtual_size(&self) -> Result<u64> {
        self.current_rootfs_virtual_size.context(
            "rootfs virtual size cache missing; sandbox must record the user image block-device size before snapshot; ensure start() was called before pause() or snapshot",
        )
    }

    /// Create a sandbox handle for a fresh boot.
    ///
    /// This does not start Firecracker; it only prepares the object and its
    /// per-instance work directory.
    pub fn new(config: FirecrackerSandboxConfig) -> Result<Self> {
        Self::new_with_id(config, SandboxId::new())
    }

    pub(crate) fn new_with_id(mut config: FirecrackerSandboxConfig, id: SandboxId) -> Result<Self> {
        let (mut physical_drives, mut volume_drives): (Vec<_>, Vec<_>) =
            std::mem::take(&mut config.common.extra_drives)
                .into_iter()
                .partition(|drive| !drive.uses_reserved_slot());
        // Committed slot drives must take the first slots, before volumes.
        volume_drives.sort_by_key(ExtraDrive::is_volume);
        config.common.physical_extra_drive_count = physical_drives.len();
        config.common.volume_drive_slots = ConfigManager::global_config()
            .volume
            .max_volume_count
            .min(MAX_EXTRA_DRIVES.saturating_sub(config.common.physical_extra_drive_count));
        anyhow::ensure!(
            volume_drives.len() <= config.common.volume_drive_slots,
            "fresh sandbox has {} volumes but only {} reserved volume slots",
            volume_drives.len(),
            config.common.volume_drive_slots
        );
        physical_drives.extend(volume_drives);
        config.common.extra_drives = physical_drives;
        let initial_guest_drive_mounts = config
            .common
            .extra_drives
            .iter()
            .cloned()
            .enumerate()
            .filter(|(_, drive)| mounts_after_boot(drive))
            .collect();
        debug!(
            firecracker_binary = %config.common.firecracker_binary.display(),
            kernel_image = %config.kernel_image.display(),
            tools_drive_version = %config.common.tools_drive_version,
            "creating fresh firecracker sandbox"
        );
        let mut sandbox = Self::build(id, LaunchMode::Fresh(config))?;
        sandbox.initial_guest_drive_mounts = initial_guest_drive_mounts;
        Ok(sandbox)
    }

    /// Create a sandbox handle that resumes from the provided snapshot config.
    ///
    /// This only prepares the sandbox object and its per-instance workspace.
    /// Call [`FirecrackerSandbox::start`] or [`FirecrackerSandbox::start_nowait`] to boot it.
    #[tracing::instrument(skip(snapshot))]
    pub fn from_snapshot_config(snapshot: &FirecrackerSnapshotConfig) -> Result<Self> {
        let mut launch_config = SandboxLaunchConfig::new(SandboxId::new(), String::new());
        launch_config.envd_access_token = snapshot.common.envd_access_token.clone();
        Self::from_paused_state(snapshot.clone(), &launch_config)
    }

    /// The dedicated pack-recording memory device's id, when this sandbox was
    /// started with `pack_recording = true`.
    pub(crate) fn dedicated_mem_device_id(&self) -> Option<u32> {
        self.resources
            .mem_dedicated_device
            .as_ref()
            .map(|device| device.dev_id())
    }

    /// Create a sandbox handle that resumes from paused state plus launch-time
    /// additions such as volume drives requested for this resume.
    ///
    /// This only prepares the sandbox object and its per-instance workspace.
    /// Call [`FirecrackerSandbox::start`] or [`FirecrackerSandbox::start_nowait`] to boot it.
    pub(crate) fn from_paused_state(
        mut snapshot: FirecrackerSnapshotConfig,
        launch_config: &SandboxLaunchConfig,
    ) -> Result<Self> {
        if snapshot.common.volume_drive_slots == 0 {
            // Legacy snapshots contain every configured extra drive directly.
            snapshot.common.physical_extra_drive_count = snapshot.common.extra_drives.len();
        }
        anyhow::ensure!(
            snapshot.common.physical_extra_drive_count <= snapshot.common.extra_drives.len(),
            "snapshot records {} physical extra drives but only {} logical drives",
            snapshot.common.physical_extra_drive_count,
            snapshot.common.extra_drives.len()
        );
        // Volume drives captured in the paused state keep their reserved slots;
        // drives supplied for this resume use the free slots that follow them.
        let captured_volume_drives =
            snapshot.common.extra_drives.len() - snapshot.common.physical_extra_drive_count;
        let launch_drive_count = launch_config.extra_drives.len();
        anyhow::ensure!(
            captured_volume_drives + launch_drive_count <= snapshot.common.volume_drive_slots,
            "snapshot has {} captured and {} launch-time volume drives but only {} reserved drive slots",
            captured_volume_drives,
            launch_drive_count,
            snapshot.common.volume_drive_slots
        );
        // Drives below `captured_extra_drives` already hold reserved slots in
        // the paused state (they are bound before `snapshot/load`); the rest
        // need a placeholder, a post-load patch, and a guest-side mount.
        let captured_extra_drives = captured_volume_drives + launch_config.captured_extra_drives;
        let initial_guest_drive_mounts = {
            let first_slot_index = snapshot
                .common
                .physical_extra_drive_count
                .saturating_add(captured_extra_drives);
            launch_config
                .extra_drives
                .iter()
                .skip(launch_config.captured_extra_drives)
                .cloned()
                .enumerate()
                .map(|(index, drive)| (first_slot_index + index, drive))
                .collect::<Vec<_>>()
        };
        // Runtime identity and auth override their values in the source snapshot.
        snapshot.common.envd_access_token = launch_config.envd_access_token.clone();
        snapshot
            .common
            .extra_drives
            .extend(launch_config.extra_drives.clone());
        let FirecrackerCommonConfig {
            mmds_metadata,
            envd_access_token,
            ..
        } = &mut snapshot.common;
        let metadata = mmds_metadata
            .get_or_insert_with(|| MmdsMetadata::new(launch_config.sandbox_id, "unknown"));
        metadata.sandbox_id = launch_config.sandbox_id.to_string();
        metadata.set_access_token(envd_access_token.as_ref());

        debug!(
            vm_state_path = %snapshot.vm_state_path.display(),
            mem_image_config_path = %snapshot.mem_overlaybd_config.image_config_path.display(),
            rootfs_path = ?snapshot.common.rootfs_image_config.as_ref().map(|rootfs| &rootfs.image_config_path),
            tools_drive_version = %snapshot.common.tools_drive_version,
            launch_volume_drives = launch_drive_count,
            "creating firecracker sandbox from paused state"
        );
        let mut sandbox = Self::build(launch_config.sandbox_id, LaunchMode::Resume(snapshot))?;
        // Drives captured in the paused state already occupy their reserved
        // slots; resume-time drives with a captured prefix are bound before
        // snapshot load, and the rest are mounted guest-side once envd is ready.
        sandbox.captured_extra_drives = captured_extra_drives;
        sandbox.initial_guest_drive_mounts = initial_guest_drive_mounts;
        Ok(sandbox)
    }

    /// Create a sandbox handle that resumes from a paused snapshot config.
    ///
    /// Compatibility wrapper for callers that only override identity and auth;
    /// resume-time drives go through [`FirecrackerSandbox::from_paused_state`].
    pub(crate) fn from_snapshot_config_with_override(
        snapshot: FirecrackerSnapshotConfig,
        id: SandboxId,
        envd_access_token: Option<EnvdAccessToken>,
    ) -> Result<Self> {
        // The source VM's runtime token is still in this config; the restored
        // guest holds it until readiness installs the override.
        let restored_guest_envd_token = snapshot.common.envd_access_token.clone();
        let mut launch_config = SandboxLaunchConfig::new(id, "unknown".to_string());
        launch_config.envd_access_token = envd_access_token;
        let mut sandbox = Self::from_paused_state(snapshot, &launch_config)?;
        sandbox.restored_guest_envd_token = restored_guest_envd_token;
        Ok(sandbox)
    }

    /// Create a sandbox handle that boots from a resolved runnable committed snapshot.
    ///
    /// This only prepares the sandbox object and its per-instance workspace.
    /// Call [`FirecrackerSandbox::start`] or [`FirecrackerSandbox::start_nowait`] to boot it.
    pub fn from_snapshot(
        snapshot: &RunnableSnapshot,
        launch_config: &SandboxLaunchConfig,
    ) -> Result<Self> {
        let snapshot_config = Self::snapshot_config_for_launch(snapshot, launch_config)?;
        let initial_guest_drive_mounts =
            Self::initial_guest_drive_mounts_for_snapshot_launch(&snapshot_config, launch_config);
        let mut sandbox = Self::build(
            launch_config.sandbox_id,
            LaunchMode::Resume(snapshot_config),
        )?;
        sandbox.initial_guest_drive_mounts = initial_guest_drive_mounts;
        sandbox.restored_guest_envd_token = launch_config.source_envd_access_token.clone();
        let captured_limit = {
            let common = sandbox.launch.common();
            common
                .extra_drives
                .len()
                .saturating_sub(common.physical_extra_drive_count)
        };
        sandbox.captured_extra_drives = launch_config.captured_extra_drives.min(captured_limit);
        Ok(sandbox)
    }

    /// Mark this handle as continuing the same VM (paused-state resume) so the
    /// readiness gate does not reseal it.
    ///
    /// This is also the meter-continuation marker: a resume continues the
    /// paused sandbox's counters, and a resume whose record carries none must
    /// report a new generation rather than a fresh generation 1. Every other
    /// launch (template create, fork child) is a brand-new VM and starts at
    /// generation 1.
    pub(crate) fn without_clone_reseal(mut self) -> Self {
        self.reseal_mode = ResealMode::Skip;
        self.usage_origin = UsageOrigin::PausedContinuation;
        self
    }

    /// Test-only accessor: the factory tests assert the mode the production
    /// constructor/factory path produced.
    #[cfg(test)]
    pub(crate) fn reseal_mode(&self) -> ResealMode {
        self.reseal_mode
    }

    fn initial_guest_drive_mounts_for_snapshot_launch(
        snapshot_config: &FirecrackerSnapshotConfig,
        launch_config: &SandboxLaunchConfig,
    ) -> Vec<(usize, ExtraDrive)> {
        let committed_slot_drives = snapshot_config
            .common
            .extra_drives
            .len()
            .saturating_sub(launch_config.extra_drives.len());
        let first_slot_index = snapshot_config
            .common
            .physical_extra_drive_count
            .saturating_add(committed_slot_drives)
            .saturating_add(launch_config.captured_extra_drives);
        launch_config
            .extra_drives
            .iter()
            .skip(launch_config.captured_extra_drives)
            .cloned()
            .enumerate()
            .map(|(index, drive)| (first_slot_index + index, drive))
            .collect()
    }

    fn snapshot_config_for_launch(
        snapshot: &RunnableSnapshot,
        launch_config: &SandboxLaunchConfig,
    ) -> Result<FirecrackerSnapshotConfig> {
        let mut snapshot_config = FirecrackerSnapshotConfig::from_runnable_snapshot(snapshot)?;
        let free_slots = snapshot.manifest().free_drive_slots();
        anyhow::ensure!(
            launch_config.captured_extra_drives <= launch_config.extra_drives.len(),
            "captured launch drive count exceeds configured drives"
        );
        anyhow::ensure!(
            launch_config.extra_drives.len() <= free_slots,
            "snapshot supports at most {} launch-time drives, requested {}",
            free_slots,
            launch_config.extra_drives.len()
        );
        anyhow::ensure!(
            launch_config
                .extra_drives
                .iter()
                .all(ExtraDrive::uses_reserved_slot)
                && launch_config
                    .extra_drives
                    .is_sorted_by_key(ExtraDrive::is_volume),
            "launch-time drives must use reserved slots, with attached drives before volumes"
        );
        snapshot_config
            .common
            .extra_drives
            .extend(launch_config.extra_drives.clone());
        snapshot_config.common.mmds_metadata = Some(
            MmdsMetadata::new(launch_config.sandbox_id, launch_config.snapshot_id.clone())
                .with_access_token(launch_config.envd_access_token.as_ref())
                .with_extra(launch_config.extra_mmds.clone()),
        );
        snapshot_config.common.envd_access_token = launch_config.envd_access_token.clone();
        snapshot_config.common.network_policy = launch_config.network.clone();

        // Launch-provided custom config overrides the value persisted in the
        // source snapshot; otherwise inherit the snapshot's.
        snapshot_config.common.custom_extension_params = launch_config
            .custom_extension_params
            .clone()
            .or_else(|| snapshot.committed().custom_extension_params.clone());

        if let Some(launch_env_vars) = &launch_config.env_vars {
            snapshot_config
                .common
                .env_vars
                .get_or_insert_default()
                .extend(launch_env_vars.clone());
        }

        Ok(snapshot_config)
    }

    /// Start the sandbox by launching Firecracker and waiting for readiness.
    ///
    /// This waits for the Firecracker API socket and the in-guest envd daemon.
    #[tracing::instrument(skip(self))]
    pub async fn start(&mut self) -> Result<()> {
        debug!("starting firecracker sandbox");
        self.start_nowait().await?;
        self.wait_for_ready().await
    }

    /// Start the sandbox WITHOUT waiting for envd's readiness.
    ///
    /// This only waits for the Firecracker API socket to be available and
    /// returns immediately after VM start command is issued.
    pub(crate) async fn start_nowait(&mut self) -> Result<()> {
        let restoring = matches!(&self.launch, LaunchMode::Resume(_));
        let common = match &mut self.launch {
            LaunchMode::Fresh(config) => &mut config.common,
            LaunchMode::Resume(config) => &mut config.common,
        };
        let (binary, identity) = super::runtime::resolve(
            ConfigManager::global_config(),
            common.firecracker_runtime.as_ref(),
            restoring,
        )?;
        // The serialized legacy path is deliberately ignored.
        common.firecracker_binary = binary;
        common.firecracker_runtime = Some(identity);
        self.prepare_tools_drive().await?;
        self.launch.validate()?;
        trace!("launch config validated");
        let result = match &self.launch {
            LaunchMode::Fresh(config) => {
                let result = self.start_fresh(config.clone()).await;
                if result.is_err() {
                    // A fresh launch that never became usable is terminal for
                    // this sandbox; reservations must not leak. A paused-state
                    // resume deliberately keeps its reservations.
                    self.release_managed_drive_reservations().await;
                }
                result
            }
            // A failed resume keeps every reservation: paused-state resumes
            // must retain them, and a failed create-from-snapshot is released
            // by the orchestrator only after it has stopped the backend.
            LaunchMode::Resume(config) => self.start_resume(config.clone()).await,
        };
        result?;
        // A resumed VM's shape lives in the snapshot state, not in this
        // config; read it back once so status and usage report real numbers.
        self.refresh_vm_shape().await;
        self.spawn_memory_controller();
        self.start_usage_meter();
        if self.metrics_registration.is_none() {
            self.metrics_registration = Some(crate::sandbox::register_metrics_source(
                self.id,
                self.metrics_source.clone(),
            ));
        }
        Ok(())
    }

    /// Read the running VM's vCPU/memory shape back from Firecracker.
    ///
    /// Best effort: a failure only leaves the launch-time values in place.
    async fn refresh_vm_shape(&mut self) {
        match self.fc_instance.machine_config().await {
            Ok(machine) => {
                if machine.vcpu_count > 0 {
                    self.vcpu_count = machine.vcpu_count as u32;
                }
                if machine.mem_size_mib > 0 {
                    self.mem_size_mib = machine.mem_size_mib as u32;
                }
            }
            Err(error) => {
                debug!(sandbox_id = %self.id, %error, "could not read the machine configuration");
            }
        }
        self.usage_source
            .set_shape(self.vcpu_count, self.mem_size_mib);
        self.metrics_source.set_shape(
            i32::try_from(self.vcpu_count).unwrap_or(i32::MAX),
            i64::from(self.mem_size_mib) * 1024 * 1024,
        );
    }

    /// Spawn the balloon controller for a just-started VM.
    ///
    /// The controller is spawned even when disabled so `Manual` policy
    /// changes still work and `memory_status` has real state; with
    /// `enabled = false` it stays in `observe` semantics and never patches
    /// the balloon.
    fn spawn_memory_controller(&mut self) {
        // One controller per sandbox: a resume after a capture that never
        // dropped it must not spawn a second one.
        if self.memory_controller.is_some() {
            return;
        }
        let autoscaling = self.launch.common().memory_autoscaling.clone();
        let effective_policy = self.current_memory_policy.unwrap_or_else(|| {
            if autoscaling.enabled {
                SandboxMemoryPolicy::Auto
            } else {
                SandboxMemoryPolicy::Manual {
                    usable_mib: self.mem_size_mib.max(1),
                }
            }
        });
        self.current_memory_policy = Some(effective_policy);
        // A disabled controller stays in observe mode: it tracks state and
        // reports what it would do, but never PATCHes the balloon.
        let mode = if autoscaling.enabled {
            autoscaling.mode
        } else {
            MemoryControllerMode::Observe
        };
        let controller = MemoryController::spawn(
            self.id,
            self.fc_instance.balloon_client(),
            self.mem_size_mib,
            effective_policy,
            autoscaling,
            mode,
            false,
        );
        self.usage_source
            .set_memory(Some(controller.status_handle(self.mem_size_mib)));
        self.metrics_source
            .set_guest_memory(Some(controller.guest_memory_source()));
        self.memory_controller = Some(controller);
    }

    /// Start (or resume) the host-side usage meter for this VM.
    fn start_usage_meter(&mut self) {
        // This sandbox should have a live meter from here on. If it cannot
        // attach, `usage_snapshot` reports no reading rather than serving a
        // paused checkpoint for a running sandbox.
        self.usage_meter_expected = true;
        // Already sampling: a capture that never detached the meter (a volume
        // snapshot that failed before pausing the VM) must not start a second
        // sampler from a fresh baseline.
        if self.usage_meter.is_some() {
            return;
        }
        let metering = ConfigManager::global_config().usage_metering.clone();
        if !metering.enabled {
            return;
        }
        let Some(pid) = self.host_pid() else {
            return;
        };
        let interval = SandboxUsageMeter::configured_interval();
        // Borrow the checkpoint: if the meter cannot start (the process is
        // already gone, or /proc is unreadable) the counters must survive for
        // the next attempt instead of being discarded and silently restarted
        // from zero.
        //
        // The origin decides only the no-checkpoint case. A checkpoint, when
        // present, is always this sandbox's own frozen counters (a capture
        // resumed in place), so it is always continued:
        // - new VM (template create, fork child): generation 1;
        // - paused continuation with no saved counters: announce the loss in
        //   a new generation a consumer cannot confuse with a fresh meter.
        let start = match &self.usage_checkpoint {
            Some(checkpoint) => MeterStart::Checkpoint(checkpoint),
            None => match self.usage_origin {
                UsageOrigin::NewVm => MeterStart::Fresh,
                UsageOrigin::PausedContinuation => MeterStart::LostCounters,
            },
        };
        match SandboxUsageMeter::spawn(self.id, pid, interval, start) {
            Some(meter) => {
                debug!(sandbox_id = %self.id, interval_ms = interval.as_millis() as u64, "usage meter started");
                self.usage_checkpoint = None;
                let handle = meter.host_handle();
                self.usage_source.set_meter(Some(handle.clone()));
                let host: std::sync::Arc<dyn crate::sandbox::HostMetricSource> =
                    std::sync::Arc::new(handle);
                self.metrics_source.set_host(Some(host));
                self.usage_meter = Some(meter);
            }
            None => {
                self.usage_source.set_meter(None);
                warn!(sandbox_id = %self.id, "usage meter unavailable: /proc read failed");
            }
        }
        self.metrics_source.set_host(None);
    }

    fn finalize_usage_for_terminate(&mut self) {
        self.usage_meter_expected = false;
        if let Some(mut meter) = self.usage_meter.take() {
            self.usage_checkpoint = Some(meter.finalize_for_terminate());
        }
        self.usage_source.set_meter(None);
        self.metrics_source.set_host(None);
    }

    fn freeze_meter_after_pause(
        usage_meter_expected: &mut bool,
        usage_meter: &mut Option<SandboxUsageMeter>,
        usage_checkpoint: &mut Option<UsageMeterCheckpoint>,
        usage_source: &UsageReadSource,
        metrics_source: &MetricsSource,
    ) {
        *usage_meter_expected = false;
        if let Some(mut meter) = usage_meter.take() {
            *usage_checkpoint = Some(meter.finalize_for_pause());
        }
        usage_source.set_meter(None);
        metrics_source.set_host(None);
    }

    /// Run the capture pause in the billing-safe order: flush guest data while
    /// the VM still runs and is metered, pause the VM, and only then freeze
    /// the meter.
    ///
    /// Freezing before the pause leaves the flush window (up to ~30 s of
    /// volume sync) unbilled; freezing after it keeps every moment the guest
    /// could run billable. If the flush or pause fails, nothing has been
    /// frozen and the meter keeps running for the recovered sandbox.
    async fn flush_pause_and_freeze<F, P>(
        flush: F,
        pause: P,
        usage_meter_expected: &mut bool,
        usage_meter: &mut Option<SandboxUsageMeter>,
        usage_checkpoint: &mut Option<UsageMeterCheckpoint>,
        usage_source: &UsageReadSource,
        metrics_source: &MetricsSource,
    ) -> Result<()>
    where
        F: std::future::Future<Output = Result<()>>,
        P: std::future::Future<Output = Result<()>>,
    {
        flush.await?;
        pause.await?;
        Self::freeze_meter_after_pause(
            usage_meter_expected,
            usage_meter,
            usage_checkpoint,
            usage_source,
            metrics_source,
        );
        Ok(())
    }

    /// Drop the balloon controller. No PATCH may race a pause or snapshot,
    /// and neither registry handle may outlive the live controller.
    fn stop_memory_controller(&mut self) {
        self.memory_controller = None;
        self.usage_source.set_memory(None);
        self.metrics_source.set_guest_memory(None);
    }

    /// Hand the pause-time checkpoint to the paused-state record that is
    /// persisted with the sandbox, and stop reporting from a live meter.
    fn take_usage_checkpoint(&mut self) -> Option<UsageMeterCheckpoint> {
        // Clone, not take: the paused state must carry the counters for a
        // later resume, AND the sandbox must keep answering `usage_snapshot`
        // with its frozen reading while it is paused. Taking would make a
        // paused sandbox look unmetered.
        self.usage_checkpoint.clone()
    }

    /// Restore the counters persisted with a paused sandbox.
    pub(crate) fn restore_usage_checkpoint(&mut self, checkpoint: Option<UsageMeterCheckpoint>) {
        self.usage_checkpoint = checkpoint;
    }

    async fn prepare_tools_drive(&mut self) -> Result<()> {
        if self.resources.tools_ublk_device.is_some() {
            return Ok(());
        }
        let config = ConfigManager::global_config();
        if let Some(image_config) =
            crate::sandbox::resolve_tools_image(config, &self.launch.common().tools_drive_version)
                .await?
        {
            self.resources.tools_ublk_device = Some(
                UblkDeviceManager::global()
                    .get_or_create_shared_tools(&UblkCreateSpec::Overlaybd {
                        image_config,
                        global_config: config.ublk.overlaybd.global_config_path.clone(),
                    })
                    .await?,
            );
        }
        Ok(())
    }

    /// Wait for the sandbox to be fully ready.
    ///
    /// This should be called after `start_nowait()` if you want to interact with the sandbox.
    ///
    /// For a restored snapshot this is also the clone gate: the guest is
    /// resealed here, and the caller cannot observe the sandbox as `Running`
    /// until this returns (the orchestrator keeps it in `Creating`/`Resuming`
    /// and publishes no proxy route), so no aenv-mediated API, exec, file or
    /// proxy request reaches an unresealed clone. Direct network reachability
    /// is a separate property: envd listens on the guest's interaction address
    /// and the guest's own services keep listening from the snapshot, so
    /// whether they are reachable depends on the sandbox's network policy.
    /// A reseal failure fails the readiness call, and the launch rolls back.
    ///
    /// Ordering: the reseal runs AFTER `init`, not before it. A restored envd
    /// still holds the SOURCE sandbox's access token until `init` installs this
    /// clone's token, so an upload before `init` is rejected with 401 for any
    /// source that had a token (secure v2 sandboxes and their snapshots/forks).
    /// `init` does not expose the guest to traffic; it only sets env, workdir,
    /// user and the token.
    ///
    /// A launch that has a vsock broker also probes the guest relay's envd path
    /// after the handshake, before the initial drive mounts: a tools drive
    /// without the relay would otherwise publish a route that answers 502 for
    /// every request while TCP readiness passed. The failure names the tools
    /// drive version, and the caller's rollback tears the sandbox down.
    #[tracing::instrument(skip(self))]
    pub(crate) async fn wait_for_ready(&self) -> Result<()> {
        let Some(envd_instance) = self.envd_instance.as_ref() else {
            return Err(anyhow::anyhow!("envd instance not initialized"));
        };
        let envd_ready_started = Instant::now();
        crate::operation::staged(
            "wait_guest_agent",
            envd_instance.wait_for_ready(
                self.runtime_policy.envd_timeout,
                self.runtime_policy.envd_poll_interval,
            ),
        )
        .await?;
        let envd_ready = envd_ready_started.elapsed();
        if let Some(tools) = &self.resources.tools_ublk_device {
            let _ = UblkDeviceManager::global()
                .notify_sandbox_ready(tools.image_config_path())
                .await;
        }
        if let Some(device_key) = &self.resources.mem_snapshot_image_config_path {
            // envd is up: release held background downloads for this memory
            // device. Best-effort — downloads would also start after the
            // fallback timeout.
            UblkDeviceManager::global()
                .notify_sandbox_ready(device_key)
                .await;
        }
        if let Some(device_key) = &self.resources.rootfs_image_config_path {
            // Same release for the rootfs image's background download.
            UblkDeviceManager::global()
                .notify_sandbox_ready(device_key)
                .await;
        }
        // `init` then the clone reseal, in that order, through one function so
        // the ordering cannot drift. A hung envd must not pin launch forever:
        // readiness holds the drive-owner reconcile lock, so every guest call
        // here is bounded.
        let reseal = self.clone_reseal_plan()?;
        let init = async {
            tokio::time::timeout(self.runtime_policy.envd_timeout, async {
                if let Some(held) = &self.restored_guest_envd_token {
                    envd_instance.adopt_restored_guest(held).await?;
                }
                envd_instance
                    .init(
                        self.launch.common().env_vars.clone(),
                        self.launch.common().default_workdir.clone(),
                        self.launch.common().default_user.clone(),
                    )
                    .await
            })
            .await
            .context("timed out waiting for envd init")?
        };
        let report = reseal::init_then_reseal(
            envd_instance,
            init,
            reseal.as_ref().map(|(plan, deadline)| (plan, *deadline)),
        )
        .await
        .with_context(|| format!("sandbox {} failed the init-then-reseal handshake", self.id))?;
        // One line per launch. These phases are where a cold restore spends its
        // whole budget: the resumed guest faults its memory in from the snapshot
        // layers, so the envd-ready wait and every guest call (init, reseal) pay
        // for whatever is not already cached on this node. Nothing else logs
        // them, and the reseal's own `elapsed_ms` hides `init` inside its start.
        info!(
            sandbox_id = %self.id,
            envd_ready_ms = envd_ready.as_millis() as u64,
            init_ms = report.init.as_millis() as u64,
            reseal_ms = report.reseal.map(|report| report.elapsed.as_millis() as u64),
            reseal_attempts = report.reseal.map(|report| report.attempts),
            "sandbox readiness phases"
        );

        // A broker exists whenever the guest launched with a vsock device. The
        // relay it reaches also carries the guest -> host forwards, so one envd
        // probe covers both. Without it, a tools drive lacking the relay (or a
        // kernel without AF_VSOCK, where the relay parks) would publish a route
        // that answers 502 forever while TCP readiness still passed.
        if let Some(endpoint) = self.vsock.as_ref() {
            endpoint
                .probe_envd(
                    self.runtime_policy.envd_timeout,
                    self.runtime_policy.envd_poll_interval,
                )
                .await
                .with_context(|| {
                    format!(
                        "sandbox {} did not answer envd on the vsock path (tools drive {}); \
                         the tools drive probably predates the guest vsock relay, or the guest \
                         kernel lacks AF_VSOCK; select a relay-capable tools release or disable \
                         `[vsock] enabled`",
                        self.id,
                        self.tools_drive_version()
                    )
                })?;
        }

        // The snapshot already carries mount state for its existing drives,
        // and init mounts fresh drives except read-only volumes. Only the
        // remaining drives need a guest-side mount.
        if !self.initial_guest_drive_mounts.is_empty() {
            let guest_mount_started = Instant::now();
            let envd = self
                .envd_instance
                .clone()
                .context("Sandbox is not running")?;
            guest_volumes::mount_initial_guest_drives(
                envd,
                self.initial_guest_drive_mounts.clone(),
            )
            .await?;
            info!(
                sandbox_id = %self.id,
                guest_mount_ms = guest_mount_started.elapsed().as_millis() as u64,
                volume_mount_count = self.initial_guest_drive_mounts.len(),
                "mounted launch-time volume drives in guest"
            );
        }

        Ok(())
    }

    /// Build the reseal for this launch, or `None` when it is not required.
    ///
    /// Runs only for a launch that restored a snapshot (`ResealMode::Clone`)
    /// and while the deployment knob is on. A returned plan is mandatory: a
    /// failure to apply it is fatal, because a clone with inherited CRNG state
    /// or identity must never start.
    fn clone_reseal_plan(&self) -> Result<Option<(reseal::ResealPlan, Duration)>> {
        if !self
            .reseal_mode
            .required(ConfigManager::global_config().sandbox.clone_reseal)
        {
            debug!(mode = ?self.reseal_mode, "skipping clone reseal");
            return Ok(None);
        }
        let plan = reseal::ResealPlan::generate(&self.id).context("build clone reseal plan")?;
        let deadline = Duration::from_secs(
            ConfigManager::global_config()
                .sandbox
                .clone_reseal_timeout_secs,
        );
        Ok(Some((plan, deadline)))
    }

    async fn set_volume_freeze(
        &self,
        mount: &Path,
        frozen_device: Option<&str>,
    ) -> Result<crate::sandbox::process::ProcessOutput> {
        let envd = self.envd_instance.clone().context("envd is not running")?;
        guest_volumes::set_volume_freeze(envd, mount, frozen_device).await
    }

    /// Pause the running sandbox and create a snapshot for later resume.
    ///
    /// This produces `vm_state.bin`, an overlaybd memory layer, and rootfs state
    /// owned by the returned [`FirecrackerSnapshotConfig`]. For overlaybd-backed
    /// sandboxes, the snapshot stores a copy of the writable upper under the
    /// snapshot dir.
    ///
    /// The snapshot artifacts are stored in a managed temporary directory that is
    /// automatically cleaned up when the reference count drops to zero.
    /// Use [`FirecrackerSandbox::pause_to_dir`] to specify a custom, caller-managed
    /// directory for the snapshot artifacts.
    ///
    /// The managed snapshot root is structured as `<managed-snapshot-base>/<sandbox_id>/<uuid>`, where:
    /// - `<managed-snapshot-base>` is `[firecracker].work_dir/managed-snapshots`, or
    ///   `<system-temp>/aenv/managed-snapshots` when `work_dir` is unset.
    /// - `<sandbox_id>` is the [`SandboxID`](crate::types::SandboxId), used to group snapshots by sandbox and improve readability.
    pub async fn pause(&mut self) -> Result<FirecrackerSnapshotConfig> {
        let snapshot_root = self.live_snapshot_root().await?;
        snapshot_root.prepare().await?;
        let snapshot_dir = snapshot_root.path().join(Uuid::now_v7().to_string());

        let (mut snapshot, _) = self.pause_to_dir(&snapshot_dir).await?;
        snapshot.managed_snapshot_root = Some(snapshot_root);

        Ok(snapshot)
    }

    /// Pause the running sandbox and persist its snapshot artifacts into a caller-managed directory.
    #[tracing::instrument(skip(self, snapshot_dir))]
    pub async fn pause_to_dir(
        &mut self,
        snapshot_dir: &Path,
    ) -> Result<(FirecrackerSnapshotConfig, SandboxSnapshotManifest)> {
        debug!(snapshot_dir = %snapshot_dir.display(), "pausing sandbox");
        // Stop the balloon controller first: a PATCH must never race a
        // snapshot. The meter keeps running through the flush below — that is
        // real guest work — and is frozen only after the VM has paused.
        self.stop_memory_controller();
        let has_writable_volumes = self.has_writable_persistent_volumes();
        let envd = self.envd_instance.clone();
        let flush = async move {
            if has_writable_volumes {
                let envd =
                    envd.context("cannot flush writable volumes because envd is not running")?;
                guest_volumes::sync_writable_volume_filesystems(envd).await?;
            }
            Ok(())
        };
        Self::flush_pause_and_freeze(
            flush,
            self.fc_instance.pause(),
            &mut self.usage_meter_expected,
            &mut self.usage_meter,
            &mut self.usage_checkpoint,
            &self.usage_source,
            &self.metrics_source,
        )
        .await?;

        tokio::fs::create_dir_all(snapshot_dir)
            .await
            .with_context(|| format!("create snapshot dir {}", snapshot_dir.display()))?;

        let snapshot_result = self.snapshot_to_dir(snapshot_dir).await;
        match snapshot_result {
            Ok(snapshot) => {
                if let Some(endpoint) = self.vsock.take() {
                    match endpoint.reset_connections() {
                        Ok(fresh) => self.vsock = Some(fresh),
                        Err(err) => {
                            // The old endpoint is already shut down; do not keep
                            // a dead broker behind the cached proxy route.
                            self.vsock = None;
                            return Err(err).context("reset vsock connections after capture");
                        }
                    }
                }
                Ok(snapshot)
            }
            Err(err) => {
                Self::cleanup_failed_snapshot_dir(snapshot_dir).await;
                Err(err)
            }
        }
    }

    #[tracing::instrument(skip_all)]
    async fn snapshot_to_dir(
        &self,
        snapshot_dir: &Path,
    ) -> Result<(FirecrackerSnapshotConfig, SandboxSnapshotManifest)> {
        let vm_state_path = snapshot_dir.join(VM_STATE_FILE_NAME);
        // Local layers are always captured raw; when enabled, compression
        // happens once at publish time under `[snapshot.publish_compression]`.
        let (mem_layer_path, mem_virtual_size) = self
            .snapshot_memory_to_overlaybd(&vm_state_path, snapshot_dir, OverlaybdCompactOutput::Raw)
            .await?;

        // Build the memory image config: collect parent layers, make runtime
        // lowers local to this snapshot dir, and compact only if the layer
        // count exceeds the configured maximum.
        let resume_mem_image_config_path = match &self.launch {
            LaunchMode::Resume(config) => {
                Some(config.mem_overlaybd_config.image_config_path.as_path())
            }
            LaunchMode::Fresh(_) => None,
        };
        let mem_image_config = build_mem_snapshot_image_config(
            resume_mem_image_config_path,
            &mem_layer_path,
            snapshot_dir,
            OverlaybdCompactOutput::Raw,
        )
        .await?;
        let mem_image_config_path = snapshot_dir.join("mem_image.json");
        tokio::fs::write(
            &mem_image_config_path,
            serde_json::to_vec_pretty(&mem_image_config)
                .context("serialize mem image config for persistent dir")?,
        )
        .await
        .with_context(|| {
            format!(
                "write mem image config to {}",
                mem_image_config_path.display()
            )
        })?;

        let mem_overlaybd_config = OverlaybdConfig {
            image_config_path: mem_image_config_path,
            read_only: true,
            runtime_upper_mode: overlaybd::config::UpperMode::LogStructured,
        };

        let (base_rootfs_path, rootfs_virtual_size) = if self.uses_overlaybd_ublk() {
            let overlaybd_source = self
                .launch
                .common()
                .ublk_config
                .as_ref()
                .map(|config| match &config.backend {
                    UblkBackend::Overlaybd(source) => source,
                })
                .context("overlaybd snapshot requires overlaybd-backed ublk config")?;
            let rootfs_runtime = self
                .resources
                .rootfs_runtime
                .as_ref()
                .context("overlaybd snapshot requires an active ublk device")?;
            let rootfs_image_path = restack_snapshot_overlaybd_rootfs(
                &rootfs_runtime.device,
                overlaybd_source.read_only,
                &rootfs_runtime.image_config_path,
                snapshot_dir,
            )
            .await
            .context("snapshot overlaybd runtime state to persistent dir")?;
            let size = self
                .snapshot_rootfs_virtual_size()
                .context("persist rootfs virtual size for snapshot")?;
            (rootfs_image_path, size)
        } else {
            let rootfs_path = snapshot_dir.join(ROOTFS_DRIVE_PATH);
            // Preserve the writable disk state alongside the snapshot.
            let current_rootfs = self.work_dir.path().join(ROOTFS_DRIVE_PATH);
            copy_cow(&current_rootfs, &rootfs_path).await?;
            let size = self
                .snapshot_rootfs_virtual_size()
                .context("persist rootfs virtual size for snapshot")?;
            (rootfs_path, size)
        };
        let snapshot_extra_drives = self
            .snapshot_extra_drives(snapshot_dir)
            .await
            .context("snapshot extra drives to persistent dir")?;
        let manifest_extra_drives = snapshot_extra_drives
            .iter()
            .filter(|drive| !drive.is_volume())
            .cloned()
            .collect::<Vec<_>>();
        let mut snapshot_common = self.launch.common().clone();
        snapshot_common.network_policy = self.current_network_policy.clone();
        snapshot_common.custom_extension_params = self.current_custom_extension_params.clone();
        // Keep every configured drive at its original position so device
        // slots stay stable across pause/resume. OverlayBD drives are replaced
        // by their captured backings; managed drives are retained by resource
        // id (their stable reservation lets resume reopen the same device) and
        // are never serialized as host paths or manifest artifacts.
        snapshot_common.extra_drives = Self::merge_snapshot_extra_drives(
            &self.launch.common().extra_drives,
            &snapshot_extra_drives,
        );
        // Positions, not counts, define the captured topology: the physical
        // prefix must not change when a drive is excluded from the portable
        // manifest artifact list.
        let physical_extra_drive_count = snapshot_common.physical_extra_drive_count;
        anyhow::ensure!(
            physical_extra_drive_count <= snapshot_common.extra_drives.len(),
            "snapshot physical drive count {} exceeds {} configured drives",
            physical_extra_drive_count,
            snapshot_common.extra_drives.len()
        );
        let mut rootfs_read_only = false;

        // Rewrite the overlaybd backend's image config path to point at the snapshot's rootfs.
        // So that the resumed ublk device uses the captured rootfs layers instead of the original ones.
        if let Some(ublk_config) = snapshot_common.ublk_config.as_mut() {
            let UblkBackend::Overlaybd(source) = &mut ublk_config.backend;
            rootfs_read_only = source.read_only;
            source.image_config_path = base_rootfs_path.clone();
        }
        let runtime_upper_mode = snapshot_common
            .ublk_config
            .as_ref()
            .map(|config| match &config.backend {
                UblkBackend::Overlaybd(source) => source.runtime_upper_mode,
            })
            .unwrap_or(overlaybd::config::UpperMode::LogStructured);
        snapshot_common.rootfs_image_config = Some(OverlaybdConfig {
            image_config_path: base_rootfs_path.clone(),
            read_only: rootfs_read_only,
            runtime_upper_mode,
        });
        snapshot_common.rootfs_virtual_size = Some(rootfs_virtual_size);
        let mut manifest = SandboxSnapshotManifest::new(
            crate::sandbox::FIRECRACKER_BACKEND,
            vm_state_path.clone(),
            mem_overlaybd_config.image_config_path.clone(),
            mem_virtual_size,
            base_rootfs_path,
            rootfs_virtual_size,
            &manifest_extra_drives,
        )
        .context("build firecracker snapshot manifest")?;
        manifest.volume_drive_slots = snapshot_common.volume_drive_slots;
        manifest.physical_extra_drive_count = snapshot_common.physical_extra_drive_count;
        manifest.firecracker_runtime = snapshot_common.firecracker_runtime.clone();
        manifest.vsock = snapshot_common.vsock.clone();

        let snapshot = FirecrackerSnapshotConfig {
            common: snapshot_common,
            vm_state_path,
            mem_overlaybd_config,
            mem_virtual_size,
            managed_snapshot_root: None,
            pack_recording: false,
            memory_startup_pack: None,
        };

        debug!(
            vm_state_path = %snapshot.vm_state_path.display(),
            mem_image_config_path = %snapshot.mem_overlaybd_config.image_config_path.display(),
            rootfs_path = ?snapshot.common.rootfs_image_config.as_ref().map(|rootfs| &rootfs.image_config_path),
            "persistent snapshot created"
        );
        Ok((snapshot, manifest))
    }

    #[tracing::instrument(skip_all)]
    async fn snapshot_memory_to_overlaybd(
        &self,
        vm_state_path: &Path,
        snapshot_dir: &Path,
        memory_output: OverlaybdCompactOutput,
    ) -> Result<(PathBuf, u64)> {
        let mem_overlaybd_dir = snapshot_dir.join("mem_overlaybd");
        let firecracker_pid = self.fc_instance.pid()?;
        self.fc_instance
            .create_state_only_snapshot(vm_state_path)
            .await?;
        // `vm_state.bin` now represents this paused VM state. Any later
        // error aborts this direct snapshot attempt and is propagated to
        // the lifecycle caller for recovery.
        let dirty_ranges = self.fc_instance.get_dirty_memory_ranges().await?;
        convert_dirty_memory_to_overlaybd(
            firecracker_pid,
            &dirty_ranges,
            &mem_overlaybd_dir,
            memory_output,
        )
        .await
        .context("convert dirty memory ranges to overlaybd layer")
    }

    /// Resume a paused sandbox in-place.
    ///
    /// Use this when you want to keep the same sandbox instance.
    pub async fn resume(&self) -> Result<()> {
        debug!("resuming paused sandbox in-place");
        self.fc_instance.resume().await
    }

    /// Resume after a capture that paused the sandbox, restarting what the
    /// capture stopped.
    ///
    /// `pause_to_dir` freezes the usage meter into a checkpoint and drops the
    /// balloon controller so the capture's own work is never billed and no
    /// balloon PATCH races the snapshot. Both have to come back when the
    /// sandbox does: a sandbox that keeps running after a template build or a
    /// fork base is created is still a sandbox someone is billed for, and
    /// without this it would report no further usage for the rest of its life.
    async fn resume_with_metering(&mut self) -> Result<()> {
        FirecrackerSandbox::resume(self).await?;
        // Continues from the frozen counters (same meter generation).
        self.start_usage_meter();
        self.spawn_memory_controller();
        Ok(())
    }

    /// Resume a new sandbox instance from snapshot config.
    ///
    /// This creates a new sandbox, starts Firecracker, and loads the snapshot config.
    #[tracing::instrument(skip(snapshot))]
    pub async fn resume_from_snapshot_config(snapshot: &FirecrackerSnapshotConfig) -> Result<Self> {
        let mut sandbox = Self::from_snapshot_config(snapshot)?;
        sandbox.start().await?;
        Ok(sandbox)
    }

    /// Stop the Firecracker process and release network resources.
    ///
    /// Sends SIGTERM and waits for exit; if it times out, sends SIGKILL.
    #[tracing::instrument(skip(self))]
    pub async fn stop(&mut self) -> Result<()> {
        // The sandbox is going away: freeze the final counters before the
        // VMM process is signalled so teardown work is never billed.
        self.finalize_usage_for_terminate();
        self.stop_memory_controller();
        debug!("stopping firecracker sandbox");

        let timeout = self.runtime_policy.socket_timeout;
        self.resources.cancel_startup_prefetch();
        if let Err(error) = self.fc_instance.stop(timeout).await {
            // If a future Firecracker stop implementation can fail, the VM
            // may still own its devices. Request reader cleanup, but retain
            // the sandbox/device handles for a later stop attempt.
            self.resources.stop_startup_prefetch(timeout).await;
            return Err(error);
        }
        // The VM is gone: nothing can dial the sockets any more.
        if let Some(vsock) = self.vsock.take() {
            vsock.shutdown();
        }

        // Clear envd instance
        if let Some(envd) = self.envd_instance.take() {
            envd.invalidate();
        }
        self.frozen_volume_mounts.clear();

        self.resources.release(timeout).await?;

        debug!("firecracker sandbox stopped");
        Ok(())
    }

    pub(crate) fn host_interaction_ip(&self) -> Option<std::net::Ipv4Addr> {
        self.resources
            .network_slot
            .as_ref()
            .map(|slot| slot.host_interaction_ip)
    }

    /// Binds the host-side vsock broker for a sandbox that has a vsock device.
    ///
    /// Runs before the VM starts or a snapshot loads so listeners exist before
    /// the guest can dial. The operator flag is checked here as well: a device
    /// that is already baked into a snapshot stays inert (guest dials are
    /// refused and everything uses TCP) once the feature is turned off. When
    /// the feature is enabled and the broker cannot be set up, the launch
    /// fails instead of silently degrading.
    fn bind_vsock_endpoint(
        &self,
        common: &FirecrackerCommonConfig,
    ) -> Result<Option<VsockEndpoint>> {
        let settings = &ConfigManager::global_config().vsock;
        if common.vsock.is_none() || !settings.enabled {
            return Ok(None);
        }
        VsockEndpoint::bind(
            self.id,
            self.work_dir.path(),
            common.control_plane_port,
            &VsockLimits::from_config(settings),
            VsockServices::global(),
        )
        .map(Some)
        .context("bind vsock broker for sandbox with vsock enabled")
    }

    pub(crate) fn firecracker_binary_path(&self) -> &Path {
        &self.launch.common().firecracker_binary
    }

    pub(crate) fn tools_drive_version(&self) -> &str {
        &self.launch.common().tools_drive_version
    }

    /// Resolve the Firecracker stdout log path (created only when capture is enabled).
    pub fn firecracker_stdout_path(&self) -> PathBuf {
        self.launch
            .common()
            .stdout_path
            .clone()
            .unwrap_or_else(|| self.default_log_dir())
            .join("firecracker-stdout.log")
    }

    /// Resolve the Firecracker stderr log path (created only when capture is enabled).
    pub fn firecracker_stderr_path(&self) -> PathBuf {
        self.launch
            .common()
            .stderr_path
            .clone()
            .unwrap_or_else(|| self.default_log_dir())
            .join("firecracker-stderr.log")
    }

    fn firecracker_stdio_paths(&self) -> (Option<PathBuf>, Option<PathBuf>) {
        let common = self.launch.common();
        let capture_output = logging_enabled(common.firecracker_log_level.as_deref());
        (
            (capture_output || common.stdout_path.is_some())
                .then(|| self.firecracker_stdout_path()),
            (capture_output || common.stderr_path.is_some())
                .then(|| self.firecracker_stderr_path()),
        )
    }

    /// Resolve the Firecracker logger output path for this sandbox.
    ///
    /// Lives in the default log directory and is named `firecracker.log`.
    /// Only used when `firecracker_log_level` is set.
    pub fn firecracker_log_path(&self) -> PathBuf {
        self.default_log_dir().join("firecracker.log")
    }

    fn default_log_dir(&self) -> PathBuf {
        self.launch
            .common()
            .serial_output_base_dir
            .clone()
            .map(|p| p.join(self.id.to_string()))
            .unwrap_or_else(|| self.work_dir.path().join("logs"))
    }

    fn uses_overlaybd_ublk(&self) -> bool {
        self.launch.common().ublk_config.is_some()
    }

    fn mmds_metadata(&self, common: &FirecrackerCommonConfig) -> MmdsMetadata {
        common
            .mmds_metadata
            .clone()
            .unwrap_or_else(|| MmdsMetadata::new(self.id, "unknown"))
    }

    /// Return the writable user image path inside this sandbox's Firecracker CWD.
    pub fn work_rootfs_path(&self) -> PathBuf {
        self.work_dir.path().join(USER_ROOTFS_DRIVE_PATH)
    }

    fn new_managed_persistent_snapshot_root(&self) -> Arc<PersistentSnapshotRootGuard> {
        let sandbox_dir = self.id.to_string();
        let root = managed_snapshot_base().join(sandbox_dir);
        Arc::new(PersistentSnapshotRootGuard::new(root))
    }

    async fn live_snapshot_root(&mut self) -> Result<Arc<PersistentSnapshotRootGuard>> {
        if let Some(root) = &self.live_snapshot_root {
            return Ok(Arc::clone(root));
        }
        let root = self
            .launch
            .managed_snapshot_root()
            .unwrap_or_else(|| self.new_managed_persistent_snapshot_root());
        root.prepare().await?;
        self.live_snapshot_root = Some(Arc::clone(&root));
        Ok(root)
    }

    /// Best-effort cleanup of a caller-managed snapshot directory after a failed pause.
    ///
    /// Removes the directory contents so the caller isn't left with a partially-written snapshot.
    async fn cleanup_failed_snapshot_dir(path: &Path) {
        match tokio::fs::remove_dir_all(path).await {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                warn!(
                    snapshot_dir = %path.display(),
                    error = %err,
                    "failed to clean up incomplete snapshot directory"
                );
            }
        }
    }
}

/// Overlaybd image config paths a sandbox opens (rootfs + extra drives).
/// For fresh launches these are source configs; for paused states they are
/// snapshot artifact configs.
/// (Memory snapshot layers are remote/repository-backed, never local-only, so
/// they are not included.)
fn rootfs_and_extra_drive_image_config_paths(common: &FirecrackerCommonConfig) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(rootfs) = &common.rootfs_image_config {
        paths.push(rootfs.image_config_path.clone());
    }
    paths.extend(
        common
            .extra_drives
            .iter()
            .filter_map(|drive| drive.image_config_path().map(Path::to_path_buf)),
    );
    paths
}

/// Read-only drives in writable reserved slots, such as read-only volumes,
/// would have their superblock written by init's default mount. They are
/// mounted `ro,noload` through envd after boot instead, as on snapshot launches.
fn mounts_after_boot(drive: &ExtraDrive) -> bool {
    drive.uses_reserved_slot() && drive.read_only()
}

/// Build the `agentenv_drives=vdc:/mnt/data,vdd:/mnt/logs:sub/path` boot arg
/// for extra drives that init mounts. Returns `None` if there are none.
/// Drive letter mapping: vda = tools drive, vdb = user image, vdc = first extra drive.
/// Each entry is `vd<letter>:<mountPath>[:<subPath>]`, with optional
/// Kubernetes-style `subPath` semantics. API validation rejects `:` in both
/// `mountPath` and `subPath`, so the `:` separators are unambiguous.
fn build_drives_boot_arg(extra_drives: &[ExtraDrive]) -> Option<String> {
    assert!(
        extra_drives.len() <= MAX_EXTRA_DRIVES,
        "too many extra drives for guest naming: {} > {}",
        extra_drives.len(),
        MAX_EXTRA_DRIVES
    );
    let entries: Vec<String> = extra_drives
        .iter()
        .enumerate()
        .filter(|(_, drive)| !mounts_after_boot(drive))
        .map(|(i, drive)| {
            let dev_letter = (b'c' + i as u8) as char;
            let mut entry = format!("vd{}:{}", dev_letter, drive.mount_path().display());
            if let Some(sub_path) = drive.sub_path() {
                entry.push(':');
                entry.push_str(&sub_path.display().to_string());
            }
            entry
        })
        .collect();
    (!entries.is_empty()).then(|| format!("agentenv_drives={}", entries.join(",")))
}

/// Append a space-separated argument to an optional kernel command line.
fn append_boot_arg(boot_args: &mut Option<String>, arg: &str) {
    *boot_args = Some(match boot_args.take() {
        Some(existing) => format!("{existing} {arg}"),
        None => arg.to_owned(),
    });
}

fn relocate_warm_log(src: Option<&Path>, target: &Path) -> Result<()> {
    let Some(src) = src else {
        return Ok(());
    };
    if src == target || !src.exists() {
        return Ok(());
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("create firecracker log directory {}", parent.display()))?;
    }
    if target.exists() {
        fs::remove_file(target)
            .with_context(|| format!("remove existing firecracker log {}", target.display()))?;
    }
    match fs::rename(src, target) {
        Ok(()) => Ok(()),
        Err(err) if err.raw_os_error() == Some(libc::EXDEV) => {
            fs::copy(src, target).with_context(|| {
                format!(
                    "copy warm firecracker log {} to {} after cross-device rename failed",
                    src.display(),
                    target.display()
                )
            })?;
            match fs::remove_file(src) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(err).with_context(|| {
                    format!(
                        "remove warm firecracker log {} after cross-device copy",
                        src.display()
                    )
                }),
            }
        }
        Err(err) => Err(err).with_context(|| {
            format!(
                "move warm firecracker log {} to {}",
                src.display(),
                target.display()
            )
        }),
    }
}

// ── Drop ─────────────────────────────────────────────────────────────────────

/// Release resources when the sandbox is dropped without `stop()`.
impl Drop for FirecrackerSandbox {
    fn drop(&mut self) {
        if let Some(envd) = self.envd_instance.as_ref() {
            envd.invalidate();
        }
        if let Some(vsock) = self.vsock.take() {
            vsock.shutdown();
        }
        // Release before the work directory and Firecracker process drop.
        drop(std::mem::take(&mut self.resources));
    }
}

// ── Private helpers ──────────────────────────────────────────────────────────

impl FirecrackerSandbox {
    fn build(id: SandboxId, launch: LaunchMode) -> Result<Self> {
        let work_dir =
            create_firecracker_work_dir(launch.common().firecracker_work_base_dir.as_deref())?;
        let fc_instance = FirecrackerInstance::new(work_dir.path().to_path_buf());
        let runtime_policy = launch.common().runtime_policy;
        let current_network_policy = launch.common().network_policy.clone();
        let current_custom_extension_params = launch.common().custom_extension_params.clone();
        debug!(work_dir = %work_dir.path().display(), "sandbox work directory prepared");

        // A resume launch restores a snapshot; a fresh boot seeds its own
        // kernel state. Paused-state resumes opt out in the factory.
        let reseal_mode = match launch {
            LaunchMode::Fresh(_) => ResealMode::Skip,
            LaunchMode::Resume(_) => ResealMode::Clone,
        };
        let vcpu_count = launch_vcpu_count(&launch);
        let mem_size_mib = launch_mem_size_mib(&launch);
        let usage_source = Arc::new(UsageReadSource::new(id, vcpu_count, mem_size_mib));
        let usage_source_registration = register_usage_source(id, Arc::clone(&usage_source));

        Ok(Self {
            id,
            runtime_policy,
            current_rootfs_virtual_size: match &launch {
                LaunchMode::Fresh(_) => None,
                LaunchMode::Resume(config) => config.common.rootfs_virtual_size,
            },
            launch,
            work_dir,
            fc_instance,
            resources: SandboxResources::default(),
            current_network_policy,
            current_custom_extension_params,
            envd_instance: None,
            frozen_volume_mounts: Vec::new(),
            initial_guest_drive_mounts: Vec::new(),
            captured_extra_drives: 0,
            live_snapshot_root: None,
            current_memory_policy: None,
            memory_controller: None,
            reseal_mode,
            restored_guest_envd_token: None,
            usage_meter: None,
            usage_checkpoint: None,
            usage_origin: UsageOrigin::NewVm,
            usage_meter_expected: false,
            usage_source,
            _usage_source_registration: usage_source_registration,
            metrics_source: MetricsSource::new(
                i32::try_from(vcpu_count).unwrap_or(i32::MAX),
                i64::from(mem_size_mib) * 1024 * 1024,
            ),
            metrics_registration: None,
            vcpu_count,
            mem_size_mib,
            vsock: None,
        })
    }

    #[tracing::instrument(skip(self, config))]
    async fn start_fresh(&mut self, config: FirecrackerSandboxConfig) -> Result<()> {
        let work_dir = self.work_dir.path();
        debug!(work_dir = %work_dir.display(), "starting fresh sandbox");

        let global_config = ConfigManager::global_config();

        // ── Tools drive: shared read-only ublk, or legacy ext4 ──
        // Symlink work_dir/rootfs.ext4 → tools drive so Firecracker can use a
        // relative path inside the work directory.
        self.link_tools_drive(&config.common, work_dir)?;
        self.vsock = self.bind_vsock_endpoint(&config.common)?;

        // ── User image: overlaybd via ublk, writable, per-sandbox ──
        let rootfs_image_config = config
            .common
            .rootfs_image_config
            .as_ref()
            .context("fresh sandbox rootfs image config is missing")?;
        crate::operation::staged(
            "attach_rootfs",
            self.attach_user_rootfs(
                rootfs_image_config,
                config.common.rootfs_virtual_size,
                None,
                config.common.rootfs_allow_shrink,
            ),
        )
        .await?;

        // ── Boot args: init=/init (tools drive has init baked in) ──
        let mut boot_args = config.boot_args.clone();
        // Tools drive contains /init; ensure boot args include init=/init.
        let missing_explicit_init_arg = match boot_args.as_deref() {
            Some(args) => !args.split_whitespace().any(|arg| arg.starts_with("init=")),
            None => true,
        };
        if missing_explicit_init_arg {
            append_boot_arg(&mut boot_args, "init=/init");
        }

        // ── Extra drives ──
        let (extra_drive_attachments, extra_drive_runtimes) =
            if config.common.extra_drives.is_empty() {
                (Vec::new(), Vec::new())
            } else {
                let overlaybd_global = global_config.ublk.overlaybd.global_config_path.clone();
                let runtime_upper_mode = global_config.ublk.overlaybd.runtime_upper_mode;
                let allow_shrink = global_config.ublk.overlaybd.allow_shrink;
                crate::operation::staged("prepare_drives", async {
                    prepare_extra_drives(
                        &config.common.extra_drives,
                        &self.id.to_string(),
                        &overlaybd_global,
                        self.work_dir.path(),
                        runtime_upper_mode,
                        |_| ExtraDrivePrepareMode::Fresh { allow_shrink },
                    )
                    .await
                    .context("prepare extra drives")
                })
                .await?
                .into_parts()
            };
        self.resources.extra_drive_runtimes = extra_drive_runtimes;

        // ── Boot args: extra drive mount points (agentenv_drives=vdc:...) ──
        if let Some(drives_arg) = build_drives_boot_arg(&config.common.extra_drives) {
            append_boot_arg(&mut boot_args, &drives_arg);
        }

        // ── Allocate network slot and create network infrastructure ──
        let network_stage = crate::operation::stage_span("setup_network").entered();
        let slot = self.allocate_network_slot()?;
        slot.set_egress_policy(config.common.network_policy.as_ref())
            .context("Failed to configure sandbox egress policy")?;
        let interaction_ip = slot.host_interaction_ip;
        let netns = slot.namespace_path();
        // Add IP configuration to boot args for the VM.
        // Uses Slot::build_ip_boot_arg() to produce the kernel ip= parameter with a
        // valid DNS server IP in the 8th field. See that method for format details.
        append_boot_arg(&mut boot_args, &slot.build_ip_boot_arg());
        append_boot_arg(&mut boot_args, GUEST_ARP_NOTIFY_BOOT_ARG);
        drop(network_stage);

        // ── Custom extension hook: start-fresh (may contribute extra boot args) ──
        if let Some(client) = CustomExtensionClient::global() {
            let mut guard = CustomExtensionHookGuard::new(client, self.id);
            let extra_boot_args = guard
                .start_fresh(
                    &netns.to_string_lossy(),
                    interaction_ip,
                    config.common.custom_extension_params.as_ref(),
                )
                .await?;
            self.resources.custom_extension_hook_guard = Some(guard);
            if let Some(extra) = extra_boot_args.filter(|args| !args.trim().is_empty()) {
                append_boot_arg(&mut boot_args, &extra);
            }
        }

        boot_args =
            add_damon_monitor_region(boot_args, config.mem_size_mib, std::env::consts::ARCH);

        crate::operation::staged("start_firecracker", async {
            self.spawn_firecracker(&config.common, &netns).await?;
            self.init_envd_instance(interaction_ip, &config.common);

            // ── Configure microVM: tools drive as rootfs + user image + extras ──
            self.fc_instance
                .wait_for_ready(
                    self.runtime_policy.socket_timeout,
                    self.runtime_policy.socket_poll_interval,
                )
                .await?;
            Ok::<(), anyhow::Error>(())
        })
        .await?;
        crate::operation::staged(
            "configure_vm",
            self.configure_microvm(&config, boot_args.as_deref(), &extra_drive_attachments),
        )
        .await?;
        crate::operation::staged("boot", self.fc_instance.start()).await?;
        if let Err(error) = self.activate_managed_drives().await {
            // The VM is already running. Stop it before the caller releases
            // the reservations so the backing device is never detached from
            // under a live guest.
            if let Err(stop_error) = FirecrackerSandbox::stop(self).await {
                warn!(
                    error = %format_args!("{stop_error:#}"),
                    "failed to stop sandbox after managed drive activation failure"
                );
            }
            return Err(error);
        }
        debug!("fresh sandbox started");
        Ok(())
    }

    #[tracing::instrument(skip(self, config))]
    async fn start_resume(&mut self, config: FirecrackerSnapshotConfig) -> Result<()> {
        let bind_resume_started = Instant::now();
        // NOTE: The virtio-balloon device is NOT configured here. Balloon state
        // is part of vm_state.bin and is restored automatically by Firecracker.
        // Snapshots taken before balloon support was added will simply not have
        // the device — free_page_reporting will be absent for those VMs, which
        // is acceptable during rollout.

        // Fail fast: memory restore requires a ublk device. Check before
        // allocating any resources (Firecracker process, network namespace, …).
        anyhow::ensure!(
            UblkDeviceManager::global().is_available(),
            "snapshot resume requires an available ublk daemon client \
             because memory restore uses a shared ublk device"
        );

        let rootfs_virtual_size = config
            .common
            .rootfs_virtual_size
            .context("snapshot rootfs virtual size is missing")?;
        let rootfs_image_config = config
            .common
            .rootfs_image_config
            .as_ref()
            .context("snapshot rootfs image config is missing")?;
        self.current_rootfs_virtual_size = Some(rootfs_virtual_size);

        self.adopt_warm_firecracker(&config.common);

        self.vsock = self.bind_vsock_endpoint(&config.common)?;

        let fc_cwd = self.work_dir.path();
        let vm_state_src = fs::canonicalize(&config.vm_state_path)
            .unwrap_or_else(|_| config.vm_state_path.clone());
        debug!(
            fc_cwd = %fc_cwd.display(),
            vm_state_path = %vm_state_src.display(),
            "starting sandbox from snapshot config"
        );

        // ── Tools drive: symlink rootfs.ext4 → tools drive (read-only, from snapshot config) ──
        self.link_tools_drive(&config.common, fc_cwd)?;

        // ── User image: restore overlaybd via ublk ──
        if config.common.ublk_config.is_some() {
            crate::operation::staged(
                "attach_rootfs",
                self.attach_user_rootfs(
                    rootfs_image_config,
                    Some(rootfs_virtual_size),
                    Some(rootfs_virtual_size),
                    false,
                ),
            )
            .await?;
        }

        // ── Extra drives and reserved volume slots ──
        let new_volume_binds =
            crate::operation::staged("prepare_drives", self.prepare_resume_drives(&config.common))
                .await?;

        // ── Network + Firecracker spawn (a warm Firecracker already has both) ──
        let needs_socket_wait = self.resources.network_slot.is_none();
        if needs_socket_wait {
            crate::operation::staged("start_firecracker", async {
                let netns = self.allocate_network_slot()?.namespace_path();
                self.spawn_firecracker(&config.common, &netns).await?;
                Ok::<(), anyhow::Error>(())
            })
            .await?;
        }
        let slot = self
            .resources
            .network_slot
            .as_mut()
            .expect("network slot comes from the warm pool or was just allocated");
        slot.set_egress_policy(config.common.network_policy.as_ref())
            .context("Failed to configure sandbox egress policy for resume")?;
        let interaction_ip = slot.host_interaction_ip;
        let netns = slot.namespace_path();

        // ── Custom extension hook: start-resume ──
        // Pack-recording VMs are throwaway recorders: hooks must not fire
        // for them (the extension would see a phantom sandbox start/stop).
        if !config.pack_recording {
            if let Some(client) = CustomExtensionClient::global() {
                let mut guard = CustomExtensionHookGuard::new(client, self.id);
                guard
                    .start_resume(
                        &netns.to_string_lossy(),
                        interaction_ip,
                        config.common.custom_extension_params.as_ref(),
                    )
                    .await?;
                self.resources.custom_extension_hook_guard = Some(guard);
            }
        }

        self.init_envd_instance(interaction_ip, &config.common);

        // ── Memory device ──
        let mem_device_path = crate::operation::staged("attach_memory", async {
            if config.pack_recording {
                self.create_pack_recording_mem_device(&config).await
            } else {
                self.acquire_shared_mem_device(&config).await
            }
        })
        .await?;

        // ── Load snapshot and resume ──
        if needs_socket_wait {
            self.fc_instance
                .wait_for_ready(
                    self.runtime_policy.socket_timeout,
                    self.runtime_policy.socket_poll_interval,
                )
                .await?;
        }

        self.configure_logger(&config.common).await?;

        // Override the network interface to use the new tap0 in our namespace
        let network_overrides = [("eth0", "tap0")];
        crate::operation::staged(
            "load_vm_state",
            self.fc_instance.load_snapshot_file(
                &vm_state_src,
                &mem_device_path,
                &network_overrides,
                false,
                config.common.track_dirty_pages,
            ),
        )
        .await?;

        self.attach_new_volume_drives(&new_volume_binds).await?;
        let mmds_metadata = self.mmds_metadata(&config.common);
        self.fc_instance.set_mmds(&mmds_metadata).await?;

        // A restored snapshot inherits whatever limiter was active when it was
        // paused, so reconcile against the node's current config while the VM is
        // still loaded-but-paused — before resume() lets the guest issue I/O.
        // Both buckets are always overwritten (configured or unlimited) so an
        // inherited dimension the current config leaves unset is cleared rather
        // than left unchanged.
        let reconciled = reconcile_disk_rate_limiter(&config.common.disk_rate_limit)?;
        self.fc_instance
            .patch_drive_rate_limiter(USER_ROOTFS_DRIVE_ID, reconciled)
            .await
            .context("reconcile disk rate limiter on snapshot resume")?;

        crate::operation::staged("resume_vcpus", self.fc_instance.resume()).await?;
        // Reservations survive pause; this is an idempotent reserved->attached
        // transition so the drive backend can report the drive as in use.
        self.activate_managed_drives().await?;

        info!(
            sandbox_id = %self.id,
            drive_bind_resume_ms = bind_resume_started.elapsed().as_millis() as u64,
            launch_volume_drives = self.initial_guest_drive_mounts.len(),
            "sandbox restored from snapshot config"
        );
        Ok(())
    }

    /// Take a pre-spawned Firecracker and its network slot from the warm pool
    /// when this launch uses the default log paths.
    fn adopt_warm_firecracker(&mut self, common: &FirecrackerCommonConfig) {
        if common.stdout_path.is_some() || common.stderr_path.is_some() {
            return;
        }
        let capture_output = logging_enabled(common.firecracker_log_level.as_deref());
        let Some(warm) = FirecrackerPool::global()
            .and_then(|pool| pool.try_acquire(capture_output, common.firecracker_runtime.as_ref()))
        else {
            return;
        };
        let warm_dir = warm.work_dir.path();
        let (warm_stdout, warm_stderr) = warm_stdio_paths(warm_dir, capture_output);
        debug!(
            slot = warm.slot.idx,
            pool_work_dir = %warm_dir.display(),
            "using warm firecracker from pool"
        );

        self.resources.network_slot = Some(warm.slot);
        self.work_dir = warm.work_dir; // Update self.work_dir before relocating logs since the fallback log paths are relative to the work_dir.
        let _cold = std::mem::replace(&mut self.fc_instance, warm.fc_instance);
        if let Err(err) = relocate_warm_log(warm_stdout.as_deref(), &self.firecracker_stdout_path())
        {
            warn!(error = %err, "failed to relocate warm firecracker stdout log");
        }
        if let Err(err) = relocate_warm_log(warm_stderr.as_deref(), &self.firecracker_stderr_path())
        {
            warn!(error = %err, "failed to relocate warm firecracker stderr log");
        }
    }

    /// Allocate a network slot, storing it before any fallible setup so that
    /// `stop()` or `Drop` releases it.
    fn allocate_network_slot(&mut self) -> Result<&mut Slot> {
        let slot = NetworkManager::global()
            .allocate_any()
            .context("Failed to allocate network slot")?;
        debug!(slot = slot.idx, "allocated network slot");
        Ok(self.resources.network_slot.insert(slot))
    }

    /// Spawn Firecracker inside the network namespace so it can access tap0.
    async fn spawn_firecracker(
        &mut self,
        common: &FirecrackerCommonConfig,
        netns: &Path,
    ) -> Result<()> {
        let (stdout_path, stderr_path) = self.firecracker_stdio_paths();
        let identity = common
            .firecracker_runtime
            .as_ref()
            .context("Firecracker runtime was not resolved before spawn")?;
        self.fc_instance
            .spawn_with_netns(
                &common.firecracker_binary,
                stdout_path.as_deref(),
                stderr_path.as_deref(),
                Some(netns),
            )
            .await?;
        identity.verify_process(self.fc_instance.pid()?)?;
        Ok(())
    }

    fn init_envd_instance(
        &mut self,
        interaction_ip: std::net::Ipv4Addr,
        common: &FirecrackerCommonConfig,
    ) {
        let envd_base_url = format!("http://{}:{}", interaction_ip, common.control_plane_port);
        self.envd_instance = Some(EnvdInstance::new(
            envd_base_url,
            common.envd_access_token.clone(),
        ));
    }

    /// Prepare snapshot-backed extra drives and the reserved volume slots.
    ///
    /// Snapshot loading reopens every serialized slot path, so all
    /// placeholders must exist. Slot drives in the source state, such as
    /// restored volumes, replace their placeholders before load. Drives newly
    /// supplied for this launch are absent from the source state; they are
    /// returned as `(slot, drive)` pairs to attach with
    /// [`attach_new_volume_drives`](Self::attach_new_volume_drives) after load.
    async fn prepare_resume_drives(
        &mut self,
        common: &FirecrackerCommonConfig,
    ) -> Result<Vec<(DriveMount, DriveMount)>> {
        let new_indices = self
            .initial_guest_drive_mounts
            .iter()
            .map(|(index, _)| *index)
            .collect::<Vec<_>>();
        let is_new_drive = |index: usize| new_indices.contains(&index);
        // Attached drives new to this launch carry the requested size, as on a
        // fresh boot; every other drive, including volumes, carries its known size.
        let allow_shrink = ConfigManager::global_config().ublk.overlaybd.allow_shrink;
        let extra_drive_attachments = self
            .prepare_snapshot_backing_drives(&common.extra_drives, |index| {
                if is_new_drive(index)
                    && common.extra_drives[index].kind() == ExtraDriveKind::LaunchSlot
                {
                    ExtraDrivePrepareMode::Fresh { allow_shrink }
                } else {
                    ExtraDrivePrepareMode::Resume
                }
            })
            .await
            .context("prepare snapshot-backed extra drives for resume")?;
        let volume_slots = self
            .prepare_volume_drive_slots(
                common.physical_extra_drive_count,
                common.volume_drive_slots,
            )
            .context("prepare reserved volume drive slots for resume")?;
        let physical_count = common.physical_extra_drive_count;
        anyhow::ensure!(
            physical_count <= extra_drive_attachments.len(),
            "snapshot expects {physical_count} physical extra drives, but only {} were prepared",
            extra_drive_attachments.len()
        );
        let volume_drive_attachments = &extra_drive_attachments[physical_count..];
        anyhow::ensure!(
            volume_drive_attachments.len() <= volume_slots.len(),
            "snapshot has more launch-time drives than reserved volume slots"
        );
        let mut new_binds = Vec::new();
        for (offset, (slot, drive)) in volume_slots
            .into_iter()
            .zip(volume_drive_attachments.iter().cloned())
            .enumerate()
        {
            if is_new_drive(physical_count + offset) {
                new_binds.push((slot, drive));
                continue;
            }
            self.bind_volume_drive_slot(&slot, &drive)
                .with_context(|| {
                    format!(
                        "bind restored drive {} to reserved drive {} before snapshot load",
                        drive.drive_id, slot.drive_id
                    )
                })?;
        }
        Ok(new_binds)
    }

    /// A volume absent from the source state was loaded as a placeholder.
    /// Replace and PATCH it once so Firecracker reopens the path and reports
    /// the real capacity.
    async fn attach_new_volume_drives(
        &self,
        volume_binds: &[(DriveMount, DriveMount)],
    ) -> Result<()> {
        for (slot, drive) in volume_binds {
            self.bind_volume_drive_slot(slot, drive).with_context(|| {
                format!(
                    "bind new volume {} to reserved drive {}",
                    drive.drive_id, slot.drive_id
                )
            })?;
            self.fc_instance
                .patch_drive_path(&slot.drive_id, &slot.attachment_path)
                .await
                .with_context(|| {
                    format!(
                        "attach new volume {} through reserved drive {}",
                        drive.drive_id, slot.drive_id
                    )
                })?;
        }
        Ok(())
    }

    /// Pack-recording VMs get a dedicated, non-shared memory device: sharing
    /// one (or the block-device page cache behind it) would hide first-touch
    /// reads from the recorder.
    async fn create_pack_recording_mem_device(
        &mut self,
        config: &FirecrackerSnapshotConfig,
    ) -> Result<PathBuf> {
        let global_config = ConfigManager::global_config();
        let device = UblkDeviceManager::global()
            .create_dedicated_mem_device(&UblkCreateSpec::Overlaybd {
                image_config: config.mem_overlaybd_config.image_config_path.clone(),
                global_config: global_config
                    .memory_snapshot
                    .overlaybd_global_config_path
                    .clone(),
            })
            .await
            .context("create dedicated memory ublk device for pack recording")?;
        let device_path = device.device_path().to_path_buf();
        let device_id = device.dev_id();
        // Store the device BEFORE any fallible step below: `stop()` owns
        // its deletion, so an arming failure cannot leak the device.
        self.resources.mem_dedicated_device = Some(device);

        // Arm the first-touch recorder BEFORE the snapshot loads so FC's
        // load-time reads and the guest's first faults are all recorded.
        let pack_config = &global_config.snapshot.memory_startup_pack;
        let output = config
            .vm_state_path
            .parent()
            .map(|dir| dir.join(crate::snapshot::MEMORY_STARTUP_TRACE_ARTIFACT))
            .context("pack recording requires a snapshot artifact dir")?;
        UblkDeviceManager::global()
            .start_pack_recording(
                device_id,
                &output,
                PackRecordingWindow {
                    max_pages: u32::try_from(
                        (pack_config.max_pack_bytes / overlaybd::startup_pack::PACK_PAGE_BYTES)
                            .min(u64::from(overlaybd::startup_pack::MAX_PACK_PAGES)),
                    )
                    .unwrap_or(overlaybd::startup_pack::MAX_PACK_PAGES),
                    min_window_ms: pack_config.record_min_window_ms,
                    quiet_ms: pack_config.record_quiet_ms,
                    max_window_ms: pack_config.record_max_window_ms,
                },
            )
            .await
            .context("arm startup pack recorder")?;
        Ok(device_path)
    }

    /// Create or reuse the shared memory device for this snapshot and start
    /// any configured startup-pack prefetch.
    async fn acquire_shared_mem_device(
        &mut self,
        config: &FirecrackerSnapshotConfig,
    ) -> Result<PathBuf> {
        let mem_global_config = ConfigManager::global_config()
            .memory_snapshot
            .overlaybd_global_config_path
            .clone();
        // Startup-manifest prefetch is off unless the deployment enables both
        // `[snapshot.memory_startup_pack]` knobs, and a snapshot without a
        // manifest is resumed purely by demand paging through the layer cache.
        // Log which one this resume got, so a slow launch in the journal says
        // whether a prefetcher was in play at all.
        info!(
            sandbox_id = %self.id,
            mem_virtual_size = config.mem_virtual_size,
            startup_manifest = config.memory_startup_pack.is_some(),
            "resuming from a snapshot memory device"
        );
        if let Some(pack) = &config.memory_startup_pack {
            match &pack.source {
                crate::snapshot::ResolvedStartupPackSource::OssUrl(_) => {
                    UblkDeviceManager::global()
                        .prefetch_startup_pack(
                            &config.mem_overlaybd_config.image_config_path,
                            &mem_global_config,
                            pack,
                        )
                        .await;
                }
                crate::snapshot::ResolvedStartupPackSource::LocalPath(_) => {
                    // Local prefetch needs the actual shared memory device,
                    // acquired below. Warming lower files is insufficient.
                }
            }
        }
        let mem_device = UblkDeviceManager::global()
            .get_or_create_shared_mem(
                &UblkCreateSpec::Overlaybd {
                    image_config: config.mem_overlaybd_config.image_config_path.clone(),
                    global_config: mem_global_config.clone(),
                },
                config.mem_virtual_size,
            )
            .await
            .context("create or reuse shared memory ublk device for resume")?;
        let device_path = mem_device.device_path().to_path_buf();

        if let Some(pack) = &config.memory_startup_pack {
            if matches!(
                &pack.source,
                crate::snapshot::ResolvedStartupPackSource::LocalPath(_)
            ) {
                self.resources
                    .stop_startup_prefetch(self.runtime_policy.socket_timeout)
                    .await;
                self.resources.startup_prefetch_task =
                    Some(super::startup_pack::submit_local_startup_prefetch(
                        mem_device.clone(),
                        mem_global_config.clone(),
                        pack.clone(),
                    ));
            }
        }

        self.resources.mem_snapshot_image_config_path =
            Some(config.mem_overlaybd_config.image_config_path.clone());
        self.resources.mem_ublk_device = Some(mem_device);
        Ok(device_path)
    }

    /// Create the writable user-image overlaybd device and link it into the
    /// Firecracker work directory as `user-rootfs`.
    async fn attach_user_rootfs(
        &mut self,
        rootfs_image_config: &OverlaybdConfig,
        requested_virtual_size: Option<u64>,
        known_source_virtual_size: Option<u64>,
        allow_shrink: bool,
    ) -> Result<()> {
        let work_dir = self.work_dir.path();
        let global_cfg_path = ConfigManager::global_config()
            .ublk
            .overlaybd
            .global_config_path
            .clone();
        let runtime_device = UblkDeviceManager::global()
            .create_overlaybd_runtime_device(CreateOverlaybdRuntimeDeviceRequest {
                source_image_config: &rootfs_image_config.image_config_path,
                global_config: &global_cfg_path,
                runtime_dir: &work_dir.join("overlaybd"),
                read_only: rootfs_image_config.read_only,
                runtime_upper_mode: rootfs_image_config.runtime_upper_mode,
                requested_virtual_size,
                known_source_virtual_size,
                allow_shrink,
            })
            .await
            .context("create user image overlaybd runtime device")?;
        self.resources.rootfs_image_config_path =
            Some(rootfs_image_config.image_config_path.clone());
        let symlink_result = std::os::unix::fs::symlink(
            runtime_device.device.device_path(),
            work_dir.join(USER_ROOTFS_DRIVE_PATH),
        )
        .context("symlink user-rootfs to ublk device");
        if let Err(err) = symlink_result {
            if let Err(release_err) = UblkDeviceManager::global()
                .release_device(&runtime_device.device)
                .await
            {
                warn!(
                    error = %release_err,
                    "failed to release user image ublk device after symlink failure"
                );
            }
            return Err(err);
        }
        self.resources.rootfs_runtime = Some(OverlaybdRuntimeHandle {
            device: runtime_device.device,
            image_config_path: runtime_device.image_config_path,
            actual_virtual_size: runtime_device.actual_virtual_size,
        });
        self.current_rootfs_virtual_size = Some(runtime_device.actual_virtual_size);
        Ok(())
    }

    /// Enable Firecracker logging when `firecracker_log_level` is configured.
    ///
    /// Must be called pre-boot (and before snapshot load). When no log level is
    /// set, this is a no-op so the default behaviour is unchanged.
    async fn configure_logger(&self, common: &FirecrackerCommonConfig) -> Result<()> {
        let Some(level) = common.firecracker_log_level.as_deref() else {
            return Ok(());
        };
        if level.trim().is_empty() {
            return Ok(());
        }
        let log_path = self.firecracker_log_path();
        if let Some(parent) = log_path.parent() {
            tokio::fs::create_dir_all(parent).await.with_context(|| {
                format!("create firecracker log directory {}", parent.display())
            })?;
        }
        self.fc_instance.set_logger(&log_path, level).await?;
        debug!(
            log_path = %log_path.display(),
            level,
            "firecracker logger enabled"
        );
        Ok(())
    }

    fn link_tools_drive(&self, common: &FirecrackerCommonConfig, work_dir: &Path) -> Result<()> {
        let tools_drive_path = match &self.resources.tools_ublk_device {
            Some(device) => Ok(device.device_path().to_path_buf()),
            None => common.resolved_tools_drive_path(ConfigManager::global_config()),
        }
        .with_context(|| {
            format!(
                "resolve tools drive version '{}' for sandbox {}",
                common.tools_drive_version, self.id
            )
        })?;
        let tools_drive_path = fs::canonicalize(&tools_drive_path).with_context(|| {
            format!(
                "open tools drive version '{}' at {} for sandbox {}",
                common.tools_drive_version,
                tools_drive_path.display(),
                self.id
            )
        })?;
        let firecracker_path = work_dir.join(ROOTFS_DRIVE_PATH);

        std::os::unix::fs::symlink(&tools_drive_path, &firecracker_path).with_context(|| {
            format!(
                "link tools drive version '{}' from {} to {} for sandbox {}",
                common.tools_drive_version,
                tools_drive_path.display(),
                firecracker_path.display(),
                self.id
            )
        })?;
        debug!(
            sandbox_id = %self.id,
            tools_drive_version = %common.tools_drive_version,
            source = %tools_drive_path.display(),
            destination = %firecracker_path.display(),
            "linked tools drive into Firecracker work directory"
        );
        Ok(())
    }

    #[tracing::instrument(skip_all)]
    async fn configure_microvm(
        &self,
        config: &FirecrackerSandboxConfig,
        boot_args: Option<&str>,
        extra_drive_attachments: &[DriveMount],
    ) -> Result<()> {
        self.configure_logger(&config.common).await?;

        self.fc_instance
            .set_machine_config(
                config.mem_size_mib,
                config.vcpu_count,
                false,
                config.common.track_dirty_pages,
            )
            .await?;

        if let Some(cpu_json) = config.common.cpu_config_json.as_deref() {
            if !cpu_json.is_empty() {
                self.fc_instance.set_cpu_config(cpu_json).await?;
            }
        }

        let kernel_image =
            fs::canonicalize(&config.kernel_image).unwrap_or_else(|_| config.kernel_image.clone());
        self.fc_instance
            .set_boot_source(&kernel_image, None, boot_args)
            .await?;

        // Drive 0 (/dev/vda): tools drive as root device, always read-only.
        self.fc_instance
            .add_drive(
                ROOTFS_DRIVE_ID,
                Path::new(ROOTFS_DRIVE_PATH),
                true,
                true,
                false,
                IoEngine::Sync,
                None,
                None,
            )
            .await
            .with_context(|| {
                format!(
                    "attach tools drive version '{}' as {} for fresh sandbox {}",
                    config.common.tools_drive_version, ROOTFS_DRIVE_PATH, self.id
                )
            })?;

        // Drive 1 (/dev/vdb): user image, writable. The disk rate limiter is
        // applied here as pre-boot drive config (rather than a post-start PATCH)
        // so throttling is in force the instant the guest starts issuing I/O.
        self.fc_instance
            .add_drive(
                USER_ROOTFS_DRIVE_ID,
                Path::new(USER_ROOTFS_DRIVE_PATH),
                false,
                false,
                true,
                IoEngine::Async,
                build_disk_rate_limiter(&config.common.disk_rate_limit)?,
                None,
            )
            .await?;

        // Drive 2+ (/dev/vdc...): physical extra drives followed by volume slots.
        // Firecracker cannot add a virtio-block device after snapshot restore,
        // so every volume uses a stable reserved slot from the first boot.
        let physical_count = config.common.physical_extra_drive_count;
        anyhow::ensure!(
            physical_count <= extra_drive_attachments.len(),
            "fresh sandbox expects {physical_count} physical extra drives, but only {} were prepared",
            extra_drive_attachments.len()
        );
        let (physical_drive_attachments, volume_drive_attachments) =
            extra_drive_attachments.split_at(physical_count);
        self.configure_extra_drives(physical_drive_attachments)
            .await?;
        let volume_slots =
            self.prepare_volume_drive_slots(physical_count, config.common.volume_drive_slots)?;
        anyhow::ensure!(
            volume_drive_attachments.len() <= volume_slots.len(),
            "fresh sandbox has more volume drives than reserved volume slots"
        );
        for (slot, drive) in volume_slots.iter().zip(volume_drive_attachments) {
            self.bind_volume_drive_slot(slot, drive).with_context(|| {
                format!(
                    "bind fresh volume {} to reserved drive {}",
                    drive.drive_id, slot.drive_id
                )
            })?;
        }
        self.configure_extra_drives(&volume_slots).await?;

        if self.resources.network_slot.is_some() {
            // Network interface.
            self.fc_instance
                .add_network_interface("eth0", None, "tap0".to_string(), None, None)
                .await
                .context("Failed to add network interface to microVM")?;
        }

        self.configure_mmds_and_balloon(self.resources.network_slot.is_some(), &config.common)
            .await?;

        Ok(())
    }

    /// Configure the pre-boot devices that are independent of the drive layout.
    ///
    /// MMDS metadata carries the sandbox id and envd access token; the balloon
    /// device enables free page reporting so the guest can return unused pages
    /// to the host. Both are required for fresh VMs, so they live in one helper
    /// with a regression test rather than inline in the boot sequence.
    async fn configure_mmds_and_balloon(
        &self,
        network_configured: bool,
        common: &FirecrackerCommonConfig,
    ) -> Result<()> {
        if network_configured {
            // MMDS
            self.fc_instance
                .set_mmds_config("eth0")
                .await
                .context("Failed to set MMDS network configuration")?;
            let mmds_metadata = self.mmds_metadata(common);
            self.fc_instance.set_mmds(&mmds_metadata).await?;
        }

        if let Some(device) = common.vsock.as_ref() {
            self.fc_instance
                .set_vsock(device.guest_cid, &device.uds_path)
                .await?;
        }

        // ── Balloon: free page reporting + statistics queue ──
        // Paired with DAMON reclaim (kernel boot args): DAMON reclaims cold
        // pagecache pages inside the guest, and the balloon device reports the
        // resulting free pages to the host VMM so it can release physical memory.
        //
        // The statistics queue is enabled whenever an interval is configured,
        // even with the controller disabled, because Firecracker cannot enable
        // it after boot: baking it into the golden means enabling the
        // controller later needs no rebake. `0` leaves it off for this VM.
        self.fc_instance
            .set_balloon(common.memory_autoscaling.stats_interval_s as u32)
            .await?;

        Ok(())
    }

    async fn configure_extra_drives(&self, extra_drive_attachments: &[DriveMount]) -> Result<()> {
        for drive in extra_drive_attachments {
            self.fc_instance
                .add_drive(
                    &drive.drive_id,
                    &drive.attachment_path,
                    false,
                    drive.read_only,
                    drive.direct,
                    IoEngine::Async,
                    None,
                    drive.cache_type,
                )
                .await
                .with_context(|| format!("Failed to add extra drive {}", drive.drive_id))?;
        }

        Ok(())
    }

    fn prepare_volume_drive_slots(
        &self,
        physical_extra_drive_count: usize,
        count: usize,
    ) -> Result<Vec<DriveMount>> {
        let mut slots = Vec::with_capacity(count);
        for index in 0..count {
            let drive_id = volume_drive_slot_id(index);
            let attachment_name = format!("{drive_id}.img");
            let attachment_path = self.work_dir.path().join(&attachment_name);
            let file = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&attachment_path)
                .with_context(|| {
                    format!("create reserved volume drive {}", attachment_path.display())
                })?;
            file.set_len(VOLUME_DRIVE_PLACEHOLDER_SIZE)
                .with_context(|| {
                    format!("size reserved volume drive {}", attachment_path.display())
                })?;
            slots.push(DriveMount {
                drive_id,
                attachment_path: PathBuf::from(attachment_name),
                read_only: false,
                cache_type: None,
                direct: true,
            });
        }
        anyhow::ensure!(
            physical_extra_drive_count + slots.len() <= MAX_EXTRA_DRIVES,
            "{} physical extra drives plus {} volume slots exceed Firecracker's {}-drive limit",
            physical_extra_drive_count,
            slots.len(),
            MAX_EXTRA_DRIVES
        );
        Ok(slots)
    }

    fn bind_volume_drive_slot(&self, slot: &DriveMount, drive: &DriveMount) -> Result<()> {
        let slot_path = self.work_dir.path().join(&slot.attachment_path);
        fs::remove_file(&slot_path)
            .with_context(|| format!("remove reserved volume drive {}", slot_path.display()))?;
        std::os::unix::fs::symlink(&drive.attachment_path, &slot_path).with_context(|| {
            format!(
                "link reserved volume drive {} to {}",
                slot_path.display(),
                drive.attachment_path.display()
            )
        })
    }

    async fn prepare_snapshot_backing_drives(
        &mut self,
        extra_drives: &[ExtraDrive],
        mode: impl Fn(usize) -> ExtraDrivePrepareMode,
    ) -> Result<Vec<DriveMount>> {
        if extra_drives.is_empty() {
            self.resources.extra_drive_runtimes.clear();
            return Ok(Vec::new());
        }

        let global_config = ConfigManager::global_config();
        let ublk_config = &global_config.ublk;
        let overlaybd_global = ublk_config.overlaybd.global_config_path.clone();
        let runtime_upper_mode = ublk_config.overlaybd.runtime_upper_mode;
        let prepared_extra_drives = prepare_extra_drives(
            extra_drives,
            &self.id.to_string(),
            &overlaybd_global,
            self.work_dir.path(),
            runtime_upper_mode,
            mode,
        )
        .await?;
        let (attachments, extra_drive_runtimes) = prepared_extra_drives.into_parts();
        self.resources.extra_drive_runtimes = extra_drive_runtimes;
        Ok(attachments)
    }

    async fn snapshot_extra_drives(&self, snapshot_dir: &Path) -> Result<Vec<ExtraDrive>> {
        // Only OverlayBD drives are captured into a snapshot. Managed drives
        // are engine-owned resources with no portable artifact and are
        // rejected before public snapshot publication; excluding them here
        // never leaves a captured managed slot behind because snapshot/fork
        // refuse while one is attached.
        let overlaybd_drives: Vec<&ExtraDrive> = self
            .launch
            .common()
            .extra_drives
            .iter()
            .filter(|drive| drive.image_config_path().is_some())
            .collect();
        if overlaybd_drives.is_empty() {
            return Ok(Vec::new());
        }
        if overlaybd_drives.len() != self.resources.extra_drive_runtimes.len() {
            bail!(
                "extra drive bookkeeping mismatch: {} overlaybd drives but {} prepared devices",
                overlaybd_drives.len(),
                self.resources.extra_drive_runtimes.len()
            );
        }

        let mut snapped = Vec::with_capacity(overlaybd_drives.len());
        for (drive, runtime) in overlaybd_drives
            .iter()
            .zip(self.resources.extra_drive_runtimes.iter())
        {
            let persistent_output_dir = drive.snapshot_output_dir();
            let output_dir = persistent_output_dir.map_or_else(
                || snapshot_dir.join("drives").join(drive.drive_id()),
                PathBuf::from,
            );
            // A volume reuses its backing directory across pauses. Preserve every
            // sealed upper under a unique name so a later restack cannot overwrite
            // a lower that is still referenced by image.json.
            let snapshot_layer_file_name = persistent_output_dir.map_or_else(
                || "snapshot.commit".to_owned(),
                |_| format!("snapshot-{}.commit", Uuid::now_v7().simple()),
            );
            let snapshot_image_config_path = restack_snapshot_overlaybd_device(
                &runtime.device,
                drive.read_only(),
                &runtime.image_config_path,
                &output_dir,
                &snapshot_layer_file_name,
                "drive",
            )
            .await
            .with_context(|| format!("snapshot extra drive '{}'", drive.drive_id()))?;
            snapped.push(
                drive
                    .with_image_config_path(snapshot_image_config_path)
                    .try_with_virtual_size(runtime.actual_virtual_size)?,
            );
        }

        Ok(snapped)
    }

    /// Merge captured OverlayBD backings into the configured drive list
    /// without reordering device slots.
    fn merge_snapshot_extra_drives(
        launch_drives: &[ExtraDrive],
        captured_drives: &[ExtraDrive],
    ) -> Vec<ExtraDrive> {
        let captured_by_id: HashMap<&str, &ExtraDrive> = captured_drives
            .iter()
            .map(|drive| (drive.drive_id(), drive))
            .collect();
        let mut merged = Vec::with_capacity(launch_drives.len());
        for drive in launch_drives {
            if drive.is_managed() {
                merged.push(drive.clone());
            } else if let Some(captured) = captured_by_id.get(drive.drive_id()) {
                merged.push((*captured).clone());
            } else {
                merged.push(drive.clone());
            }
        }
        // Defensive: never silently drop a captured drive that is missing from
        // the configured list. Appending keeps it addressable on resume rather
        // than letting device slots silently shift.
        for drive in captured_drives {
            if !merged
                .iter()
                .any(|merged| merged.drive_id() == drive.drive_id())
            {
                merged.push(drive.clone());
            }
        }
        merged
    }

    fn has_writable_persistent_volumes(&self) -> bool {
        self.launch
            .common()
            .extra_drives
            .iter()
            .any(|drive| !drive.read_only() && drive.snapshot_output_dir().is_some())
    }

    async fn snapshot_persistent_volume_drives(&self) -> Result<()> {
        let extra_drives = &self.launch.common().extra_drives;
        let overlaybd_drives: Vec<&ExtraDrive> = extra_drives
            .iter()
            .filter(|drive| drive.image_config_path().is_some())
            .collect();
        anyhow::ensure!(
            overlaybd_drives.len() == self.resources.extra_drive_runtimes.len(),
            "extra drive bookkeeping mismatch: {} OverlayBD drives but {} prepared devices",
            overlaybd_drives.len(),
            self.resources.extra_drive_runtimes.len()
        );

        for (drive, runtime) in overlaybd_drives
            .iter()
            .zip(&self.resources.extra_drive_runtimes)
        {
            let Some(output_dir) = drive.snapshot_output_dir() else {
                continue;
            };
            if drive.read_only() {
                continue;
            }
            let snapshot_layer_file_name = format!("snapshot-{}.commit", Uuid::now_v7().simple());
            restack_snapshot_overlaybd_device(
                &runtime.device,
                false,
                &runtime.image_config_path,
                output_dir,
                &snapshot_layer_file_name,
                "volume",
            )
            .await
            .with_context(|| format!("snapshot persistent volume '{}'", drive.drive_id()))?;
        }
        Ok(())
    }

    fn runtime_image_config_paths(&self) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        if let Some(tools) = &self.resources.tools_ublk_device {
            paths.push(tools.image_config_path().to_path_buf());
        }
        if let Some(rootfs_runtime) = &self.resources.rootfs_runtime {
            paths.push(rootfs_runtime.image_config_path.clone());
        }
        paths.extend(
            self.resources
                .extra_drive_runtimes
                .iter()
                .map(|runtime| runtime.image_config_path.clone()),
        );
        paths
    }
}

const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;

fn damon_monitor_region(mem_size_mib: u32, arch: &str) -> Option<(u64, u64)> {
    let memory_size = u64::from(mem_size_mib).checked_mul(MIB)?;
    if memory_size == 0 {
        return None;
    }

    match arch {
        "x86_64" => {
            let end = if memory_size <= 3 * GIB {
                memory_size
            } else if memory_size <= 255 * GIB {
                memory_size + GIB
            } else {
                memory_size + 257 * GIB
            };
            Some((4096, end))
        }
        "aarch64" => {
            let end = if memory_size <= 254 * GIB {
                2 * GIB + memory_size
            } else {
                memory_size + 258 * GIB
            };
            Some((2 * GIB, end))
        }
        _ => None,
    }
}

fn add_damon_monitor_region(
    boot_args: Option<String>,
    mem_size_mib: u32,
    arch: &str,
) -> Option<String> {
    let mut args = boot_args?;
    let has_monitor_region = args.split_whitespace().any(|arg| {
        arg.starts_with("damon_reclaim.monitor_region_start=")
            || arg.starts_with("damon_reclaim.monitor_region_end=")
    });
    let use_computed_region = args
        .split_whitespace()
        .any(|arg| arg == "damon_reclaim.monitor_region_start=0")
        && args
            .split_whitespace()
            .any(|arg| arg == "damon_reclaim.monitor_region_end=0");
    if has_monitor_region && !use_computed_region {
        return Some(args);
    }

    let Some((start, end)) = damon_monitor_region(mem_size_mib, arch) else {
        return Some(args);
    };
    if use_computed_region {
        args = args
            .split_whitespace()
            .filter(|arg| {
                *arg != "damon_reclaim.monitor_region_start=0"
                    && *arg != "damon_reclaim.monitor_region_end=0"
            })
            .collect::<Vec<_>>()
            .join(" ");
    }
    Some(format!(
        "{args} damon_reclaim.monitor_region_start={start} damon_reclaim.monitor_region_end={end}"
    ))
}

// ── LaunchMode ───────────────────────────────────────────────────────────────

enum LaunchMode {
    Fresh(FirecrackerSandboxConfig),
    Resume(FirecrackerSnapshotConfig),
}

/// Whether a meter that starts with no saved counters is a new VM or a
/// continuation of a paused sandbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UsageOrigin {
    /// Template create, fork child, or any other brand-new VM: counters start
    /// at zero in generation 1.
    NewVm,
    /// A paused sandbox resumed in place: counters continue from its
    /// checkpoint, or — when the record carries none — restart in a new
    /// generation that signals the loss to the consumer.
    PausedContinuation,
}

/// Format an instant as RFC 3339 with millisecond precision, UTC.
fn usage_timestamp(time: std::time::SystemTime) -> String {
    chrono::DateTime::<chrono::Utc>::from(time).to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// Convert an internal [`UsageSnapshot`] into the wire [`SandboxUsage`].
pub(super) fn usage_from_snapshot(
    sandbox_id: SandboxId,
    vcpu_count: u32,
    mem_size_mib: u32,
    snapshot: UsageSnapshot,
    memory_status: Option<SandboxMemoryStatus>,
) -> SandboxUsage {
    let state = match snapshot.state {
        super::usage_meter::MeterLifecycleState::Running => "running",
        super::usage_meter::MeterLifecycleState::Paused => "paused",
        super::usage_meter::MeterLifecycleState::Terminated => "terminated",
    };
    let balloon = memory_status.map(|status| SandboxUsageBalloon {
        policy: match status.policy {
            SandboxMemoryPolicy::Auto => "auto".to_string(),
            SandboxMemoryPolicy::Manual { .. } => "manual".to_string(),
        },
        mode: match status.mode {
            MemoryControllerMode::Enforce => "enforce".to_string(),
            MemoryControllerMode::Observe => "observe".to_string(),
        },
        target_mib: status.target_balloon_mib,
        observed_target_mib: status.observed_target_mib,
        actual_mib: status.actual_balloon_mib,
        stats_available: status.stats_available,
        stats_age_ms: status.stats_age_ms,
    });
    SandboxUsage {
        sandbox_id: sandbox_id.to_string(),
        meter_version: snapshot.meter_version,
        meter_generation: snapshot.meter_generation,
        state: state.to_string(),
        started_at: usage_timestamp(snapshot.started_at),
        sampled_at: usage_timestamp(snapshot.sampled_at),
        terminated_at: snapshot.terminated_at.map(usage_timestamp),
        running_ms: snapshot.running_ms,
        vcpu_count,
        configured_memory_mib: mem_size_mib,
        cpu: SandboxUsageCpu {
            usage_usec: snapshot.cpu.usage_usec,
            user_usec: snapshot.cpu.user_usec,
            system_usec: snapshot.cpu.system_usec,
            guest_usec: snapshot.cpu.guest_usec,
        },
        memory: SandboxUsageMemory {
            resident_bytes: snapshot.memory.resident_bytes,
            anon_bytes: snapshot.memory.anon_bytes,
            file_bytes: snapshot.memory.file_bytes,
            shmem_bytes: snapshot.memory.shmem_bytes,
            swap_bytes: snapshot.memory.swap_bytes,
            private_bytes: snapshot.memory.private_bytes,
            peak_resident_bytes: snapshot.memory.peak_resident_bytes,
            high_water_bytes: snapshot.memory.high_water_bytes,
            resident_byte_seconds: snapshot.memory.resident_byte_seconds.to_string(),
            private_byte_seconds: snapshot.memory.private_byte_seconds.to_string(),
            balloon,
        },
        sampling: SandboxUsageSampling {
            interval_ms: snapshot.sampling.interval_ms,
            samples: snapshot.sampling.samples,
            failed_samples: snapshot.sampling.failed_samples,
            late_samples: snapshot.sampling.late_samples,
            max_gap_ms: snapshot.sampling.max_gap_ms,
            degraded: snapshot.sampling.degraded,
        },
    }
}

/// vCPUs a launch was configured with (0 on a resume, where the shape comes
/// from the restored VM and is re-read from Firecracker after start).
fn launch_vcpu_count(launch: &LaunchMode) -> u32 {
    match launch {
        LaunchMode::Fresh(config) => config.vcpu_count,
        LaunchMode::Resume(_) => 0,
    }
}

/// Guest memory in MiB a launch was configured with.
fn launch_mem_size_mib(launch: &LaunchMode) -> u32 {
    match launch {
        LaunchMode::Fresh(config) => config.mem_size_mib,
        LaunchMode::Resume(config) => (config.mem_virtual_size / (1024 * 1024)) as u32,
    }
}

impl LaunchMode {
    fn common(&self) -> &FirecrackerCommonConfig {
        match self {
            LaunchMode::Fresh(config) => &config.common,
            LaunchMode::Resume(config) => &config.common,
        }
    }

    fn managed_snapshot_root(&self) -> Option<Arc<PersistentSnapshotRootGuard>> {
        match self {
            LaunchMode::Fresh(_) => None,
            LaunchMode::Resume(config) => config.managed_snapshot_root.clone(),
        }
    }

    fn validate(&self) -> Result<()> {
        match self {
            LaunchMode::Fresh(config) => config.validate(),
            LaunchMode::Resume(config) => config.validate(),
        }
    }
}

/// Copy a file using reflink (CoW) if available, falling back to a full copy.
async fn copy_cow(src: &Path, dst: &Path) -> Result<()> {
    let src = src.to_path_buf();
    let dst = dst.to_path_buf();
    let span = tracing::Span::current();
    // File copying can be multi-GB on snapshot paths, so keep the whole
    // reflink-or-copy fallback on a blocking thread.
    tokio::task::spawn_blocking(move || {
        let _entered = span.entered();
        let mut cmd = std::process::Command::new("cp");
        if cfg!(target_os = "linux") {
            cmd.arg("--reflink=auto");
        }
        let status = cmd.arg(&src).arg(&dst).status();
        if let Ok(s) = status {
            if s.success() {
                return Ok(());
            }
        }
        tracing::warn!(?src, ?dst, "reflink unavailable, falling back to full copy");
        fs::copy(&src, &dst)?;
        Ok(())
    })
    .await
    .context("copy_cow task failed")?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cfg::ToolsConfig;
    use crate::sandbox::{SandboxAccessTokenGenerator, SandboxExecutor};
    use crate::snapshot::{CommittedSnapshot, RunnableSnapshot, SnapshotRecord};
    use std::collections::HashMap;

    fn fresh_config() -> FirecrackerSandboxConfig {
        FirecrackerSandboxConfig::new(
            "firecracker".into(),
            "vmlinux.bin".into(),
            "0.1.0".to_string(),
            "user-image.json".into(),
        )
    }

    #[test]
    fn damon_monitor_region_follows_firecracker_memory_layout() {
        assert_eq!(damon_monitor_region(1024, "x86_64"), Some((4096, GIB)));
        assert_eq!(damon_monitor_region(3072, "x86_64"), Some((4096, 3 * GIB)));
        assert_eq!(
            damon_monitor_region(3073, "x86_64"),
            Some((4096, 4 * GIB + MIB))
        );
        assert_eq!(damon_monitor_region(4096, "x86_64"), Some((4096, 5 * GIB)));
        assert_eq!(damon_monitor_region(8192, "x86_64"), Some((4096, 9 * GIB)));
        assert_eq!(
            damon_monitor_region(255 * 1024, "x86_64"),
            Some((4096, 256 * GIB))
        );
        assert_eq!(
            damon_monitor_region(255 * 1024 + 1, "x86_64"),
            Some((4096, 512 * GIB + MIB))
        );
        assert_eq!(
            damon_monitor_region(u32::MAX, "x86_64"),
            Some((4096, u64::from(u32::MAX) * MIB + 257 * GIB))
        );

        assert_eq!(
            damon_monitor_region(1024, "aarch64"),
            Some((2 * GIB, 3 * GIB))
        );
        assert_eq!(
            damon_monitor_region(254 * 1024, "aarch64"),
            Some((2 * GIB, 256 * GIB))
        );
        assert_eq!(
            damon_monitor_region(254 * 1024 + 1, "aarch64"),
            Some((2 * GIB, 512 * GIB + MIB))
        );
        assert_eq!(
            damon_monitor_region(u32::MAX, "aarch64"),
            Some((2 * GIB, u64::from(u32::MAX) * MIB + 258 * GIB))
        );
        assert_eq!(damon_monitor_region(0, "x86_64"), None);
        assert_eq!(damon_monitor_region(1024, "riscv64"), None);
    }

    #[test]
    fn damon_monitor_region_is_added_only_when_needed() {
        for args in [
            "console=ttyS0",
            "console=ttyS0 damon_reclaim.enabled=Y",
            "console=ttyS0 damon_reclaim.enabled=N",
        ] {
            let expected = format!(
                "{args} damon_reclaim.monitor_region_start=4096 \
                 damon_reclaim.monitor_region_end=5368709120"
            );
            assert_eq!(
                add_damon_monitor_region(Some(args.to_string()), 4096, "x86_64").as_deref(),
                Some(expected.as_str())
            );
        }

        for unchanged in [
            "damon_reclaim.enabled=Y damon_reclaim.monitor_region_start=1234",
            "damon_reclaim.enabled=Y damon_reclaim.monitor_region_end=5678",
            "damon_reclaim.monitor_region_start=1234 damon_reclaim.monitor_region_end=5678",
        ] {
            assert_eq!(
                add_damon_monitor_region(Some(unchanged.to_string()), 4096, "x86_64").as_deref(),
                Some(unchanged)
            );
        }

        assert_eq!(
            add_damon_monitor_region(
                Some(
                    "console=ttyS0 damon_reclaim.monitor_region_start=0 \
                     damon_reclaim.monitor_region_end=0"
                        .to_string()
                ),
                4096,
                "x86_64"
            )
            .as_deref(),
            Some(
                "console=ttyS0 damon_reclaim.monitor_region_start=4096 \
                 damon_reclaim.monitor_region_end=5368709120"
            )
        );

        assert_eq!(
            add_damon_monitor_region(Some("console=ttyS0".to_string()), 4096, "riscv64"),
            Some("console=ttyS0".to_string())
        );
        assert_eq!(add_damon_monitor_region(None, 4096, "x86_64"), None);
    }

    #[tokio::test]
    async fn disabled_firecracker_logging_creates_no_serial_files() -> Result<()> {
        for level in [None, Some(""), Some(" \t ")] {
            for persistent in [false, true] {
                let root = TempDir::new()?;
                let serial_root = root.path().join("serial");
                let mut config = fresh_config();
                config.common.firecracker_work_base_dir = Some(root.path().join("work"));
                config.common.serial_output_base_dir = persistent.then(|| serial_root.clone());
                config.common.firecracker_log_level = level.map(str::to_owned);
                let mut sandbox = FirecrackerSandbox::new(config)?;
                sandbox.configure_logger(sandbox.launch.common()).await?;
                for (stdout, stderr) in [
                    sandbox.firecracker_stdio_paths(),
                    warm_stdio_paths(sandbox.work_dir.path(), logging_enabled(level)),
                ] {
                    sandbox
                        .fc_instance
                        .spawn_with_netns(
                            Path::new("/bin/true"),
                            stdout.as_deref(),
                            stderr.as_deref(),
                            None,
                        )
                        .await?;
                    sandbox
                        .fc_instance
                        .stop(std::time::Duration::from_secs(1))
                        .await?;
                    relocate_warm_log(stdout.as_deref(), &sandbox.firecracker_stdout_path())?;
                    relocate_warm_log(stderr.as_deref(), &sandbox.firecracker_stderr_path())?;
                }

                assert!(!sandbox
                    .work_dir
                    .path()
                    .join("firecracker-stdout.log")
                    .exists());
                assert!(!sandbox
                    .work_dir
                    .path()
                    .join("firecracker-stderr.log")
                    .exists());
                assert!(
                    !serial_root.exists(),
                    "disabled logging created a serial root"
                );
                assert!(!sandbox.default_log_dir().exists());
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn enabled_firecracker_logging_captures_cold_and_warm_output() -> Result<()> {
        for warm in [false, true] {
            let root = TempDir::new()?;
            let mut config = fresh_config();
            config.common.firecracker_work_base_dir = Some(root.path().join("work"));
            config.common.serial_output_base_dir = Some(root.path().join("serial"));
            config.common.firecracker_log_level = Some(" Info ".to_owned());
            let mut sandbox = FirecrackerSandbox::new(config)?;
            let (stdout, stderr) = if warm {
                warm_stdio_paths(sandbox.work_dir.path(), true)
            } else {
                sandbox.firecracker_stdio_paths()
            };

            // echo accepts the Firecracker arguments and writes them to stdout.
            sandbox
                .fc_instance
                .spawn_with_netns(
                    Path::new("/bin/echo"),
                    stdout.as_deref(),
                    stderr.as_deref(),
                    None,
                )
                .await?;
            let err = sandbox
                .fc_instance
                .wait_for_ready(
                    std::time::Duration::from_secs(1),
                    std::time::Duration::from_millis(1),
                )
                .await
                .expect_err("echo exits without creating an API socket");
            assert!(err.to_string().contains("exited before its API socket"));
            sandbox
                .fc_instance
                .stop(std::time::Duration::from_secs(1))
                .await?;

            relocate_warm_log(stdout.as_deref(), &sandbox.firecracker_stdout_path())?;
            relocate_warm_log(stderr.as_deref(), &sandbox.firecracker_stderr_path())?;
            assert!(fs::read_to_string(sandbox.firecracker_stdout_path())?.contains("--api-sock"));
            assert!(sandbox.firecracker_stderr_path().is_file());
        }
        Ok(())
    }

    #[test]
    fn explicit_firecracker_stdio_enables_only_the_requested_stream() -> Result<()> {
        for capture_stdout in [false, true] {
            let root = TempDir::new()?;
            let destination = root.path().join("capture");
            let mut config = fresh_config();
            config.common.firecracker_work_base_dir = Some(root.path().join("work"));
            config.common.stdout_path = capture_stdout.then(|| destination.clone());
            config.common.stderr_path = (!capture_stdout).then(|| destination.clone());
            let sandbox = FirecrackerSandbox::new(config)?;
            let (stdout, stderr) = sandbox.firecracker_stdio_paths();
            assert_eq!(
                stdout,
                capture_stdout.then(|| destination.join("firecracker-stdout.log"))
            );
            assert_eq!(
                stderr,
                (!capture_stdout).then(|| destination.join("firecracker-stderr.log"))
            );
        }
        Ok(())
    }

    #[test]
    fn fresh_volume_drives_use_reserved_slots() -> Result<()> {
        let work_base = TempDir::new()?;
        let physical_drive = ExtraDrive::try_new_overlaybd("data", "/tmp/data-image.json", true)?;
        let volume_drive =
            ExtraDrive::try_new_overlaybd("volume", "/tmp/volume-image.json", false)?
                .with_volume_snapshot_output_dir(None);
        let mut config = fresh_config();
        config.common.firecracker_work_base_dir = Some(work_base.path().to_path_buf());
        config.common.extra_drives = vec![volume_drive.clone(), physical_drive.clone()];

        let sandbox = FirecrackerSandbox::new(config)?;
        let common = sandbox.launch.common();

        assert_eq!(common.physical_extra_drive_count, 1);
        assert!(common.volume_drive_slots >= 1);
        assert_eq!(common.extra_drives, vec![physical_drive, volume_drive]);
        assert!(sandbox.initial_guest_drive_mounts.is_empty());
        Ok(())
    }

    #[test]
    fn fresh_read_only_volumes_are_mounted_after_boot() -> Result<()> {
        let work_base = TempDir::new()?;
        let physical_drive = ExtraDrive::try_new_overlaybd("data", "/tmp/data-image.json", true)?;
        let writable_volume =
            ExtraDrive::try_new_overlaybd("volume", "/tmp/volume-image.json", false)?
                .with_volume_snapshot_output_dir(None);
        let read_only_volume =
            ExtraDrive::try_new_overlaybd("image", "/tmp/image-image.json", true)?
                .with_volume_snapshot_output_dir(None);
        let mut config = fresh_config();
        config.common.firecracker_work_base_dir = Some(work_base.path().to_path_buf());
        config.common.extra_drives = vec![
            read_only_volume.clone(),
            physical_drive.clone(),
            writable_volume.clone(),
        ];

        let sandbox = FirecrackerSandbox::new(config)?;

        assert_eq!(
            sandbox.launch.common().extra_drives,
            vec![physical_drive, read_only_volume.clone(), writable_volume]
        );
        assert_eq!(
            sandbox.initial_guest_drive_mounts,
            vec![(1, read_only_volume)]
        );
        assert_eq!(
            build_drives_boot_arg(&sandbox.launch.common().extra_drives),
            Some("agentenv_drives=vdc:/mnt/data,vde:/mnt/volume".to_string())
        );
        Ok(())
    }

    fn overlaybd_config() -> FirecrackerSandboxConfig {
        let mut config = fresh_config();
        config.common.ublk_config = Some(crate::sandbox::ublk::UblkConfig::overlaybd(
            "overlaybd-image.json".into(),
            false,
        ));
        config
    }

    fn rate_limit_cfg() -> crate::cfg::DiskRateLimitConfig {
        crate::cfg::DiskRateLimitConfig {
            enabled: true,
            bandwidth_bytes_per_sec: 0,
            bandwidth_burst_bytes: 0,
            iops: 0,
            iops_burst: 0,
        }
    }

    #[test]
    fn rate_limiter_disabled_returns_none() {
        let mut cfg = rate_limit_cfg();
        cfg.enabled = false;
        cfg.bandwidth_bytes_per_sec = 104_857_600;
        assert!(build_disk_rate_limiter(&cfg).unwrap().is_none());
    }

    #[test]
    fn rate_limiter_enabled_but_all_zero_returns_none() {
        assert!(build_disk_rate_limiter(&rate_limit_cfg())
            .unwrap()
            .is_none());
    }

    #[test]
    fn rate_limiter_bandwidth_size_equals_per_second_rate() {
        let mut cfg = rate_limit_cfg();
        cfg.bandwidth_bytes_per_sec = 104_857_600; // 100 MB/s
        cfg.bandwidth_burst_bytes = 10_485_760;
        let rl = build_disk_rate_limiter(&cfg)
            .unwrap()
            .expect("limiter present");
        let bw = rl.bandwidth.expect("bandwidth bucket");
        // With refill pinned to 1000 ms, bucket size == sustained bytes/sec.
        assert_eq!(bw.refill_time, RATE_LIMIT_REFILL_TIME_MS);
        assert_eq!(bw.size, 104_857_600);
        assert_eq!(bw.one_time_burst, Some(10_485_760));
        assert!(rl.ops.is_none());
    }

    #[test]
    fn rate_limiter_iops_bucket_populated() {
        let mut cfg = rate_limit_cfg();
        cfg.iops = 3000;
        cfg.iops_burst = 500;
        let rl = build_disk_rate_limiter(&cfg)
            .unwrap()
            .expect("limiter present");
        let ops = rl.ops.expect("ops bucket");
        assert_eq!(ops.refill_time, RATE_LIMIT_REFILL_TIME_MS);
        assert_eq!(ops.size, 3000);
        assert_eq!(ops.one_time_burst, Some(500));
        assert!(rl.bandwidth.is_none());
    }

    #[test]
    fn rate_limiter_rejects_values_beyond_i64_range() {
        let mut cfg = rate_limit_cfg();
        cfg.bandwidth_bytes_per_sec = u64::MAX;
        assert!(build_disk_rate_limiter(&cfg).is_err());
    }

    #[test]
    fn reconcile_disabled_makes_both_buckets_disabled() {
        // Firecracker treats an absent bucket in a PATCH as "leave unchanged", so
        // clearing an inherited limiter requires overwriting BOTH buckets with a
        // disabled (size == 0) bucket rather than sending an empty RateLimiter.
        let mut cfg = rate_limit_cfg();
        cfg.enabled = false;
        cfg.bandwidth_bytes_per_sec = 100 << 20;
        cfg.iops = 3000;
        let rl = reconcile_disk_rate_limiter(&cfg).unwrap();
        let bw = rl.bandwidth.expect("bandwidth bucket present");
        let ops = rl.ops.expect("ops bucket present");
        assert_eq!(bw.size, 0);
        assert_eq!(ops.size, 0);
    }

    #[test]
    fn reconcile_bandwidth_only_clears_inherited_iops() {
        // Enabled with bandwidth but no iops: bandwidth gets its configured
        // bucket, while the unset iops dimension is overwritten with a disabled
        // bucket so a snapshot-inherited IOPS limit does not survive the resume.
        let mut cfg = rate_limit_cfg();
        cfg.enabled = true;
        cfg.bandwidth_bytes_per_sec = 100 << 20;
        cfg.iops = 0;
        let rl = reconcile_disk_rate_limiter(&cfg).unwrap();
        let bw = rl.bandwidth.expect("bandwidth bucket present");
        let ops = rl.ops.expect("ops bucket present");
        assert_eq!(bw.refill_time, RATE_LIMIT_REFILL_TIME_MS);
        assert_eq!(bw.size, 100 << 20);
        assert_eq!(ops.size, 0);
    }

    #[test]
    fn reconcile_iops_only_clears_inherited_bandwidth() {
        let mut cfg = rate_limit_cfg();
        cfg.enabled = true;
        cfg.bandwidth_bytes_per_sec = 0;
        cfg.iops = 3000;
        let rl = reconcile_disk_rate_limiter(&cfg).unwrap();
        let bw = rl.bandwidth.expect("bandwidth bucket present");
        let ops = rl.ops.expect("ops bucket present");
        assert_eq!(bw.size, 0);
        assert_eq!(ops.refill_time, RATE_LIMIT_REFILL_TIME_MS);
        assert_eq!(ops.size, 3000);
    }

    #[test]
    fn reconcile_both_dimensions_use_configured_buckets() {
        let mut cfg = rate_limit_cfg();
        cfg.enabled = true;
        cfg.bandwidth_bytes_per_sec = 100 << 20;
        cfg.iops = 3000;
        let rl = reconcile_disk_rate_limiter(&cfg).unwrap();
        let bw = rl.bandwidth.expect("bandwidth bucket present");
        let ops = rl.ops.expect("ops bucket present");
        assert_eq!(bw.refill_time, RATE_LIMIT_REFILL_TIME_MS);
        assert_eq!(bw.size, 100 << 20);
        assert_eq!(ops.refill_time, RATE_LIMIT_REFILL_TIME_MS);
        assert_eq!(ops.size, 3000);
    }

    #[test]
    fn paused_state_image_cache_paths_use_snapshot_artifact_config() {
        let mut common = fresh_config().common;
        common
            .rootfs_image_config
            .as_mut()
            .expect("fresh config has a rootfs")
            .image_config_path = "snapshot/rootfs/image.json".into();
        let state = FirecrackerPausedState::new(FirecrackerSnapshotConfig {
            memory_startup_pack: None,
            common,
            vm_state_path: "snapshot/vm_state.bin".into(),
            mem_overlaybd_config: OverlaybdConfig {
                image_config_path: "snapshot/mem_image.json".into(),
                read_only: true,
                runtime_upper_mode: overlaybd::config::UpperMode::LogStructured,
            },
            mem_virtual_size: 4096,
            managed_snapshot_root: None,
            pack_recording: false,
        });

        assert_eq!(
            state.runtime_artifacts(),
            RuntimeArtifactSet::from_overlaybd_image_configs(vec![PathBuf::from(
                "snapshot/rootfs/image.json"
            )])
        );
    }

    #[test]
    fn snapshot_config_runtime_identity_replaces_source_auth() -> Result<()> {
        let source_id = SandboxId::new();
        let child_id = SandboxId::new();
        let generator = SandboxAccessTokenGenerator::new("fork-test-seed")?;
        let source_token = generator.generate(source_id);
        let child_token = generator.generate(child_id);
        let mut common = fresh_config().common;
        common.mmds_metadata =
            Some(MmdsMetadata::new(source_id, "snapshot").with_access_token(Some(&source_token)));
        common.envd_access_token = Some(source_token.clone());
        let snapshot = FirecrackerSnapshotConfig {
            common,
            vm_state_path: "snapshot/vm_state.bin".into(),
            mem_overlaybd_config: OverlaybdConfig {
                image_config_path: "snapshot/mem_image.json".into(),
                read_only: true,
                runtime_upper_mode: overlaybd::config::UpperMode::LogStructured,
            },
            mem_virtual_size: 4096,
            managed_snapshot_root: None,
            pack_recording: false,
            memory_startup_pack: None,
        };

        let mut launch_config = SandboxLaunchConfig::new(child_id, "snapshot".to_string());
        launch_config.envd_access_token = Some(child_token.clone());
        let child = FirecrackerSandbox::from_paused_state(snapshot, &launch_config)?;
        let common = child.launch.common();
        let metadata = common.mmds_metadata.as_ref().expect("child MMDS metadata");
        let expected =
            MmdsMetadata::new(child_id, "snapshot").with_access_token(Some(&child_token));

        assert_eq!(child.id, child_id);
        assert_eq!(common.envd_access_token.as_ref(), Some(&child_token));
        assert_eq!(metadata.sandbox_id, child_id.to_string());
        assert_eq!(metadata.access_token_hash, expected.access_token_hash);
        assert_ne!(
            metadata.access_token_hash,
            MmdsMetadata::new(source_id, "snapshot")
                .with_access_token(Some(&source_token))
                .access_token_hash
        );
        Ok(())
    }

    #[test]
    fn paused_state_without_tools_drive_version_remains_readable_but_not_resumable() -> Result<()> {
        let temp = TempDir::new()?;
        let vm_state_path = temp.path().join("vm-state.bin");
        let mem_image_path = temp.path().join("mem-image.json");
        let rootfs_image_path = temp.path().join("rootfs-image.json");
        fs::write(&vm_state_path, b"state")?;
        fs::write(&mem_image_path, b"{}")?;
        fs::write(&rootfs_image_path, b"{}")?;

        let mut common = fresh_config().common;
        common.rootfs_virtual_size = Some(4096);
        common
            .rootfs_image_config
            .as_mut()
            .expect("fresh config has a rootfs")
            .image_config_path = rootfs_image_path;
        let mut value = serde_json::to_value(FirecrackerSnapshotConfig {
            memory_startup_pack: None,
            common,
            vm_state_path,
            mem_overlaybd_config: OverlaybdConfig {
                image_config_path: mem_image_path,
                read_only: true,
                runtime_upper_mode: overlaybd::config::UpperMode::LogStructured,
            },
            mem_virtual_size: 4096,
            managed_snapshot_root: None,
            pack_recording: false,
        })?;
        let common = value["common"]
            .as_object_mut()
            .expect("common config must be an object");
        common.remove("tools_drive_version");
        common.insert(
            "tools_drive_path".to_string(),
            serde_json::Value::String("/legacy/node/tools.ext4".to_string()),
        );

        let state = FirecrackerPausedState::decode(PathBuf::new(), value)?;

        assert!(state
            .snapshot_config()
            .common
            .tools_drive_version
            .is_empty());
        let err = state
            .snapshot_config()
            .validate()
            .expect_err("legacy paused state must not resume without a tools drive version");
        assert!(err
            .to_string()
            .contains("sandbox state does not record a tools drive version"));
        Ok(())
    }

    #[test]
    fn executor_requires_running_envd_instance() -> Result<()> {
        let sandbox = FirecrackerSandbox::new(fresh_config())?;
        let err = match SandboxExecutor::executor(&sandbox) {
            Ok(_) => panic!("envd should be missing"),
            Err(err) => err,
        };
        assert!(err.to_string().contains("Sandbox is not running"));
        Ok(())
    }

    #[tokio::test]
    async fn wait_for_ready_requires_envd_instance() -> Result<()> {
        let sandbox = FirecrackerSandbox::new(fresh_config())?;
        let err = sandbox
            .wait_for_ready()
            .await
            .expect_err("envd should be missing");
        assert!(err.to_string().contains("envd instance not initialized"));
        Ok(())
    }

    #[tokio::test]
    async fn stop_without_process_clears_envd_instance() -> Result<()> {
        let mut sandbox = FirecrackerSandbox::new(fresh_config())?;
        sandbox.envd_instance = Some(EnvdInstance::new(
            format!(
                "http://127.0.0.1:{}",
                ToolsConfig::default().control_plane_port
            ),
            None,
        ));

        sandbox.stop().await?;

        assert!(sandbox.envd_instance.is_none());
        Ok(())
    }

    #[test]
    fn host_interaction_ip_reflects_network_slot_state() -> Result<()> {
        let mut sandbox = FirecrackerSandbox::new(fresh_config())?;
        assert_eq!(sandbox.host_interaction_ip(), None);

        let manager = NetworkManager::new(false, 0, 0);
        let slot = manager.allocate_test_slot()?;
        let expected = slot.host_interaction_ip;
        sandbox.resources.network_slot = Some(slot);

        assert_eq!(sandbox.host_interaction_ip(), Some(expected));
        let slot = sandbox
            .resources
            .network_slot
            .take()
            .expect("network slot should still be present");
        manager.release(slot)?;
        Ok(())
    }

    #[test]
    fn work_rootfs_path_uses_overlaybd_symlink_path() -> Result<()> {
        let sandbox = FirecrackerSandbox::new(overlaybd_config())?;
        assert_eq!(
            sandbox.work_rootfs_path(),
            sandbox.work_dir.path().join("user-rootfs")
        );
        assert!(sandbox.uses_overlaybd_ublk());
        Ok(())
    }

    #[test]
    fn build_drives_boot_arg_uses_custom_mount_path() -> Result<()> {
        let drives = vec![
            ExtraDrive::try_new_overlaybd_with_mount_path(
                "data",
                "/tmp/data-image.json",
                true,
                "/workspace/data",
                None::<std::path::PathBuf>,
            )?,
            ExtraDrive::try_new_overlaybd("logs", "/tmp/logs-image.json", true)?,
        ];

        assert_eq!(
            build_drives_boot_arg(&drives),
            Some("agentenv_drives=vdc:/workspace/data,vdd:/mnt/logs".to_string())
        );
        Ok(())
    }

    #[test]
    fn build_drives_boot_arg_includes_sub_path() -> Result<()> {
        let drives = vec![ExtraDrive::try_new_overlaybd_with_mount_path(
            "data",
            "/tmp/data-image.json",
            true,
            "/mnt/data",
            Some("sub/dir"),
        )?];

        assert_eq!(
            build_drives_boot_arg(&drives),
            Some("agentenv_drives=vdc:/mnt/data:sub/dir".to_string())
        );
        Ok(())
    }

    #[test]
    fn build_drives_boot_arg_omits_drives_mounted_after_boot() -> Result<()> {
        let drives = vec![
            ExtraDrive::try_new_overlaybd("image", "/tmp/image.json", true)?
                .with_volume_snapshot_output_dir(None),
        ];

        assert_eq!(build_drives_boot_arg(&drives), None);
        Ok(())
    }

    #[test]
    fn fresh_slot_drives_precede_volumes() -> Result<()> {
        let work_base = TempDir::new()?;
        let volume = ExtraDrive::try_new_overlaybd("volume", "/tmp/volume-image.json", false)?
            .with_volume_snapshot_output_dir(None);
        let slot_drive = ExtraDrive::try_new_overlaybd("data", "/tmp/data-image.json", false)?
            .with_kind(ExtraDriveKind::LaunchSlot);
        let mut config = fresh_config();
        config.common.firecracker_work_base_dir = Some(work_base.path().to_path_buf());
        config.common.extra_drives = vec![volume.clone(), slot_drive.clone()];

        let sandbox = FirecrackerSandbox::new(config)?;

        let common = sandbox.launch.common();
        assert_eq!(common.physical_extra_drive_count, 0);
        assert_eq!(common.extra_drives, vec![slot_drive, volume]);
        Ok(())
    }

    #[test]
    fn snapshot_launch_adds_drives_after_committed_slot_drives() -> Result<()> {
        let committed_drive = crate::snapshot::ResolvedAttachedDrive::Overlaybd {
            drive_id: "data".to_owned(),
            image_config_path: "/tmp/data-image.json".into(),
            read_only: false,
            virtual_size: 4096,
            mount_path: ExtraDrive::default_mount_path("data"),
            sub_path: None,
        };
        let snapshot = RunnableSnapshot::from_test_slot_drive_manifest(
            SnapshotRecord::mock_ready(CommittedSnapshot::mock()),
            vec![committed_drive],
        );
        let volume = ExtraDrive::try_new_overlaybd("volume", "/tmp/volume-image.json", false)?
            .with_volume_snapshot_output_dir(None);
        let launch_config = SandboxLaunchConfig {
            sandbox_id: SandboxId::new(),
            snapshot_id: "tpl-test".to_string(),
            extra_drives: vec![volume.clone()],
            ..SandboxLaunchConfig::default()
        };

        let snapshot_config =
            FirecrackerSandbox::snapshot_config_for_launch(&snapshot, &launch_config)?;

        assert_eq!(snapshot_config.common.physical_extra_drive_count, 0);
        assert_eq!(
            snapshot_config
                .common
                .extra_drives
                .iter()
                .map(ExtraDrive::kind)
                .collect::<Vec<_>>(),
            vec![ExtraDriveKind::LaunchSlot, ExtraDriveKind::Volume]
        );
        assert_eq!(
            FirecrackerSandbox::initial_guest_drive_mounts_for_snapshot_launch(
                &snapshot_config,
                &launch_config
            ),
            vec![(1, volume.clone())]
        );

        let free_slots = snapshot.manifest().free_drive_slots();
        let too_many = SandboxLaunchConfig {
            extra_drives: vec![volume.clone(); free_slots + 1],
            ..launch_config.clone()
        };
        assert!(FirecrackerSandbox::snapshot_config_for_launch(&snapshot, &too_many).is_err());

        let slot_drive = ExtraDrive::try_new_overlaybd("logs", "/tmp/logs-image.json", false)?
            .with_kind(ExtraDriveKind::LaunchSlot);
        for extra_drives in [
            vec![ExtraDrive::try_new_overlaybd(
                "logs",
                "/tmp/logs-image.json",
                false,
            )?],
            vec![volume, slot_drive],
        ] {
            let invalid = SandboxLaunchConfig {
                extra_drives,
                ..launch_config.clone()
            };
            assert!(FirecrackerSandbox::snapshot_config_for_launch(&snapshot, &invalid).is_err());
        }
        Ok(())
    }

    #[test]
    fn from_snapshot_merges_launch_env_over_snapshot_env() -> Result<()> {
        let mut snapshot_env_vars = HashMap::new();
        snapshot_env_vars.insert("FROM_SNAPSHOT".to_string(), "true".to_string());
        snapshot_env_vars.insert("SHARED_KEY".to_string(), "snapshot".to_string());
        let record = SnapshotRecord {
            id: crate::snapshot::SnapshotId::generate(),
            ..SnapshotRecord::mock_ready(CommittedSnapshot {
                context: crate::snapshot::CommandContext::new(snapshot_env_vars, "/"),
                ..CommittedSnapshot::mock()
            })
        };
        let snapshot = RunnableSnapshot::from_test_manifest(record, Vec::new());
        let launch_config = SandboxLaunchConfig {
            env_vars: Some(HashMap::from([
                ("FROM_LAUNCH".to_string(), "true".to_string()),
                ("SHARED_KEY".to_string(), "launch".to_string()),
            ])),
            sandbox_id: SandboxId::new(),
            snapshot_id: "tpl-test".to_string(),
            network: None,
            extra_mmds: serde_json::Map::new(),
            extra_drives: Vec::new(),
            captured_extra_drives: 0,
            custom_extension_params: None,
            envd_access_token: None,
            source_envd_access_token: None,
        };

        let snapshot_config =
            FirecrackerSandbox::snapshot_config_for_launch(&snapshot, &launch_config)
                .expect("snapshot launch config should merge env vars");
        let env_vars = snapshot_config
            .common
            .env_vars
            .as_ref()
            .expect("env vars should be present after merge");
        assert_eq!(env_vars.get("FROM_SNAPSHOT"), Some(&"true".to_string()));
        assert_eq!(env_vars.get("FROM_LAUNCH"), Some(&"true".to_string()));
        assert_eq!(env_vars.get("SHARED_KEY"), Some(&"launch".to_string()));
        Ok(())
    }

    /// Build custom extension params from a JSON object literal.
    fn params(value: serde_json::Value) -> CustomExtensionParams {
        value
            .as_object()
            .expect("params must be a JSON object")
            .clone()
    }

    #[test]
    fn from_snapshot_custom_extension_params_launch_overrides_snapshot() -> Result<()> {
        let record = SnapshotRecord {
            id: crate::snapshot::SnapshotId::generate(),
            ..SnapshotRecord::mock_ready(CommittedSnapshot {
                custom_extension_params: Some(params(serde_json::json!({"from": "snapshot"}))),
                ..CommittedSnapshot::mock()
            })
        };
        let snapshot = RunnableSnapshot::from_test_manifest(record, Vec::new());

        // Launch-provided value wins over the snapshot-persisted one.
        let launch_config = SandboxLaunchConfig {
            sandbox_id: SandboxId::new(),
            snapshot_id: "tpl-test".to_string(),
            custom_extension_params: Some(params(serde_json::json!({"from": "launch"}))),
            ..SandboxLaunchConfig::default()
        };
        let snapshot_config =
            FirecrackerSandbox::snapshot_config_for_launch(&snapshot, &launch_config)?;
        assert_eq!(
            snapshot_config.common.custom_extension_params,
            Some(params(serde_json::json!({"from": "launch"})))
        );

        // Without a launch value, the snapshot's persisted config is inherited.
        let launch_config = SandboxLaunchConfig {
            sandbox_id: SandboxId::new(),
            snapshot_id: "tpl-test".to_string(),
            ..SandboxLaunchConfig::default()
        };
        let snapshot_config =
            FirecrackerSandbox::snapshot_config_for_launch(&snapshot, &launch_config)?;
        assert_eq!(
            snapshot_config.common.custom_extension_params,
            Some(params(serde_json::json!({"from": "snapshot"})))
        );
        Ok(())
    }

    const MANAGED_TEST_ID: &str = "00000000-0000-4000-8000-000000000001";

    fn managed_test_drive() -> ExtraDrive {
        ExtraDrive::try_new_managed(
            MANAGED_TEST_ID,
            false,
            ExtraDrive::default_mount_path(MANAGED_TEST_ID),
            None::<PathBuf>,
        )
        .expect("managed test drive")
    }

    #[test]
    fn managed_drive_snapshot_and_fork_are_refused_while_sandbox_stays_live() -> Result<()> {
        let temp = TempDir::new()?;
        let mut config = fresh_config();
        config.common.firecracker_work_base_dir = Some(temp.path().join("work"));
        config.common.extra_drives = vec![managed_test_drive()];
        let sandbox = FirecrackerSandbox::new_with_id(config, SandboxId::new())?;

        let error = sandbox
            .reject_managed_drive_snapshot()
            .expect_err("snapshot/fork must refuse an attached managed drive");
        assert!(
            !error.is_terminal() && error.is_refused(),
            "refusal must be a non-terminal client refusal"
        );
        let message = error.to_string();
        assert!(message.contains("managed drives attached"), "{message}");
        assert!(message.contains(MANAGED_TEST_ID), "{message}");
        Ok(())
    }

    #[test]
    fn fork_child_can_append_a_managed_drive_into_reserved_slots() -> Result<()> {
        let mut common = fresh_config().common;
        common.physical_extra_drive_count = 0;
        common.volume_drive_slots = 2;
        let snapshot = FirecrackerSnapshotConfig {
            common,
            vm_state_path: "snapshot/vm_state.bin".into(),
            mem_overlaybd_config: OverlaybdConfig {
                image_config_path: "snapshot/mem_image.json".into(),
                read_only: true,
                runtime_upper_mode: overlaybd::config::UpperMode::LogStructured,
            },
            mem_virtual_size: 4096,
            managed_snapshot_root: None,
            pack_recording: false,
            memory_startup_pack: None,
        };
        let child = SandboxForkSpec {
            sandbox_id: SandboxId::new(),
            envd_access_token: None,
            extra_drives: vec![managed_test_drive()],
            replace_drive_ids: Vec::new(),
        };

        let (config, captured_tail) = snapshot_config_for_fork(&snapshot, &child)?;

        assert_eq!(captured_tail, 0, "a new fork drive is not captured state");
        assert_eq!(config.common.extra_drives.len(), 1);
        assert_eq!(
            config.common.extra_drives[0].managed_drive_id(),
            Some(MANAGED_TEST_ID)
        );
        assert_eq!(config.common.physical_extra_drive_count, 0);
        Ok(())
    }

    #[test]
    fn fork_child_of_source_with_read_only_volume_builds_on_its_captured_slot() -> Result<()> {
        let temp = TempDir::new()?;
        std::fs::create_dir_all(temp.path().join("work"))?;
        let volume = ExtraDrive::try_new_overlaybd("image", "/tmp/image-image.json", true)?
            .with_volume_snapshot_output_dir(None);
        let mut common = fresh_config().common;
        common.firecracker_work_base_dir = Some(temp.path().join("work"));
        common.physical_extra_drive_count = 0;
        common.volume_drive_slots = 1;
        common.extra_drives = vec![volume];
        let snapshot = FirecrackerSnapshotConfig {
            common,
            vm_state_path: "snapshot/vm_state.bin".into(),
            mem_overlaybd_config: OverlaybdConfig {
                image_config_path: "snapshot/mem_image.json".into(),
                read_only: true,
                runtime_upper_mode: overlaybd::config::UpperMode::LogStructured,
            },
            mem_virtual_size: 4096,
            managed_snapshot_root: None,
            pack_recording: false,
            memory_startup_pack: None,
        };
        let child = SandboxForkSpec {
            sandbox_id: SandboxId::new(),
            envd_access_token: None,
            extra_drives: Vec::new(),
            replace_drive_ids: Vec::new(),
        };

        let (child_snapshot, captured_tail) = snapshot_config_for_fork(&snapshot, &child)?;
        assert_eq!(
            captured_tail, 1,
            "the read-only volume already occupies its captured slot"
        );
        let sandbox = FirecrackerSandbox::from_snapshot_config_with_override(
            child_snapshot,
            child.sandbox_id,
            None,
        )?;
        assert_eq!(sandbox.captured_extra_drives, 1);
        assert!(
            sandbox.initial_guest_drive_mounts.is_empty(),
            "a captured read-only volume must not be mounted again in the child"
        );
        Ok(())
    }

    #[tokio::test]
    async fn wait_for_ready_runs_envd_init_before_any_reseal_upload() -> Result<()> {
        // Drives the production readiness path, not just the reseal seam: a
        // restored envd still holds the source token until `init`, so an upload
        // that reached `/files` first would be rejected with 401. If the call
        // site ever moves the reseal before init (or drops init), this records
        // `/files` first and fails.
        use axum::{
            http::StatusCode,
            routing::{get, post},
            Router,
        };
        use std::sync::{Arc, Mutex};

        let events: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
        let init_events = events.clone();
        let files_events = events.clone();
        let app = Router::new()
            .route("/health", get(|| async { StatusCode::OK }))
            .route(
                "/init",
                post(move || {
                    let events = init_events.clone();
                    async move {
                        events.lock().unwrap().push("init");
                        StatusCode::NO_CONTENT
                    }
                }),
            )
            .route(
                "/files",
                post(move || {
                    let events = files_events.clone();
                    async move {
                        events.lock().unwrap().push("files");
                        (StatusCode::UNAUTHORIZED, "clone token not installed yet")
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let server = tokio::spawn(async move { axum::serve(listener, app).await });

        let snapshot = FirecrackerSnapshotConfig {
            common: fresh_config().common,
            vm_state_path: "snapshot/vm_state.bin".into(),
            mem_overlaybd_config: OverlaybdConfig {
                image_config_path: "snapshot/mem_image.json".into(),
                read_only: true,
                runtime_upper_mode: overlaybd::config::UpperMode::LogStructured,
            },
            mem_virtual_size: 4096,
            managed_snapshot_root: None,
            pack_recording: false,
            memory_startup_pack: None,
        };
        let clone_token =
            SandboxAccessTokenGenerator::new("wait-for-ready-ordering")?.generate(SandboxId::new());
        let mut sandbox = FirecrackerSandbox::from_snapshot_config_with_override(
            snapshot,
            SandboxId::new(),
            Some(clone_token.clone()),
        )?;
        sandbox.envd_instance = Some(EnvdInstance::new(
            format!("http://{address}"),
            Some(clone_token),
        ));

        let error = sandbox
            .wait_for_ready()
            .await
            .expect_err("a stub guest that rejects the reseal upload fails readiness");
        server.abort();

        let events = events.lock().unwrap().clone();
        assert_eq!(
            events.first(),
            Some(&"init"),
            "envd init must run before any reseal upload: {events:?}"
        );
        assert!(
            events.contains(&"files"),
            "the reseal attempted its upload: {events:?}"
        );
        assert!(
            format!("{error:#}").contains("init-then-reseal handshake"),
            "readiness fails closed: {error:#}"
        );
        Ok(())
    }

    #[test]
    fn snapshot_restores_reseal_but_paused_resumes_and_cold_boots_do_not() -> Result<()> {
        let snapshot = FirecrackerSnapshotConfig {
            common: fresh_config().common,
            vm_state_path: "snapshot/vm_state.bin".into(),
            mem_overlaybd_config: OverlaybdConfig {
                image_config_path: "snapshot/mem_image.json".into(),
                read_only: true,
                runtime_upper_mode: overlaybd::config::UpperMode::LogStructured,
            },
            mem_virtual_size: 4096,
            managed_snapshot_root: None,
            pack_recording: false,
            memory_startup_pack: None,
        };

        // Template/golden start, snapshot start and fork children all build
        // their backend from a captured snapshot config.
        let clone = FirecrackerSandbox::from_snapshot_config_with_override(
            snapshot.clone(),
            SandboxId::new(),
            None,
        )?;
        assert_eq!(clone.reseal_mode, ResealMode::Clone);
        assert!(clone.reseal_mode.required(true));

        // A paused-state resume continues the same VM.
        let resumed = FirecrackerSandbox::from_snapshot_config_with_override(
            snapshot,
            SandboxId::new(),
            None,
        )?
        .without_clone_reseal();
        assert_eq!(resumed.reseal_mode, ResealMode::Skip);
        assert!(!resumed.reseal_mode.required(true));

        // A cold boot seeds its own kernel state.
        let fresh = FirecrackerSandbox::new(fresh_config())?;
        assert_eq!(fresh.reseal_mode, ResealMode::Skip);
        Ok(())
    }

    // ───────────────────────────── usage metering ─────────────────────────

    use std::convert::Infallible;

    use http_body_util::{BodyExt, Full};
    use hyper::body::Incoming;
    use hyper::server::conn::http1;
    use hyper::service::service_fn;
    use hyper::{Request, Response, StatusCode};
    use hyper_util::rt::TokioIo;

    fn paused_snapshot_config() -> FirecrackerSnapshotConfig {
        FirecrackerSnapshotConfig {
            common: fresh_config().common,
            vm_state_path: "snapshot/vm_state.bin".into(),
            mem_overlaybd_config: OverlaybdConfig {
                image_config_path: "snapshot/mem_image.json".into(),
                read_only: true,
                runtime_upper_mode: overlaybd::config::UpperMode::LogStructured,
            },
            mem_virtual_size: 4096,
            managed_snapshot_root: None,
            pack_recording: false,
            memory_startup_pack: None,
        }
    }

    /// Adopt a real `/proc`-readable process as this sandbox's VMM so meter
    /// starts exercise the production sampling path without Firecracker.
    fn attach_meter_process(sandbox: &mut FirecrackerSandbox) {
        let mut command = tokio::process::Command::new("sh");
        command.arg("-c").arg("sleep 60").kill_on_drop(true);
        let child = command.spawn().expect("spawn metered process");
        sandbox.fc_instance.attach_test_child(child);
    }

    /// Fake Firecracker API on the sandbox's unix socket: answers `PATCH /vm`
    /// (pause/resume) after `delay` with `status`, and 404 for anything else.
    fn serve_vm_patch(
        socket_path: std::path::PathBuf,
        delay: Duration,
        status: StatusCode,
    ) -> tokio::task::JoinHandle<()> {
        let listener =
            tokio::net::UnixListener::bind(&socket_path).expect("bind fake firecracker api socket");
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                tokio::spawn(async move {
                    let _ = http1::Builder::new()
                        .keep_alive(false)
                        .serve_connection(
                            TokioIo::new(stream),
                            service_fn(move |request: Request<Incoming>| async move {
                                let is_vm = request.uri().path() == "/vm";
                                // Drain the body so the client never sees a
                                // half-read request.
                                let _ = request.into_body().collect().await;
                                tokio::time::sleep(delay).await;
                                let status = if is_vm { status } else { StatusCode::NOT_FOUND };
                                Ok::<_, Infallible>(
                                    Response::builder()
                                        .status(status)
                                        .body(Full::new(bytes::Bytes::new()))
                                        .expect("build fake response"),
                                )
                            }),
                        )
                        .await;
                });
            }
        })
    }

    fn usage_generation(sandbox: &FirecrackerSandbox) -> u64 {
        sandbox
            .usage_snapshot()
            .expect("a running sandbox with a live meter has a reading")
            .meter_generation
    }

    fn frozen_checkpoint(generation: u64) -> UsageMeterCheckpoint {
        let now = std::time::SystemTime::now();
        UsageMeterCheckpoint {
            meter_version: crate::sandbox::firecracker::usage_meter::METER_VERSION,
            meter_generation: generation,
            state: crate::sandbox::firecracker::usage_meter::MeterLifecycleState::Paused,
            started_at: now,
            sampled_at: Some(now),
            terminated_at: None,
            running_ms: 0,
            user_usec: 0,
            system_usec: 0,
            guest_usec: 0,
            resident_byte_micros: "0".to_string(),
            private_byte_micros: "0".to_string(),
            peak_resident_bytes: 0,
            high_water_bytes: 0,
            sampling_samples: 0,
            sampling_failed_samples: 0,
            sampling_late_samples: 0,
            sampling_max_gap_ms: 0,
            sampling_degraded: false,
            interval_ms: 1000,
        }
    }

    /// A brand-new VM — a template create or a fork child — starts its meter
    /// at generation 1, whatever snapshot it booted from.
    #[tokio::test]
    async fn template_create_and_fork_child_start_at_generation_one() -> Result<()> {
        let snapshot = RunnableSnapshot::from_test_manifest(
            SnapshotRecord::mock_ready(CommittedSnapshot::mock()),
            Vec::new(),
        );
        let launch_config = SandboxLaunchConfig {
            sandbox_id: SandboxId::new(),
            snapshot_id: "tpl-test".to_string(),
            ..SandboxLaunchConfig::default()
        };
        let mut template = FirecrackerSandbox::from_snapshot(&snapshot, &launch_config)?;
        attach_meter_process(&mut template);
        template.start_usage_meter();
        assert_eq!(
            usage_generation(&template),
            1,
            "a template create is a new VM and must start at generation 1"
        );

        let mut fork_child = FirecrackerSandbox::from_snapshot_config_with_override(
            paused_snapshot_config(),
            SandboxId::new(),
            None,
        )?;
        attach_meter_process(&mut fork_child);
        fork_child.start_usage_meter();
        assert_eq!(
            usage_generation(&fork_child),
            1,
            "a fork child never inherits its parent's counters: generation 1"
        );
        Ok(())
    }

    /// A paused resume whose record carries no counters must announce a loss
    /// in a new generation, and two such losses must never share a value.
    #[tokio::test]
    async fn paused_resume_without_counters_starts_a_new_generation() -> Result<()> {
        let mut first = FirecrackerSandbox::from_snapshot_config_with_override(
            paused_snapshot_config(),
            SandboxId::new(),
            None,
        )?
        .without_clone_reseal();
        attach_meter_process(&mut first);
        first.start_usage_meter();
        let first_generation = usage_generation(&first);
        assert!(
            first_generation > 1,
            "a loss with no prior checkpoint must not look like a fresh meter, got {first_generation}"
        );
        assert!(
            first_generation <= crate::sandbox::firecracker::usage_meter::MAX_REPORTABLE_GENERATION,
            "the signed-int64 wire contract must carry the generation, got {first_generation}"
        );

        let mut second = FirecrackerSandbox::from_snapshot_config_with_override(
            paused_snapshot_config(),
            SandboxId::new(),
            None,
        )?
        .without_clone_reseal();
        attach_meter_process(&mut second);
        second.start_usage_meter();
        let second_generation = usage_generation(&second);
        assert!(
            second_generation > first_generation,
            "a later loss must outrank the earlier one: {first_generation} then {second_generation}"
        );
        Ok(())
    }

    /// A paused resume with a readable checkpoint continues its counters and
    /// generation; a pause/resume is never a bill reset.
    #[tokio::test]
    async fn paused_resume_with_counters_continues_the_same_generation() -> Result<()> {
        let mut source = FirecrackerSandbox::from_snapshot_config_with_override(
            paused_snapshot_config(),
            SandboxId::new(),
            None,
        )?;
        attach_meter_process(&mut source);
        source.start_usage_meter();
        let mut meter = source.usage_meter.take().expect("live meter");
        let checkpoint = meter.finalize_for_pause();
        drop(meter);

        let mut resumed = FirecrackerSandbox::from_snapshot_config_with_override(
            paused_snapshot_config(),
            SandboxId::new(),
            None,
        )?
        .without_clone_reseal();
        resumed.restore_usage_checkpoint(Some(checkpoint.clone()));
        attach_meter_process(&mut resumed);
        resumed.start_usage_meter();

        assert_eq!(
            usage_generation(&resumed),
            checkpoint.meter_generation,
            "a readable checkpoint continues the same generation"
        );
        Ok(())
    }

    /// A running sandbox whose meter failed to attach must report no reading:
    /// serving its old paused checkpoint would look like a stale paused
    /// sandbox and hide the metering failure.
    #[tokio::test]
    async fn resume_without_a_meter_reports_missing_instead_of_a_stale_reading() -> Result<()> {
        let mut sandbox = FirecrackerSandbox::from_snapshot_config_with_override(
            paused_snapshot_config(),
            SandboxId::new(),
            None,
        )?
        .without_clone_reseal();
        sandbox.restore_usage_checkpoint(Some(frozen_checkpoint(3)));
        // No process is attached, so the meter cannot start.
        sandbox.start_usage_meter();
        assert!(sandbox.usage_meter.is_none());
        assert!(
            sandbox.usage_snapshot().is_none(),
            "a running sandbox without a live meter must report missing, not its paused checkpoint"
        );
        Ok(())
    }

    /// The capture pause must keep billing the VM through the flush and until
    /// the pause has actually succeeded. A slow pause is the observable proof:
    /// the checkpoint time includes it.
    #[tokio::test]
    async fn capture_pause_freezes_the_meter_only_after_the_vm_pauses() -> Result<()> {
        let mut sandbox = FirecrackerSandbox::from_snapshot_config_with_override(
            paused_snapshot_config(),
            SandboxId::new(),
            None,
        )?;
        attach_meter_process(&mut sandbox);
        sandbox.start_usage_meter();
        assert!(
            sandbox.usage_meter.is_some(),
            "meter starts on the test process"
        );

        let server = serve_vm_patch(
            sandbox.fc_instance.socket_path().to_path_buf(),
            Duration::from_millis(300),
            StatusCode::NO_CONTENT,
        );
        // A directory cannot be created under a regular file: the capture
        // fails after the pause, which is exactly the point under test.
        let blocker = tempfile::NamedTempFile::new()?;
        let snapshot_dir = blocker.path().join("capture");
        let pause_started = Instant::now();
        sandbox
            .pause_to_dir(&snapshot_dir)
            .await
            .expect_err("capture directory creation must fail under a file");
        let elapsed = pause_started.elapsed();
        server.abort();

        let checkpoint = sandbox
            .usage_checkpoint
            .as_ref()
            .expect("a successful pause freezes a checkpoint");
        assert!(
            checkpoint.running_ms >= 300,
            "the meter must count the 300 ms pause, got {}ms of {}ms",
            checkpoint.running_ms,
            elapsed.as_millis()
        );
        assert!(
            checkpoint.running_ms <= elapsed.as_millis() as u64 + 100,
            "the checkpoint must not exceed real elapsed time: {}ms vs {}ms",
            checkpoint.running_ms,
            elapsed.as_millis()
        );
        Ok(())
    }

    /// A failed pause must not freeze or drop the meter: the VM keeps running
    /// and every one of those moments stays billable.
    #[tokio::test]
    async fn failed_pause_keeps_the_meter_running() -> Result<()> {
        let mut sandbox = FirecrackerSandbox::from_snapshot_config_with_override(
            paused_snapshot_config(),
            SandboxId::new(),
            None,
        )?;
        attach_meter_process(&mut sandbox);
        sandbox.start_usage_meter();
        assert!(sandbox.usage_meter.is_some());

        let server = serve_vm_patch(
            sandbox.fc_instance.socket_path().to_path_buf(),
            Duration::ZERO,
            StatusCode::INTERNAL_SERVER_ERROR,
        );
        let blocker = tempfile::NamedTempFile::new()?;
        let error = sandbox
            .pause_to_dir(&blocker.path().join("capture"))
            .await
            .expect_err("the fake Firecracker rejects the pause");
        server.abort();

        assert!(
            format!("{error:#}").contains("pause"),
            "the pause failure must surface: {error:#}"
        );
        assert!(
            sandbox.usage_meter.is_some(),
            "a failed pause must leave the meter sampling"
        );
        assert!(
            sandbox.usage_checkpoint.is_none(),
            "nothing may be frozen before the VM has paused"
        );
        Ok(())
    }

    /// The pause/freeze/resume cycle `snapshot_volumes` runs around its drive
    /// snapshot must not bill the paused window as running time.
    #[tokio::test]
    async fn volume_snapshot_pause_window_is_not_running_time() -> Result<()> {
        let mut sandbox = FirecrackerSandbox::from_snapshot_config_with_override(
            paused_snapshot_config(),
            SandboxId::new(),
            None,
        )?;
        attach_meter_process(&mut sandbox);
        sandbox.start_usage_meter();
        let server = serve_vm_patch(
            sandbox.fc_instance.socket_path().to_path_buf(),
            Duration::ZERO,
            StatusCode::NO_CONTENT,
        );

        // Exactly the step `snapshot_volumes` takes around the drive capture.
        FirecrackerSandbox::flush_pause_and_freeze(
            std::future::ready(Ok(())),
            sandbox.fc_instance.pause(),
            &mut sandbox.usage_meter_expected,
            &mut sandbox.usage_meter,
            &mut sandbox.usage_checkpoint,
            &sandbox.usage_source,
            &sandbox.metrics_source,
        )
        .await?;
        let frozen = sandbox
            .usage_checkpoint
            .clone()
            .expect("the pause froze a checkpoint");

        tokio::time::sleep(Duration::from_millis(250)).await;
        sandbox.resume_with_metering().await?;
        server.abort();

        let after = sandbox
            .usage_snapshot()
            .expect("resumed sandbox has a live meter")
            .running_ms;
        assert!(
            after.saturating_sub(frozen.running_ms) < 100,
            "paused time must not be billed as running: {}ms -> {}ms",
            frozen.running_ms,
            after
        );
        Ok(())
    }

    #[test]
    fn fork_child_rejects_appending_a_non_managed_drive() -> Result<()> {
        let mut common = fresh_config().common;
        common.volume_drive_slots = 1;
        let snapshot = FirecrackerSnapshotConfig {
            common,
            vm_state_path: "snapshot/vm_state.bin".into(),
            mem_overlaybd_config: OverlaybdConfig {
                image_config_path: "snapshot/mem_image.json".into(),
                read_only: true,
                runtime_upper_mode: overlaybd::config::UpperMode::LogStructured,
            },
            mem_virtual_size: 4096,
            managed_snapshot_root: None,
            pack_recording: false,
            memory_startup_pack: None,
        };
        let child = SandboxForkSpec {
            sandbox_id: SandboxId::new(),
            envd_access_token: None,
            extra_drives: vec![ExtraDrive::try_new_overlaybd(
                "late",
                "/tmp/late-image.json",
                true,
            )?],
            replace_drive_ids: Vec::new(),
        };

        let error = snapshot_config_for_fork(&snapshot, &child)
            .expect_err("non-managed fork appends cannot be attached to captured state");
        assert!(error.to_string().contains("only managed drives"));
        Ok(())
    }

    #[test]
    fn new_guest_drive_slots_start_after_captured_and_physical_drives() -> Result<()> {
        let mut common = fresh_config().common;
        common.physical_extra_drive_count = 2;
        common.volume_drive_slots = 4;
        let snapshot = FirecrackerSnapshotConfig {
            common,
            vm_state_path: "snapshot/vm_state.bin".into(),
            mem_overlaybd_config: OverlaybdConfig {
                image_config_path: "snapshot/mem_image.json".into(),
                read_only: true,
                runtime_upper_mode: overlaybd::config::UpperMode::LogStructured,
            },
            mem_virtual_size: 4096,
            managed_snapshot_root: None,
            pack_recording: false,
            memory_startup_pack: None,
        };

        let volume = ExtraDrive::try_new_overlaybd("vol", "/tmp/vol.json", true)?
            .with_volume_snapshot_output_dir(None);
        let launch = SandboxLaunchConfig {
            captured_extra_drives: 1,
            extra_drives: vec![volume, managed_test_drive()],
            ..SandboxLaunchConfig::default()
        };

        let mounts =
            FirecrackerSandbox::initial_guest_drive_mounts_for_snapshot_launch(&snapshot, &launch);

        assert_eq!(
            mounts.len(),
            1,
            "captured drives must not be mounted again in the guest"
        );
        assert_eq!(
            mounts[0].0, 3,
            "the first new drive must use the slot after physical+captured"
        );
        assert_eq!(mounts[0].1.managed_drive_id(), Some(MANAGED_TEST_ID));
        Ok(())
    }

    #[test]
    fn merge_snapshot_extra_drives_keeps_slot_positions_and_managed_drives() -> Result<()> {
        let data = ExtraDrive::try_new_overlaybd("data", "/tmp/live-data.json", true)?;
        let volume = ExtraDrive::try_new_overlaybd("vol", "/tmp/live-vol.json", false)?
            .with_volume_snapshot_output_dir(Some(PathBuf::from("/tmp/volume-output")));
        let managed = managed_test_drive();
        let launch = vec![data, managed, volume];

        let captured_data = ExtraDrive::try_new_overlaybd("data", "/tmp/snap-data.json", true)?;
        let captured_volume = ExtraDrive::try_new_overlaybd("vol", "/tmp/snap-vol.json", false)?
            .with_volume_snapshot_output_dir(Some(PathBuf::from("/tmp/volume-output")));

        let merged = FirecrackerSandbox::merge_snapshot_extra_drives(
            &launch,
            &[captured_data, captured_volume],
        );

        assert_eq!(merged.len(), 3, "no drive may be silently dropped");
        assert_eq!(
            merged[0].image_config_path(),
            Some(Path::new("/tmp/snap-data.json"))
        );
        assert_eq!(
            merged[1].managed_drive_id(),
            Some(MANAGED_TEST_ID),
            "managed drives keep their exact device slot"
        );
        assert_eq!(
            merged[2].image_config_path(),
            Some(Path::new("/tmp/snap-vol.json"))
        );
        assert!(merged[2].is_volume());
        Ok(())
    }

    #[test]
    fn snapshot_rootfs_virtual_size_requires_cached_value() -> Result<()> {
        let sandbox = FirecrackerSandbox::new(overlaybd_config())?;
        let err = sandbox
            .snapshot_rootfs_virtual_size()
            .expect_err("missing cached rootfs virtual size should fail");
        assert!(err
            .to_string()
            .contains("ensure start() was called before pause() or snapshot"));
        Ok(())
    }
}
