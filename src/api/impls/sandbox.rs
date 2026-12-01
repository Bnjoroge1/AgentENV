use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use axum_extra::extract::CookieJar;
use headers::Host;
use http::Method;

use tracing::{Instrument, info, warn};
use uuid::Uuid;

use crate::cfg::ConfigManager;
use crate::image::ResolvedBlockImage;
use crate::orchestrator::{
    preloop_attrs_log_value, record_template_id, trace_preloop_attrs, validate_attribution_labels,
    validate_user_metadata, without_preloop_attrs, CreateSandboxRequest, NewTimeout,
    OrchestratorError, ResumeVolumeMounts, SandboxForkChildSpec, SandboxLaunchSource,
    SandboxListFilter, SandboxMetadata, SandboxOperation, SandboxState, SandboxTimeoutAction,
    UsageReadFailure,
};
use crate::prometheus::SandboxStageTimer;
use crate::sandbox::custom_extension::HookStatusError;
use crate::sandbox::{
    normalize_mount_path, CustomExtensionParams, ExtraDrive, ExtraDriveKind, SandboxCaptureError,
};
use crate::sandbox::{BaseSandboxNetworkPolicy, SandboxNetworkEgressPolicy, SandboxNetworkPolicy};
use crate::snapshot::{
    CommittedSnapshot, SnapshotAlias, SnapshotId, SnapshotManager, SnapshotPublishMetadata,
    SnapshotPublishSource, SnapshotRecord, SnapshotVolume,
};
use crate::types::{ImageConfigs, SandboxId, SandboxResources};
use crate::volume::{VolumeManager, VolumeMode};
use agentenv_http_server::apis::sandboxes::*;
use agentenv_http_server::models;
use agentenv_http_server::types::Nullable;

mod async_ops;
#[cfg(test)]
mod otel_tests;
#[cfg(test)]
mod resume_metadata_tests;

use async_ops::{unless_cancelled, Accepted, CreateRoute};

use super::attached_drives::resolve_attached_drives;
use super::pagination::{PaginationCursor, DEFAULT_PAGE_LIMIT, MAX_PAGE_LIMIT};
use super::volumes::{
    error_response as volume_error_response, resolve_volume_mount_references, resolve_volume_mounts,
};
use super::ApiImpl;

fn sandbox_not_found(id: impl Into<String>) -> models::Error {
    ApiImpl::error(404, format!("sandbox {} not found", id.into()))
}

/// Labels the current API span with the template a create launches and the
/// job-identity labels the caller attached. Span attributes only.
fn trace_create_request(template_id: &str, metadata: Option<&HashMap<String, String>>) {
    record_template_id(template_id);
    if let Some(metadata) = metadata {
        trace_preloop_attrs(
            &tracing::Span::current(),
            metadata
                .iter()
                .map(|(key, value)| (key.as_str(), value.as_str())),
        );
    }
}

/// Labels the current API span with the sandbox a request acts on.
fn trace_sandbox_id(sandbox_id: impl std::fmt::Display) {
    if agentenv_observability::otel::is_active() {
        agentenv_observability::otel::set_attribute(
            &tracing::Span::current(),
            "sandbox_id",
            sandbox_id.to_string(),
        );
    }
}

/// Find the [`HookStatusError`] in an orchestrator error chain, present when
/// the failure was a non-2xx response from the custom extension.
fn hook_status_error(err: &OrchestratorError) -> Option<&HookStatusError> {
    let OrchestratorError::SandboxOperationFailed { source, .. } = err else {
        return None;
    };
    source
        .chain()
        .find_map(|cause| cause.downcast_ref::<HookStatusError>())
}

/// Error message to surface to the caller as a client error (4xx) when the
/// custom extension rejected the operation with a 4xx hook response.
/// Extension 5xx responses and other failures are surfaced as 500 by the
/// callers' generic error arms.
fn hook_client_error_message(err: &OrchestratorError) -> Option<String> {
    hook_status_error(err)
        .filter(|hook_err| hook_err.is_client_error())
        .map(ToString::to_string)
}

/// Maps a replayed create request key that no retry can satisfy to a 409.
///
/// A key journaled for a different request, or one whose first attempt already
/// failed, is permanent for that request key: resending it can never create a
/// sandbox. Answering 500 would tell clients the failure is transient and have
/// them retry forever. A concurrent create that is still in flight is not a
/// rejection and keeps the generic 500, because retrying it after the first
/// attempt settles does succeed.
fn create_replay_rejection(err: &OrchestratorError) -> Option<models::Error> {
    match err {
        OrchestratorError::CreateRequestShapeMismatch { .. }
        | OrchestratorError::CreateRequestAlreadyFailed { .. }
        | OrchestratorError::OperationCancelled { .. } => {
            Some(ApiImpl::error(409, err.to_string()))
        }
        _ => None,
    }
}

/// Rejects a create request whose declared repository identity is not the one
/// this node is configured to read. A snapshot is only resolvable on a node
/// whose configured repository matches, so failing here prevents silently
/// reading a different store.
fn validate_repository_identity(
    requested: Option<&str>,
    configured: Option<&str>,
) -> Result<(), models::Error> {
    let Some(requested) = requested else {
        return Ok(());
    };
    if configured == Some(requested) {
        return Ok(());
    }
    Err(ApiImpl::error(
        400,
        format!(
            "repository '{}' does not match this node's configured snapshot repository '{}'",
            requested,
            configured.unwrap_or("<unconfigured>")
        ),
    ))
}

/// Rejects a create request whose user metadata already exceeds the limits a
/// `PATCH /sandboxes/{sandboxID}/metadata` merge enforces. The check runs
/// before any snapshot load, image resolve or create reservation so a rejected
/// request has no side effects and leaves no journal entry behind.
fn validate_create_metadata(
    metadata: Option<&HashMap<String, String>>,
) -> Result<(), models::Error> {
    let Some(metadata) = metadata else {
        return Ok(());
    };
    validate_user_metadata(metadata)
        .map_err(|reason| ApiImpl::error(400, format!("invalid metadata: {reason}")))
}

fn default_sandbox_timeout() -> Duration {
    static DEFAULT_SANDBOX_TIMEOUT: OnceLock<Duration> = OnceLock::new();

    *DEFAULT_SANDBOX_TIMEOUT.get_or_init(|| {
        Duration::from_secs(
            ConfigManager::global_config()
                .orchestrator
                .default_sandbox_timeout_secs,
        )
    })
}

impl From<OrchestratorError> for models::Error {
    fn from(err: OrchestratorError) -> Self {
        if let Some(message) = hook_client_error_message(&err) {
            return Self::new(400, message);
        }
        if let Some(error) = drive_error_from_launch(&err) {
            return Self::new(i32::from(error.status_code()), error.to_string());
        }
        if let Some(message) = capture_refusal_from_launch(&err) {
            return Self::new(400, message);
        }
        match err {
            OrchestratorError::ShuttingDown => {
                Self::new(503, "orchestrator is shutting down".to_string())
            }
            OrchestratorError::SandboxNotFound(id) => sandbox_not_found(id),
            OrchestratorError::InvalidSandboxState { .. } => Self::new(400, err.to_string()),
            OrchestratorError::InvalidMetadata { .. } => Self::new(400, err.to_string()),
            OrchestratorError::SandboxOperationFailed {
                sandbox_id,
                operation,
                source,
            } => Self::new(
                500,
                format!(
                    "sandbox {} operation {:?} failed: {}",
                    sandbox_id,
                    operation,
                    ApiImpl::internal_error(source.as_ref()).message
                ),
            ),
            OrchestratorError::SandboxOperationConflict { .. } => Self::new(409, err.to_string()),
            OrchestratorError::CreateRequestShapeMismatch { .. }
            | OrchestratorError::CreateRequestAlreadyFailed { .. }
            | OrchestratorError::OperationCancelled { .. } => Self::new(409, err.to_string()),
            other => ApiImpl::internal_error(&other),
        }
    }
}

impl From<SandboxState> for models::SandboxState {
    fn from(state: SandboxState) -> Self {
        match state {
            SandboxState::Pausing
            | SandboxState::Paused
            | SandboxState::Snapshotting
            | SandboxState::Forking => Self::Paused,
            _ => Self::Running,
        }
    }
}

fn started_at(created_at: SystemTime) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::<chrono::Utc>::from(created_at)
}

fn end_at(expires_at: Option<SystemTime>) -> chrono::DateTime<chrono::Utc> {
    expires_at
        .map(chrono::DateTime::<chrono::Utc>::from)
        // distant future for non-expiring sandbox
        .unwrap_or(chrono::DateTime::<chrono::Utc>::from(
            std::time::UNIX_EPOCH + Duration::from_secs(60 * 60 * 24 * 365 * 100),
        ))
}

fn volume_mounts_model(mounts: &HashMap<String, String>) -> Vec<models::SandboxVolumeMount> {
    mounts
        .iter()
        .map(|(path, name)| models::SandboxVolumeMount::new(name.clone(), path.clone()))
        .collect()
}

fn volume_mounts_from_model(
    mounts: Option<&[models::SandboxVolumeMount]>,
) -> Result<Option<HashMap<String, String>>, models::Error> {
    let Some(mounts) = mounts.filter(|mounts| !mounts.is_empty()) else {
        return Ok(None);
    };

    let mut result = HashMap::with_capacity(mounts.len());
    for mount in mounts {
        if result
            .insert(mount.path.clone(), mount.name.clone())
            .is_some()
        {
            return Err(ApiImpl::error(
                400,
                format!("duplicate volume mount path: {}", mount.path),
            ));
        }
    }
    Ok(Some(result))
}

/// Reject duplicate drive ids and overlapping guest mount paths across every
/// attached drive and volume mount in a launch request.
///
/// The Firecracker config layer validates this too, but by then the API has
/// already reserved volumes and, for managed drives, would have reserved
/// engine resources. Rejecting here keeps invalid requests from leaking either
/// reservation, and it catches collisions between the two independent lists
/// (`attachedDrives` and `volumeMounts`) that are otherwise validated
/// separately.
fn validate_extra_drive_layout<'a>(
    extra_drives: impl IntoIterator<Item = &'a ExtraDrive>,
) -> Result<(), models::Error> {
    let extra_drives = extra_drives.into_iter();
    let (count, _) = extra_drives.size_hint();
    let mut drive_ids: HashSet<&str> = HashSet::with_capacity(count);
    let mut mount_paths: Vec<std::path::PathBuf> = Vec::with_capacity(count);
    for drive in extra_drives {
        if !drive_ids.insert(drive.drive_id()) {
            return Err(models::Error::new(
                400,
                format!("duplicate attached drive driveID: {}", drive.drive_id()),
            ));
        }
        let mount_path = normalize_mount_path(drive.mount_path().to_path_buf())
            .map_err(|error| models::Error::new(400, error.to_string()))?;
        if mount_paths
            .iter()
            .any(|existing| existing.starts_with(&mount_path) || mount_path.starts_with(existing))
        {
            return Err(models::Error::new(
                400,
                format!(
                    "attached drive mountPath overlaps another attached drive or volume mount: {}",
                    mount_path.display()
                ),
            ));
        }
        mount_paths.push(mount_path);
    }
    Ok(())
}

fn check_snapshot_volume_replacement(
    snapshot_volumes: &[SnapshotVolume],
    explicit_mounts: bool,
) -> Result<(), models::Error> {
    if explicit_mounts && !snapshot_volumes.is_empty() {
        return Err(ApiImpl::error(
            400,
            "this snapshot has volume mounts, which cannot be replaced; \
             omit volumeMounts to restore them",
        ));
    }
    Ok(())
}

/// Extract a typed drive error from a failed sandbox launch.
///
/// The drive backend's typed error is preserved through the sandbox launch
/// context chain; stringifying it would turn a missing drive (404) or an
/// already-attached drive (409) into an opaque 500.
fn drive_error_from_launch(error: &OrchestratorError) -> Option<crate::drive::DriveError> {
    match error {
        OrchestratorError::SandboxOperationFailed { source, .. } => source
            .chain()
            .find_map(|cause| cause.downcast_ref::<crate::drive::DriveError>().cloned()),
        _ => None,
    }
}

/// Extract an explicit snapshot/fork policy refusal, which is a client error
/// that leaves the source sandbox running.
fn capture_refusal_from_launch(error: &OrchestratorError) -> Option<String> {
    match error {
        OrchestratorError::SandboxOperationFailed { source, .. } => {
            source
                .chain()
                .find_map(|cause| match cause.downcast_ref::<SandboxCaptureError>() {
                    Some(capture) if capture.is_refused() => Some(capture.to_string()),
                    _ => None,
                })
        }
        _ => None,
    }
}

/// The restored guest keeps its captured filesystems, so launch-time attached
/// drives are accepted only by snapshots without volumes or attached drives.
fn check_snapshot_attached_drives(
    committed: &CommittedSnapshot,
    explicit_drives: bool,
) -> Result<(), models::Error> {
    if explicit_drives
        && (!committed.volume_snapshots.is_empty() || !committed.attached_drives.is_empty())
    {
        return Err(ApiImpl::error(
            400,
            "this snapshot has volume mounts or attached drives, which cannot be replaced; \
             omit attachedDrives to restore them",
        ));
    }
    Ok(())
}

fn check_attached_drive_overlap(
    drives: &[ExtraDrive],
    volume_mounts: &HashMap<String, String>,
) -> Result<(), models::Error> {
    for path in volume_mounts.keys() {
        let path = normalize_mount_path(path.into())
            .map_err(|error| ApiImpl::error(400, error.to_string()))?;
        if let Some(drive) = drives.iter().find(|drive| {
            path.starts_with(drive.mount_path()) || drive.mount_path().starts_with(&path)
        }) {
            return Err(ApiImpl::error(
                400,
                format!(
                    "attached drive '{}' mount path {} overlaps volume mount path {}",
                    drive.drive_id(),
                    drive.mount_path().display(),
                    path.display()
                ),
            ));
        }
    }
    Ok(())
}

#[derive(Default)]
struct PreparedVolumeMounts {
    owner: Option<String>,
    drives: Vec<ExtraDrive>,
    mounts: HashMap<String, String>,
    volume_ids: Vec<String>,
}

async fn prepare_volume_mounts(
    api: &ApiImpl,
    mounts: Option<&HashMap<String, String>>,
) -> Result<PreparedVolumeMounts, models::Error> {
    let Some(mounts) = mounts.filter(|mounts| !mounts.is_empty()) else {
        return Ok(PreparedVolumeMounts::default());
    };
    let owner = format!("pending-{}", Uuid::now_v7().simple());
    let (drives, mounts) = resolve_volume_mounts(&api.volume_manager, mounts, &owner).await?;
    Ok(PreparedVolumeMounts {
        owner: Some(owner),
        drives,
        volume_ids: mounts.values().cloned().collect(),
        mounts,
    })
}

/// Maps an orchestrator resume failure to the API error status the resume and
/// connect endpoints report for it.
fn resume_orchestrator_error(error: crate::orchestrator::OrchestratorError) -> models::Error {
    match error {
        OrchestratorError::SandboxNotFound(id) => {
            ApiImpl::error(404, format!("sandbox {id} not found"))
        }
        OrchestratorError::InvalidTimeout { timeout, .. } => {
            ApiImpl::error(400, format!("invalid timeout: {timeout}"))
        }
        OrchestratorError::InvalidSandboxState { state, .. } => {
            ApiImpl::error(409, format!("sandbox cannot be resumed from {state} state"))
        }
        OrchestratorError::InvalidVolumeMounts { reason, .. } => ApiImpl::error(400, reason),
        OrchestratorError::InvalidMetadata { .. } => ApiImpl::error(400, error.to_string()),
        OrchestratorError::VolumeMountConflict { reason, .. } => ApiImpl::error(409, reason),
        error @ (OrchestratorError::SandboxOperationConflict { .. }
        | OrchestratorError::OperationCancelled { .. }) => ApiImpl::error(409, error.to_string()),
        error => ApiImpl::internal_error(&error),
    }
}

/// Resumes `sandbox_id`, attaching `requested` volume mounts when present and
/// replacing the sandbox's attribution labels with `requested_metadata` when
/// present.
///
/// The volume reservation is finalized to the sandbox on success and released
/// on any resume failure, so callers only map the returned error status.
async fn resume_sandbox_with_volume_mounts(
    api: &ApiImpl,
    sandbox_id: SandboxId,
    timeout: NewTimeout,
    requested: Option<HashMap<String, String>>,
    requested_metadata: Option<HashMap<String, String>>,
) -> Result<SandboxMetadata, models::Error> {
    let Some(requested) = requested else {
        return api
            .orchestrator
            .resume_sandbox_with_volumes_and_metadata(sandbox_id, timeout, None, requested_metadata)
            .await
            .map_err(resume_orchestrator_error);
    };

    let resolve_started = std::time::Instant::now();
    // Validate references and paths without reserving, so an already-running
    // sandbox can be matched against its recorded mounts first.
    let resolved = resolve_volume_mount_references(&api.volume_manager, &requested).await?;
    let volume_resolve_ms = resolve_started.elapsed().as_millis() as u64;
    tracing::info!(
        sandbox_id = %sandbox_id,
        volume_resolve_ms,
        volume_mount_count = resolved.len(),
        "resolved resume volume mounts"
    );
    let metadata = api
        .orchestrator
        .get_sandbox(&sandbox_id)
        .await
        .map_err(resume_orchestrator_error)?
        .ok_or_else(|| ApiImpl::error(404, format!("sandbox {sandbox_id} not found")))?;

    if metadata.state != SandboxState::Paused && metadata.state != SandboxState::Resuming {
        // Only a paused (or concurrently resuming) sandbox can attach new
        // volumes; let the orchestrator report the state conflict without
        // reserving anything.
        return api
            .orchestrator
            .resume_sandbox_with_volumes_and_metadata(
                sandbox_id,
                timeout,
                Some(ResumeVolumeMounts::restored(resolved)),
                requested_metadata,
            )
            .await
            .map_err(resume_orchestrator_error);
    }

    if !metadata.volume_mounts.is_empty() {
        // Mounts are already attached: the orchestrator accepts the request
        // only when it repeats them exactly.
        return api
            .orchestrator
            .resume_sandbox_with_volumes_and_metadata(
                sandbox_id,
                timeout,
                Some(ResumeVolumeMounts::restored(resolved)),
                requested_metadata,
            )
            .await
            .map_err(resume_orchestrator_error);
    }

    let prepared = prepare_volume_mounts(api, Some(&requested)).await?;
    let owner = prepared.owner.clone();
    let volumes = ResumeVolumeMounts {
        mounts: prepared.mounts.clone(),
        drives: prepared.drives.clone(),
    };
    match api
        .orchestrator
        .resume_sandbox_with_volumes_and_metadata(
            sandbox_id,
            timeout,
            Some(volumes),
            requested_metadata,
        )
        .await
    {
        Ok(metadata) => {
            if let Err(error) = finish_volume_reservation(
                &api.volume_manager,
                owner.as_deref(),
                Some(sandbox_id),
                &prepared.volume_ids,
            )
            .await
            {
                tracing::warn!(
                    sandbox_id = %sandbox_id,
                    %error,
                    "failed to finalize volume reservation for resumed sandbox"
                );
                return Err(ApiImpl::error(
                    500,
                    format!("failed to finalize volume reservation: {error}"),
                ));
            }
            tracing::info!(
                sandbox_id = %sandbox_id,
                volume_resolve_ms,
                volume_mount_count = metadata.volume_mounts.len(),
                "resumed sandbox with volume mounts"
            );
            Ok(metadata)
        }
        Err(error) => {
            let _ = finish_volume_reservation(
                &api.volume_manager,
                owner.as_deref(),
                None,
                &prepared.volume_ids,
            )
            .await;
            Err(resume_orchestrator_error(error))
        }
    }
}

async fn finish_volume_reservation(
    manager: &VolumeManager,
    owner: Option<&str>,
    sandbox_id: Option<SandboxId>,
    volume_ids: &[String],
) -> Result<(), crate::volume::VolumeError> {
    let Some(owner) = owner else { return Ok(()) };
    let sandbox_id = sandbox_id.map(|id| id.to_string());
    manager
        .replace_owner_for(owner, sandbox_id.as_deref(), volume_ids)
        .await
}

/// Volume leases a fork holds for its children until each child has launched.
#[derive(Default)]
struct ForkVolumeLeases {
    /// Exclusive volumes the fork created for each child. Cleanup releases and deletes them.
    created: HashMap<SandboxId, Vec<String>>,
    /// Read-only source volumes each child leases. Cleanup only releases the lease, so a
    /// fork never deletes a volume it did not create.
    read_only: HashMap<SandboxId, Vec<String>>,
}

impl ForkVolumeLeases {
    fn add_created(&mut self, child_id: SandboxId, volume_id: String) {
        self.created.entry(child_id).or_default().push(volume_id);
    }

    fn add_read_only(&mut self, child_id: SandboxId, volume_id: String) {
        self.read_only.entry(child_id).or_default().push(volume_id);
    }

    fn is_empty(&self) -> bool {
        self.created.is_empty() && self.read_only.is_empty()
    }

    /// Keeps only the leases of children that did not launch.
    fn retain_unlaunched(&mut self, launched: &HashSet<SandboxId>) {
        self.created
            .retain(|child_id, _| !launched.contains(child_id));
        self.read_only
            .retain(|child_id, _| !launched.contains(child_id));
    }
}

async fn cleanup_fork_volume_leases(manager: &VolumeManager, leases: &ForkVolumeLeases) {
    for (child_id, volume_ids) in &leases.created {
        release_fork_volume_leases(manager, child_id, volume_ids).await;
        for volume_id in volume_ids {
            let _ = manager.delete(volume_id).await;
        }
    }
    for (child_id, volume_ids) in &leases.read_only {
        release_fork_volume_leases(manager, child_id, volume_ids).await;
    }
}

async fn release_fork_volume_leases(
    manager: &VolumeManager,
    child_id: &SandboxId,
    volume_ids: &[String],
) {
    let owner = child_id.to_string();
    if let Err(error) = manager.replace_owner_for(&owner, None, volume_ids).await {
        warn!(%owner, %error, "failed to release fork volume leases");
    }
}

async fn cleanup_volume_ids(manager: &VolumeManager, volume_ids: &[String]) {
    for volume_id in volume_ids {
        let _ = manager.delete(volume_id).await;
    }
}

/// Takes a lease on a read-only source volume for a fork child and keeps the
/// volume's backing materialized on this node, as a launch of the volume does.
async fn lease_read_only_fork_volume(
    manager: &VolumeManager,
    volume_id: &str,
    owner: &str,
) -> Result<(), models::Error> {
    manager
        .reserve(volume_id, owner)
        .await
        .map_err(|error| volume_error_response(error).1)?;
    let volume = manager
        .materialize_backing(volume_id)
        .await
        .map_err(|error| volume_error_response(error).1)?;
    if volume.backing_image_config.is_none() {
        return Err(ApiImpl::error(
            500,
            format!("volume {volume_id} has no backing image"),
        ));
    }
    Ok(())
}

/// Builds one launch spec per fork child. Exclusive source volumes get a
/// private copy per child. Read-only source volumes stay shared: the cloned
/// snapshot already carries their captured drive, so a child takes a lease
/// and adds no second drive with the same id.
async fn prepare_volume_fork_specs(
    api: &ApiImpl,
    source: &SandboxMetadata,
    count: u32,
) -> Result<(Vec<SandboxForkChildSpec>, ForkVolumeLeases), models::Error> {
    let source_owner = source.id.to_string();
    let mut source_volumes = HashMap::with_capacity(source.volume_mounts.len());
    for reference in source.volume_mounts.values() {
        let volume = api
            .volume_manager
            .get(reference)
            .await
            .map_err(|error| volume_error_response(error).1)?;
        source_volumes.insert(reference, volume);
    }

    let mut leases = ForkVolumeLeases::default();
    let mut specs = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let child_id = SandboxId::new();
        let owner = child_id.to_string();
        let mut volume_mounts = HashMap::with_capacity(source.volume_mounts.len());
        let mut child_mounts = HashMap::new();
        let mut replace_drive_ids = Vec::new();

        for (mount_path, reference) in &source.volume_mounts {
            let volume = source_volumes
                .get(reference)
                .expect("source volume was resolved above");
            if volume.mode == VolumeMode::Exclusive {
                let child_name = format!("volume-fork-{}", Uuid::now_v7().simple());
                let child = match api
                    .volume_manager
                    .create_child_for_owner(
                        &volume.id,
                        child_name,
                        VolumeMode::Exclusive,
                        volume.size_mb,
                        &source_owner,
                        &owner,
                    )
                    .await
                {
                    Ok(child) => child,
                    Err(error) => {
                        cleanup_fork_volume_leases(&api.volume_manager, &leases).await;
                        return Err(volume_error_response(error).1);
                    }
                };
                leases.add_created(child_id, child.id.clone());
                child_mounts.insert(mount_path.clone(), child.id.clone());
                replace_drive_ids.push((volume.id.clone(), child.id.clone()));
                volume_mounts.insert(mount_path.clone(), child.id);
            } else {
                // Recorded before the lease is taken, so cleanup releases it on any
                // later failure. Releasing a lease that was never taken changes nothing.
                leases.add_read_only(child_id, volume.id.clone());
                if let Err(error) =
                    lease_read_only_fork_volume(&api.volume_manager, &volume.id, &owner).await
                {
                    cleanup_fork_volume_leases(&api.volume_manager, &leases).await;
                    return Err(error);
                }
                volume_mounts.insert(mount_path.clone(), volume.id.clone());
            }
        }

        let (extra_drives, _) =
            match resolve_volume_mounts(&api.volume_manager, &child_mounts, &owner).await {
                Ok(result) => result,
                Err(error) => {
                    cleanup_fork_volume_leases(&api.volume_manager, &leases).await;
                    return Err(error);
                }
            };

        specs.push(SandboxForkChildSpec {
            sandbox_id: child_id,
            volume_mounts,
            extra_drives,
            replace_drive_ids,
        });
    }

    Ok((specs, leases))
}

async fn snapshot_sandbox_volumes(
    api: &ApiImpl,
    metadata: &SandboxMetadata,
) -> Result<Vec<SnapshotVolume>, models::Error> {
    let mut snapshots = Vec::with_capacity(metadata.volume_mounts.len());
    for (mount_path, reference) in &metadata.volume_mounts {
        let snapshot = api
            .volume_manager
            .snapshot_volume_state(reference)
            .await
            .map_err(|error| volume_error_response(error).1)?;
        snapshots.push(SnapshotVolume {
            mount_path: mount_path.clone(),
            mode: snapshot.mode,
            size_mb: snapshot.size_mb,
            layers: snapshot.backing_layers,
        });
    }
    Ok(snapshots)
}

async fn restore_snapshot_volume_mounts(
    api: &ApiImpl,
    snapshot: &crate::snapshot::RunnableSnapshot,
) -> Result<(HashMap<String, String>, Vec<String>), models::Error> {
    let mut mounts = HashMap::new();
    let mut volume_ids = Vec::with_capacity(snapshot.committed().volume_snapshots.len());
    for volume_snapshot in &snapshot.committed().volume_snapshots {
        let mount_path = match normalize_mount_path(volume_snapshot.mount_path.clone().into()) {
            Ok(path) => path,
            Err(error) => {
                cleanup_volume_ids(&api.volume_manager, &volume_ids).await;
                return Err(ApiImpl::error(400, error.to_string()));
            }
        };
        let name = format!("volume-restore-{}", Uuid::now_v7().simple());
        let child = match api
            .volume_manager
            .create_from_snapshot(
                name,
                volume_snapshot.mode,
                volume_snapshot.size_mb,
                volume_snapshot.layers.clone(),
            )
            .await
        {
            Ok(child) => child,
            Err(error) => {
                cleanup_volume_ids(&api.volume_manager, &volume_ids).await;
                return Err(volume_error_response(error).1);
            }
        };
        volume_ids.push(child.id.clone());
        mounts.insert(mount_path.to_string_lossy().into_owned(), child.id);
    }
    Ok((mounts, volume_ids))
}

impl From<SandboxTimeoutAction> for models::SandboxOnTimeout {
    fn from(action: SandboxTimeoutAction) -> Self {
        match action {
            SandboxTimeoutAction::Pause => Self::Pause,
            SandboxTimeoutAction::Delete => Self::Kill,
        }
    }
}

impl From<&SandboxMetadata> for models::ListedSandbox {
    /// Builds the listed-sandbox row from borrowed metadata so a listing only
    /// copies the response fields, not the whole record.
    fn from(m: &SandboxMetadata) -> Self {
        Self {
            template_id: m.snapshot_id.clone(),
            alias: m.snapshot_alias.clone(),
            sandbox_id: m.id.into(),
            client_id: "".to_string(), // Deprecated field, only reserved for E2B Python SDK.
            started_at: started_at(m.created_at),
            end_at: end_at(m.expires_at),
            cpu_count: m.resources.cpu_count,
            memory_mb: m.resources.memory_mib,
            disk_size_mb: m.resources.disk_size_mib,
            metadata: m.user_metadata.clone(),
            state: m.state.into(),
            envd_version: m.runtime_versions.envd_version.clone(),
            volume_mounts: Some(volume_mounts_model(&m.volume_mounts)),
        }
    }
}

impl From<SandboxMetadata> for models::Sandbox {
    fn from(m: SandboxMetadata) -> Self {
        Self {
            template_id: m.snapshot_id,
            sandbox_id: m.id.into(),
            alias: m.snapshot_alias,
            client_id: "".to_string(), // Deprecated field, only reserved for E2B Python SDK.
            envd_version: m.runtime_versions.envd_version.clone(),
            envd_access_token: None,
            traffic_access_token: None,
            domain: None,
            metadata: m.user_metadata,
        }
    }
}

impl From<&SandboxNetworkPolicy> for models::SandboxNetworkConfig {
    fn from(policy: &SandboxNetworkPolicy) -> Self {
        let egress = &policy.egress;
        Self {
            allow_public_traffic: Some(policy.allow_public_traffic),
            allow_out: (!egress.allowed_cidrs.is_empty() || !egress.allowed_domains.is_empty())
                .then(|| {
                    egress
                        .allowed_cidrs
                        .iter()
                        .map(ToString::to_string)
                        .chain(egress.allowed_domains.iter().cloned())
                        .collect()
                }),
            deny_out: (!egress.denied_cidrs.is_empty()).then(|| {
                egress
                    .denied_cidrs
                    .iter()
                    .map(ToString::to_string)
                    .collect()
            }),
            mask_request_host: None,
        }
    }
}

fn base_policy_from_allow_internet_access(value: Option<bool>) -> BaseSandboxNetworkPolicy {
    match value {
        Some(true) => BaseSandboxNetworkPolicy::Allow,
        Some(false) => BaseSandboxNetworkPolicy::Deny,
        None => BaseSandboxNetworkPolicy::Default,
    }
}

fn allow_internet_access_from_base_policy(policy: BaseSandboxNetworkPolicy) -> Nullable<bool> {
    match policy {
        BaseSandboxNetworkPolicy::Default => Nullable::Null,
        BaseSandboxNetworkPolicy::Allow => Nullable::Present(true),
        BaseSandboxNetworkPolicy::Deny => Nullable::Present(false),
    }
}

impl From<SandboxMetadata> for models::SandboxDetail {
    fn from(m: SandboxMetadata) -> Self {
        let network = (!m.network_policy.allow_public_traffic
            || m.network_policy.has_explicit_egress_rules())
        .then(|| models::SandboxNetworkConfig::from(&m.network_policy));
        let allow_internet_access = Some(allow_internet_access_from_base_policy(
            m.network_policy.base_policy,
        ));

        Self {
            template_id: m.snapshot_id,
            alias: m.snapshot_alias,
            sandbox_id: m.id.into(),
            client_id: "".to_string(), // Deprecated field, only reserved for E2B Python SDK.
            started_at: started_at(m.created_at),
            end_at: end_at(m.expires_at),
            envd_version: m.runtime_versions.envd_version.clone(),
            envd_access_token: None,
            allow_internet_access,
            domain: None,
            cpu_count: m.resources.cpu_count,
            memory_mb: m.resources.memory_mib,
            disk_size_mb: m.resources.disk_size_mib,
            metadata: m.user_metadata,
            state: m.state.into(),
            network,
            lifecycle: Some(models::SandboxLifecycle {
                auto_resume: m.auto_resume,
                on_timeout: m.timeout_action.into(),
            }),
            volume_mounts: Some(volume_mounts_model(&m.volume_mounts)),
            operation: None,
            vmm_rss_bytes: None,
            guest_memory_bytes: None,
        }
    }
}

impl ApiImpl {
    fn sandbox_model(&self, metadata: SandboxMetadata) -> models::Sandbox {
        let traffic_access_token = (!metadata.network_policy.allow_public_traffic)
            .then(|| self.traffic_access_token(metadata.id));
        let envd_access_token = self
            .orchestrator
            .get_envd_access_token(&metadata)
            .map(|token| token.expose().to_owned());
        let mut sandbox = models::Sandbox::from(metadata);
        sandbox.envd_access_token = envd_access_token;
        sandbox.traffic_access_token = Some(match traffic_access_token {
            Some(token) => Nullable::Present(token),
            None => Nullable::Null,
        });
        sandbox.domain = self
            .sandbox_proxy_domains()
            .first()
            .map(|domain| Nullable::Present(domain.clone()));
        sandbox
    }

    fn sandbox_detail_model(&self, metadata: SandboxMetadata) -> models::SandboxDetail {
        let envd_access_token = self
            .orchestrator
            .get_envd_access_token(&metadata)
            .map(|token| token.expose().to_owned());
        let mut sandbox = models::SandboxDetail::from(metadata);
        sandbox.envd_access_token = envd_access_token;
        sandbox.domain = self
            .sandbox_proxy_domains()
            .first()
            .map(|domain| Nullable::Present(domain.clone()));
        sandbox
    }
}

fn parse_metadata_filter(raw: &Option<String>) -> Option<HashMap<String, String>> {
    let raw = raw.as_ref()?;
    let map: HashMap<String, String> = url::form_urlencoded::parse(raw.as_bytes())
        .filter(|(key, value)| !key.is_empty() && !value.is_empty())
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    if map.is_empty() {
        None
    } else {
        Some(map)
    }
}

fn duration_from_secs(secs: Option<u32>) -> Option<Duration> {
    secs.map(|s| Duration::from_secs(s as u64))
}

fn cold_start_resources(body: &models::NewColdSandbox) -> Result<SandboxResources, models::Error> {
    let config = ConfigManager::global_config();
    let default_cpu = config.machine.vcpu_count;
    let default_mem = config.machine.mem_size_mib;
    let cpu_count = body.cpu_count.unwrap_or(default_cpu);
    if cpu_count == 0 {
        return Err(ApiImpl::error(
            400,
            "cpuCount must be greater than 0".to_string(),
        ));
    }
    let memory_mib = body.memory_mb.unwrap_or(default_mem);
    if memory_mib < 128 {
        return Err(ApiImpl::error(
            400,
            "memoryMB must be at least 128".to_string(),
        ));
    }
    let disk_size_mib = body.disk_size_mb.unwrap_or(0);
    if body.disk_size_mb.is_some() && (disk_size_mib < 1024 || !disk_size_mib.is_multiple_of(1024))
    {
        return Err(ApiImpl::error(
            400,
            "diskSizeMB must be at least 1024 and divisible by 1024".to_string(),
        ));
    }
    Ok(SandboxResources {
        cpu_count,
        memory_mib,
        // Zero means omitted; the orchestrator fills it from the resolved rootfs.
        disk_size_mib,
    })
}

/// Build source image configs from the resolved rootfs and attached drives.
fn build_image_configs(
    rootfs: &ResolvedBlockImage,
    attached: &[super::attached_drives::ResolvedAttachedDrive],
) -> ImageConfigs {
    let mut image_configs = ImageConfigs::new();
    if let Some(config) = &rootfs.raw_config {
        image_configs.add(None::<String>, "/", config.clone());
    }
    for r in attached {
        if let Some(config) = &r.raw_config {
            image_configs.add(
                Some(r.drive.drive_id()),
                r.drive.mount_path().display().to_string(),
                config.clone(),
            );
        }
    }
    image_configs
}

/// Convert a generated params model into the internal params map.
fn params_model_to_map(
    model: &std::collections::HashMap<String, agentenv_http_server::types::Object>,
) -> serde_json::Map<String, serde_json::Value> {
    model
        .iter()
        .map(|(key, value)| (key.clone(), value.0.clone()))
        .collect()
}

/// Convert stored params into the generated response model. Absent params
/// yield an empty object (empty params).
fn params_map_to_model(
    params: Option<&serde_json::Map<String, serde_json::Value>>,
) -> std::collections::HashMap<String, agentenv_http_server::types::Object> {
    match params {
        Some(map) => map
            .iter()
            .map(|(key, value)| {
                (
                    key.clone(),
                    agentenv_http_server::types::Object(value.clone()),
                )
            })
            .collect(),
        None => std::collections::HashMap::new(),
    }
}

/// Reject non-empty custom extension params when no custom extension is
/// configured. Empty params (absent or `{}`) are always allowed.
fn validate_custom_extension_params(params: Option<&CustomExtensionParams>) -> anyhow::Result<()> {
    if !crate::sandbox::custom_extension_params_is_empty(params)
        && crate::sandbox::CustomExtensionClient::global().is_none()
    {
        anyhow::bail!(
            "customExtensionParams requires the custom extension to be configured ([custom_extension].url)"
        );
    }
    Ok(())
}

fn network_policy_from_create(
    allow_internet_access: Option<bool>,
    network: Option<&models::SandboxNetworkConfig>,
) -> anyhow::Result<SandboxNetworkPolicy> {
    let base_policy = base_policy_from_allow_internet_access(allow_internet_access);
    let allow_out = network.and_then(|network| network.allow_out.clone());
    let deny_out = network.and_then(|network| network.deny_out.clone());
    let egress = SandboxNetworkEgressPolicy::new(allow_out, deny_out)?;
    let allow_public_traffic = network
        .and_then(|network| network.allow_public_traffic)
        .unwrap_or(true);
    let policy = SandboxNetworkPolicy::new(allow_public_traffic, base_policy, egress);
    validate_ipv4_cidrs(&policy)?;
    validate_domain_allowlist(&policy)?;
    Ok(policy)
}

fn network_policy_from_update(
    body: &models::SandboxNetworkUpdateConfig,
) -> anyhow::Result<SandboxNetworkPolicy> {
    let policy = SandboxNetworkEgressPolicy::new(body.allow_out.clone(), body.deny_out.clone())?;
    let policy = SandboxNetworkPolicy::new(
        true,
        base_policy_from_allow_internet_access(body.allow_internet_access),
        policy,
    );
    validate_ipv4_cidrs(&policy)?;
    validate_domain_allowlist(&policy)?;
    Ok(policy)
}

fn validate_ipv4_cidrs(policy: &SandboxNetworkPolicy) -> anyhow::Result<()> {
    if policy
        .egress
        .allowed_cidrs
        .iter()
        .chain(policy.egress.denied_cidrs.iter())
        .any(|cidr| matches!(cidr, ipnetwork::IpNetwork::V6(_)))
    {
        anyhow::bail!("IPv6 CIDRs are not supported by the sandbox network API");
    }
    Ok(())
}

fn validate_domain_allowlist(policy: &SandboxNetworkPolicy) -> anyhow::Result<()> {
    use crate::sandbox::ALL_INTERNET_TRAFFIC_CIDR;

    // E2B's domain inspection applies to HTTP/HTTPS (TCP 80/443); other TCP
    // ports remain CIDR-only. Do not reject a mixed domain/CIDR policy here:
    // the runtime still honors its explicit CIDR grants on every port.
    if policy.has_domain_allow_rules()
        && !policy
            .egress
            .denied_cidrs
            .iter()
            .any(|cidr| cidr == &ALL_INTERNET_TRAFFIC_CIDR)
    {
        anyhow::bail!("allowOut contains domains but denyOut is missing {ALL_INTERNET_TRAFFIC_CIDR} (ALL_TRAFFIC)");
    }
    Ok(())
}

impl ApiImpl {
    /// Creates a sandbox from a template or snapshot, preserving v1 additive
    /// drive launches and the v2 image-drive replacement policy.
    async fn create_sandbox_from_snapshot(
        &self,
        body: &models::NewSandbox,
        attached_drives: Option<&[models::AttachedDrive]>,
        restrict_image_drives: bool,
        route: &CreateRoute,
    ) -> Result<SandboxesPostResponse, ()> {
        let configured_repository =
            SnapshotRecord::configured_repository_identity(ConfigManager::global_config());
        if let Err(error) = validate_repository_identity(
            body.repository.as_deref(),
            configured_repository.as_deref(),
        ) {
            return Ok(SandboxesPostResponse::Status400_BadRequest(error));
        }
        if let Err(error) = validate_create_metadata(body.metadata.as_ref()) {
            return Ok(SandboxesPostResponse::Status400_BadRequest(error));
        }
        trace_create_request(&body.template_id, body.metadata.as_ref());
        let timer = SandboxStageTimer::new("create_warm");
        let snapshot = match timer
            .time(
                "load_snapshot",
                self.snapshot_manager.load_runnable(&body.template_id),
            )
            .await
        {
            Ok(Some(snapshot)) => snapshot,
            Ok(None) => {
                return Ok(SandboxesPostResponse::Status400_BadRequest(Self::error(
                    400,
                    format!("template {} not found", body.template_id),
                )));
            }
            Err(err) => {
                warn!(error = ?err, template_id = %body.template_id, "failed to load runnable snapshot");
                let error = Self::snapshot_manager_error(&err);
                // A snapshot whose publication has not committed is a state
                // conflict the caller can wait out, not a server failure.
                return Ok(if error.code == 409 {
                    SandboxesPostResponse::Status409_Conflict(error)
                } else {
                    SandboxesPostResponse::Status500_ServerError(error)
                });
            }
        };

        let network_policy =
            match network_policy_from_create(body.allow_internet_access, body.network.as_ref()) {
                Ok(network) => network,
                Err(err) => {
                    return Ok(SandboxesPostResponse::Status400_BadRequest(Self::error(
                        400,
                        err.to_string(),
                    )));
                }
            };

        let custom_params = body
            .custom_extension_params
            .as_ref()
            .map(params_model_to_map);
        if let Err(err) = validate_custom_extension_params(custom_params.as_ref()) {
            return Ok(SandboxesPostResponse::Status400_BadRequest(Self::error(
                400,
                err.to_string(),
            )));
        }

        if let Err(error) = check_snapshot_volume_replacement(
            &snapshot.committed().volume_snapshots,
            body.volume_mounts.is_some(),
        ) {
            return Ok(SandboxesPostResponse::Status400_BadRequest(error));
        }
        let managed_only = attached_drives.is_some_and(|drives| {
            !drives.is_empty() && drives.iter().all(|drive| {
                matches!(
                    &drive.source,
                    Nullable::Present(source) if source.drive_id.is_some() && source.image.is_none()
                )
            })
        });
        if restrict_image_drives && !managed_only {
            if let Err(error) =
                check_snapshot_attached_drives(snapshot.committed(), attached_drives.is_some())
            {
                return Ok(SandboxesPostResponse::Status400_BadRequest(error));
            }
        }
        let attached_drives = attached_drives.unwrap_or_default();
        let volume_drive_count = body
            .volume_mounts
            .as_ref()
            .map_or_else(|| snapshot.committed().volume_snapshots.len(), Vec::len);
        let requested_drive_count = attached_drives.len() + volume_drive_count;
        let free_slots = snapshot.manifest().free_drive_slots();
        if requested_drive_count > free_slots {
            return Ok(SandboxesPostResponse::Status400_BadRequest(Self::error(
                400,
                format!(
                    "this snapshot has {free_slots} free drive slots, but \
                     {requested_drive_count} attached drives and volumes were requested"
                ),
            )));
        }
        let image_resolver = self.image_resolver();
        let attached_drives: Vec<_> = match unless_cancelled!(
            SandboxesPostResponse::Status409_Conflict,
            timer.time(
                "resolve_attached_drives",
                resolve_attached_drives(attached_drives, image_resolver.as_ref()),
            )
        ) {
            Ok(resolved) => resolved
                .into_iter()
                .map(|resolved| resolved.drive.with_kind(ExtraDriveKind::LaunchSlot))
                .collect(),
            Err(err) => {
                warn!(error = %err.message, "failed to resolve attached drives");
                return Ok(Self::attached_drive_response(
                    err,
                    SandboxesPostResponse::Status400_BadRequest,
                    SandboxesPostResponse::Status404_NotFound,
                    SandboxesPostResponse::Status409_Conflict,
                    SandboxesPostResponse::Status503_ManagedDrivesAreNotAvailableOnThisNode,
                    SandboxesPostResponse::Status500_ServerError,
                ));
            }
        };

        let restores_volumes =
            body.volume_mounts.is_none() && !snapshot.committed().volume_snapshots.is_empty();
        let (requested_volume_mounts, restored_volume_ids) = if let Some(mounts) =
            body.volume_mounts.as_deref()
        {
            let mounts = match volume_mounts_from_model(Some(mounts)) {
                Ok(mounts) => mounts,
                Err(error) => {
                    return Ok(SandboxesPostResponse::Status400_BadRequest(error));
                }
            };
            if let Some(mounts) = &mounts {
                if let Err(error) = check_attached_drive_overlap(&attached_drives, mounts) {
                    return Ok(SandboxesPostResponse::Status400_BadRequest(error));
                }
            }
            (mounts, Vec::new())
        } else {
            match restore_snapshot_volume_mounts(self, &snapshot).await {
                Ok((mounts, volume_ids)) => ((!mounts.is_empty()).then_some(mounts), volume_ids),
                Err(error) => {
                    return Ok(match error.code {
                        500 => SandboxesPostResponse::Status500_ServerError(error),
                        _ => SandboxesPostResponse::Status400_BadRequest(error),
                    });
                }
            }
        };
        let PreparedVolumeMounts {
            owner: pending_volume_owner,
            drives: volume_drives,
            mounts: volume_mounts,
            volume_ids: reserved_volume_ids,
        } = match prepare_volume_mounts(self, requested_volume_mounts.as_ref()).await {
            Ok(prepared) => prepared,
            Err(error) => {
                cleanup_volume_ids(&self.volume_manager, &restored_volume_ids).await;
                return Ok(match error.code {
                    500.. => SandboxesPostResponse::Status500_ServerError(error),
                    409 => SandboxesPostResponse::Status409_Conflict(error),
                    _ => SandboxesPostResponse::Status400_BadRequest(error),
                });
            }
        };
        // Captured volume slots must stay first; only the tail is patched in
        // as new launch-time drives after loading the VM snapshot.
        let captured_extra_drives = if restores_volumes {
            volume_drives.len()
        } else {
            0
        };
        let mut extra_drives = Vec::with_capacity(attached_drives.len() + volume_drives.len());
        if restores_volumes {
            extra_drives.extend(volume_drives);
            extra_drives.extend(attached_drives);
        } else {
            extra_drives.extend(attached_drives);
            extra_drives.extend(volume_drives);
        }
        let captured_drives = snapshot.manifest().extra_drives();
        if let Err(error) = validate_extra_drive_layout(captured_drives.iter().chain(&extra_drives))
        {
            let _ = finish_volume_reservation(
                &self.volume_manager,
                pending_volume_owner.as_deref(),
                None,
                &reserved_volume_ids,
            )
            .await;
            cleanup_volume_ids(&self.volume_manager, &restored_volume_ids).await;
            return Ok(SandboxesPostResponse::Status400_BadRequest(error));
        }

        let request = CreateSandboxRequest {
            source: SandboxLaunchSource::Snapshot(Box::new((*snapshot).clone())),
            extra_drives,
            captured_extra_drives,
            timeout: duration_from_secs(body.timeout),
            timeout_action: match body.auto_pause {
                Some(false) => SandboxTimeoutAction::Delete,
                _ => SandboxTimeoutAction::Pause,
            },
            auto_resume: body.auto_resume.as_ref().is_some_and(|cfg| cfg.enabled),
            user_metadata: body.metadata.clone(),
            env_vars: body
                .env_vars
                .clone()
                .filter(|env_vars| !env_vars.is_empty()),
            network_policy,
            secure: body.secure == Some(true),
            custom_extension_params: custom_params,
            volume_mounts,
            request_key: body.request_id.clone(),
        };

        match timer
            .time("create_sandbox", route.launch(&self.orchestrator, request))
            .await
        {
            Ok(metadata) => {
                if let Err(error) = finish_volume_reservation(
                    &self.volume_manager,
                    pending_volume_owner.as_deref(),
                    Some(metadata.id),
                    &reserved_volume_ids,
                )
                .await
                {
                    let _ = self.orchestrator.delete_sandbox(metadata.id).await;
                    if let Some(owner) = pending_volume_owner.as_deref() {
                        let _ = self
                            .volume_manager
                            .replace_owner_for(owner, None, &reserved_volume_ids)
                            .await;
                    }
                    cleanup_volume_ids(&self.volume_manager, &restored_volume_ids).await;
                    return Ok(SandboxesPostResponse::Status500_ServerError(Self::error(
                        500,
                        format!("failed to finalize volume reservation: {error}"),
                    )));
                }
                let sandbox_id = metadata.id.to_string();
                trace_sandbox_id(&sandbox_id);
                Ok(
                    SandboxesPostResponse::Status201_TheSandboxWasCreatedSuccessfully {
                        body: self.sandbox_model(metadata),
                        x_agentenv_sandbox_id: Some(sandbox_id),
                    },
                )
            }
            Err(err) => {
                let _ = finish_volume_reservation(
                    &self.volume_manager,
                    pending_volume_owner.as_deref(),
                    None,
                    &reserved_volume_ids,
                )
                .await;
                cleanup_volume_ids(&self.volume_manager, &restored_volume_ids).await;
                if let Some(error) = create_replay_rejection(&err) {
                    return Ok(SandboxesPostResponse::Status409_Conflict(error));
                }
                if let Some(drive_error) = drive_error_from_launch(&err) {
                    return Ok(Self::attached_drive_response(
                        Self::error(
                            i32::from(drive_error.status_code()),
                            drive_error.to_string(),
                        ),
                        SandboxesPostResponse::Status400_BadRequest,
                        SandboxesPostResponse::Status404_NotFound,
                        SandboxesPostResponse::Status409_Conflict,
                        SandboxesPostResponse::Status503_ManagedDrivesAreNotAvailableOnThisNode,
                        SandboxesPostResponse::Status500_ServerError,
                    ));
                }
                // The custom extension rejected the start hook with a 4xx
                // (start-resume for template-based creates).
                if let Some(message) = hook_client_error_message(&err) {
                    return Ok(SandboxesPostResponse::Status400_BadRequest(Self::error(
                        400, message,
                    )));
                }
                Ok(SandboxesPostResponse::Status500_ServerError(
                    Self::internal_error(&err),
                ))
            }
        }
    }
    /// Creates a sandbox from an external OCI image, answering as the
    /// synchronous endpoint does. `route` says how the launch reaches the
    /// orchestrator.
    async fn create_cold_sandbox(
        &self,
        body: &models::NewColdSandbox,
        route: &CreateRoute,
    ) -> Result<SandboxesColdPostResponse, ()> {
        let configured_repository =
            SnapshotRecord::configured_repository_identity(ConfigManager::global_config());
        if let Err(error) = validate_repository_identity(
            body.repository.as_deref(),
            configured_repository.as_deref(),
        ) {
            return Ok(SandboxesColdPostResponse::Status400_BadRequest(error));
        }
        if let Err(error) = validate_create_metadata(body.metadata.as_ref()) {
            return Ok(SandboxesColdPostResponse::Status400_BadRequest(error));
        }
        trace_create_request(&body.image, body.metadata.as_ref());
        let image_resolver = self.image_resolver();
        let timer = SandboxStageTimer::new("create_cold");
        let resolved_rootfs = match unless_cancelled!(
            SandboxesColdPostResponse::Status409_Conflict,
            timer.time("resolve_rootfs", image_resolver.resolve(&body.image))
        ) {
            Ok(resolved) => resolved,
            Err(err) if err.is_user_error() => {
                return Ok(SandboxesColdPostResponse::Status400_BadRequest(
                    Self::error(400, err.to_string()),
                ));
            }
            Err(err) => {
                warn!(error = %format_args!("{err:#}"), image = %body.image, "failed to resolve sandbox rootfs image");
                return Ok(SandboxesColdPostResponse::Status500_ServerError(
                    Self::error(
                        500,
                        format!("resolve sandbox rootfs image '{}': {err:#}", body.image),
                    ),
                ));
            }
        };
        let resources = match cold_start_resources(body) {
            Ok(resources) => resources,
            Err(err) => return Ok(SandboxesColdPostResponse::Status400_BadRequest(err)),
        };
        let resolved_attached = match unless_cancelled!(
            SandboxesColdPostResponse::Status409_Conflict,
            timer.time(
                "resolve_attached_drives",
                resolve_attached_drives(
                    body.attached_drives.as_deref().unwrap_or_default(),
                    image_resolver.as_ref(),
                ),
            )
        ) {
            Ok(resolved) => resolved,
            Err(err) => {
                warn!(error = %err.message, "failed to resolve attached drives");
                return Ok(Self::attached_drive_response(
                    err,
                    SandboxesColdPostResponse::Status400_BadRequest,
                    SandboxesColdPostResponse::Status404_NotFound,
                    SandboxesColdPostResponse::Status409_Conflict,
                    SandboxesColdPostResponse::Status503_ManagedDrivesAreNotAvailableOnThisNode,
                    SandboxesColdPostResponse::Status500_ServerError,
                ));
            }
        };

        let network_policy =
            match network_policy_from_create(body.allow_internet_access, body.network.as_ref()) {
                Ok(network) => network,
                Err(err) => {
                    return Ok(SandboxesColdPostResponse::Status400_BadRequest(
                        Self::error(400, err.to_string()),
                    ));
                }
            };

        let custom_params = body
            .custom_extension_params
            .as_ref()
            .map(params_model_to_map);
        if let Err(err) = validate_custom_extension_params(custom_params.as_ref()) {
            return Ok(SandboxesColdPostResponse::Status400_BadRequest(
                Self::error(400, err.to_string()),
            ));
        }

        let requested_volume_mounts = match volume_mounts_from_model(body.volume_mounts.as_deref())
        {
            Ok(mounts) => mounts,
            Err(error) => {
                return Ok(SandboxesColdPostResponse::Status400_BadRequest(error));
            }
        };
        let PreparedVolumeMounts {
            owner: pending_volume_owner,
            drives: volume_drives,
            mounts: volume_mounts,
            volume_ids: reserved_volume_ids,
        } = match prepare_volume_mounts(self, requested_volume_mounts.as_ref()).await {
            Ok(prepared) => prepared,
            Err(error) if error.code >= 500 => {
                return Ok(SandboxesColdPostResponse::Status500_ServerError(error));
            }
            Err(error) if error.code == 409 => {
                return Ok(SandboxesColdPostResponse::Status409_Conflict(error));
            }
            Err(error) => return Ok(SandboxesColdPostResponse::Status400_BadRequest(error)),
        };

        let image_configs = build_image_configs(&resolved_rootfs, &resolved_attached);
        let mut extra_drives: Vec<_> = resolved_attached.into_iter().map(|r| r.drive).collect();
        extra_drives.extend(volume_drives);
        if let Err(error) = validate_extra_drive_layout(&extra_drives) {
            let _ = finish_volume_reservation(
                &self.volume_manager,
                pending_volume_owner.as_deref(),
                None,
                &reserved_volume_ids,
            )
            .await;
            return Ok(SandboxesColdPostResponse::Status400_BadRequest(error));
        }

        let request = CreateSandboxRequest {
            source: SandboxLaunchSource::Image {
                image_ref: resolved_rootfs.image_ref,
                overlaybd_config_path: resolved_rootfs.overlaybd_config_path,
                context: Box::new(resolved_rootfs.base_context.into()),
                resources: Some(resources),
                extra_drives,
                extra_boot_args: body.extra_boot_args.clone(),
                image_configs: Box::new(image_configs),
            },
            extra_drives: Vec::new(),
            captured_extra_drives: 0,
            timeout: duration_from_secs(body.timeout),
            timeout_action: match body.auto_pause {
                Some(false) => SandboxTimeoutAction::Delete,
                _ => SandboxTimeoutAction::Pause,
            },
            auto_resume: body.auto_resume.as_ref().is_some_and(|cfg| cfg.enabled),
            user_metadata: body.metadata.clone(),
            env_vars: body
                .env_vars
                .clone()
                .filter(|env_vars| !env_vars.is_empty()),
            network_policy,
            secure: body.secure == Some(true),
            custom_extension_params: custom_params,
            volume_mounts,
            request_key: body.request_id.clone(),
        };

        match timer
            .time("create_sandbox", route.launch(&self.orchestrator, request))
            .await
        {
            Ok(metadata) => {
                if let Err(error) = finish_volume_reservation(
                    &self.volume_manager,
                    pending_volume_owner.as_deref(),
                    Some(metadata.id),
                    &reserved_volume_ids,
                )
                .await
                {
                    let _ = self.orchestrator.delete_sandbox(metadata.id).await;
                    if let Some(owner) = pending_volume_owner.as_deref() {
                        let _ = self
                            .volume_manager
                            .replace_owner_for(owner, None, &reserved_volume_ids)
                            .await;
                    }
                    return Ok(SandboxesColdPostResponse::Status500_ServerError(
                        Self::error(
                            500,
                            format!("failed to finalize volume reservation: {error}"),
                        ),
                    ));
                }
                let sandbox_id = metadata.id.to_string();
                trace_sandbox_id(&sandbox_id);
                Ok(
                    SandboxesColdPostResponse::Status201_TheSandboxWasCreatedSuccessfully {
                        body: self.sandbox_model(metadata),
                        x_agentenv_sandbox_id: Some(sandbox_id),
                    },
                )
            }
            Err(err) => {
                let _ = finish_volume_reservation(
                    &self.volume_manager,
                    pending_volume_owner.as_deref(),
                    None,
                    &reserved_volume_ids,
                )
                .await;
                let invalid_request = match &err {
                    OrchestratorError::SandboxOperationFailed { source, .. } => {
                        source.chain().find_map(|cause| {
                            cause
                                .downcast_ref::<uvm_ublk_daemon::InvalidRequestError>()
                                .map(ToString::to_string)
                        })
                    }
                    _ => None,
                };
                // The custom extension rejecting the start hook with a 4xx is
                // a client error too.
                let invalid_request = invalid_request.or_else(|| hook_client_error_message(&err));
                match invalid_request {
                    Some(message) => Ok(SandboxesColdPostResponse::Status400_BadRequest(
                        Self::error(400, message),
                    )),
                    None => {
                        if let Some(error) = create_replay_rejection(&err) {
                            return Ok(SandboxesColdPostResponse::Status409_Conflict(error));
                        }
                        if let Some(drive_error) = drive_error_from_launch(&err) {
                            let status = drive_error.status_code();
                            let error = Self::error(i32::from(status), drive_error.to_string());
                            return Ok(match status {
                                404 => SandboxesColdPostResponse::Status404_NotFound(error),
                                409 => SandboxesColdPostResponse::Status409_Conflict(error),
                                503 => SandboxesColdPostResponse::Status503_ManagedDrivesAreNotAvailableOnThisNode(error),
                                500 => SandboxesColdPostResponse::Status500_ServerError(error),
                                _ => SandboxesColdPostResponse::Status400_BadRequest(error),
                            });
                        }
                        Ok(SandboxesColdPostResponse::Status500_ServerError(
                            Self::internal_error(&err),
                        ))
                    }
                }
            }
        }
    }
    /// Runs one capture's publication to completion: counts its upload, runs
    /// the publish, and records a failure on the durable record so polls see
    /// it even when nobody reads the returned error.
    pub(crate) async fn run_snapshot_publication<F, P>(
        &self,
        timer: SandboxStageTimer,
        metadata: SnapshotPublishMetadata,
        publish: F,
    ) -> crate::repository::RepositoryResult<SnapshotRecord>
    where
        F: FnOnce(Arc<SnapshotManager>, SnapshotPublishMetadata) -> P,
        P: Future<Output = crate::repository::RepositoryResult<SnapshotRecord>>,
    {
        let snapshot_id = metadata.id.clone();
        let upload = self.snapshot_manager.track_publication(&snapshot_id);
        // The publication's stage span joins the request's trace by context,
        // not by tracing parenting: a tracing child would hold the request's
        // span open in the registry until the upload finishes, long after the
        // request answered `201`.
        let publish_span = timer.detached_stage_span("publish");
        let result = crate::operation::scope_upload(
            upload,
            timer.time_in_span(
                "publish",
                publish_span,
                publish(Arc::clone(&self.snapshot_manager), metadata),
            ),
        )
        .await;
        if let Err(err) = &result {
            warn!(snapshot_id = %snapshot_id, error = %err, "snapshot publication failed");
            if let Err(mark) = self
                .snapshot_manager
                .fail_publication(&snapshot_id, err.to_string())
                .await
            {
                warn!(snapshot_id = %snapshot_id, error = %mark, "failed to record snapshot publication failure");
            }
        }
        self.snapshot_manager
            .finish_publication_tracking(&snapshot_id);
        result
    }

    /// Runs one committed capture's publication in a task detached from the
    /// request: dropping the returned handle (or the HTTP connection behind
    /// it) never cancels the publish. Failures land on the durable record
    /// where polls report them, so a lost error response never loses the
    /// error.
    pub(crate) fn spawn_snapshot_publication<F, P>(
        &self,
        timer: SandboxStageTimer,
        metadata: SnapshotPublishMetadata,
        publish: F,
    ) -> tokio::task::JoinHandle<()>
    where
        F: FnOnce(Arc<SnapshotManager>, SnapshotPublishMetadata) -> P + Send + 'static,
        P: Future<Output = crate::repository::RepositoryResult<SnapshotRecord>> + Send + 'static,
    {
        let api = self.clone();
        // `tokio::spawn` does not carry the tracing context. Without it the
        // detached publish span adopts no parent, so the sampler treats it as
        // a root and drops it even when the request's trace is sampled.
        let parent = tracing::Span::current();
        tokio::spawn(
            async move {
                let _ = api.run_snapshot_publication(timer, metadata, publish).await;
            }
            .instrument(parent),
        )
    }

    /// Runs a publication in a task and waits for it. A client that
    /// disconnects stops waiting, but the upload and its commit still finish:
    /// the default "publish then use" request never cancels work it started.
    async fn publish_snapshot_before_answering<F, P>(
        &self,
        timer: SandboxStageTimer,
        metadata: SnapshotPublishMetadata,
        publish: F,
    ) -> crate::repository::RepositoryResult<SnapshotRecord>
    where
        F: FnOnce(Arc<SnapshotManager>, SnapshotPublishMetadata) -> P + Send + 'static,
        P: Future<Output = crate::repository::RepositoryResult<SnapshotRecord>> + Send + 'static,
    {
        let snapshot_id = metadata.id.clone();
        let api = self.clone();
        // See `spawn_snapshot_publication`: the spawned task must inherit the
        // handler's tracing context for the publish span to join the trace.
        let parent = tracing::Span::current();
        let publication = tokio::spawn(
            async move { api.run_snapshot_publication(timer, metadata, publish).await }
                .instrument(parent),
        );
        match publication.await {
            Ok(result) => result,
            Err(join) => {
                let error =
                    crate::repository::RepositoryError::backend("join snapshot publication", join);
                warn!(snapshot_id = %snapshot_id, error = %error, "snapshot publication task ended without a result");
                if let Err(mark) = self
                    .snapshot_manager
                    .fail_publication(&snapshot_id, error.to_string())
                    .await
                {
                    warn!(snapshot_id = %snapshot_id, error = %mark, "failed to record snapshot publication failure");
                }
                Err(error)
            }
        }
    }

    /// Writes the durable pending record a capture's publication is tracked
    /// by, before any layer uploads. Polls answer `publishing` from it, and a
    /// failure lands on it; the alias is bound only when the publication
    /// commits.
    async fn begin_snapshot_publication(
        &self,
        timer: &SandboxStageTimer,
        sandbox_id: &SandboxId,
        metadata: &SnapshotPublishMetadata,
    ) -> Result<SnapshotRecord, models::Error> {
        match timer
            .time(
                "begin_publication",
                self.snapshot_manager.begin_publication(metadata),
            )
            .await
        {
            Ok(record) => Ok(record),
            Err(err) => {
                let error =
                    Self::bad_request_for_repository_build_error(&err).unwrap_or_else(|| {
                        warn!(error = ?err, %sandbox_id, "failed to open snapshot publication");
                        Self::error(500, err.to_string())
                    });
                Err(error)
            }
        }
    }
}

#[async_trait]
impl Sandboxes<()> for ApiImpl {
    type Claims = super::Claims;

    async fn sandboxes_cold_post(
        &self,
        _method: &Method,
        _host: &Host,
        _cookies: &CookieJar,
        _claims: &Self::Claims,
        query_params: &models::SandboxesColdPostQueryParams,
        body: &models::NewColdSandbox,
    ) -> Result<SandboxesColdPostResponse, ()> {
        if query_params.r#async == Some(true) {
            return Ok(self.accept_cold_create(body).await);
        }
        self.create_cold_sandbox(body, &CreateRoute::Inline).await
    }

    async fn sandboxes_metrics_get(
        &self,
        _method: &Method,
        _host: &Host,
        _cookies: &CookieJar,
        _claims: &Self::Claims,
        query: &models::SandboxesMetricsGetQueryParams,
    ) -> Result<SandboxesMetricsGetResponse, ()> {
        use SandboxesMetricsGetResponse::*;
        let ids = match parse_sandbox_ids(&query.sandbox_ids, 100) {
            Ok(ids) => ids,
            Err(message) => return Ok(Status400_BadRequest(ApiImpl::error(400, message))),
        };
        match self.orchestrator.latest_sandbox_metrics(&ids).await {
            Ok(samples) => Ok(
                Status200_SuccessfullyReturnedAllRunningSandboxesWithMetrics(
                    models::SandboxesWithMetrics {
                        sandboxes: samples
                            .into_iter()
                            .map(|(id, metric)| (id.to_string(), metric.into()))
                            .collect(),
                    },
                ),
            ),
            Err(error) => Ok(Status500_ServerError(error.into())),
        }
    }

    async fn v2_sandboxes_sandbox_id_logs_get(
        &self,
        _method: &Method,
        _host: &Host,
        _cookies: &CookieJar,
        _claims: &Self::Claims,
        path: &models::V2SandboxesSandboxIdLogsGetPathParams,
        query: &models::V2SandboxesSandboxIdLogsGetQueryParams,
    ) -> Result<V2SandboxesSandboxIdLogsGetResponse, ()> {
        use V2SandboxesSandboxIdLogsGetResponse::*;
        let Ok(id) = SandboxId::parse_str(&path.sandbox_id) else {
            return Ok(Status404_NotFound(sandbox_not_found(&path.sandbox_id)));
        };
        let level = query.level.map(Into::into);
        match self
            .orchestrator
            .sandbox_logs(
                id,
                query.cursor.map(|value| value as i64),
                query.limit.unwrap_or(1000) as usize,
                query.direction != Some(models::LogsDirection::LogsDirectionForward),
                level,
                query.search.clone(),
            )
            .await
        {
            Ok(entries) => Ok(Status200_SuccessfullyReturnedTheSandboxLogs(
                models::SandboxLogsV2Response {
                    logs: entries
                        .into_iter()
                        .map(|entry| models::SandboxLogEntry {
                            timestamp: entry.timestamp,
                            level: entry.level.into(),
                            message: entry.message,
                            fields: entry.fields.into_iter().collect(),
                        })
                        .collect(),
                },
            )),
            Err(OrchestratorError::SandboxNotFound(_)) => {
                Ok(Status404_NotFound(sandbox_not_found(&path.sandbox_id)))
            }
            Err(error) => {
                warn!(sandbox_id = %id, %error, "sandbox log query failed");
                Ok(Status500_ServerError(ApiImpl::error(
                    500,
                    "Failed to fetch sandbox logs",
                )))
            }
        }
    }

    async fn sandboxes_sandbox_id_metrics_get(
        &self,
        _method: &Method,
        _host: &Host,
        _cookies: &CookieJar,
        _claims: &Self::Claims,
        path: &models::SandboxesSandboxIdMetricsGetPathParams,
        query: &models::SandboxesSandboxIdMetricsGetQueryParams,
    ) -> Result<SandboxesSandboxIdMetricsGetResponse, ()> {
        use SandboxesSandboxIdMetricsGetResponse::*;
        if !valid_metrics_interval(query.start, query.end) {
            return Ok(Status400_BadRequest(ApiImpl::error(
                400,
                "start/end must be non-negative and start must not exceed end",
            )));
        }
        let Ok(id) = SandboxId::parse_str(&path.sandbox_id) else {
            return Ok(Status404_NotFound(sandbox_not_found(&path.sandbox_id)));
        };
        match self
            .orchestrator
            .sandbox_metrics_history(
                id,
                query.start.map(|t| t as i64),
                query.end.map(|t| t as i64),
            )
            .await
        {
            Ok(samples) => Ok(Status200_SuccessfullyReturnedTheSandboxMetrics(
                samples.into_iter().map(Into::into).collect(),
            )),
            Err(OrchestratorError::SandboxNotFound(_)) => {
                Ok(Status404_NotFound(sandbox_not_found(&path.sandbox_id)))
            }
            Err(error) => Ok(Status500_ServerError(error.into())),
        }
    }

    async fn sandboxes_sandbox_id_usage_get(
        &self,
        _method: &Method,
        _host: &Host,
        _cookies: &CookieJar,
        _claims: &Self::Claims,
        path: &models::SandboxesSandboxIdUsageGetPathParams,
    ) -> Result<SandboxesSandboxIdUsageGetResponse, ()> {
        use SandboxesSandboxIdUsageGetResponse::*;
        let Ok(id) = SandboxId::parse_str(&path.sandbox_id) else {
            return Ok(Status404_NotFound(sandbox_not_found(&path.sandbox_id)));
        };
        match self.orchestrator.sandbox_usage(id).await {
            Ok(usage) => Ok(Status200_SuccessfullyReturnedTheSandboxUsage(usage.into())),
            Err(OrchestratorError::SandboxNotFound(_)) => {
                Ok(Status404_NotFound(sandbox_not_found(&path.sandbox_id)))
            }
            Err(OrchestratorError::InvalidSandboxState { state, .. })
                if !matches!(state, SandboxState::Running) =>
            {
                Ok(Status409_Conflict(ApiImpl::error(
                    409,
                    "sandbox is not running: usage is measured for a live sandbox only; collect the final reading before pausing or deleting it",
                )))
            }
            Err(OrchestratorError::SandboxOperationFailed {
                operation: SandboxOperation::ReadUsage,
                ..
            }) => Ok(Status409_Conflict(ApiImpl::error(
                409,
                "sandbox has no usage meter",
            ))),
            Err(error) => Ok(Status500_ServerError(error.into())),
        }
    }

    async fn sandboxes_usage_get(
        &self,
        _method: &Method,
        _host: &Host,
        _cookies: &CookieJar,
        _claims: &Self::Claims,
        query: &models::SandboxesUsageGetQueryParams,
    ) -> Result<SandboxesUsageGetResponse, ()> {
        use SandboxesUsageGetResponse::*;
        let ids = match parse_sandbox_ids(&query.sandbox_ids, 256) {
            Ok(ids) => ids,
            Err(message) => return Ok(Status400_BadRequest(ApiImpl::error(400, message))),
        };
        let (usage, missing, missing_reasons) =
            collect_sandbox_usage(&ids, |id| self.orchestrator.sandbox_usage_for_batch(id)).await;
        Ok(Status200_SuccessfullyReturnedTheSandboxUsageBatch(
            models::SandboxUsageBatch {
                usage,
                missing,
                missing_reasons,
            },
        ))
    }

    async fn sandboxes_get(
        &self,
        _method: &Method,
        _host: &Host,
        _cookies: &CookieJar,
        _claims: &Self::Claims,
        query_params: &models::SandboxesGetQueryParams,
    ) -> Result<SandboxesGetResponse, ()> {
        let filter = SandboxListFilter {
            states: Some(vec![SandboxState::Running]),
            user_metadata: parse_metadata_filter(&query_params.metadata),
            ..SandboxListFilter::matches_all()
        };

        let list = match self.orchestrator.list_sandboxes_filtered(filter).await {
            Ok(list) => list,
            Err(err) => {
                return Ok(SandboxesGetResponse::Status500_ServerError(err.into()));
            }
        };

        let out = list
            .iter()
            .map(|metadata| models::ListedSandbox::from(metadata.as_ref()))
            .collect();

        Ok(SandboxesGetResponse::Status200_SuccessfullyReturnedAllRunningSandboxes(out))
    }

    async fn sandboxes_post(
        &self,
        _method: &Method,
        _host: &Host,
        _cookies: &CookieJar,
        _claims: &Self::Claims,
        query_params: &models::SandboxesPostQueryParams,
        body: &models::NewSandbox,
    ) -> Result<SandboxesPostResponse, ()> {
        if query_params.r#async == Some(true) {
            return Ok(self.accept_snapshot_create(body).await);
        }
        self.create_sandbox_from_snapshot(
            body,
            body.attached_drives.as_deref(),
            false,
            &CreateRoute::Inline,
        )
        .await
    }

    async fn v2_sandboxes_post(
        &self,
        _method: &Method,
        _host: &Host,
        _cookies: &CookieJar,
        _claims: &Self::Claims,
        body: &models::NewSandboxV2,
    ) -> Result<V2SandboxesPostResponse, ()> {
        let attached_drives = body.attached_drives.as_deref();
        let body = models::NewSandbox {
            template_id: body.template_id.clone(),
            request_id: body.request_id.clone(),
            repository: body.repository.clone(),
            timeout: Some(body.timeout.unwrap_or(300)),
            auto_pause: body.auto_pause,
            auto_resume: body.auto_resume.clone(),
            secure: Some(true),
            allow_internet_access: body.allow_internet_access,
            network: body.network.clone(),
            metadata: body.metadata.clone(),
            env_vars: body.env_vars.clone(),
            custom_extension_params: body.custom_extension_params.clone(),
            mcp: body.mcp.clone(),
            volume_mounts: body.volume_mounts.clone(),
            attached_drives: None,
        };
        Ok(
            match self
                .create_sandbox_from_snapshot(&body, attached_drives, true, &CreateRoute::Inline)
                .await?
            {
                SandboxesPostResponse::Status201_TheSandboxWasCreatedSuccessfully {
                    body,
                    x_agentenv_sandbox_id,
                } => V2SandboxesPostResponse::Status201_TheSandboxWasCreatedSuccessfully {
                    body,
                    x_agentenv_sandbox_id,
                },
                SandboxesPostResponse::Status202_TheOperationWasAccepted { .. } => {
                    unreachable!("v2 create never asks for an asynchronous operation")
                }
                SandboxesPostResponse::Status400_BadRequest(error) => {
                    V2SandboxesPostResponse::Status400_BadRequest(error)
                }
                SandboxesPostResponse::Status401_AuthenticationError(error) => {
                    V2SandboxesPostResponse::Status401_AuthenticationError(error)
                }
                SandboxesPostResponse::Status404_NotFound(error) => {
                    V2SandboxesPostResponse::Status404_NotFound(error)
                }
                SandboxesPostResponse::Status503_ManagedDrivesAreNotAvailableOnThisNode(error) => {
                    V2SandboxesPostResponse::Status503_ManagedDrivesAreNotAvailableOnThisNode(error)
                }
                SandboxesPostResponse::Status409_Conflict(error) => {
                    V2SandboxesPostResponse::Status409_Conflict(error)
                }
                SandboxesPostResponse::Status500_ServerError(error) => {
                    V2SandboxesPostResponse::Status500_ServerError(error)
                }
            },
        )
    }

    async fn v2_sandboxes_sandbox_id_connect_post(
        &self,
        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        claims: &Self::Claims,
        path_params: &models::V2SandboxesSandboxIdConnectPostPathParams,
        body: &Option<models::ConnectSandboxV2>,
    ) -> Result<V2SandboxesSandboxIdConnectPostResponse, ()> {
        use SandboxesSandboxIdConnectPostResponse as V1;
        use V2SandboxesSandboxIdConnectPostResponse as V2;

        let path_params = models::SandboxesSandboxIdConnectPostPathParams {
            sandbox_id: path_params.sandbox_id.clone(),
        };
        let body = models::ConnectSandbox {
            timeout: body.as_ref().and_then(|body| body.timeout).unwrap_or(300),
            volume_mounts: None,
        };
        Ok(
            match self
                .sandboxes_sandbox_id_connect_post(
                    method,
                    host,
                    cookies,
                    claims,
                    &path_params,
                    &models::SandboxesSandboxIdConnectPostQueryParams { r#async: None },
                    &body,
                )
                .await?
            {
                V1::Status202_TheOperationWasAccepted { .. } => {
                    unreachable!("v2 connect never asks for an asynchronous operation")
                }
                V1::Status200_TheSandboxWasAlreadyRunning(body) => {
                    V2::Status200_TheSandboxWasAlreadyRunning(body)
                }
                V1::Status201_TheSandboxWasResumedSuccessfully(body) => {
                    V2::Status201_TheSandboxWasResumedSuccessfully(body)
                }
                V1::Status400_BadRequest(error) => V2::Status400_BadRequest(error),
                V1::Status401_AuthenticationError(error) => {
                    V2::Status401_AuthenticationError(error)
                }
                V1::Status404_NotFound(error) => V2::Status404_NotFound(error),
                V1::Status409_Conflict(error) => V2::Status409_Conflict(error),
                V1::Status500_ServerError(error) => V2::Status500_ServerError(error),
            },
        )
    }

    async fn sandboxes_sandbox_id_connect_post(
        &self,
        _method: &Method,
        _host: &Host,
        _cookies: &CookieJar,
        _claims: &Self::Claims,
        path_params: &models::SandboxesSandboxIdConnectPostPathParams,
        query_params: &models::SandboxesSandboxIdConnectPostQueryParams,
        body: &models::ConnectSandbox,
    ) -> Result<SandboxesSandboxIdConnectPostResponse, ()> {
        let path_id = &path_params.sandbox_id;
        let Ok(sandbox_id) = SandboxId::parse_str(path_id) else {
            return Ok(SandboxesSandboxIdConnectPostResponse::Status404_NotFound(
                sandbox_not_found(path_id),
            ));
        };
        let metadata = match self.orchestrator.get_sandbox(&sandbox_id).await {
            Ok(Some(metadata)) => metadata,
            Ok(None) => {
                return Ok(SandboxesSandboxIdConnectPostResponse::Status404_NotFound(
                    sandbox_not_found(sandbox_id),
                ));
            }
            Err(err) => {
                return Ok(
                    SandboxesSandboxIdConnectPostResponse::Status500_ServerError(err.into()),
                );
            }
        };

        let requested = match volume_mounts_from_model(body.volume_mounts.as_deref()) {
            Ok(requested) => requested,
            Err(error) => {
                return Ok(SandboxesSandboxIdConnectPostResponse::Status400_BadRequest(
                    error,
                ));
            }
        };

        if query_params.r#async == Some(true) {
            // Only a connect that has to resume has work to wait for; every
            // other connect answers at once below.
            let resumes = match requested {
                None => matches!(metadata.state, SandboxState::Paused | SandboxState::Pausing),
                Some(_) => metadata.state != SandboxState::Killing,
            };
            if resumes {
                let timeout = NewTimeout::Set(Duration::from_secs(body.timeout as u64));
                return Ok(
                    match self
                        .accept_resume(sandbox_id, &metadata, timeout, requested, None)
                        .await
                    {
                        Accepted::Operation(record) => {
                            SandboxesSandboxIdConnectPostResponse::Status202_TheOperationWasAccepted {
                                x_agentenv_sandbox_id: Some(sandbox_id.to_string()),
                                body: async_ops::operation_model(&record),
                            }
                        }
                        Accepted::Ready(sandbox) => {
                            SandboxesSandboxIdConnectPostResponse::Status201_TheSandboxWasResumedSuccessfully(sandbox)
                        }
                        Accepted::Rejected(error) => match error.code {
                            404 => SandboxesSandboxIdConnectPostResponse::Status404_NotFound(error),
                            400 => SandboxesSandboxIdConnectPostResponse::Status400_BadRequest(error),
                            409 => SandboxesSandboxIdConnectPostResponse::Status409_Conflict(error),
                            _ => SandboxesSandboxIdConnectPostResponse::Status500_ServerError(error),
                        },
                    },
                );
            }
        }

        if requested.is_none() {
            // No volume mounts requested: keep the historical connect behavior.
            match metadata.state {
                SandboxState::Creating
                | SandboxState::Resuming
                | SandboxState::Running
                | SandboxState::Snapshotting
                | SandboxState::Forking => {
                    match self
                        .orchestrator
                        .keep_alive_for(sandbox_id, duration_from_secs(Some(body.timeout)), false)
                        .await
                    {
                        Ok(_) => {}
                        Err(OrchestratorError::SandboxNotFound(id)) => {
                            return Ok(SandboxesSandboxIdConnectPostResponse::Status404_NotFound(
                                sandbox_not_found(id),
                            ));
                        }
                        Err(OrchestratorError::InvalidTimeout { timeout, .. }) => {
                            return Ok(
                                SandboxesSandboxIdConnectPostResponse::Status400_BadRequest(
                                    Self::error(400, format!("invalid timeout: {timeout:?}")),
                                ),
                            );
                        }
                        Err(err) => {
                            return Ok(
                                SandboxesSandboxIdConnectPostResponse::Status500_ServerError(
                                    err.into(),
                                ),
                            );
                        }
                    }
                    return Ok(
                        SandboxesSandboxIdConnectPostResponse::Status200_TheSandboxWasAlreadyRunning(
                            self.sandbox_model(metadata),
                        ),
                    );
                }
                SandboxState::Killing => {
                    return Ok(SandboxesSandboxIdConnectPostResponse::Status404_NotFound(
                        sandbox_not_found(sandbox_id),
                    ));
                }
                SandboxState::Pausing | SandboxState::Paused => {}
            }

            // try to resume the sandbox
            match self
                .orchestrator
                .resume_sandbox(
                    sandbox_id,
                    NewTimeout::Set(Duration::from_secs(body.timeout as u64)),
                )
                .await
            {
                Ok(resumed_metadata) => {
                    return Ok(
                    SandboxesSandboxIdConnectPostResponse::Status201_TheSandboxWasResumedSuccessfully(
                        self.sandbox_model(resumed_metadata),
                    ),
                );
                }
                Err(OrchestratorError::SandboxNotFound(id)) => {
                    return Ok(SandboxesSandboxIdConnectPostResponse::Status404_NotFound(
                        sandbox_not_found(id),
                    ));
                }
                Err(OrchestratorError::InvalidSandboxState { state, .. }) => {
                    return Ok(SandboxesSandboxIdConnectPostResponse::Status400_BadRequest(
                        Self::error(
                            400,
                            format!("sandbox cannot be resumed from {} state", state),
                        ),
                    ));
                }
                Err(err @ OrchestratorError::SandboxOperationConflict { .. }) => {
                    return Ok(SandboxesSandboxIdConnectPostResponse::Status409_Conflict(
                        Self::error(409, err.to_string()),
                    ));
                }
                Err(err) => {
                    return Ok(
                        SandboxesSandboxIdConnectPostResponse::Status500_ServerError(err.into()),
                    );
                }
            }
        }

        if metadata.state == SandboxState::Killing {
            return Ok(SandboxesSandboxIdConnectPostResponse::Status404_NotFound(
                sandbox_not_found(sandbox_id),
            ));
        }

        // Volume mounts were requested: validate and attach them, which also
        // enforces exact-match semantics for an already-running sandbox.
        match resume_sandbox_with_volume_mounts(
            self,
            sandbox_id,
            NewTimeout::Set(Duration::from_secs(body.timeout as u64)),
            requested,
            None,
        )
        .await
        {
            Ok(resumed_metadata) => return Ok(
                SandboxesSandboxIdConnectPostResponse::Status201_TheSandboxWasResumedSuccessfully(
                    self.sandbox_model(resumed_metadata),
                ),
            ),
            Err(error) => {
                return Ok(match error.code {
                    404 => SandboxesSandboxIdConnectPostResponse::Status404_NotFound(error),
                    400 => SandboxesSandboxIdConnectPostResponse::Status400_BadRequest(error),
                    409 => SandboxesSandboxIdConnectPostResponse::Status409_Conflict(error),
                    _ => SandboxesSandboxIdConnectPostResponse::Status500_ServerError(error),
                });
            }
        }
    }

    async fn sandboxes_sandbox_id_delete(
        &self,
        _method: &Method,
        _host: &Host,
        _cookies: &CookieJar,
        _claims: &Self::Claims,
        path_params: &models::SandboxesSandboxIdDeletePathParams,
        query_params: &models::SandboxesSandboxIdDeleteQueryParams,
    ) -> Result<SandboxesSandboxIdDeleteResponse, ()> {
        let path_id = &path_params.sandbox_id;
        let Ok(sandbox_id) = SandboxId::parse_str(path_id) else {
            return Ok(SandboxesSandboxIdDeleteResponse::Status404_NotFound(
                sandbox_not_found(path_id),
            ));
        };
        let discard_volumes = query_params.volumes.as_deref() == Some("discard");
        // An asynchronous create or resume still at work is cancelled and
        // cleaned up first, so the delete below finds its final state.
        self.operations
            .cancel(sandbox_id, async_ops::CANCEL_WAIT)
            .await;
        let known_operation = self.operations.handle(sandbox_id).is_some();
        let deleted = self
            .orchestrator
            .delete_sandbox_with_volume_policy(sandbox_id, discard_volumes)
            .await;
        match deleted {
            Ok(_) => {
                self.operations.remove(sandbox_id).await;
                Ok(SandboxesSandboxIdDeleteResponse::Status204_TheSandboxWasKilledSuccessfully)
            }
            // A cancelled or failed create leaves no sandbox, only its record.
            Err(OrchestratorError::SandboxNotFound(_)) if known_operation => {
                self.operations.remove(sandbox_id).await;
                Ok(SandboxesSandboxIdDeleteResponse::Status204_TheSandboxWasKilledSuccessfully)
            }
            Err(OrchestratorError::SandboxNotFound(id)) => Ok(
                SandboxesSandboxIdDeleteResponse::Status404_NotFound(sandbox_not_found(id)),
            ),
            Err(err) => Ok(SandboxesSandboxIdDeleteResponse::Status500_ServerError(
                err.into(),
            )),
        }
    }

    async fn sandboxes_sandbox_id_fork_post(
        &self,
        _method: &Method,
        _host: &Host,
        _cookies: &CookieJar,
        _claims: &Self::Claims,
        path_params: &models::SandboxesSandboxIdForkPostPathParams,
        body: &Option<models::SandboxForkRequest>,
    ) -> Result<SandboxesSandboxIdForkPostResponse, ()> {
        let path_id = &path_params.sandbox_id;
        let Ok(sandbox_id) = SandboxId::parse_str(path_id) else {
            return Ok(SandboxesSandboxIdForkPostResponse::Status404_NotFound(
                sandbox_not_found(path_id),
            ));
        };

        let source_metadata = match self.orchestrator.get_sandbox(&sandbox_id).await {
            Ok(Some(metadata)) => metadata,
            Ok(None) => {
                return Ok(SandboxesSandboxIdForkPostResponse::Status404_NotFound(
                    sandbox_not_found(sandbox_id),
                ));
            }
            Err(error) => {
                return Ok(SandboxesSandboxIdForkPostResponse::Status500_ServerError(
                    error.into(),
                ));
            }
        };

        let count = body.as_ref().and_then(|b| b.count).unwrap_or(1);
        if !(1..=100).contains(&count) {
            return Ok(SandboxesSandboxIdForkPostResponse::Status400_BadRequest(
                Self::error(400, "count must be between 1 and 100"),
            ));
        }
        let requested_drives = body
            .as_ref()
            .and_then(|body| body.attached_drives.as_deref())
            .unwrap_or_default();
        if !requested_drives.is_empty() && count != 1 {
            return Ok(SandboxesSandboxIdForkPostResponse::Status400_BadRequest(
                Self::error(
                    400,
                    "attachedDrives are exclusive per fork child; fork with count=1 when attaching drives",
                ),
            ));
        }
        let image_resolver = self.image_resolver();
        let resolved_fork_drives =
            match resolve_attached_drives(requested_drives, image_resolver.as_ref()).await {
                Ok(drives) => drives,
                Err(error) => {
                    return Ok(match error.code {
                        404 => SandboxesSandboxIdForkPostResponse::Status404_NotFound(error),
                        409 => SandboxesSandboxIdForkPostResponse::Status409_Conflict(error),
                        500 => SandboxesSandboxIdForkPostResponse::Status500_ServerError(error),
                        _ => SandboxesSandboxIdForkPostResponse::Status400_BadRequest(error),
                    });
                }
            };
        if !source_metadata.volume_mounts.is_empty() {
            if let Err(error) = self.orchestrator.snapshot_volume_mounts(sandbox_id).await {
                return Ok(SandboxesSandboxIdForkPostResponse::Status500_ServerError(
                    error.into(),
                ));
            }
            if let Err(error) = self
                .volume_manager
                .recover_backings(
                    &sandbox_id.to_string(),
                    &source_metadata
                        .volume_mounts
                        .values()
                        .cloned()
                        .collect::<Vec<_>>(),
                )
                .await
            {
                return Ok(SandboxesSandboxIdForkPostResponse::Status500_ServerError(
                    Self::error(
                        500,
                        format!("failed to recover local volume backing before fork: {error}"),
                    ),
                ));
            }
        }
        let (child_specs, child_volume_leases) = if source_metadata.volume_mounts.is_empty() {
            (
                (0..count)
                    .map(|_| SandboxForkChildSpec {
                        sandbox_id: SandboxId::new(),
                        ..Default::default()
                    })
                    .collect(),
                ForkVolumeLeases::default(),
            )
        } else {
            match prepare_volume_fork_specs(self, &source_metadata, count).await {
                Ok(specs) => specs,
                Err(error) => {
                    return Ok(match error.code {
                        404 => SandboxesSandboxIdForkPostResponse::Status404_NotFound(error),
                        409 => SandboxesSandboxIdForkPostResponse::Status409_Conflict(error),
                        500 => SandboxesSandboxIdForkPostResponse::Status500_ServerError(error),
                        _ => SandboxesSandboxIdForkPostResponse::Status400_BadRequest(error),
                    });
                }
            }
        };
        let mut child_specs = child_specs;
        if !resolved_fork_drives.is_empty() {
            let drives = resolved_fork_drives
                .into_iter()
                .map(|resolved| resolved.drive)
                .collect::<Vec<_>>();
            let Some(spec) = child_specs.first_mut() else {
                cleanup_fork_volume_leases(&self.volume_manager, &child_volume_leases).await;
                return Ok(SandboxesSandboxIdForkPostResponse::Status500_ServerError(
                    Self::error(500, "fork specification could not be built"),
                ));
            };
            let mut all_drives = spec.extra_drives.clone();
            all_drives.extend(drives.iter().cloned());
            if let Err(error) = validate_extra_drive_layout(&all_drives) {
                cleanup_fork_volume_leases(&self.volume_manager, &child_volume_leases).await;
                return Ok(match error.code {
                    404 => SandboxesSandboxIdForkPostResponse::Status404_NotFound(error),
                    409 => SandboxesSandboxIdForkPostResponse::Status409_Conflict(error),
                    _ => SandboxesSandboxIdForkPostResponse::Status400_BadRequest(error),
                });
            }
            // Read-only volumes add no drive to the child spec, so the new drives are
            // checked against every mount path the child has.
            if let Err(error) = check_attached_drive_overlap(&drives, &spec.volume_mounts) {
                cleanup_fork_volume_leases(&self.volume_manager, &child_volume_leases).await;
                return Ok(SandboxesSandboxIdForkPostResponse::Status400_BadRequest(
                    error,
                ));
            }
            spec.extra_drives = all_drives;
        }
        let new_timeout = body
            .as_ref()
            .and_then(|body| body.timeout)
            .map_or(NewTimeout::UseExisting, |timeout| {
                NewTimeout::Set(Duration::from_secs(timeout as u64))
            });
        let timer = SandboxStageTimer::new("fork");
        match timer
            .time(
                "fork",
                self.orchestrator
                    .fork_sandbox_with_specs(sandbox_id, child_specs, new_timeout),
            )
            .await
        {
            Ok(outcomes) => {
                if !child_volume_leases.is_empty() {
                    let launched: HashSet<_> = outcomes
                        .iter()
                        .filter_map(|outcome| outcome.as_ref().ok().map(|metadata| metadata.id))
                        .collect();
                    let mut unlaunched = child_volume_leases;
                    unlaunched.retain_unlaunched(&launched);
                    cleanup_fork_volume_leases(&self.volume_manager, &unlaunched).await;
                }
                let results = outcomes
                    .into_iter()
                    .map(|outcome| match outcome {
                        Ok(metadata) => models::SandboxForkResult {
                            sandbox: Some(self.sandbox_model(metadata)),
                            error: None,
                        },
                        Err(err) => models::SandboxForkResult {
                            sandbox: None,
                            error: Some(models::Error::from(err)),
                        },
                    })
                    .collect();
                Ok(
                    SandboxesSandboxIdForkPostResponse::Status201_TheSandboxWasSnapshottedAndTheForksWereAttempted(results),
                )
            }
            Err(OrchestratorError::SandboxNotFound(id)) => {
                cleanup_fork_volume_leases(&self.volume_manager, &child_volume_leases).await;
                Ok(SandboxesSandboxIdForkPostResponse::Status404_NotFound(
                    sandbox_not_found(id),
                ))
            }
            Err(OrchestratorError::InvalidSandboxState { state, .. }) => Ok({
                cleanup_fork_volume_leases(&self.volume_manager, &child_volume_leases).await;
                SandboxesSandboxIdForkPostResponse::Status409_Conflict(Self::error(
                    409,
                    format!("sandbox cannot be forked from {} state", state),
                ))
            }),
            Err(err) => {
                cleanup_fork_volume_leases(&self.volume_manager, &child_volume_leases).await;
                if let Some(message) =
                    capture_refusal_from_launch(&err).or_else(|| hook_client_error_message(&err))
                {
                    return Ok(SandboxesSandboxIdForkPostResponse::Status400_BadRequest(
                        Self::error(400, message),
                    ));
                }
                if let Some(drive_error) = drive_error_from_launch(&err) {
                    let status = drive_error.status_code();
                    let error = Self::error(i32::from(status), drive_error.to_string());
                    return Ok(match status {
                        404 => SandboxesSandboxIdForkPostResponse::Status404_NotFound(error),
                        409 => SandboxesSandboxIdForkPostResponse::Status409_Conflict(error),
                        503 => SandboxesSandboxIdForkPostResponse::Status503_ManagedDrivesAreNotAvailableOnThisNode(error),
                        400 => SandboxesSandboxIdForkPostResponse::Status400_BadRequest(error),
                        _ => SandboxesSandboxIdForkPostResponse::Status500_ServerError(error),
                    });
                }
                Ok(SandboxesSandboxIdForkPostResponse::Status500_ServerError(
                    err.into(),
                ))
            }
        }
    }

    async fn sandboxes_sandbox_id_get(
        &self,
        _method: &Method,
        _host: &Host,
        _cookies: &CookieJar,
        _claims: &Self::Claims,
        path_params: &models::SandboxesSandboxIdGetPathParams,
    ) -> Result<SandboxesSandboxIdGetResponse, ()> {
        let path_id = &path_params.sandbox_id;
        let Ok(sandbox_id) = SandboxId::parse_str(path_id) else {
            return Ok(SandboxesSandboxIdGetResponse::Status404_NotFound(
                sandbox_not_found(path_id),
            ));
        };
        let operation = self.operations.record(sandbox_id);
        let metadata = match self.orchestrator.get_sandbox(&sandbox_id).await {
            Ok(Some(metadata)) => metadata,
            Ok(None) => {
                // A create that has not registered its sandbox yet, or that
                // failed, is known only by its operation.
                return Ok(match operation {
                    Some(record) => {
                        SandboxesSandboxIdGetResponse::Status200_SuccessfullyReturnedTheSandbox(
                            async_ops::detail_for_operation(&record),
                        )
                    }
                    None => SandboxesSandboxIdGetResponse::Status404_NotFound(sandbox_not_found(
                        sandbox_id,
                    )),
                });
            }
            Err(err) => {
                return Ok(SandboxesSandboxIdGetResponse::Status500_ServerError(
                    err.into(),
                ));
            }
        };
        let mut detail = self.sandbox_detail_model(metadata);
        detail.operation = operation.as_ref().map(async_ops::operation_model);
        if detail.state == models::SandboxState::Running {
            if let Some(vmm) = self.orchestrator.sandbox_vmm_memory(sandbox_id).await {
                detail.vmm_rss_bytes = Some(i64::try_from(vmm.vmm_rss_bytes).unwrap_or(i64::MAX));
                detail.guest_memory_bytes =
                    Some(i64::try_from(vmm.guest_memory_bytes).unwrap_or(i64::MAX));
            }
        }
        Ok(SandboxesSandboxIdGetResponse::Status200_SuccessfullyReturnedTheSandbox(detail))
    }

    async fn sandboxes_sandbox_id_network_put(
        &self,
        _method: &Method,
        _host: &Host,
        _cookies: &CookieJar,
        _claims: &Self::Claims,
        path_params: &models::SandboxesSandboxIdNetworkPutPathParams,
        body: &models::SandboxNetworkUpdateConfig,
    ) -> Result<SandboxesSandboxIdNetworkPutResponse, ()> {
        let path_id = &path_params.sandbox_id;
        let Ok(sandbox_id) = SandboxId::parse_str(path_id) else {
            return Ok(SandboxesSandboxIdNetworkPutResponse::Status404_NotFound(
                sandbox_not_found(path_id),
            ));
        };
        let network = match network_policy_from_update(body) {
            Ok(network) => network,
            Err(err) => {
                return Ok(SandboxesSandboxIdNetworkPutResponse::Status400_BadRequest(
                    Self::error(400, err.to_string()),
                ));
            }
        };

        match self
            .orchestrator
            .replace_sandbox_network_policy(sandbox_id, network)
            .await
        {
            Ok(()) => Ok(SandboxesSandboxIdNetworkPutResponse::Status204_SuccessfullyUpdatedTheSandboxNetworkConfiguration),
            Err(OrchestratorError::SandboxNotFound(id)) => Ok(
                SandboxesSandboxIdNetworkPutResponse::Status404_NotFound(sandbox_not_found(id)),
            ),
            Err(OrchestratorError::InvalidSandboxState { state, .. }) => {
                Ok(SandboxesSandboxIdNetworkPutResponse::Status409_Conflict(
                    Self::error(
                        409,
                        format!("sandbox network cannot be updated from {} state", state),
                    ),
                ))
            }
            Err(err @ OrchestratorError::SandboxOperationConflict { .. }) => {
                Ok(SandboxesSandboxIdNetworkPutResponse::Status409_Conflict(
                    Self::error(409, err.to_string()),
                ))
            }
            Err(err) => Ok(SandboxesSandboxIdNetworkPutResponse::Status500_ServerError(err.into())),
        }
    }

    async fn sandboxes_sandbox_id_metadata_patch(
        &self,
        _method: &Method,
        _host: &Host,
        _cookies: &CookieJar,
        _claims: &Self::Claims,
        path_params: &models::SandboxesSandboxIdMetadataPatchPathParams,
        body: &models::SandboxMetadataUpdate,
    ) -> Result<SandboxesSandboxIdMetadataPatchResponse, ()> {
        let path_id = &path_params.sandbox_id;
        let Ok(sandbox_id) = SandboxId::parse_str(path_id) else {
            return Ok(SandboxesSandboxIdMetadataPatchResponse::Status404_NotFound(
                sandbox_not_found(path_id),
            ));
        };

        trace_sandbox_id(sandbox_id);
        trace_preloop_attrs(
            &tracing::Span::current(),
            body.metadata
                .iter()
                .map(|(key, value)| (key.as_str(), value.as_str())),
        );
        let remove = body.remove.as_deref().unwrap_or_default();
        let attrs = preloop_attrs_log_value(
            body.metadata
                .iter()
                .map(|(key, value)| (key.as_str(), value.as_str()))
                .chain(
                    remove
                        .iter()
                        .filter(|key| !body.metadata.contains_key(*key))
                        .map(|key| (key.as_str(), "<removed>")),
                ),
        )
        .unwrap_or_default();
        match self
            .orchestrator
            .merge_sandbox_metadata(sandbox_id, &body.metadata, remove)
            .await
        {
            Ok(_) => {
                info!(sandbox_id = %sandbox_id, preloop_attrs = %attrs, "sandbox metadata merged");
                Ok(SandboxesSandboxIdMetadataPatchResponse::Status204_SuccessfullyMergedTheSandboxMetadata)
            }
            Err(OrchestratorError::SandboxNotFound(id)) => Ok(
                SandboxesSandboxIdMetadataPatchResponse::Status404_NotFound(sandbox_not_found(id)),
            ),
            Err(err @ OrchestratorError::SandboxOperationConflict { .. }) => {
                Ok(SandboxesSandboxIdMetadataPatchResponse::Status409_Conflict(
                    Self::error(409, err.to_string()),
                ))
            }
            Err(err @ OrchestratorError::InvalidMetadata { .. }) => Ok(
                SandboxesSandboxIdMetadataPatchResponse::Status400_BadRequest(Self::error(
                    400,
                    err.to_string(),
                )),
            ),
            Err(err) => {
                Ok(SandboxesSandboxIdMetadataPatchResponse::Status500_ServerError(err.into()))
            }
        }
    }

    async fn sandboxes_sandbox_id_custom_extension_params_get(
        &self,
        _method: &Method,
        _host: &Host,
        _cookies: &CookieJar,
        _claims: &Self::Claims,
        path_params: &models::SandboxesSandboxIdCustomExtensionParamsGetPathParams,
    ) -> Result<SandboxesSandboxIdCustomExtensionParamsGetResponse, ()> {
        let path_id = &path_params.sandbox_id;
        let Ok(sandbox_id) = SandboxId::parse_str(path_id) else {
            return Ok(
                SandboxesSandboxIdCustomExtensionParamsGetResponse::Status404_NotFound(
                    sandbox_not_found(path_id),
                ),
            );
        };

        match self.orchestrator.get_sandbox(&sandbox_id).await {
            Ok(Some(metadata)) => Ok(
                SandboxesSandboxIdCustomExtensionParamsGetResponse::Status200_TheCurrentCustomExtensionParams(
                    params_map_to_model(metadata.custom_extension_params.as_ref()),
                ),
            ),
            Ok(None) => Ok(
                SandboxesSandboxIdCustomExtensionParamsGetResponse::Status404_NotFound(
                    sandbox_not_found(path_id),
                ),
            ),
            Err(err) => Ok(
                SandboxesSandboxIdCustomExtensionParamsGetResponse::Status500_ServerError(err.into()),
            ),
        }
    }

    async fn sandboxes_sandbox_id_custom_extension_params_patch(
        &self,
        _method: &Method,
        _host: &Host,
        _cookies: &CookieJar,
        _claims: &Self::Claims,
        path_params: &models::SandboxesSandboxIdCustomExtensionParamsPatchPathParams,
        body: &std::collections::HashMap<String, agentenv_http_server::types::Object>,
    ) -> Result<SandboxesSandboxIdCustomExtensionParamsPatchResponse, ()> {
        let path_id = &path_params.sandbox_id;
        let Ok(sandbox_id) = SandboxId::parse_str(path_id) else {
            return Ok(
                SandboxesSandboxIdCustomExtensionParamsPatchResponse::Status404_NotFound(
                    sandbox_not_found(path_id),
                ),
            );
        };
        let patch = params_model_to_map(body);

        match self
            .orchestrator
            .patch_sandbox_custom_extension_params(sandbox_id, patch)
            .await
        {
            Ok(new_params) => Ok(SandboxesSandboxIdCustomExtensionParamsPatchResponse::Status200_TheUpdatedFullCustomExtensionParams(
                params_map_to_model(new_params.as_ref()),
            )),
            Err(OrchestratorError::SandboxNotFound(id)) => Ok(
                SandboxesSandboxIdCustomExtensionParamsPatchResponse::Status404_NotFound(
                    sandbox_not_found(id),
                ),
            ),
            Err(OrchestratorError::InvalidSandboxState { state, .. }) => Ok(
                SandboxesSandboxIdCustomExtensionParamsPatchResponse::Status409_Conflict(
                    Self::error(
                        409,
                        format!("sandbox custom extension params cannot be patched from {} state", state),
                    ),
                ),
            ),
            Err(err @ OrchestratorError::SandboxOperationConflict { .. }) => Ok(
                SandboxesSandboxIdCustomExtensionParamsPatchResponse::Status409_Conflict(
                    Self::error(409, err.to_string()),
                ),
            ),
            // The extension rejected the patch (4xx), the extension itself
            // failed (5xx), or no extension is configured.
            Err(err @ OrchestratorError::SandboxOperationFailed { .. }) => {
                match hook_status_error(&err).filter(|hook_err| hook_err.is_server_error()) {
                    Some(hook_err) => Ok(
                        SandboxesSandboxIdCustomExtensionParamsPatchResponse::Status500_ServerError(
                            Self::error(500, hook_err.to_string()),
                        ),
                    ),
                    None => Ok(
                        SandboxesSandboxIdCustomExtensionParamsPatchResponse::Status400_BadRequest(
                            Self::error(400, err.to_string()),
                        ),
                    ),
                }
            }
            Err(err) => Ok(
                SandboxesSandboxIdCustomExtensionParamsPatchResponse::Status500_ServerError(err.into()),
            ),
        }
    }

    async fn sandboxes_sandbox_id_pause_post(
        &self,
        _method: &Method,
        _host: &Host,
        _cookies: &CookieJar,
        _claims: &Self::Claims,
        path_params: &models::SandboxesSandboxIdPausePostPathParams,
    ) -> Result<SandboxesSandboxIdPausePostResponse, ()> {
        let path_id = &path_params.sandbox_id;
        let Ok(sandbox_id) = SandboxId::parse_str(path_id) else {
            return Ok(SandboxesSandboxIdPausePostResponse::Status404_NotFound(
                sandbox_not_found(path_id),
            ));
        };
        let timer = SandboxStageTimer::new("pause");
        match timer
            .time("pause", self.orchestrator.pause_sandbox(sandbox_id))
            .await
        {
            Ok(_) => Ok(
                SandboxesSandboxIdPausePostResponse::Status204_TheSandboxWasPausedSuccessfullyAndCanBeResumed,
            ),
            Err(OrchestratorError::SandboxNotFound(id)) => Ok(
                SandboxesSandboxIdPausePostResponse::Status404_NotFound(sandbox_not_found(id)),
            ),
            Err(OrchestratorError::InvalidSandboxState { state, .. }) => Ok(
                SandboxesSandboxIdPausePostResponse::Status409_Conflict(Self::error(
                    409,
                    format!("sandbox cannot be paused from {} state", state),
                )),
            ),
            Err(err) => Ok(SandboxesSandboxIdPausePostResponse::Status500_ServerError(
                err.into(),
            )),
        }
    }

    async fn sandboxes_sandbox_id_snapshots_post(
        &self,
        _method: &Method,
        _host: &Host,
        _cookies: &CookieJar,
        _claims: &Self::Claims,
        path_params: &models::SandboxesSandboxIdSnapshotsPostPathParams,
        query_params: &models::SandboxesSandboxIdSnapshotsPostQueryParams,
        body: &models::SandboxSnapshotRequest,
    ) -> Result<SandboxesSandboxIdSnapshotsPostResponse, ()> {
        let timer = SandboxStageTimer::new("snapshot");
        let path_id = &path_params.sandbox_id;
        let Ok(sandbox_id) = SandboxId::parse_str(path_id) else {
            return Ok(SandboxesSandboxIdSnapshotsPostResponse::Status404_NotFound(
                sandbox_not_found(path_id),
            ));
        };

        let alias = match &body.name {
            Some(name) => match SnapshotAlias::parse(name) {
                Ok(alias) => Some(alias),
                Err(err) => {
                    return Ok(
                        SandboxesSandboxIdSnapshotsPostResponse::Status400_BadRequest(Self::error(
                            400,
                            format!("invalid snapshot alias: {}", err),
                        )),
                    );
                }
            },
            None => None,
        };

        let capture = match timer
            .time("capture", self.orchestrator.capture_snapshot(sandbox_id))
            .await
        {
            Ok(capture) => capture,
            Err(OrchestratorError::SandboxNotFound(id)) => {
                return Ok(SandboxesSandboxIdSnapshotsPostResponse::Status404_NotFound(
                    sandbox_not_found(id),
                ));
            }
            Err(OrchestratorError::InvalidSandboxState { state, .. }) => {
                return Ok(
                    SandboxesSandboxIdSnapshotsPostResponse::Status400_BadRequest(Self::error(
                        400,
                        format!("sandbox cannot be snapshotted from {} state", state),
                    )),
                );
            }
            Err(err) => {
                if let Some(message) = capture_refusal_from_launch(&err) {
                    return Ok(
                        SandboxesSandboxIdSnapshotsPostResponse::Status400_BadRequest(Self::error(
                            400, message,
                        )),
                    );
                }
                return Ok(
                    SandboxesSandboxIdSnapshotsPostResponse::Status500_ServerError(
                        Self::internal_error(&err),
                    ),
                );
            }
        };

        let volume_snapshots = match snapshot_sandbox_volumes(self, &capture.metadata).await {
            Ok(snapshots) => snapshots,
            Err(error) => {
                return Ok(match error.code {
                    500 => SandboxesSandboxIdSnapshotsPostResponse::Status500_ServerError(error),
                    _ => SandboxesSandboxIdSnapshotsPostResponse::Status400_BadRequest(error),
                });
            }
        };

        let publish_metadata = SnapshotPublishMetadata {
            id: SnapshotId::generate(),
            alias,
            source: SnapshotPublishSource::Sandbox {
                source_sandbox_id: capture.metadata.id.to_string(),
                source_sandbox_metadata: without_preloop_attrs(
                    capture.metadata.user_metadata.as_ref(),
                ),
            },
            context: capture.metadata.context.clone(),
            startup: capture.metadata.startup.clone(),
            resources: capture.metadata.resources,
            runtime_versions: capture.metadata.runtime_versions.clone(),
            build_source: capture.metadata.build_source.clone(),
            virtualization_mode: capture.metadata.virtualization_mode,
            image_configs: capture.metadata.image_configs.clone(),
            volume_snapshots,
            custom_extension_params: capture.metadata.custom_extension_params.clone(),
        };

        let captured_snapshot = capture.captured_snapshot;
        if query_params.r#async == Some(true) {
            // Write the durable record the publication is tracked by before it
            // starts, then detach the upload: the request answers `publishing`
            // while the publish task runs to completion regardless of whether
            // the client is still connected.
            let pending = match self
                .begin_snapshot_publication(&timer, &sandbox_id, &publish_metadata)
                .await
            {
                Ok(record) => record,
                Err(error) => {
                    return Ok(Self::client_or_server_response(
                        error,
                        SandboxesSandboxIdSnapshotsPostResponse::Status400_BadRequest,
                        SandboxesSandboxIdSnapshotsPostResponse::Status500_ServerError,
                    ));
                }
            };
            self.spawn_snapshot_publication(
                timer,
                publish_metadata,
                move |snapshot_manager, metadata| async move {
                    crate::sandbox::publish_captured(&snapshot_manager, metadata, captured_snapshot)
                        .await
                },
            );
            return Ok(
                SandboxesSandboxIdSnapshotsPostResponse::Status201_SnapshotCreatedAndCommitted(
                    models::SnapshotInfo::from(pending),
                ),
            );
        }

        // Default: publish then use. The caller may start a sandbox from the
        // snapshot, or from its alias, as soon as this answers, so wait for
        // the commit instead of handing back a record whose layers are still
        // uploading. `async=true` opts into the publishing record above.
        if let Err(error) = self
            .begin_snapshot_publication(&timer, &sandbox_id, &publish_metadata)
            .await
        {
            return Ok(Self::client_or_server_response(
                error,
                SandboxesSandboxIdSnapshotsPostResponse::Status400_BadRequest,
                SandboxesSandboxIdSnapshotsPostResponse::Status500_ServerError,
            ));
        }
        let published = self
            .publish_snapshot_before_answering(
                timer,
                publish_metadata,
                move |snapshot_manager, metadata| async move {
                    crate::sandbox::publish_captured(&snapshot_manager, metadata, captured_snapshot)
                        .await
                },
            )
            .await;
        match published {
            Ok(record) => Ok(
                SandboxesSandboxIdSnapshotsPostResponse::Status201_SnapshotCreatedAndCommitted(
                    models::SnapshotInfo::from(record),
                ),
            ),
            Err(err) => {
                let error = Self::bad_request_for_repository_build_error(&err)
                    .unwrap_or_else(|| Self::error(500, err.to_string()));
                Ok(Self::client_or_server_response(
                    error,
                    SandboxesSandboxIdSnapshotsPostResponse::Status400_BadRequest,
                    SandboxesSandboxIdSnapshotsPostResponse::Status500_ServerError,
                ))
            }
        }
    }

    async fn sandboxes_sandbox_id_refreshes_post(
        &self,
        _method: &Method,
        _host: &Host,
        _cookies: &CookieJar,
        _claims: &Self::Claims,
        path_params: &models::SandboxesSandboxIdRefreshesPostPathParams,
        body: &Option<models::SandboxRefreshRequest>,
    ) -> Result<SandboxesSandboxIdRefreshesPostResponse, ()> {
        let path_id = &path_params.sandbox_id;
        let Ok(sandbox_id) = SandboxId::parse_str(path_id) else {
            return Ok(SandboxesSandboxIdRefreshesPostResponse::Status404_NotFound(
                sandbox_not_found(path_id),
            ));
        };
        let timeout = body
            .as_ref()
            .and_then(|b| b.duration)
            .map(|d| Duration::from_secs(d as u64));

        match self
            .orchestrator
            .keep_alive_for(sandbox_id, timeout, false)
            .await
        {
            Ok(_) => Ok(
                SandboxesSandboxIdRefreshesPostResponse::Status204_SuccessfullyRefreshedTheSandbox,
            ),
            Err(OrchestratorError::SandboxNotFound(id)) => Ok(
                SandboxesSandboxIdRefreshesPostResponse::Status404_NotFound(sandbox_not_found(id)),
            ),
            Err(err) => {
                Ok(SandboxesSandboxIdRefreshesPostResponse::Status500_ServerError(err.into()))
            }
        }
    }

    async fn sandboxes_sandbox_id_resume_post(
        &self,
        _method: &Method,
        _host: &Host,
        _cookies: &CookieJar,
        _claims: &Self::Claims,
        path_params: &models::SandboxesSandboxIdResumePostPathParams,
        query_params: &models::SandboxesSandboxIdResumePostQueryParams,
        body: &models::ResumedSandbox,
    ) -> Result<SandboxesSandboxIdResumePostResponse, ()> {
        let path_id = &path_params.sandbox_id;
        let Ok(sandbox_id) = SandboxId::parse_str(path_id) else {
            return Ok(SandboxesSandboxIdResumePostResponse::Status404_NotFound(
                sandbox_not_found(path_id),
            ));
        };
        let timeout = duration_from_secs(body.timeout).unwrap_or(default_sandbox_timeout());
        let requested = match volume_mounts_from_model(body.volume_mounts.as_deref()) {
            Ok(requested) => requested,
            Err(error) => {
                return Ok(SandboxesSandboxIdResumePostResponse::Status400_BadRequest(
                    error,
                ));
            }
        };
        let requested_metadata = body.metadata.clone();
        // Reject keys outside the attribution namespace up front, so the async
        // path below answers 400 instead of accepting an operation that only
        // fails once it runs.
        if let Some(requested_metadata) = requested_metadata.as_ref() {
            if let Err(error) = validate_attribution_labels(sandbox_id, requested_metadata) {
                return Ok(SandboxesSandboxIdResumePostResponse::Status400_BadRequest(
                    ApiImpl::error(400, error.to_string()),
                ));
            }
        }

        if query_params.r#async == Some(true) {
            match self.orchestrator.get_sandbox(&sandbox_id).await {
                Ok(Some(metadata))
                    if matches!(
                        metadata.state,
                        SandboxState::Paused | SandboxState::Pausing | SandboxState::Resuming
                    ) =>
                {
                    return Ok(
                        match self
                            .accept_resume(
                                sandbox_id,
                                &metadata,
                                NewTimeout::Set(timeout),
                                requested,
                                requested_metadata,
                            )
                            .await
                        {
                            Accepted::Operation(record) => {
                                SandboxesSandboxIdResumePostResponse::Status202_TheOperationWasAccepted {
                                    x_agentenv_sandbox_id: Some(sandbox_id.to_string()),
                                    body: async_ops::operation_model(&record),
                                }
                            }
                            Accepted::Ready(sandbox) => {
                                SandboxesSandboxIdResumePostResponse::Status201_TheSandboxWasResumedSuccessfully(sandbox)
                            }
                            Accepted::Rejected(error) => match error.code {
                                404 => SandboxesSandboxIdResumePostResponse::Status404_NotFound(error),
                                400 => SandboxesSandboxIdResumePostResponse::Status400_BadRequest(error),
                                409 => SandboxesSandboxIdResumePostResponse::Status409_Conflict(error),
                                _ => SandboxesSandboxIdResumePostResponse::Status500_ServerError(error),
                            },
                        },
                    );
                }
                // Nothing to wait for: answer as the blocking request does.
                Ok(_) => {}
                Err(err) => {
                    return Ok(SandboxesSandboxIdResumePostResponse::Status500_ServerError(
                        err.into(),
                    ));
                }
            }
        }

        let timer = SandboxStageTimer::new("resume");
        match timer
            .time(
                "resume",
                resume_sandbox_with_volume_mounts(
                    self,
                    sandbox_id,
                    NewTimeout::Set(timeout),
                    requested,
                    requested_metadata,
                ),
            )
            .await
        {
            Ok(metadata) => {
                return Ok(
                    SandboxesSandboxIdResumePostResponse::Status201_TheSandboxWasResumedSuccessfully(
                        self.sandbox_model(metadata),
                    ),
                );
            }
            Err(error) => {
                return Ok(match error.code {
                    404 => SandboxesSandboxIdResumePostResponse::Status404_NotFound(error),
                    400 => SandboxesSandboxIdResumePostResponse::Status400_BadRequest(error),
                    409 => SandboxesSandboxIdResumePostResponse::Status409_Conflict(error),
                    _ => SandboxesSandboxIdResumePostResponse::Status500_ServerError(error),
                });
            }
        }
    }

    async fn sandboxes_sandbox_id_timeout_post(
        &self,
        _method: &Method,
        _host: &Host,
        _cookies: &CookieJar,
        _claims: &Self::Claims,
        path_params: &models::SandboxesSandboxIdTimeoutPostPathParams,
        body: &Option<models::SandboxTimeoutRequest>,
    ) -> Result<SandboxesSandboxIdTimeoutPostResponse, ()> {
        let path_id = &path_params.sandbox_id;
        let Ok(sandbox_id) = SandboxId::parse_str(path_id) else {
            return Ok(SandboxesSandboxIdTimeoutPostResponse::Status404_NotFound(
                sandbox_not_found(path_id),
            ));
        };
        let timeout = body.as_ref().map(|b| Duration::from_secs(b.timeout as u64));

        match self
            .orchestrator
            .keep_alive_for(sandbox_id, timeout, true)
            .await
        {
            Ok(_) => Ok(
                SandboxesSandboxIdTimeoutPostResponse::Status204_SuccessfullySetTheSandboxTimeout,
            ),
            Err(OrchestratorError::SandboxNotFound(id)) => Ok(
                SandboxesSandboxIdTimeoutPostResponse::Status404_NotFound(sandbox_not_found(id)),
            ),
            Err(err) => {
                Ok(SandboxesSandboxIdTimeoutPostResponse::Status500_ServerError(err.into()))
            }
        }
    }

    async fn v2_sandboxes_get(
        &self,
        _method: &Method,
        _host: &Host,
        _cookies: &CookieJar,
        _claims: &Self::Claims,
        query_params: &models::V2SandboxesGetQueryParams,
    ) -> Result<V2SandboxesGetResponse, ()> {
        let states = if query_params.state.len() == 1 {
            Some(vec![match query_params.state[0] {
                models::SandboxState::Running => SandboxState::Running,
                models::SandboxState::Paused => SandboxState::Paused,
            }])
        } else {
            // Only two states are supported. If multiple states are provided,
            // treat it as no state filter (i.e. return all sandboxes regardless of state)
            None
        };
        let include_running = states
            .as_ref()
            .is_none_or(|states| states.contains(&SandboxState::Running));
        let descending = !matches!(query_params.order, Some(models::OrderDirection::Asc));

        let filter = SandboxListFilter {
            states,
            excluded_states: None,
            user_metadata: parse_metadata_filter(&query_params.metadata),
            started_after: query_params.started_after.map(SystemTime::from),
            template: query_params.template.clone(),
            exclude_template_builders: false,
        };

        let cursor = match query_params.next_token.as_deref() {
            Some(token) => match PaginationCursor::parse(token) {
                Ok(cursor) if cursor.is_descending() == descending => cursor,
                Ok(_) => {
                    return Ok(V2SandboxesGetResponse::Status400_BadRequest(Self::error(
                        400,
                        "next token was issued for a different sort order".to_string(),
                    )));
                }
                Err(err) => {
                    return Ok(V2SandboxesGetResponse::Status400_BadRequest(Self::error(
                        400,
                        format!("invalid next token: {}", err),
                    )));
                }
            },
            None if descending => {
                PaginationCursor::new_descending(SystemTime::now(), SandboxId::max())
            }
            None => PaginationCursor::new_ascending(SystemTime::UNIX_EPOCH, SandboxId::max()),
        };

        let page_limit = query_params
            .limit
            .unwrap_or(DEFAULT_PAGE_LIMIT)
            .clamp(1, MAX_PAGE_LIMIT);

        // Page in the store rather than materializing the table: the listing
        // must not cost a full scan plus sort per request.
        // The synthesized "first page" cursor must not filter anything.
        let after = query_params
            .next_token
            .is_some()
            .then(|| (cursor.time(), *cursor.value()));
        let mut page_items = match self
            .orchestrator
            .list_sandbox_page(filter.clone(), descending, after, page_limit as usize + 1)
            .await
        {
            Ok(items) => items,
            Err(err) => {
                return Ok(V2SandboxesGetResponse::Status500_ServerError(err.into()));
            }
        };

        let x_total_running = match include_running {
            true => match self
                .orchestrator
                .count_sandboxes_filtered(SandboxListFilter {
                    states: Some(vec![SandboxState::Running]),
                    exclude_template_builders: true,
                    ..filter
                })
                .await
            {
                Ok(count) => Some(count.try_into().unwrap_or(i32::MAX)),
                Err(err) => {
                    return Ok(V2SandboxesGetResponse::Status500_ServerError(err.into()));
                }
            },
            false => None,
        };

        // Fetch one item beyond the requested page so an exactly-full final
        // page does not emit a continuation token for an empty page.
        let has_more = page_items.len() > page_limit as usize;
        if has_more {
            page_items.truncate(page_limit as usize);
        }
        let next_token = has_more.then(|| {
            let last = page_items
                .last()
                .expect("a page with more items has a last returned item");
            PaginationCursor::new(last.created_at, last.id, descending).encode()
        });

        // Only the returned page is materialized; the store ordered
        // reference-counted handles instead of copied records.
        let out = page_items
            .iter()
            .map(|metadata| models::ListedSandbox::from(metadata.as_ref()))
            .collect::<Vec<_>>();

        Ok(
            V2SandboxesGetResponse::Status200_SuccessfullyReturnedAllRunningSandboxes {
                body: out,
                x_next_token: next_token,
                x_total_running,
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orchestrator::SandboxOperation;
    use crate::sandbox::SandboxCaptureError;

    /// Both journal rejections are permanent for the request key, so every
    /// create endpoint must answer 409 instead of a retryable 500.
    #[test]
    fn metadata_update_errors_map_to_their_http_status() {
        let sandbox_id = SandboxId::new();

        let invalid = models::Error::from(OrchestratorError::InvalidMetadata {
            sandbox_id,
            reason: "metadata has 65 entries, the limit is 64".to_string(),
        });
        assert_eq!(invalid.code, 400);
        assert!(
            invalid.message.contains("limit is 64"),
            "{}",
            invalid.message
        );

        let missing = models::Error::from(OrchestratorError::SandboxNotFound(sandbox_id));
        assert_eq!(missing.code, 404);

        let conflict = models::Error::from(OrchestratorError::SandboxOperationConflict {
            sandbox_id,
            operation: SandboxOperation::UpdateMetadata,
            detail: "sandbox is Pausing".to_string(),
        });
        assert_eq!(conflict.code, 409);
    }

    #[test]
    fn replayed_create_keys_are_rejected_with_409() {
        let sandbox_id = SandboxId::new();
        for (error, expected) in [
            (
                OrchestratorError::CreateRequestShapeMismatch {
                    sandbox_id,
                    request_key: "req-shaped".to_string(),
                },
                "already journaled for a different request",
            ),
            (
                OrchestratorError::CreateRequestAlreadyFailed {
                    sandbox_id,
                    request_key: "req-failed".to_string(),
                    message: "boot failed".to_string(),
                },
                "already failed: boot failed",
            ),
        ] {
            let mapped =
                create_replay_rejection(&error).expect("replayed create key must answer 409");
            assert_eq!(mapped.code, 409);
            assert!(
                mapped.message.contains(expected),
                "unexpected message: {}",
                mapped.message
            );
            assert_eq!(mapped.message, error.to_string());
        }
    }

    /// A create that is still launching is retryable, so it keeps the generic
    /// operation conflict and the 500 a client retries.
    #[test]
    fn in_flight_create_conflicts_stay_retryable() {
        let error = OrchestratorError::SandboxOperationConflict {
            sandbox_id: SandboxId::new(),
            operation: SandboxOperation::Start,
            detail: "create request req-launching is already launching".to_string(),
        };

        assert!(create_replay_rejection(&error).is_none());
        // With no rejection, the create arms fall through to the generic
        // server error, which is what an in-flight duplicate answers today.
        assert_eq!(ApiImpl::internal_error(&error).code, 500);
    }

    #[test]
    fn fork_result_error_preserves_managed_drive_status() {
        use crate::drive::DriveError;
        for (source, expected_code) in [
            (DriveError::Invalid("invalid attachment".into()), 400),
            (DriveError::NotFound("missing drive".into()), 404),
            (DriveError::Conflict("drive already attached".into()), 409),
            (
                DriveError::Unavailable("configure managed drives".into()),
                503,
            ),
        ] {
            let error = OrchestratorError::SandboxOperationFailed {
                sandbox_id: SandboxId::new(),
                operation: SandboxOperation::Start,
                source: anyhow::Error::new(source).context("prepare attached drive"),
            };
            assert_eq!(models::Error::from(error).code, expected_code);
        }
    }

    #[test]
    fn hook_status_error_found_in_direct_anyhow_chain() {
        let err = OrchestratorError::SandboxOperationFailed {
            sandbox_id: SandboxId::new(),
            operation: SandboxOperation::Start,
            source: anyhow::Error::new(HookStatusError::new_for_test(
                reqwest::StatusCode::FORBIDDEN,
            )),
        };
        let hook_err = hook_status_error(&err).expect("hook status error must be found");
        assert!(hook_err.is_client_error());
        assert!(hook_client_error_message(&err)
            .expect("4xx hook failure must surface as a client error")
            .contains("403"));
    }

    #[test]
    fn hook_status_error_found_through_capture_error_wrapping() {
        // Fork wraps child start failures in SandboxCaptureError before the
        // orchestrator stores them as the SandboxOperationFailed source.
        let source = SandboxCaptureError::recoverable(
            anyhow::Error::new(HookStatusError::new_for_test(
                reqwest::StatusCode::BAD_GATEWAY,
            ))
            .context("start forked sandbox"),
        );
        let err = OrchestratorError::SandboxOperationFailed {
            sandbox_id: SandboxId::new(),
            operation: SandboxOperation::Fork,
            source: source.into(),
        };
        let hook_err = hook_status_error(&err)
            .expect("hook status error must be found through SandboxCaptureError");
        assert!(hook_err.is_server_error());
        // A 5xx hook failure must not be classified as a client error.
        assert!(hook_client_error_message(&err).is_none());
    }

    #[test]
    fn fork_result_error_preserves_extension_rejection() {
        for (status, expected_code) in [
            (reqwest::StatusCode::FORBIDDEN, 400),
            (reqwest::StatusCode::BAD_GATEWAY, 500),
        ] {
            let error = OrchestratorError::SandboxOperationFailed {
                sandbox_id: SandboxId::new(),
                operation: SandboxOperation::Start,
                source: anyhow::Error::new(HookStatusError::new_for_test(status)),
            };
            let response = models::Error::from(error);
            assert_eq!(response.code, expected_code);
            assert!(response.message.contains(status.as_str()));
        }
    }

    #[test]
    fn hook_status_error_absent_for_other_errors() {
        let err = OrchestratorError::SandboxNotFound(SandboxId::new());
        assert!(hook_status_error(&err).is_none());

        let err = OrchestratorError::SandboxOperationFailed {
            sandbox_id: SandboxId::new(),
            operation: SandboxOperation::Start,
            source: anyhow::anyhow!("boom"),
        };
        assert!(hook_status_error(&err).is_none());
        assert!(hook_client_error_message(&err).is_none());
    }

    #[test]
    fn snapshot_volume_replacement_requires_implicit_mounts() {
        let snapshot_volumes = [SnapshotVolume {
            mount_path: "/volume".to_string(),
            mode: VolumeMode::Exclusive,
            size_mb: 16,
            layers: Vec::new(),
        }];

        assert!(check_snapshot_volume_replacement(&[], true).is_ok());
        assert!(check_snapshot_volume_replacement(&snapshot_volumes, false).is_ok());

        let error = check_snapshot_volume_replacement(&snapshot_volumes, true)
            .expect_err("explicit mounts must not replace snapshot volumes");
        assert_eq!(error.code, 400);
    }

    #[test]
    fn snapshot_attached_drives_require_a_snapshot_without_mounts() {
        let empty = CommittedSnapshot::mock();
        let with_volume = CommittedSnapshot {
            volume_snapshots: vec![SnapshotVolume {
                mount_path: "/volume".to_string(),
                mode: VolumeMode::Exclusive,
                size_mb: 16,
                layers: Vec::new(),
            }],
            ..CommittedSnapshot::mock()
        };
        let with_drive = CommittedSnapshot {
            attached_drives: vec![crate::snapshot::CommittedAttachedDrive::Overlaybd {
                drive_id: "data".to_string(),
                layers: Vec::new(),
                read_only: true,
                virtual_size: 4096,
                mount_path: "/mnt/data".into(),
                sub_path: None,
            }],
            ..CommittedSnapshot::mock()
        };

        assert!(check_snapshot_attached_drives(&empty, true).is_ok());
        for committed in [&with_volume, &with_drive] {
            assert!(check_snapshot_attached_drives(committed, false).is_ok());
            let error = check_snapshot_attached_drives(committed, true)
                .expect_err("explicit attached drives must not join existing mounts");
            assert_eq!(error.code, 400);
        }
    }

    #[test]
    fn attached_drive_mount_paths_must_not_overlap_volume_mounts() -> anyhow::Result<()> {
        let drives = [ExtraDrive::try_new_overlaybd_with_mount_path(
            "data",
            "/tmp/image.json",
            true,
            "/workspace/data",
            None::<std::path::PathBuf>,
        )?];
        let mounts = |path: &str| HashMap::from([(path.to_string(), "vol_1".to_string())]);

        assert!(check_attached_drive_overlap(&drives, &mounts("/workspace/logs")).is_ok());
        for path in ["/workspace/data", "/workspace//data/cache", "/workspace"] {
            let error = check_attached_drive_overlap(&drives, &mounts(path))
                .expect_err("overlapping mount paths should fail");
            assert_eq!(error.code, 400);
        }
        Ok(())
    }

    #[test]
    fn volume_mounts_from_model_maps_names_by_path() {
        let mounts = vec![
            models::SandboxVolumeMount::new("cache".to_string(), "/cache".to_string()),
            models::SandboxVolumeMount::new("vol_123".to_string(), "/data".to_string()),
        ];

        let result = volume_mounts_from_model(Some(&mounts)).unwrap().unwrap();

        assert_eq!(result.get("/cache").map(String::as_str), Some("cache"));
        assert_eq!(result.get("/data").map(String::as_str), Some("vol_123"));
    }

    #[test]
    fn volume_mounts_from_model_rejects_duplicate_paths() {
        let mounts = vec![
            models::SandboxVolumeMount::new("first".to_string(), "/data".to_string()),
            models::SandboxVolumeMount::new("second".to_string(), "/data".to_string()),
        ];

        let error = volume_mounts_from_model(Some(&mounts)).unwrap_err();

        assert_eq!(error.code, 400);
        assert!(error.message.contains("duplicate volume mount path"));
    }

    #[test]
    fn resume_error_mapping_preserves_status_codes() {
        let sandbox_id = SandboxId::new();
        let cases = [
            (OrchestratorError::SandboxNotFound(sandbox_id), 404),
            (
                OrchestratorError::InvalidSandboxState {
                    sandbox_id,
                    state: SandboxState::Paused,
                },
                409,
            ),
            (
                OrchestratorError::InvalidVolumeMounts {
                    sandbox_id,
                    reason: "too many volumes".to_string(),
                },
                400,
            ),
            (
                OrchestratorError::InvalidMetadata {
                    sandbox_id,
                    reason: "resume metadata key 'owner' is outside the reserved preloop.attr. namespace"
                        .to_string(),
                },
                400,
            ),
            (
                OrchestratorError::VolumeMountConflict {
                    sandbox_id,
                    reason: "mount set changed".to_string(),
                },
                409,
            ),
            (OrchestratorError::InternalError("boom".to_string()), 500),
        ];

        for (error, expected) in cases {
            assert_eq!(resume_orchestrator_error(error).code, expected);
        }
    }

    #[test]
    fn parse_metadata_filter_with_none_returns_none() {
        assert_eq!(parse_metadata_filter(&None), None);
    }

    #[test]
    fn parse_metadata_filter_with_empty_string_returns_none() {
        assert_eq!(parse_metadata_filter(&Some(String::new())), None);
    }

    #[test]
    fn parse_metadata_filter_with_single_pair() {
        let result = parse_metadata_filter(&Some("key=value".to_string()));
        assert_eq!(
            result,
            Some(HashMap::from([("key".to_string(), "value".to_string())]))
        );
    }

    #[test]
    fn parse_metadata_filter_with_multiple_pairs() {
        let result = parse_metadata_filter(&Some("a=1&b=2".to_string()));
        assert_eq!(result.map(|m| m.len()), Some(2));
    }

    #[test]
    fn parse_metadata_filter_filters_empty_keys() {
        let result = parse_metadata_filter(&Some("=value&key=val".to_string()));
        let map = result.unwrap();
        assert!(!map.contains_key(""));
        assert!(map.contains_key("key"));
    }

    #[test]
    fn parse_metadata_filter_with_encoded_characters() {
        let result = parse_metadata_filter(&Some(
            "key%20with%20spaces=value%20with%20spaces".to_string(),
        ));
        assert_eq!(
            result,
            Some(HashMap::from([(
                "key with spaces".to_string(),
                "value with spaces".to_string()
            )]))
        );
    }

    #[test]
    fn cold_start_resources_maps_and_validates_optional_disk_mb() {
        let mut body = models::NewColdSandbox::new("ubuntu:24.04".to_string());
        body.cpu_count = Some(2);
        body.memory_mb = Some(512);

        let resources = cold_start_resources(&body).unwrap();
        assert_eq!(resources.cpu_count, 2);
        assert_eq!(resources.memory_mib, 512);
        assert_eq!(resources.disk_size_mib, 0);

        body.disk_size_mb = Some(8192);
        assert_eq!(cold_start_resources(&body).unwrap().disk_size_mib, 8192);

        body.disk_size_mb = Some(0);
        assert!(cold_start_resources(&body).is_err());

        body.disk_size_mb = Some(512);
        assert!(cold_start_resources(&body).is_err());

        body.disk_size_mb = Some(1536);
        assert!(cold_start_resources(&body).is_err());
    }

    #[test]
    fn build_image_configs_preserves_rootfs_and_attached_drives() {
        let rootfs_config = serde_json::json!({
            "Cmd": ["/bin/bash"],
            "WorkingDir": "/workspace"
        });
        let rootfs = ResolvedBlockImage {
            image_digest: None,
            image_ref: "ubuntu:24.04".to_string(),
            overlaybd_config_path: "/tmp/rootfs-image.json".into(),
            base_context: crate::image::ImageBaseContext::default(),
            raw_config: Some(rootfs_config.clone()),
        };
        let drive_config = serde_json::json!({
            "Env": ["DATA=1"]
        });
        let attached = super::super::attached_drives::ResolvedAttachedDrive {
            drive: crate::sandbox::ExtraDrive::try_new_overlaybd_with_mount_path(
                "data",
                "/tmp/data-image.json",
                true,
                "/data",
                None::<std::path::PathBuf>,
            )
            .expect("valid test drive"),
            raw_config: Some(drive_config.clone()),
        };

        let image_configs = build_image_configs(&rootfs, &[attached]);

        assert_eq!(image_configs.len(), 2);
        let entries = image_configs.entries();
        assert_eq!(entries[0].drive_id, None);
        assert_eq!(entries[0].mount_path, "/");
        assert_eq!(entries[0].config, rootfs_config);
        assert_eq!(entries[1].drive_id.as_deref(), Some("data"));
        assert_eq!(entries[1].mount_path, "/data");
        assert_eq!(entries[1].config, drive_config);
    }

    #[test]
    fn network_update_replaces_base_policy_and_egress() {
        let body = models::SandboxNetworkUpdateConfig {
            allow_out: Some(vec!["8.8.8.8".to_string()]),
            deny_out: Some(vec!["203.0.113.0/24".to_string()]),
            allow_internet_access: Some(false),
        };

        let policy = network_policy_from_update(&body).unwrap();

        assert_eq!(policy.base_policy, BaseSandboxNetworkPolicy::Deny);
        assert_eq!(
            policy.egress.allowed_cidrs,
            vec!["8.8.8.8/32".parse().unwrap()]
        );
        assert_eq!(
            policy.egress.denied_cidrs,
            vec!["203.0.113.0/24".parse().unwrap()]
        );
    }

    #[test]
    fn network_create_preserves_private_ingress() {
        let mut network = models::SandboxNetworkConfig::new();
        network.allow_public_traffic = Some(false);

        let policy = network_policy_from_create(None, Some(&network)).unwrap();

        assert!(!policy.allow_public_traffic);
        assert_eq!(
            models::SandboxNetworkConfig::from(&policy).allow_public_traffic,
            Some(false)
        );
    }

    #[test]
    fn empty_network_update_clears_base_policy_and_egress() {
        let policy = network_policy_from_update(&models::SandboxNetworkUpdateConfig::new())
            .expect("empty update should be valid");

        assert_eq!(policy, SandboxNetworkPolicy::default());
    }

    #[test]
    fn network_create_accepts_domain_allowlist_with_explicit_deny_all() {
        let network = models::SandboxNetworkConfig {
            allow_out: Some(vec!["example.com".to_string()]),
            deny_out: Some(vec!["0.0.0.0/0".to_string()]),
            ..models::SandboxNetworkConfig::new()
        };

        let policy = network_policy_from_create(None, Some(&network)).unwrap();
        assert_eq!(policy.egress.allowed_domains, ["example.com"]);
        assert_eq!(
            policy.egress.denied_cidrs,
            vec!["0.0.0.0/0".parse().unwrap()]
        );
    }

    #[test]
    fn network_create_rejects_ipv6_cidrs() {
        let network = models::SandboxNetworkConfig {
            allow_out: Some(vec!["2001:db8::/32".to_string()]),
            ..models::SandboxNetworkConfig::new()
        };

        let error = network_policy_from_create(None, Some(&network)).unwrap_err();
        assert!(error.to_string().contains("IPv6 CIDRs"));
    }

    #[test]
    fn network_create_rejects_domain_allowlist_without_explicit_deny_all() {
        let network = models::SandboxNetworkConfig {
            allow_out: Some(vec!["example.com".to_string()]),
            ..models::SandboxNetworkConfig::new()
        };

        let error = network_policy_from_create(None, Some(&network)).unwrap_err();
        assert!(error.to_string().contains("0.0.0.0/0"));
    }

    #[test]
    fn network_update_accepts_domain_allowlist_with_explicit_deny_all() {
        let body = models::SandboxNetworkUpdateConfig {
            allow_out: Some(vec!["example.com".to_string()]),
            deny_out: Some(vec!["0.0.0.0/0".to_string()]),
            allow_internet_access: None,
        };
        let policy = network_policy_from_update(&body).unwrap();
        assert_eq!(policy.egress.allowed_domains, ["example.com"]);
        assert_eq!(
            policy.egress.denied_cidrs,
            vec!["0.0.0.0/0".parse().unwrap()]
        );
    }

    #[test]
    fn network_update_rejects_ipv6_cidrs() {
        let body = models::SandboxNetworkUpdateConfig {
            allow_out: Some(vec!["2001:db8::/32".to_string()]),
            deny_out: None,
            allow_internet_access: None,
        };

        let error = network_policy_from_update(&body).unwrap_err();
        assert!(error.to_string().contains("IPv6 CIDRs"));
    }

    const LAYOUT_MANAGED_ID: &str = "00000000-0000-4000-8000-000000000001";

    fn managed_layout_drive(mount_path: &str) -> ExtraDrive {
        ExtraDrive::try_new_managed(
            LAYOUT_MANAGED_ID,
            false,
            mount_path,
            None::<std::path::PathBuf>,
        )
        .expect("managed drive")
    }

    #[test]
    fn extra_drive_layout_rejects_volume_mount_overlap() {
        let attached = managed_layout_drive("/mnt/00000000-0000-4000-8000-000000000001");
        let volume = ExtraDrive::try_new_overlaybd_with_mount_path(
            "vol",
            "/tmp/volume.json",
            false,
            "/mnt/00000000-0000-4000-8000-000000000001/nested",
            None::<std::path::PathBuf>,
        )
        .expect("volume drive");

        let error = validate_extra_drive_layout(&[attached, volume])
            .expect_err("a volume mount under an attached drive must be rejected");
        assert_eq!(error.code, 400);
        assert!(error.message.contains("overlaps"));
    }

    #[test]
    fn extra_drive_layout_rejects_duplicate_ids_across_lists() {
        let attached = managed_layout_drive("/mnt/attached");
        let duplicate = ExtraDrive::try_new_overlaybd_with_mount_path(
            attached.drive_id().to_string(),
            "/tmp/volume.json",
            false,
            "/mnt/volume",
            None::<std::path::PathBuf>,
        )
        .expect("volume drive");

        let error = validate_extra_drive_layout(&[attached, duplicate])
            .expect_err("duplicate drive ids must be rejected");
        assert_eq!(error.code, 400);
        assert!(error.message.contains("duplicate attached drive driveID"));
    }

    #[test]
    fn extra_drive_layout_accepts_disjoint_mounts() {
        let attached = managed_layout_drive("/mnt/attached");
        let volume = ExtraDrive::try_new_overlaybd_with_mount_path(
            "vol",
            "/tmp/volume.json",
            false,
            "/mnt/volume",
            None::<std::path::PathBuf>,
        )
        .expect("volume drive");

        validate_extra_drive_layout(&[attached, volume]).expect("disjoint mounts must pass");
    }

    #[test]
    fn network_update_rejects_domain_allowlist_without_explicit_deny_all() {
        let body = models::SandboxNetworkUpdateConfig {
            allow_out: Some(vec!["example.com".to_string()]),
            deny_out: None,
            allow_internet_access: None,
        };
        let error = network_policy_from_update(&body).unwrap_err();
        assert!(error.to_string().contains("0.0.0.0/0"));
    }

    #[test]
    fn sandboxes_post_rejects_mismatched_repository_with_400() {
        let response = validate_repository_identity(
            Some("oss:other-bucket/prefix"),
            Some("posix:/srv/snapshots"),
        )
        .map_err(SandboxesPostResponse::Status400_BadRequest);

        match response {
            Err(SandboxesPostResponse::Status400_BadRequest(error)) => {
                assert_eq!(error.code, 400);
                assert!(error.message.contains("oss:other-bucket/prefix"));
                assert!(error.message.contains("posix:/srv/snapshots"));
            }
            other => panic!("expected 400 BadRequest, got {other:?}"),
        }
    }

    #[test]
    fn sandboxes_cold_post_rejects_mismatched_repository_with_400() {
        let response = validate_repository_identity(
            Some("oss:other-bucket/prefix"),
            Some("posix:/srv/snapshots"),
        )
        .map_err(SandboxesColdPostResponse::Status400_BadRequest);

        match response {
            Err(SandboxesColdPostResponse::Status400_BadRequest(error)) => {
                assert_eq!(error.code, 400);
                assert!(error.message.contains("oss:other-bucket/prefix"));
                assert!(error.message.contains("posix:/srv/snapshots"));
            }
            other => panic!("expected 400 BadRequest, got {other:?}"),
        }
    }

    #[test]
    fn create_accepts_repository_that_matches_configured_identity() {
        assert!(validate_repository_identity(
            Some("posix:/srv/snapshots"),
            Some("posix:/srv/snapshots")
        )
        .is_ok());
    }

    #[test]
    fn create_accepts_omitted_repository() {
        assert!(validate_repository_identity(None, Some("posix:/srv/snapshots")).is_ok());
        assert!(validate_repository_identity(None, None).is_ok());
    }

    #[test]
    fn create_rejects_repository_when_node_has_no_identity() {
        let error = validate_repository_identity(Some("oss:bucket"), None)
            .expect_err("a node without a configured identity cannot match");

        assert_eq!(error.code, 400);
        assert!(error.message.contains("oss:bucket"));
        assert!(error.message.contains("<unconfigured>"));
    }

    #[test]
    fn create_rejects_metadata_over_the_merge_limits_with_400() {
        let mut metadata = HashMap::new();
        for i in 0..65 {
            metadata.insert(format!("key-{i}"), String::new());
        }
        let error = validate_create_metadata(Some(&metadata))
            .expect_err("65 entries exceed the 64-entry limit");
        assert_eq!(error.code, 400);
        assert!(error.message.contains("64"), "{}", error.message);

        let oversized_key = HashMap::from([("k".repeat(129), String::new())]);
        assert_eq!(
            validate_create_metadata(Some(&oversized_key))
                .expect_err("129-byte key exceeds the limit")
                .code,
            400
        );

        let oversized_value = HashMap::from([("key".to_string(), "v".repeat(1025))]);
        assert_eq!(
            validate_create_metadata(Some(&oversized_value))
                .expect_err("1025-byte value exceeds the limit")
                .code,
            400
        );

        let at_limits = HashMap::from([("k".repeat(128), "v".repeat(1024))]);
        assert!(validate_create_metadata(Some(&at_limits)).is_ok());
        assert!(validate_create_metadata(None).is_ok());
        assert!(validate_create_metadata(Some(&HashMap::new())).is_ok());
    }
}

impl From<crate::sandbox::SandboxUsage> for models::SandboxUsage {
    fn from(usage: crate::sandbox::SandboxUsage) -> Self {
        let started_at = chrono::DateTime::parse_from_rfc3339(&usage.started_at)
            .map(|time| time.with_timezone(&chrono::Utc))
            .unwrap_or_else(|_| chrono::Utc::now());
        let sampled_at = chrono::DateTime::parse_from_rfc3339(&usage.sampled_at)
            .map(|time| time.with_timezone(&chrono::Utc))
            .unwrap_or_else(|_| chrono::Utc::now());
        let terminated_at = usage
            .terminated_at
            .as_deref()
            .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
            .map(|time| time.with_timezone(&chrono::Utc));
        let mut memory = models::SandboxUsageMemory::new(
            usage.memory.resident_bytes as i64,
            usage.memory.anon_bytes as i64,
            usage.memory.file_bytes as i64,
            usage.memory.shmem_bytes as i64,
            usage.memory.swap_bytes as i64,
            usage.memory.private_bytes as i64,
            usage.memory.peak_resident_bytes as i64,
            usage.memory.high_water_bytes as i64,
            usage.memory.resident_byte_seconds,
            usage.memory.private_byte_seconds,
        );
        memory.balloon = usage.memory.balloon.map(|balloon| {
            let mut generated = models::SandboxUsageBalloon::new(
                balloon.policy,
                balloon.mode,
                balloon.target_mib as i32,
                balloon.observed_target_mib as i32,
                balloon.stats_available,
            );
            generated.actual_mib = balloon
                .actual_mib
                .map(|value| Nullable::Present(value as i32));
            generated.stats_age_ms = balloon
                .stats_age_ms
                .map(|value| Nullable::Present(value as i64));
            generated
        });
        let mut generated = models::SandboxUsage::new(
            usage.sandbox_id,
            usage.meter_version as i32,
            i64::try_from(usage.meter_generation).unwrap_or(i64::MAX),
            usage.state,
            started_at,
            sampled_at,
            usage.running_ms as i64,
            usage.vcpu_count as i32,
            usage.configured_memory_mib as i32,
            models::SandboxUsageCpu::new(
                usage.cpu.usage_usec as i64,
                usage.cpu.user_usec as i64,
                usage.cpu.system_usec as i64,
                usage.cpu.guest_usec as i64,
            ),
            memory,
            models::SandboxUsageSampling::new(
                usage.sampling.interval_ms as i32,
                usage.sampling.samples as i64,
                usage.sampling.failed_samples as i64,
                usage.sampling.late_samples as i64,
                usage.sampling.max_gap_ms as i64,
                usage.sampling.degraded,
            ),
        );
        generated.terminated_at = terminated_at.map(Nullable::Present);
        generated
    }
}

impl From<crate::sandbox::SandboxMetric> for models::SandboxMetric {
    fn from(sample: crate::sandbox::SandboxMetric) -> Self {
        Self {
            timestamp: sample.timestamp,
            timestamp_unix: sample.timestamp.timestamp(),
            cpu_count: sample.cpu_count,
            mem_total: sample.mem_total,
            host_cpu_usec: sample.host_cpu_usec,
            host_cpu_pct: sample.host_cpu_pct,
            host_mem_resident: sample.host_mem_resident,
            host_mem_private: sample.host_mem_private,
            host_mem_resident_peak: sample.host_mem_resident_peak,
            guest_mem_used: sample.guest_mem_used,
            guest_mem_used_peak: sample.guest_mem_used_peak,
            guest_mem_cache: sample.guest_mem_cache,
            guest_oom_kills: sample.guest_oom_kills,
            guest_alloc_stalls: sample.guest_alloc_stalls,
            guest_cpu_pct: sample.guest_cpu_pct,
            guest_disk_used: sample.guest_disk_used,
            guest_disk_total: sample.guest_disk_total,
        }
    }
}

fn valid_metrics_interval(start: Option<u64>, end: Option<u64>) -> bool {
    start.is_none_or(|s| s <= i64::MAX as u64)
        && end.is_none_or(|e| e <= i64::MAX as u64)
        && !matches!((start, end), (Some(s), Some(e)) if s > e)
}

/// Parse the `sandbox_ids` query parameter: one comma-separated list of
/// distinct sandbox IDs, at most `limit` of them.
fn parse_sandbox_ids(values: &[String], limit: usize) -> Result<Vec<SandboxId>, String> {
    if values.len() != 1 {
        return Err("sandbox_ids must be a single comma-separated list".to_string());
    }
    let ids: Vec<_> = values[0].split(',').collect();
    if ids.len() > limit {
        return Err(format!("sandbox_ids must contain at most {limit} IDs"));
    }
    let mut seen = HashSet::new();
    let mut parsed = Vec::new();
    for id in ids {
        let id = SandboxId::parse_str(id)
            .map_err(|_| "sandbox_ids must contain valid sandbox IDs".to_string())?;
        if !seen.insert(id) {
            return Err("sandbox_ids must contain distinct IDs".to_string());
        }
        parsed.push(id);
    }
    Ok(parsed)
}

/// Fetch one reading per requested id, preserving request order.
///
/// An id without a reading is reported in `missing` with a stable reason code,
/// so a caller can tell a paused sandbox (no longer billable), a deleted one,
/// and a metering failure apart. One bad id never fails a batch a billing
/// reader depends on.
async fn collect_sandbox_usage<F, Fut>(
    ids: &[SandboxId],
    fetch: F,
) -> (
    Vec<models::SandboxUsage>,
    Vec<String>,
    HashMap<String, String>,
)
where
    F: Fn(SandboxId) -> Fut,
    Fut: Future<Output = std::result::Result<crate::sandbox::SandboxUsage, UsageReadFailure>>,
{
    let mut usage = Vec::with_capacity(ids.len());
    let mut missing = Vec::new();
    let mut missing_reasons = HashMap::new();
    for &id in ids {
        match fetch(id).await {
            Ok(reading) => usage.push(reading.into()),
            Err(failure) => {
                let id = id.to_string();
                missing.push(id.clone());
                missing_reasons.insert(id, failure.reason().to_string());
            }
        }
    }
    (usage, missing, missing_reasons)
}

#[cfg(test)]
mod metrics_contract_tests {
    use super::*;

    fn joined_ids(count: usize) -> String {
        (0..count)
            .map(|_| SandboxId::new().to_string())
            .collect::<Vec<_>>()
            .join(",")
    }

    #[test]
    fn sandbox_metrics_validates_csv_and_interval() {
        let a = SandboxId::new();
        let b = SandboxId::new();
        assert_eq!(
            parse_sandbox_ids(&[format!("{a},{b}")], 100).unwrap(),
            vec![a, b]
        );
        let alternate_a = a.to_string().replace('-', "");
        for values in [
            vec![],
            vec!["".into()],
            vec!["not-a-uuid".into()],
            vec![format!("{a},not-a-uuid")],
            vec![format!("{a},{a}")],
            vec![format!("{a},{alternate_a}")],
            vec![format!("{a},")],
            vec![a.to_string(), b.to_string()],
            vec![joined_ids(101)],
        ] {
            assert!(parse_sandbox_ids(&values, 100).is_err());
        }
        // /sandboxes/metrics keeps its own limit of 100.
        assert_eq!(
            parse_sandbox_ids(&[joined_ids(100)], 100).unwrap().len(),
            100
        );
        assert_eq!(
            parse_sandbox_ids(&[joined_ids(256)], 256).unwrap().len(),
            256
        );
        assert!(valid_metrics_interval(Some(0), Some(i64::MAX as u64)));
        assert!(!valid_metrics_interval(Some(u64::MAX), None));
        assert!(!valid_metrics_interval(Some(2), Some(1)));
    }
}

#[cfg(test)]
mod publication_tests {
    use super::*;
    use anyhow::Result;
    use std::time::Instant;

    use crate::api::impls::image_build::tests::test_api;
    use crate::sandbox::CapturedSandboxSnapshot;
    use crate::snapshot::mock::write_mock_built_artifacts;
    use crate::snapshot::{SandboxSnapshotManifest, SnapshotCatalog, SnapshotPublicationStatus};
    use crate::volume::VolumeLimits;

    async fn publication_api() -> Result<(tempfile::TempDir, ApiImpl, SandboxSnapshotManifest)> {
        let (root, api, _) = test_api(VolumeLimits::default()).await?;
        let (_, _, manifest) = write_mock_built_artifacts(&root.path().join("publish-artifacts"))?;
        Ok((root, api, manifest))
    }

    fn publish_metadata() -> SnapshotPublishMetadata {
        SnapshotPublishMetadata {
            source: SnapshotPublishSource::Sandbox {
                source_sandbox_id: "src-sandbox".to_string(),
                source_sandbox_metadata: None,
            },
            ..SnapshotPublishMetadata::mock()
        }
    }

    /// The POST can answer while layers are still uploading, and dropping the
    /// spawned task's handle — what disconnecting the request does to the
    /// handler future — never cancels the publication.
    #[tokio::test]
    async fn detached_publication_outlives_the_request_handle() -> Result<()> {
        let (_root, api, manifest) = publication_api().await?;
        let metadata = publish_metadata();
        let snapshot_id = metadata.id.clone();
        let pending = api.snapshot_manager.begin_publication(&metadata).await?;
        assert!(pending.committed.is_none());

        // The gate holds the publish open the way a multi-GiB upload does.
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
        let handle = api.spawn_snapshot_publication(
            SandboxStageTimer::new("snapshot"),
            metadata,
            move |snapshot_manager, metadata| async move {
                entered_tx
                    .send(())
                    .expect("test is waiting for the publish");
                release_rx.await.expect("test must release the publish");
                crate::sandbox::publish_captured(
                    &snapshot_manager,
                    metadata,
                    CapturedSandboxSnapshot::new(manifest, ()),
                )
                .await
            },
        );

        // The request is answered while the publish is still parked.
        entered_rx.await?;
        let record = api
            .snapshot_manager
            .get(snapshot_id.to_string())
            .await?
            .expect("pending record is durable");
        assert!(record.committed.is_none());
        assert_eq!(
            record.publication.as_ref().map(|p| p.status),
            Some(SnapshotPublicationStatus::Publishing)
        );
        let info = models::SnapshotInfo::from(record);
        assert_eq!(info.status, models::SnapshotStatus::Publishing);

        // Disconnecting the client drops the request handle; the publish must
        // still run to completion once it is released.
        drop(handle);
        release_tx
            .send(())
            .expect("publish task must still be alive");
        let deadline = Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let record = api
                .snapshot_manager
                .get(snapshot_id.to_string())
                .await?
                .expect("snapshot record remains");
            if record.committed.is_some() {
                assert_eq!(
                    record.publication.as_ref().map(|p| p.status),
                    Some(SnapshotPublicationStatus::Ready)
                );
                return Ok(());
            }
            assert!(
                Instant::now() < deadline,
                "publication did not commit after the request handle was dropped"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    /// A failed publication lands on the durable record with its error, so a
    /// poll reports `failed` plus the message instead of hanging or 404ing.
    #[tokio::test]
    async fn failed_publication_is_visible_on_the_record() -> Result<()> {
        let (root, api, manifest) = publication_api().await?;
        let metadata = publish_metadata();
        let snapshot_id = metadata.id.clone();
        api.snapshot_manager.begin_publication(&metadata).await?;

        // Remove the captured artifacts so the real publish path fails on the
        // missing layer files, the same way an upload that cannot start dies.
        std::fs::remove_dir_all(root.path().join("publish-artifacts"))?;
        let handle = api.spawn_snapshot_publication(
            SandboxStageTimer::new("snapshot"),
            metadata,
            move |snapshot_manager, metadata| async move {
                crate::sandbox::publish_captured(
                    &snapshot_manager,
                    metadata,
                    CapturedSandboxSnapshot::new(manifest, ()),
                )
                .await
            },
        );
        handle.await?;

        let record = api
            .snapshot_manager
            .get(snapshot_id.to_string())
            .await?
            .expect("failed record stays");
        assert!(record.committed.is_none());
        let publication = record
            .publication
            .as_ref()
            .expect("publication info remains");
        assert_eq!(publication.status, SnapshotPublicationStatus::Failed);
        assert!(publication.error.is_some());
        let expected_error = publication.error.clone();
        let info = models::SnapshotInfo::from(record);
        assert_eq!(info.status, models::SnapshotStatus::Failed);
        assert_eq!(info.error, expected_error);
        Ok(())
    }

    /// Restart recovery fails only the interrupted publications this node
    /// owned; another node's live publish is untouched, and a failed record
    /// still answers polls with its error.
    #[tokio::test]
    async fn recovery_fails_only_this_nodes_interrupted_publications() -> Result<()> {
        let (_root, api, _manifest) = publication_api().await?;
        let metadata = publish_metadata();
        let snapshot_id = metadata.id.clone();
        api.snapshot_manager.begin_publication(&metadata).await?;

        // A publication another node is still running.
        let mut foreign = publish_metadata();
        foreign.id = SnapshotId::generate();
        let foreign_record =
            SnapshotRecord::sandbox_publishing(&foreign, Some("other-node".to_string()));
        let foreign_id = foreign_record.id.clone();
        api.snapshot_manager
            .repository()
            .create(foreign_record)
            .await?;

        let failed = api.snapshot_manager.fail_interrupted_publications().await?;
        assert_eq!(failed, 1);

        let record = api
            .snapshot_manager
            .get(snapshot_id.to_string())
            .await?
            .expect("record remains");
        let publication = record.publication.as_ref().expect("publication info");
        assert_eq!(publication.status, SnapshotPublicationStatus::Failed);
        assert_eq!(
            publication.error.as_deref(),
            Some("snapshot publication interrupted by server restart")
        );

        let foreign = api
            .snapshot_manager
            .get(foreign_id.to_string())
            .await?
            .expect("foreign record remains");
        assert_eq!(
            foreign.publication.as_ref().map(|p| p.status),
            Some(SnapshotPublicationStatus::Publishing)
        );
        Ok(())
    }

    /// Deleting a sandbox snapshot while its upload is still running must not
    /// let the late-finishing publish resurrect it: `SnapshotCatalog::delete`
    /// removes the pre-created pending record (and any committed files), so
    /// `commit`'s fallback for an unknown id must not recreate a snapshot
    /// that can reference files the delete already removed.
    #[tokio::test]
    async fn deleting_a_publishing_snapshot_via_the_snapshot_route_is_not_resurrected() -> Result<()>
    {
        use agentenv_http_server::apis::snapshots::{Snapshots, SnapshotsSnapshotIdDeleteResponse};

        let (_root, api, manifest) = publication_api().await?;
        let metadata = publish_metadata();
        let snapshot_id = metadata.id.clone();
        api.snapshot_manager.begin_publication(&metadata).await?;

        let response = api
            .snapshots_snapshot_id_delete(
                &Method::DELETE,
                &Host::from(http::uri::Authority::from_static("localhost")),
                &CookieJar::new(),
                &super::super::Claims,
                &models::SnapshotsSnapshotIdDeletePathParams {
                    snapshot_id: snapshot_id.to_string(),
                },
            )
            .await
            .unwrap();
        assert!(matches!(
            response,
            SnapshotsSnapshotIdDeleteResponse::Status204_TheSnapshotWasDeletedSuccessfully
        ));
        assert!(api
            .snapshot_manager
            .get(snapshot_id.to_string())
            .await?
            .is_none());

        // The upload that started before the delete finishes afterward.
        let handle = api.spawn_snapshot_publication(
            SandboxStageTimer::new("snapshot"),
            metadata,
            move |snapshot_manager, metadata| async move {
                crate::sandbox::publish_captured(
                    &snapshot_manager,
                    metadata,
                    CapturedSandboxSnapshot::new(manifest, ()),
                )
                .await
            },
        );
        handle.await?;

        assert!(
            api.snapshot_manager
                .get(snapshot_id.to_string())
                .await?
                .is_none(),
            "a late-finishing publish must not resurrect a deleted snapshot"
        );
        Ok(())
    }

    /// Same race, reached through the template deletion route: `DELETE
    /// /templates/{id}` also calls `SnapshotManager::delete` for any record,
    /// sandbox-sourced ones included.
    #[tokio::test]
    async fn deleting_a_publishing_snapshot_via_the_template_route_is_not_resurrected() -> Result<()>
    {
        use agentenv_http_server::apis::templates::{Templates, TemplatesTemplateIdDeleteResponse};

        let (_root, api, manifest) = publication_api().await?;
        let metadata = publish_metadata();
        let snapshot_id = metadata.id.clone();
        api.snapshot_manager.begin_publication(&metadata).await?;

        let response = api
            .templates_template_id_delete(
                &Method::DELETE,
                &Host::from(http::uri::Authority::from_static("localhost")),
                &CookieJar::new(),
                &super::super::Claims,
                &models::TemplatesTemplateIdDeletePathParams {
                    template_id: snapshot_id.to_string(),
                },
            )
            .await
            .unwrap();
        assert!(matches!(
            response,
            TemplatesTemplateIdDeleteResponse::Status204_TheTemplateWasDeletedSuccessfully
        ));
        assert!(api
            .snapshot_manager
            .get(snapshot_id.to_string())
            .await?
            .is_none());

        let handle = api.spawn_snapshot_publication(
            SandboxStageTimer::new("snapshot"),
            metadata,
            move |snapshot_manager, metadata| async move {
                crate::sandbox::publish_captured(
                    &snapshot_manager,
                    metadata,
                    CapturedSandboxSnapshot::new(manifest, ()),
                )
                .await
            },
        );
        handle.await?;

        assert!(
            api.snapshot_manager
                .get(snapshot_id.to_string())
                .await?
                .is_none(),
            "a late-finishing publish must not resurrect a deleted snapshot"
        );
        Ok(())
    }
}

#[cfg(test)]
mod usage_batch_contract_tests {
    use super::*;

    fn sample_usage(sandbox_id: SandboxId) -> crate::sandbox::SandboxUsage {
        crate::sandbox::SandboxUsage {
            sandbox_id: sandbox_id.to_string(),
            meter_version: 1,
            meter_generation: 2,
            state: "running".to_string(),
            started_at: "2026-01-01T00:00:00.000Z".to_string(),
            sampled_at: "2026-01-01T00:00:10.000Z".to_string(),
            terminated_at: None,
            running_ms: 10_000,
            vcpu_count: 2,
            configured_memory_mib: 512,
            cpu: crate::sandbox::SandboxUsageCpu {
                usage_usec: 123,
                user_usec: 100,
                system_usec: 23,
                guest_usec: 90,
            },
            memory: crate::sandbox::SandboxUsageMemory {
                resident_bytes: 1024,
                anon_bytes: 512,
                file_bytes: 256,
                shmem_bytes: 0,
                swap_bytes: 0,
                private_bytes: 512,
                peak_resident_bytes: 1024,
                high_water_bytes: 1024,
                resident_byte_seconds: "10".to_string(),
                private_byte_seconds: "5".to_string(),
                balloon: None,
            },
            sampling: crate::sandbox::SandboxUsageSampling {
                interval_ms: 1000,
                samples: 10,
                failed_samples: 0,
                late_samples: 0,
                max_gap_ms: 1000,
                degraded: false,
            },
        }
    }

    #[test]
    fn batch_ids_enforce_distinctness_and_the_256_limit() {
        let a = SandboxId::new();
        let b = SandboxId::new();
        assert_eq!(
            parse_sandbox_ids(&[format!("{a},{b}")], 256).unwrap(),
            vec![a, b]
        );
        for values in [
            vec![],
            vec!["".into()],
            vec!["not-a-uuid".into()],
            vec![format!("{a},not-a-uuid")],
            vec![format!("{a},{a}")],
            vec![format!("{a},")],
            vec![a.to_string(), b.to_string()],
        ] {
            assert!(parse_sandbox_ids(&values, 256).is_err());
        }
        assert_eq!(
            parse_sandbox_ids(&[], 256).unwrap_err(),
            "sandbox_ids must be a single comma-separated list"
        );
        assert_eq!(
            parse_sandbox_ids(&[String::new()], 256).unwrap_err(),
            "sandbox_ids must contain valid sandbox IDs"
        );
        assert_eq!(
            parse_sandbox_ids(&[format!("{a},{a}")], 256).unwrap_err(),
            "sandbox_ids must contain distinct IDs"
        );
        let at_limit = (0..256)
            .map(|_| SandboxId::new().to_string())
            .collect::<Vec<_>>()
            .join(",");
        assert_eq!(
            parse_sandbox_ids(std::slice::from_ref(&at_limit), 256)
                .unwrap()
                .len(),
            256
        );
        let over_limit = format!("{},{}", at_limit, SandboxId::new());
        assert_eq!(
            parse_sandbox_ids(&[over_limit], 256).unwrap_err(),
            "sandbox_ids must contain at most 256 IDs"
        );
    }

    #[tokio::test]
    async fn batch_keeps_request_order_and_reports_missing_ids_with_reasons() {
        let running = SandboxId::new();
        let unknown = SandboxId::new();
        let paused = SandboxId::new();
        let unmetered = SandboxId::new();
        let broken = SandboxId::new();
        let ids = [running, unknown, paused, unmetered, broken];

        let (usage, missing, missing_reasons) = collect_sandbox_usage(&ids, |id| async move {
            match id {
                id if id == running => Ok(sample_usage(id)),
                id if id == unknown => Err(UsageReadFailure::NotFound),
                id if id == paused => Err(UsageReadFailure::NotRunning(SandboxState::Paused)),
                id if id == unmetered => Err(UsageReadFailure::Unmetered),
                _ => Err(UsageReadFailure::Error),
            }
        })
        .await;

        assert_eq!(
            usage,
            vec![models::SandboxUsage::from(sample_usage(running))]
        );
        assert_eq!(
            missing,
            vec![
                unknown.to_string(),
                paused.to_string(),
                unmetered.to_string(),
                broken.to_string(),
            ]
        );
        assert_eq!(
            missing_reasons,
            HashMap::from([
                (unknown.to_string(), "not_found".to_string()),
                (paused.to_string(), "not_running".to_string()),
                (unmetered.to_string(), "unmetered".to_string()),
                (broken.to_string(), "error".to_string()),
            ])
        );
    }

    #[test]
    fn batch_always_carries_both_arrays_and_the_reason_map() {
        let batch = models::SandboxUsageBatch {
            usage: Vec::new(),
            missing: Vec::new(),
            missing_reasons: HashMap::new(),
        };
        assert_eq!(
            serde_json::to_value(&batch).unwrap(),
            serde_json::json!({"usage": [], "missing": [], "missingReasons": {}})
        );
        let missing_id = SandboxId::new().to_string();
        let missing_only = models::SandboxUsageBatch {
            usage: Vec::new(),
            missing: vec![missing_id.clone()],
            missing_reasons: HashMap::from([(missing_id, "not_running".to_string())]),
        };
        assert_eq!(
            serde_json::to_value(&missing_only).unwrap()["usage"],
            serde_json::json!([])
        );
        assert_eq!(
            serde_json::to_value(&missing_only).unwrap()["missingReasons"],
            serde_json::json!({ missing_only.missing[0].clone(): "not_running" })
        );
    }
}

#[cfg(test)]
mod async_operation_tests {
    use super::*;
    use crate::api::impls::image_build::tests::test_api_with_factory;
    use crate::api::impls::Claims;
    use crate::operation::OperationStatus;
    use crate::sandbox::mock::{MockAction, MockBackendFactory, MockBehavior, MockOperation};
    use crate::volume::VolumeLimits;
    use anyhow::Result;

    async fn api_with(behavior: Arc<MockBehavior>) -> Result<(tempfile::TempDir, ApiImpl)> {
        let factory = Arc::new(MockBackendFactory::with_behavior(behavior))
            as Arc<dyn crate::sandbox::SandboxBackendFactory>;
        let (root, api, _) = test_api_with_factory(VolumeLimits::default(), factory).await?;
        Ok((root, api))
    }

    fn host() -> Host {
        Host::from(http::uri::Authority::from_static("localhost"))
    }

    fn template_body(request_id: Option<&str>) -> models::NewSandbox {
        let mut body = models::NewSandbox::new("test-template".to_string());
        body.request_id = request_id.map(str::to_owned);
        body
    }

    async fn create_async(api: &ApiImpl, body: &models::NewSandbox) -> SandboxesPostResponse {
        api.sandboxes_post(
            &Method::POST,
            &host(),
            &CookieJar::new(),
            &Claims,
            &models::SandboxesPostQueryParams {
                r#async: Some(true),
            },
            body,
        )
        .await
        .expect("handler")
    }

    fn accepted(response: SandboxesPostResponse) -> models::SandboxOperation {
        match response {
            SandboxesPostResponse::Status202_TheOperationWasAccepted {
                body,
                x_agentenv_sandbox_id,
            } => {
                assert_eq!(
                    x_agentenv_sandbox_id.as_deref(),
                    Some(body.sandbox_id.as_str())
                );
                body
            }
            other => panic!("expected 202, got {other:?}"),
        }
    }

    async fn detail(api: &ApiImpl, sandbox_id: &str) -> Option<models::SandboxDetail> {
        match api
            .sandboxes_sandbox_id_get(
                &Method::GET,
                &host(),
                &CookieJar::new(),
                &Claims,
                &models::SandboxesSandboxIdGetPathParams {
                    sandbox_id: sandbox_id.to_owned(),
                },
            )
            .await
            .expect("handler")
        {
            SandboxesSandboxIdGetResponse::Status200_SuccessfullyReturnedTheSandbox(detail) => {
                Some(detail)
            }
            SandboxesSandboxIdGetResponse::Status404_NotFound(_) => None,
            other => panic!("unexpected GET answer {other:?}"),
        }
    }

    async fn delete(api: &ApiImpl, sandbox_id: &str) -> SandboxesSandboxIdDeleteResponse {
        api.sandboxes_sandbox_id_delete(
            &Method::DELETE,
            &host(),
            &CookieJar::new(),
            &Claims,
            &models::SandboxesSandboxIdDeletePathParams {
                sandbox_id: sandbox_id.to_owned(),
            },
            &models::SandboxesSandboxIdDeleteQueryParams { volumes: None },
        )
        .await
        .expect("handler")
    }

    async fn until_finished(api: &ApiImpl, sandbox_id: &str) -> models::SandboxDetail {
        for _ in 0..400 {
            if let Some(detail) = detail(api, sandbox_id).await {
                let status = detail.operation.as_ref().map(|operation| operation.status);
                if matches!(
                    status,
                    Some(models::SandboxOperationStatus::Running)
                        | Some(models::SandboxOperationStatus::Failed)
                ) {
                    return detail;
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("operation did not finish");
    }

    #[tokio::test]
    async fn sandbox_snapshots_omit_preloop_attr_labels() -> Result<()> {
        let (_root, api) = api_with(Arc::new(MockBehavior::new())).await?;
        let operation = accepted(create_async(&api, &template_body(None)).await);
        until_finished(&api, &operation.sandbox_id).await;
        let sandbox_id =
            SandboxId::parse_str(&operation.sandbox_id).expect("sandbox ids are UUIDs");
        api.orchestrator()
            .merge_sandbox_metadata(
                sandbox_id,
                &std::collections::HashMap::from([
                    ("team".to_string(), "pool".to_string()),
                    ("preloop.attr.run".to_string(), "run-1".to_string()),
                ]),
                &[],
            )
            .await?;

        let response = api
            .sandboxes_sandbox_id_snapshots_post(
                &Method::POST,
                &host(),
                &CookieJar::new(),
                &Claims,
                &models::SandboxesSandboxIdSnapshotsPostPathParams {
                    sandbox_id: operation.sandbox_id.clone(),
                },
                &models::SandboxesSandboxIdSnapshotsPostQueryParams { r#async: None },
                &models::SandboxSnapshotRequest { name: None },
            )
            .await
            .expect("handler");
        let SandboxesSandboxIdSnapshotsPostResponse::Status201_SnapshotCreatedAndCommitted(info) =
            response
        else {
            panic!("expected the snapshot record to be created");
        };

        // The default publication commits before the 201 answers, so the
        // snapshot is readable and resolvable now.
        let record = api
            .snapshot_manager
            .get(&info.snapshot_id)
            .await?
            .expect("the snapshot record exists once the request answers");
        let crate::snapshot::SnapshotSource::Sandbox {
            source_sandbox_metadata,
            ..
        } = &record.source
        else {
            panic!("a sandbox snapshot records its source sandbox");
        };
        assert_eq!(
            source_sandbox_metadata,
            &Some(std::collections::HashMap::from([(
                "team".to_string(),
                "pool".to_string()
            )]))
        );

        // The sandbox keeps its labels: only the snapshot record omits them.
        let kept = api
            .orchestrator()
            .get_sandbox(&sandbox_id)
            .await?
            .expect("the sandbox survives its snapshot");
        assert_eq!(
            kept.user_metadata
                .as_ref()
                .and_then(|metadata| metadata.get("preloop.attr.run"))
                .map(String::as_str),
            Some("run-1")
        );
        Ok(())
    }

    /// The default snapshot publication answers only after the commit, so the
    /// caller can start the snapshot (or its alias) immediately with no poll.
    #[tokio::test]
    async fn snapshot_create_commits_before_it_answers() -> Result<()> {
        let (_root, api) = api_with(Arc::new(MockBehavior::new())).await?;
        let operation = accepted(create_async(&api, &template_body(None)).await);
        until_finished(&api, &operation.sandbox_id).await;

        let response = api
            .sandboxes_sandbox_id_snapshots_post(
                &Method::POST,
                &host(),
                &CookieJar::new(),
                &Claims,
                &models::SandboxesSandboxIdSnapshotsPostPathParams {
                    sandbox_id: operation.sandbox_id.clone(),
                },
                &models::SandboxesSandboxIdSnapshotsPostQueryParams { r#async: None },
                &models::SandboxSnapshotRequest {
                    name: Some("ready-now".to_string()),
                },
            )
            .await
            .expect("handler");
        let SandboxesSandboxIdSnapshotsPostResponse::Status201_SnapshotCreatedAndCommitted(info) =
            response
        else {
            panic!("expected the snapshot to be created");
        };
        assert_eq!(info.status, models::SnapshotStatus::Ready);
        assert_eq!(info.names, vec!["ready-now".to_string()]);
        let snapshot_id = SnapshotId::parse(&info.snapshot_id).expect("snapshot ids are UUIDs");
        assert_eq!(
            api.snapshot_manager
                .resolve_committed_alias("ready-now")
                .await?,
            Some(snapshot_id.clone())
        );
        let runnable = api
            .snapshot_manager
            .load_runnable("ready-now")
            .await?
            .expect("the committed snapshot resolves without waiting");
        assert_eq!(runnable.record().id, snapshot_id);
        Ok(())
    }

    #[tokio::test]
    async fn an_async_create_answers_202_then_reports_its_stages_and_ends_running() -> Result<()> {
        let behavior = Arc::new(MockBehavior::new());
        behavior.set_on_operation(
            MockOperation::StartNowait,
            Arc::new(|| crate::operation::stage("boot")),
        );
        behavior.push_action(
            MockOperation::StartNowait,
            MockAction::SucceedAfter(Duration::from_millis(400)),
        );
        let (_root, api) = api_with(behavior).await?;

        let operation = accepted(create_async(&api, &template_body(None)).await);
        assert_eq!(operation.kind, models::SandboxOperationKind::Create);
        assert_eq!(operation.status, models::SandboxOperationStatus::Creating);

        // Before the sandbox is registered the node answers from the operation.
        let early = detail(&api, &operation.sandbox_id)
            .await
            .expect("known sandbox");
        assert_eq!(
            early.operation.as_ref().map(|o| o.kind),
            Some(models::SandboxOperationKind::Create)
        );
        assert_eq!(early.template_id, "test-template");

        let done = until_finished(&api, &operation.sandbox_id).await;
        let finished = done.operation.expect("operation");
        assert_eq!(finished.status, models::SandboxOperationStatus::Running);
        assert_eq!(finished.stage.as_deref(), Some("running"));
        assert!(finished.finished_at.is_some());
        assert_eq!(done.state, models::SandboxState::Running);
        assert_eq!(done.sandbox_id, operation.sandbox_id);
        Ok(())
    }

    #[tokio::test]
    async fn a_shutdown_failed_operation_is_reported_by_get_and_not_revived() -> Result<()> {
        let behavior = Arc::new(MockBehavior::new());
        behavior.push_action(
            MockOperation::StartNowait,
            MockAction::SucceedAfter(Duration::from_secs(60)),
        );
        let (root, api) = api_with(behavior).await?;
        let operations = Arc::new(
            crate::operation::OperationRegistry::open(root.path().join("operations")).await?,
        );
        let api = api.with_operations(Arc::clone(&operations));
        let operation = accepted(create_async(&api, &template_body(None)).await);

        operations.fail_in_flight().await;
        let handle = operations
            .handle(SandboxId::parse_str(&operation.sandbox_id)?)
            .expect("operation handle");
        // A detached task that was already in flight may report success while
        // shutdown drains it, but that must not revive the restart failure.
        operations.finish(&handle, Ok(())).await;

        let detail = detail(&api, &operation.sandbox_id)
            .await
            .expect("failed operation remains readable");
        let failed = detail.operation.expect("operation");
        assert_eq!(failed.status, models::SandboxOperationStatus::Failed);
        assert_eq!(
            failed.error.as_deref(),
            Some("the node restarted while the operation was in flight")
        );
        assert_eq!(detail.state, models::SandboxState::Paused);
        Ok(())
    }

    #[tokio::test]
    async fn a_repeated_request_id_returns_the_existing_operation() -> Result<()> {
        let behavior = Arc::new(MockBehavior::new());
        behavior.push_action(
            MockOperation::StartNowait,
            MockAction::SucceedAfter(Duration::from_secs(60)),
        );
        let (_root, api) = api_with(behavior).await?;
        let body = template_body(Some("same-key"));

        let first = accepted(create_async(&api, &body).await);
        let again = accepted(create_async(&api, &body).await);
        assert_eq!(first.sandbox_id, again.sandbox_id);
        assert_eq!(again.status, models::SandboxOperationStatus::Creating);

        // The same key for another request is a conflict.
        let mut other = body.clone();
        other.timeout = Some(99);
        assert!(matches!(
            create_async(&api, &other).await,
            SandboxesPostResponse::Status409_Conflict(_)
        ));

        let _ = delete(&api, &first.sandbox_id).await;
        Ok(())
    }

    #[tokio::test]
    async fn a_replayed_request_id_after_the_create_finished_returns_the_sandbox() -> Result<()> {
        let (_root, api) = api_with(Arc::new(MockBehavior::new())).await?;
        let body = template_body(Some("done-key"));
        let first = accepted(create_async(&api, &body).await);
        until_finished(&api, &first.sandbox_id).await;

        match create_async(&api, &body).await {
            SandboxesPostResponse::Status201_TheSandboxWasCreatedSuccessfully { body, .. } => {
                assert_eq!(body.sandbox_id, first.sandbox_id);
            }
            other => panic!("expected the finished sandbox, got {other:?}"),
        }
        Ok(())
    }

    #[tokio::test]
    async fn a_failed_async_create_is_readable_with_its_status_and_then_deletable() -> Result<()> {
        let (_root, api) = api_with(Arc::new(MockBehavior::new())).await?;
        let body = models::NewSandbox::new("no-such-template".to_string());

        let operation = accepted(create_async(&api, &body).await);
        let done = until_finished(&api, &operation.sandbox_id).await;
        let failed = done.operation.expect("operation");
        assert_eq!(failed.status, models::SandboxOperationStatus::Failed);
        assert_eq!(failed.error_code, Some(400));
        assert!(failed
            .error
            .unwrap_or_default()
            .contains("no-such-template"));
        assert_eq!(done.state, models::SandboxState::Paused);

        assert!(matches!(
            delete(&api, &operation.sandbox_id).await,
            SandboxesSandboxIdDeleteResponse::Status204_TheSandboxWasKilledSuccessfully
        ));
        assert!(detail(&api, &operation.sandbox_id).await.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn deleting_a_creating_sandbox_cancels_the_launch_and_cleans_up() -> Result<()> {
        let behavior = Arc::new(MockBehavior::new());
        behavior.push_action(
            MockOperation::StartNowait,
            MockAction::SucceedAfter(Duration::from_secs(60)),
        );
        let (_root, api) = api_with(Arc::clone(&behavior)).await?;
        let operation = accepted(create_async(&api, &template_body(Some("cancel-me"))).await);
        tokio::time::sleep(Duration::from_millis(200)).await;

        let deleted =
            tokio::time::timeout(Duration::from_secs(20), delete(&api, &operation.sandbox_id))
                .await
                .expect("a delete must cancel the slow start instead of waiting it out");
        assert!(matches!(
            deleted,
            SandboxesSandboxIdDeleteResponse::Status204_TheSandboxWasKilledSuccessfully
        ));
        assert!(detail(&api, &operation.sandbox_id).await.is_none());
        assert_eq!(behavior.stop_calls(), 1);
        let id = SandboxId::parse_str(&operation.sandbox_id)?;
        assert!(api.orchestrator.get_sandbox(&id).await?.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn an_async_connect_resumes_a_paused_sandbox_and_reports_it() -> Result<()> {
        let behavior = Arc::new(MockBehavior::new());
        let (_root, api) = api_with(Arc::clone(&behavior)).await?;
        let created = accepted(create_async(&api, &template_body(None)).await);
        until_finished(&api, &created.sandbox_id).await;
        let id = SandboxId::parse_str(&created.sandbox_id)?;
        api.orchestrator.pause_sandbox(id).await?;

        behavior.set_on_operation(
            MockOperation::StartNowait,
            Arc::new(|| crate::operation::stage("attach_memory")),
        );
        behavior.push_action(
            MockOperation::StartNowait,
            MockAction::SucceedAfter(Duration::from_millis(300)),
        );
        let connect = |asynchronous| {
            let api = api.clone();
            let sandbox_id = created.sandbox_id.clone();
            async move {
                api.sandboxes_sandbox_id_connect_post(
                    &Method::POST,
                    &host(),
                    &CookieJar::new(),
                    &Claims,
                    &models::SandboxesSandboxIdConnectPostPathParams { sandbox_id },
                    &models::SandboxesSandboxIdConnectPostQueryParams {
                        r#async: asynchronous,
                    },
                    &models::ConnectSandbox {
                        timeout: 60,
                        volume_mounts: None,
                    },
                )
                .await
                .expect("handler")
            }
        };
        let operation = match connect(Some(true)).await {
            SandboxesSandboxIdConnectPostResponse::Status202_TheOperationWasAccepted {
                body,
                ..
            } => body,
            other => panic!("expected 202, got {other:?}"),
        };
        assert_eq!(operation.kind, models::SandboxOperationKind::Resume);
        let done = until_finished(&api, &created.sandbox_id).await;
        assert_eq!(
            done.operation
                .map(|operation| (operation.kind, operation.status)),
            Some((
                models::SandboxOperationKind::Resume,
                models::SandboxOperationStatus::Running
            ))
        );

        // Already running: nothing to wait for, answered as always.
        assert!(matches!(
            connect(Some(true)).await,
            SandboxesSandboxIdConnectPostResponse::Status200_TheSandboxWasAlreadyRunning(_)
        ));
        Ok(())
    }

    #[tokio::test]
    async fn a_tracked_publication_reports_its_uploaded_bytes_on_the_snapshot() -> Result<()> {
        let (_root, api) = api_with(Arc::new(MockBehavior::new())).await?;
        let record = api
            .snapshot_manager
            .get("test-template")
            .await?
            .expect("the harness publishes a template");
        assert_eq!(api.snapshot_info(record.clone()).bytes_total, None);

        let progress = api.snapshot_manager.track_publication(&record.id);
        crate::operation::scope_upload(progress, async {
            crate::operation::upload_expected(1000);
            crate::operation::upload_inflight(400);
        })
        .await;
        let info = api.snapshot_info(record.clone());
        assert_eq!(
            (info.bytes_uploaded, info.bytes_total),
            (Some(400), Some(1000))
        );
        let json = serde_json::to_value(&info)?;
        assert_eq!(json["bytesUploaded"], 400);

        // The count stays readable after the publication ends.
        api.snapshot_manager.finish_publication_tracking(&record.id);
        assert_eq!(api.snapshot_info(record).bytes_uploaded, Some(400));
        Ok(())
    }

    fn kernel_vmrss(pid: u32) -> u64 {
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).expect("read status");
        status
            .lines()
            .find_map(|line| {
                line.strip_prefix("VmRSS:")
                    .and_then(|rest| rest.trim().trim_end_matches(" kB").parse::<u64>().ok())
            })
            .expect("VmRSS in status")
            * 1024
    }

    /// A test child that is always reaped, on every return path: clippy's
    /// zombie-process rule is right that an early `?` would otherwise leak
    /// one.
    struct ReapedChild(std::process::Child);

    impl Drop for ReapedChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn spawn_sleeper() -> ReapedChild {
        ReapedChild(
            std::process::Command::new("sh")
                .arg("-c")
                .arg("sleep 30")
                .spawn()
                .expect("spawn sleeper"),
        )
    }

    /// Two concurrently running sandboxes each report the RSS of their own
    /// VMM process — never each other's — along with the configured guest
    /// memory, and neither field survives pause or delete.
    #[tokio::test]
    async fn a_running_sandbox_reports_its_own_vmm_memory() -> Result<()> {
        use crate::sandbox::{
            register_usage_source, MeterStart, SandboxUsageMeter, UsageReadSource,
        };

        let (_root, api) = api_with(Arc::new(MockBehavior::new())).await?;
        let first = accepted(create_async(&api, &template_body(None)).await);
        let second = accepted(create_async(&api, &template_body(None)).await);
        let first = until_finished(&api, &first.sandbox_id).await;
        let second = until_finished(&api, &second.sandbox_id).await;
        let id_a = SandboxId::parse_str(&first.sandbox_id)?;
        let id_b = SandboxId::parse_str(&second.sandbox_id)?;

        // Mock backends spawn no process; give each sandbox a live meter over
        // a real /proc-readable child, the way the Firecracker backend does
        // when it registers its VMM at start.
        let child_a = spawn_sleeper();
        let child_b = spawn_sleeper();
        assert_ne!(child_a.0.id(), child_b.0.id());
        let registrations = [
            (id_a, &child_a, first.memory_mb),
            (id_b, &child_b, second.memory_mb),
        ]
        .into_iter()
        .map(|(id, child, memory_mb)| {
            let pid = nix::unistd::Pid::from_raw(child.0.id() as i32);
            let meter =
                SandboxUsageMeter::spawn(id, pid, Duration::from_millis(100), MeterStart::Fresh)
                    .expect("meter starts on the test process");
            let source = Arc::new(UsageReadSource::new(id, 1, memory_mb));
            source.set_meter(Some(meter.host_handle()));
            register_usage_source(id, source)
        })
        .collect::<Vec<_>>();

        // Each detail read takes a fresh /proc sample through the meter, so
        // poll until the child's post-fork RSS settles and both readings
        // agree with the kernel's view of each sandbox's own pid.
        let jitter: u64 = 64 * 1024;
        let (detail_a, detail_b) = 'poll: {
            for _ in 0..40 {
                let a = detail(&api, &first.sandbox_id)
                    .await
                    .expect("first sandbox runs");
                let b = detail(&api, &second.sandbox_id)
                    .await
                    .expect("second sandbox runs");
                let a_ok = a
                    .vmm_rss_bytes
                    .is_some_and(|rss| rss.abs_diff(kernel_vmrss(child_a.0.id()) as i64) <= jitter);
                let b_ok = b
                    .vmm_rss_bytes
                    .is_some_and(|rss| rss.abs_diff(kernel_vmrss(child_b.0.id()) as i64) <= jitter);
                if a_ok && b_ok {
                    break 'poll (a, b);
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            panic!("a sandbox's vmmRssBytes never matched its own pid's VmRSS");
        };
        assert!(
            detail_a.vmm_rss_bytes.is_some_and(|rss| rss > 0),
            "a running sandbox reports a nonzero VMM RSS"
        );
        assert_eq!(
            detail_a.guest_memory_bytes,
            Some(i64::from(first.memory_mb) * 1024 * 1024)
        );
        assert_eq!(
            detail_b.guest_memory_bytes,
            Some(i64::from(second.memory_mb) * 1024 * 1024)
        );

        // Paused: no live VMM, so both fields disappear from the detail.
        api.orchestrator.pause_sandbox(id_a).await?;
        let paused = detail(&api, &first.sandbox_id)
            .await
            .expect("a paused sandbox is still listed");
        assert_eq!(paused.state, models::SandboxState::Paused);
        assert!(paused.vmm_rss_bytes.is_none());
        assert!(paused.guest_memory_bytes.is_none());

        // Deleted: the sandbox itself is gone.
        let deleted = delete(&api, &second.sandbox_id).await;
        assert!(matches!(
            deleted,
            SandboxesSandboxIdDeleteResponse::Status204_TheSandboxWasKilledSuccessfully
        ));
        assert!(detail(&api, &second.sandbox_id).await.is_none());

        drop(registrations);
        Ok(())
    }

    #[test]
    fn operation_status_is_terminal_only_when_the_work_ended() {
        assert!(!OperationStatus::Creating.is_terminal());
        assert!(!OperationStatus::Resuming.is_terminal());
        assert!(OperationStatus::Running.is_terminal());
        assert!(OperationStatus::Failed.is_terminal());
    }
}
