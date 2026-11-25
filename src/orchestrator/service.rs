use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};
use std::time::{Duration, SystemTime};

use anyhow::Context;
use serde::Serialize;
use tokio::sync::{broadcast, oneshot, watch, Mutex, OnceCell, RwLock};
use tokio::time::MissedTickBehavior;
use tracing::{debug, info, trace, warn, Instrument};

use crate::cfg::ConfigManager;
use crate::image::cache::{
    local_image_services_from_global_config, RuntimeImageOwner, RuntimeImageRefs,
};
use crate::sandbox::usage_source;
use crate::sandbox::{
    CustomExtensionClient, CustomExtensionParams, EnvdAccessToken, EnvdApi,
    FirecrackerSandboxFactory, FreshSandboxBuildSpec, PausedSandboxState, RuntimeArtifactSet,
    SandboxAccessTokenGenerator, SandboxBackend, SandboxBackendFactory, SandboxCaptureError,
    SandboxForkSpec, SandboxLaunchConfig, SandboxLogEntry, SandboxNetworkPolicy,
    SandboxRuntimeInfo, SandboxUsage, SandboxVmmMemory,
};
use crate::snapshot::{SnapshotRuntimeVersions, SnapshotSource};
use crate::types::{bytes_to_mib_ceil, ImageConfigs, SandboxId, SandboxResources};
use crate::volume::VolumeManager;

use super::launch_plan::{CreateLaunchSource, LaunchPlan};
use super::metrics::{
    aggregate_resource_metrics, OrchestratorCounters, OrchestratorMetrics, SandboxContribution,
};
use super::persistence::{
    CreatePhase, CreateReservation, DisabledSandboxPersister, FileBackedSandboxPersister,
    SandboxPersister,
};
use super::proxy::{ProxyLookupResult, ProxyRoute, ProxyRouteTable, ProxyTarget};
use super::store::*;
use super::types::{
    CreateSandboxRequest, ResumeVolumeMounts, SandboxForkChildSpec, SandboxLaunchSource,
    SandboxLifecycleEvent, SandboxLifecycleEventType, SandboxState, SnapshotCaptureResult,
};
use super::{OrchestratorError, Result, SandboxForkOutcome, SandboxOperation, UsageReadFailure};

#[path = "sandbox_metrics.rs"]
mod sandbox_metrics;
use crate::logging::LogLevel;
use crate::sandbox::logs::log_query_window;
use sandbox_metrics::SandboxMetrics;

type SandboxHandle = Arc<Mutex<Box<dyn SandboxBackend>>>;
#[derive(Default)]
enum DeleteProgress {
    #[default]
    Capture,
    Stop {
        capture_failed: bool,
    },
    Release {
        capture_failed: bool,
    },
    Done,
}

/// Maximum time to wait for a sandbox to leave a transitional state.
/// Guards against indefinite blocking when a sandbox's in-progress operation
/// never completes (e.g. the task holding the state panics without rolling back).
const WAIT_TRANSITION_TIMEOUT: Duration = Duration::from_secs(60);
const SANDBOX_EVENT_CHANNEL_CAPACITY: usize = 1024;
/// How often orphaned managed-drive owners are reconciled against positive
/// orchestrator liveness knowledge. The first tick runs immediately.
const MANAGED_DRIVE_OWNER_RECONCILE_INTERVAL: Duration = Duration::from_secs(60);
const MAX_SANDBOX_LOG_LIMIT: usize = 1000;
const SANDBOX_LOG_QUERY_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug)]
enum ShutdownOutcome {
    Success,
    Failed(String),
}

impl ShutdownOutcome {
    fn from_result(result: Result<()>) -> Self {
        match result {
            Ok(()) => Self::Success,
            Err(OrchestratorError::InternalError(message)) => Self::Failed(message),
            Err(err) => Self::Failed(err.to_string()),
        }
    }

    fn as_result(&self) -> Result<()> {
        match self {
            Self::Success => Ok(()),
            Self::Failed(message) => Err(OrchestratorError::InternalError(message.clone())),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FailedLaunchStage {
    Registered,
    TransitionalPersisted,
    RunningPersisted,
}

impl FailedLaunchStage {
    fn rollback_expected_state(self, plan: &LaunchPlan) -> Option<SandboxState> {
        match self {
            Self::Registered => None,
            Self::TransitionalPersisted => Some(plan.transitional_state()),
            Self::RunningPersisted => Some(SandboxState::Running),
        }
    }

    fn should_detach_proxy_route(self) -> bool {
        matches!(self, Self::RunningPersisted)
    }
}

pub struct Orchestrator<
    S: MetadataStore = InMemoryMetadataStore,
    F: SandboxBackendFactory = Arc<dyn SandboxBackendFactory>,
    P: SandboxPersister = FileBackedSandboxPersister,
> {
    store: S,
    factory: F,
    persister: P,
    sandboxes: RwLock<HashMap<SandboxId, SandboxHandle>>,
    /// Coordinates managed-drive owner registration (launch/fork startup) with
    /// owner-liveness reconciliation. Launches/fork take a READ guard, so
    /// unrelated starts still proceed concurrently. Reconcile takes the WRITE
    /// guard only long enough to capture a consistent keep-set plus backend
    /// reservation snapshot; the slow per-drive backend release then runs
    /// with no guard held, so it never blocks launch/fork/pause/snapshot. A
    /// stale keep-set still cannot release a reservation that is mid
    /// registration, because that registration's own READ guard cannot
    /// coexist with the snapshot's WRITE guard.
    drive_owner_reconcile: RwLock<()>,
    template_build_ids: RwLock<HashSet<SandboxId>>,
    deletions: Mutex<HashMap<SandboxId, Arc<Mutex<DeleteProgress>>>>,
    proxy_routes: RwLock<ProxyRouteTable>,
    next_proxy_route_version: AtomicU64,
    counters: OrchestratorCounters,
    sandbox_metrics: Mutex<SandboxMetrics>,
    sandbox_event_tx: broadcast::Sender<SandboxLifecycleEvent>,
    default_sandbox_timeout: Duration,
    is_shutting_down: std::sync::atomic::AtomicBool,
    shutdown_tx: watch::Sender<bool>,
    shutdown_outcome: OnceCell<ShutdownOutcome>,
    image_refs: Arc<dyn RuntimeImageRefs>,
    access_tokens: SandboxAccessTokenGenerator,
    volume_manager: Option<Arc<VolumeManager>>,
    /// Serializes metadata merges, so a merge's in-memory update and its
    /// persisted write happen in the same order as the merges themselves. Without
    /// it an earlier merge could overwrite a later one on disk.
    metadata_merge: Mutex<()>,
}

impl Orchestrator<InMemoryMetadataStore, FirecrackerSandboxFactory, DisabledSandboxPersister> {
    pub async fn with_in_memory_store() -> Arc<Self> {
        Self::new(
            InMemoryMetadataStore::new(),
            FirecrackerSandboxFactory::new(),
            DisabledSandboxPersister,
        )
        .await
        .expect("in-memory orchestrator should never fail to initialize")
    }
}

impl<F> Orchestrator<InMemoryMetadataStore, F>
where
    F: SandboxBackendFactory,
{
    pub async fn with_file_backed_store_and_factory(factory: F) -> Result<Arc<Self>> {
        let config = ConfigManager::global_config();
        let store = InMemoryMetadataStore::new();
        let persister = FileBackedSandboxPersister::new(
            config.orchestrator.persisted_sandbox_store_path.clone(),
            config.virtualization_mode,
        );
        Self::new(store, factory, persister).await
    }

    pub async fn with_file_backed_store_factory_and_volumes(
        factory: F,
        volume_manager: Arc<VolumeManager>,
    ) -> Result<Arc<Self>> {
        let config = ConfigManager::global_config();
        let store = InMemoryMetadataStore::new();
        let persister = FileBackedSandboxPersister::new(
            config.orchestrator.persisted_sandbox_store_path.clone(),
            config.virtualization_mode,
        );
        let image_refs = local_image_services_from_global_config().runtime_refs;
        Self::new_inner_with_volumes(store, factory, persister, image_refs, Some(volume_manager))
            .await
    }
}

impl<S, F, P> Orchestrator<S, F, P>
where
    S: MetadataStore + 'static,
    F: SandboxBackendFactory,
    P: SandboxPersister + 'static,
{
    pub async fn new(store: S, factory: F, persister: P) -> Result<Arc<Self>> {
        let image_refs = local_image_services_from_global_config().runtime_refs;
        Self::new_inner(store, factory, persister, image_refs).await
    }

    async fn new_inner(
        store: S,
        factory: F,
        persister: P,
        image_refs: Arc<dyn RuntimeImageRefs>,
    ) -> Result<Arc<Self>> {
        Self::new_inner_with_volumes(store, factory, persister, image_refs, None).await
    }

    async fn new_inner_with_volumes(
        store: S,
        factory: F,
        persister: P,
        image_refs: Arc<dyn RuntimeImageRefs>,
        volume_manager: Option<Arc<VolumeManager>>,
    ) -> Result<Arc<Self>> {
        let app_config = ConfigManager::global_config();
        let config = &app_config.orchestrator;
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (sandbox_event_tx, _sandbox_event_rx) =
            broadcast::channel(SANDBOX_EVENT_CHANNEL_CAPACITY);

        // Restore persisted sandboxes from the previous run, keeping the paused
        // ones (with their state) for the paused-protection reconcile below.
        let persisted = persister.load_all(&factory).await?;
        let managed_seed_must_exist = persisted_sandboxes_require_managed_seed(&persisted);
        let access_tokens = tokio::task::spawn_blocking(move || {
            SandboxAccessTokenGenerator::load_or_create(app_config, managed_seed_must_exist)
        })
        .await
        .context("join sandbox access-token seed loader")??;
        let restored_paused: Vec<(SandboxId, Arc<dyn PausedSandboxState>)> = persisted
            .iter()
            .filter(|metadata| metadata.state == SandboxState::Paused)
            .filter_map(|metadata| {
                metadata
                    .paused_state
                    .as_ref()
                    .map(|paused_state| (metadata.id, Arc::clone(paused_state)))
            })
            .collect();
        let restored_ids: Vec<SandboxId> = persisted.iter().map(|metadata| metadata.id).collect();
        for metadata in persisted {
            store.add(metadata).await?;
        }
        // A sandbox is persisted only once it is paused, so a `Ready` entry whose
        // sandbox was not restored has nothing left to return.
        let reconciled = persister
            .reconcile_creates_at_startup(&restored_ids)
            .await?;
        if reconciled > 0 {
            info!(removed = reconciled, "reconciled create journal at startup");
        }

        let orchestrator = Arc::new(Self {
            store,
            factory,
            persister,
            sandboxes: RwLock::new(HashMap::new()),
            drive_owner_reconcile: RwLock::new(()),
            template_build_ids: RwLock::new(HashSet::new()),
            deletions: Mutex::new(HashMap::new()),
            proxy_routes: RwLock::new(ProxyRouteTable::default()),
            next_proxy_route_version: AtomicU64::new(1),
            counters: OrchestratorCounters::default(),
            sandbox_metrics: Mutex::new(SandboxMetrics::default()),
            sandbox_event_tx,
            default_sandbox_timeout: Duration::from_secs(config.default_sandbox_timeout_secs),
            is_shutting_down: std::sync::atomic::AtomicBool::new(false),
            shutdown_tx,
            shutdown_outcome: OnceCell::new(),
            image_refs,
            access_tokens,
            volume_manager,
            metadata_merge: Mutex::new(()),
        });

        Self::start_metrics_task(&orchestrator);

        // Start the auto-evict task.
        let evict_interval = Duration::from_millis(config.auto_evict_interval_ms);
        Self::start_auto_evict_task(Arc::clone(&orchestrator), evict_interval, shutdown_rx);

        // Positive owner-liveness reconcile for managed drives. Without this,
        // a reservation created just before a process crash has no terminal
        // path and would stay unavailable forever. The first tick runs after
        // persisted sandboxes have been restored, and paused records remain in
        // the keep set because they are recoverable.
        if ConfigManager::global_config().drive.enabled() {
            Self::start_managed_drive_owner_reconcile_task(
                Arc::clone(&orchestrator),
                MANAGED_DRIVE_OWNER_RECONCILE_INTERVAL,
                orchestrator.shutdown_tx.subscribe(),
            );
        }

        // Reconcile durable paused protection, then start maintenance (fail-closed).
        let gc = app_config.image.cache.gc_schedule();
        if gc.enabled {
            match orchestrator
                .reconcile_paused_at_startup(&restored_paused)
                .await
            {
                Ok(()) => {
                    Self::start_local_image_maintenance_task(
                        Arc::clone(&orchestrator),
                        gc.interval,
                        orchestrator.shutdown_tx.subscribe(),
                    );
                }
                Err(error) => {
                    warn!(
                        error = %error,
                        "local image protection reconcile failed at startup; not starting maintenance (fail-closed)"
                    );
                }
            }
        }

        Ok(orchestrator)
    }

    async fn run_cancellation_safe<T>(
        self: &Arc<Self>,
        operation: &'static str,
        sandbox_id: SandboxId,
        future: impl std::future::Future<Output = Result<T>> + Send + 'static,
    ) -> Result<T>
    where
        T: Send + 'static,
    {
        let (tx, rx) = oneshot::channel();
        // The work runs on its own task so a caller that stops waiting cannot
        // cancel it; it still reports into the caller's async operation.
        crate::operation::spawn(async move {
            let result = future.await;
            if tx.send(result).is_err() {
                debug!(
                    sandbox_id = %sandbox_id,
                    operation,
                    "operation completed after caller stopped waiting"
                );
            }
        });

        rx.await.map_err(|err| {
            OrchestratorError::InternalError(format!(
                "operation task ended before reporting result: {err}"
            ))
        })?
    }

    async fn protect_image_refs(
        &self,
        owner: RuntimeImageOwner,
        artifacts: RuntimeArtifactSet,
        context: &'static str,
    ) -> Result<()> {
        self.image_refs
            .pin(owner, artifacts)
            .await
            .map_err(|error| {
                OrchestratorError::InternalError(format!("pin {context} image refs: {error:#}"))
            })
    }

    async fn release_image_refs(&self, owner: RuntimeImageOwner) {
        self.image_refs.unpin_best_effort(owner).await;
    }

    async fn publish_sandbox_volume_backings(
        &self,
        sandbox_id: SandboxId,
        volume_ids: &[String],
    ) -> Result<()> {
        let Some(manager) = self.volume_manager.as_ref() else {
            return Ok(());
        };
        manager
            .recover_and_publish_backings(&sandbox_id.to_string(), volume_ids)
            .await
            .map_err(|error| OrchestratorError::SandboxOperationFailed {
                sandbox_id,
                operation: SandboxOperation::SnapshotVolumes,
                source: error.into(),
            })
    }

    async fn finalize_terminal_volumes(&self, metadata: &SandboxMetadata) {
        let Some(manager) = self.volume_manager.as_ref() else {
            return;
        };
        let volume_ids = metadata.volume_mounts.values().cloned().collect::<Vec<_>>();
        if volume_ids.is_empty() {
            return;
        }
        let owner = metadata.id.to_string();
        if let Err(error) = manager
            .recover_and_publish_backings(&owner, &volume_ids)
            .await
        {
            warn!(sandbox_id = %metadata.id, %error, "failed to publish volumes during terminal sandbox cleanup");
        }
        if let Err(error) = manager.replace_owner_for(&owner, None, &volume_ids).await {
            warn!(sandbox_id = %metadata.id, %error, "failed to release volumes during terminal sandbox cleanup");
        }
    }

    /// Release every managed-drive reservation owned by a terminal sandbox.
    ///
    /// Called exactly once per terminal path (delete, timeout-evict-to-delete,
    /// failed create, terminal pause/fork/snapshot failure). Paused sandboxes
    /// deliberately keep their reservations, and `release` is idempotent so a
    /// retried cleanup cannot double-release.
    async fn release_managed_drives(&self, sandbox_id: SandboxId) {
        let owner = sandbox_id.to_string();
        match crate::drive::DriveManager::global() {
            Ok(manager) => match manager.release(&owner).await {
                Ok(released) if !released.is_empty() => {
                    debug!(
                        %sandbox_id,
                        released = released.len(),
                        "released managed drive reservations"
                    );
                }
                Ok(_) => {}
                Err(error) => warn!(
                    %sandbox_id,
                    error = %error,
                    "failed to release managed drive reservations"
                ),
            },
            Err(error) => debug!(
                %sandbox_id,
                error = %error,
                "managed drives unavailable during terminal sandbox cleanup"
            ),
        }
    }

    /// Positive owner set passed to the drive backend: live handles plus
    /// recoverable paused records. Never a broad "all stored IDs" set, which
    /// would keep crash-orphaned reservations forever.
    async fn managed_drive_owner_keep_set(&self) -> Result<HashSet<String>> {
        let live_ids: HashSet<SandboxId> = {
            let sandboxes = self.sandboxes.read().await;
            sandboxes.keys().copied().collect()
        };
        let mut keep = HashSet::with_capacity(live_ids.len());
        for id in &live_ids {
            keep.insert(id.to_string());
        }
        for metadata in self.store.list().await? {
            if managed_drive_owner_is_retained(&metadata, &live_ids) {
                keep.insert(metadata.id.to_string());
            }
        }
        Ok(keep)
    }

    /// Release managed drives whose owner is proven missing or terminal.
    ///
    /// Safe to run periodically: the backend only releases owners absent from
    /// the positive set, detaches before publishing Ready, and reports live-VM
    /// detach failures instead of forcing them.
    async fn reconcile_managed_drive_owners(&self) {
        if !ConfigManager::global_config().drive.enabled() {
            return;
        }
        let manager = match crate::drive::DriveManager::global() {
            Ok(manager) => manager,
            Err(error) => {
                debug!(
                    error = %error,
                    "managed drives unavailable; skipping owner reconcile"
                );
                return;
            }
        };
        // The write guard is held only long enough to capture a single
        // consistent instant: the keep set plus the backend's reservation
        // snapshot. Launch/fork/pause/snapshot each hold a *read* guard
        // around their own reserve-then-register sequence, so while this
        // write guard is held no new reservation can finish registering and
        // none can be mid-registration; the snapshot taken here therefore
        // cannot miss a soon-to-be-live owner, making a stale-snapshot race
        // impossible. The slow per-drive release work below then runs with
        // no lock held at all, so it never blocks launch/fork/pause/
        // snapshot while it waits on engine detach calls.
        let (keep, snapshot) = {
            let _drive_owner_guard = self.drive_owner_reconcile.write().await;
            let keep = match self.managed_drive_owner_keep_set().await {
                Ok(keep) => keep,
                Err(error) => {
                    warn!(error = %error, "failed to compute managed drive owner keep set");
                    return;
                }
            };
            let snapshot = match manager.reservation_snapshot().await {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    warn!(error = %error, "failed to snapshot managed drive reservations");
                    return;
                }
            };
            (keep, snapshot)
        };
        match manager.reconcile_owners_from(&snapshot, &keep).await {
            Ok(report) if report.failed.is_empty() => debug!(
                checked = report.checked,
                released = report.repaired.len(),
                orphaned_ephemeral = report.orphaned_ephemeral.len(),
                "reconciled managed drive owners"
            ),
            Ok(report) => warn!(
                checked = report.checked,
                failed = report.failed.len(),
                "managed drive owner reconcile left unreleased drives"
            ),
            Err(error) => warn!(error = %error, "managed drive owner reconcile failed"),
        }
    }

    fn start_managed_drive_owner_reconcile_task(
        this: Arc<Self>,
        interval: Duration,
        mut shutdown_rx: watch::Receiver<bool>,
    ) {
        let Ok(runtime_handle) = tokio::runtime::Handle::try_current() else {
            warn!("managed drive owner reconcile task not started: no Tokio runtime available");
            return;
        };
        let this = Arc::downgrade(&this);
        runtime_handle.spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = shutdown_rx.changed() => {
                        if *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    _ = ticker.tick() => {
                        let Some(this) = this.upgrade() else {
                            break;
                        };
                        this.reconcile_managed_drive_owners().await;
                    }
                }
            }
        });
    }

    /// Snapshot the running set's local runtime artifacts for maintenance.
    async fn collect_running_artifacts(&self) -> Vec<(SandboxId, RuntimeArtifactSet)> {
        let handles = {
            self.sandboxes
                .read()
                .await
                .iter()
                .map(|(sandbox_id, handle)| (*sandbox_id, Arc::clone(handle)))
                .collect::<Vec<_>>()
        };
        let mut running = Vec::with_capacity(handles.len());
        for (sandbox_id, handle) in handles {
            let artifacts = {
                let sandbox = handle.lock().await;
                sandbox.runtime_info().runtime_artifacts
            };
            running.push((sandbox_id, artifacts));
        }
        running
    }

    /// Fail-closed startup reconcile before maintenance can run: durably protect
    /// every restored paused sandbox, then drop orphaned paused protection.
    async fn reconcile_paused_at_startup(
        &self,
        restored_paused: &[(SandboxId, Arc<dyn PausedSandboxState>)],
    ) -> Result<()> {
        let mut live_paused = Vec::with_capacity(restored_paused.len());
        for (sandbox_id, paused_state) in restored_paused {
            self.protect_image_refs(
                RuntimeImageOwner::PausedSandbox(*sandbox_id),
                paused_state.runtime_artifacts(),
                "paused sandbox",
            )
            .await?;
            live_paused.push(*sandbox_id);
        }
        self.image_refs
            .reconcile_paused(&live_paused)
            .await
            .map_err(|error| {
                OrchestratorError::InternalError(format!(
                    "reconcile local image protection: {error:#}"
                ))
            })
    }

    /// Creates and starts a new sandbox from a resolved launch source.
    ///
    /// This call only returns after the sandbox is fully ready and persisted
    /// as `Running`, so callers can treat a successful return as immediately
    /// usable without additional polling.
    pub async fn create_sandbox(
        self: &Arc<Self>,
        mut request: CreateSandboxRequest,
    ) -> Result<SandboxMetadata> {
        // Callers without a create identity get no deduplication.
        request.request_key = None;
        self.create_sandbox_untracked(request).await
    }

    /// Creates a sandbox with deduplication on the caller's request key.
    ///
    /// When [`CreateSandboxRequest::request_key`] is set, a durable journal
    /// entry is written before any VM work starts. Replaying the same key with
    /// the same request returns the sandbox created by the first attempt;
    /// replaying it with a different request is rejected. Without a key this is
    /// exactly [`Self::create_sandbox`].
    pub async fn create_sandbox_idempotent(
        self: &Arc<Self>,
        request: CreateSandboxRequest,
    ) -> Result<SandboxMetadata> {
        let Some(request_key) = request.request_key.clone() else {
            return self.create_sandbox_untracked(request).await;
        };
        let fingerprint = create_request_fingerprint(&request)?;

        match self
            .persister
            .reserve_create(&request_key, &fingerprint)
            .await?
        {
            CreateReservation::Reserved { sandbox_id } => {
                let this = Arc::clone(self);
                self.run_cancellation_safe("create", sandbox_id, async move {
                    this.create_reserved_sandbox(sandbox_id, request, request_key)
                        .await
                })
                .await
            }
            CreateReservation::Launching { sandbox_id } => Err(create_conflict(
                sandbox_id,
                format!("create request {request_key} is already launching"),
            )),
            CreateReservation::Ready { sandbox_id } => {
                self.store.get(&sandbox_id).await?.ok_or_else(|| {
                    create_conflict(
                        sandbox_id,
                        format!(
                            "create request {request_key} is journaled ready but the sandbox record is gone"
                        ),
                    )
                })
            }
            CreateReservation::Failed {
                sandbox_id,
                message,
            } => Err(OrchestratorError::CreateRequestAlreadyFailed {
                sandbox_id,
                request_key,
                message,
            }),
            CreateReservation::Conflict { sandbox_id, .. } => {
                Err(OrchestratorError::CreateRequestShapeMismatch {
                    sandbox_id,
                    request_key,
                })
            }
        }
    }

    /// Claims `request_key` in the create journal for a caller that launches
    /// later under [`Self::create_sandbox_with_id`].
    ///
    /// `fingerprint` stands for the request; replaying the key with another one
    /// is a conflict. A claim that is already launching, ready or failed comes
    /// back as such, so the caller can answer a retry without launching twice.
    pub async fn reserve_create(
        &self,
        request_key: &str,
        fingerprint: &str,
    ) -> Result<CreateReservation> {
        Ok(self
            .persister
            .reserve_create(request_key, fingerprint)
            .await?)
    }

    /// Launches a sandbox under an id the caller already handed out.
    ///
    /// With `journal_key` the id must come from [`Self::reserve_create`] for
    /// that key, and the launch is journaled like [`Self::create_sandbox_idempotent`].
    pub async fn create_sandbox_with_id(
        self: &Arc<Self>,
        sandbox_id: SandboxId,
        request: CreateSandboxRequest,
        journal_key: Option<String>,
    ) -> Result<SandboxMetadata> {
        let this = Arc::clone(self);
        self.run_cancellation_safe("create", sandbox_id, async move {
            match journal_key {
                Some(key) => this.create_reserved_sandbox(sandbox_id, request, key).await,
                None => this.create_sandbox_inner(sandbox_id, request, false).await,
            }
        })
        .await
    }

    async fn create_sandbox_untracked(
        self: &Arc<Self>,
        request: CreateSandboxRequest,
    ) -> Result<SandboxMetadata> {
        let sandbox_id = SandboxId::new();
        let this = Arc::clone(self);
        self.run_cancellation_safe("create", sandbox_id, async move {
            this.create_sandbox_inner(sandbox_id, request, false).await
        })
        .await
    }

    /// Launches a sandbox under an ID already reserved in the create journal,
    /// then records the terminal phase. Runs inside a cancellation-safe task so
    /// a failure is journaled even when the caller stops waiting.
    async fn create_reserved_sandbox(
        self: Arc<Self>,
        sandbox_id: SandboxId,
        request: CreateSandboxRequest,
        request_key: String,
    ) -> Result<SandboxMetadata> {
        self.persister.mark_create_launching(&request_key).await?;
        let result = Arc::clone(&self)
            .create_sandbox_inner(sandbox_id, request, false)
            .await;
        let phase = match &result {
            Ok(_) => CreatePhase::Ready,
            // The launch was refused before any VM work; release the claim so a
            // retry can proceed instead of being stuck on a failed create.
            Err(OrchestratorError::ShuttingDown) => CreatePhase::Reserved,
            Err(err) => CreatePhase::Failed {
                message: err.to_string(),
            },
        };
        if let Err(err) = self.persister.finish_create(&request_key, phase).await {
            // Leaving the record in `Launching` makes replays fail closed
            // instead of launching a second VM for the same key.
            warn!(
                sandbox_id = %sandbox_id,
                request_key = %request_key,
                %err,
                "failed to record terminal create phase"
            );
        }
        result
    }

    pub(crate) async fn create_template_builder(
        self: &Arc<Self>,
        build_id: SandboxId,
        request: CreateSandboxRequest,
    ) -> Result<SandboxMetadata> {
        let this = Arc::clone(self);
        self.run_cancellation_safe("create_builder", build_id, async move {
            this.create_sandbox_inner(build_id, request, true).await
        })
        .await
    }

    #[tracing::instrument(
        name = "create_sandbox",
        skip(self, request),
        fields(sandbox_id = %sandbox_id, preloop_attrs = tracing::field::Empty)
    )]
    async fn create_sandbox_inner(
        self: Arc<Self>,
        sandbox_id: SandboxId,
        request: CreateSandboxRequest,
        template_builder: bool,
    ) -> Result<SandboxMetadata> {
        if let Err(err) = self.ensure_accepting_lifecycle_operations() {
            self.counters.record_create_fail(1);
            return Err(err);
        }

        let CreateSandboxRequest {
            source,
            timeout,
            timeout_action,
            user_metadata,
            env_vars,
            auto_resume,
            network_policy,
            custom_extension_params,
            secure,
            volume_mounts,
            extra_drives: launch_extra_drives,
            captured_extra_drives,
            // Deduplication is handled before launch.
            request_key: _,
        } = request;
        let envd_access_token = secure.then(|| self.access_tokens.generate(sandbox_id));
        info!(timeout = ?timeout, "creating sandbox");

        record_preloop_attrs(user_metadata.as_ref());
        let result = match source {
            SandboxLaunchSource::Snapshot(snapshot) => {
                let record = snapshot.record();
                record_template_id(&record.id);
                let committed = snapshot.committed();
                let configured_mode = ConfigManager::global_config().virtualization_mode;
                if committed.virtualization_mode != configured_mode {
                    self.counters.record_create_fail(1);
                    return Err(OrchestratorError::VirtualizationModeMismatch {
                        resource: format!("snapshot {}", record.id),
                        resource_mode: committed.virtualization_mode,
                        node_mode: configured_mode,
                    });
                }
                let launch_image_configs = committed.image_configs.clone();
                // Name the source snapshot in this launch's log lines. A cold
                // resume (the snapshot's memory layer is not in the node's block
                // cache) is orders of magnitude slower than the next resume of
                // the same snapshot, so the id is what makes a slow launch
                // attributable to one snapshot instead of to "restores".
                info!(snapshot_id = %record.id, "launching sandbox from snapshot");
                let mut extra_mmds = serde_json::Map::new();
                if !launch_image_configs.is_empty() {
                    extra_mmds.insert("imageConfigs".to_string(), launch_image_configs.to_value());
                };
                // Effective custom config: a launch-provided value overrides the
                // one persisted in the source snapshot; otherwise inherit it.
                // Store the effective value so publishing a snapshot from this
                // sandbox keeps the inherited config instead of dropping it.
                let effective_custom_extension_params = custom_extension_params
                    .clone()
                    .or_else(|| committed.custom_extension_params.clone());
                let launch_config = SandboxLaunchConfig {
                    sandbox_id,
                    snapshot_id: record.id.to_string(),
                    env_vars,
                    network: network_policy.runtime_policy(),
                    extra_mmds,
                    custom_extension_params: effective_custom_extension_params.clone(),
                    envd_access_token: envd_access_token.clone(),
                    source_envd_access_token: self.source_envd_access_token(&record.source),
                    extra_drives: launch_extra_drives.clone(),
                    captured_extra_drives,
                };

                let transitional_metadata = SandboxMetadata {
                    id: sandbox_id,
                    template_builder,
                    snapshot_id: record.id.to_string(),
                    snapshot_alias: record.alias.as_ref().map(ToString::to_string),
                    virtualization_mode: committed.virtualization_mode,
                    runtime_versions: committed.runtime_versions.clone(),
                    build_source: committed.build_source.clone(),
                    resources: *snapshot.resources(),
                    context: committed.context.clone(),
                    startup: committed.startup.clone(),
                    image_configs: launch_image_configs,
                    timeout_action,
                    auto_resume,
                    user_metadata,
                    network_policy,
                    custom_extension_params: effective_custom_extension_params,
                    volume_mounts: volume_mounts.clone(),
                    secure,
                    ..Default::default()
                };

                self.launch_sandbox(LaunchPlan::for_create_from_snapshot(
                    sandbox_id,
                    snapshot,
                    launch_config,
                    transitional_metadata,
                    NewTimeout::Set(timeout.unwrap_or(self.default_sandbox_timeout)),
                ))
                .await
            }
            SandboxLaunchSource::Image {
                image_ref,
                overlaybd_config_path,
                context,
                resources,
                mut extra_drives,
                extra_boot_args,
                image_configs,
            } => {
                if captured_extra_drives != 0 {
                    self.counters.record_create_fail(1);
                    return Err(OrchestratorError::InternalError(
                        "a fresh image launch cannot mark extra drives as captured".to_string(),
                    ));
                }
                record_template_id(&image_ref);
                let context = *context;
                extra_drives.extend(launch_extra_drives);
                let resources = resources.unwrap_or_else(default_fresh_sandbox_resources);
                let launch_image_configs = *image_configs;
                let mut extra_mmds = serde_json::Map::new();
                if !launch_image_configs.is_empty() {
                    extra_mmds.insert("imageConfigs".to_string(), launch_image_configs.to_value());
                };
                // Keep the source image reference out of guest-visible MMDS metadata.
                let launch_config = SandboxLaunchConfig {
                    sandbox_id,
                    snapshot_id: "unknown".to_owned(),
                    env_vars,
                    network: network_policy.runtime_policy(),
                    extra_mmds,
                    custom_extension_params: custom_extension_params.clone(),
                    envd_access_token,
                    source_envd_access_token: None,
                    extra_drives: Vec::new(),
                    captured_extra_drives: 0,
                };
                let build_spec = FreshSandboxBuildSpec {
                    image_config_path: overlaybd_config_path,
                    context: context.clone(),
                    resources,
                    extra_drives,
                    extra_boot_args,
                };

                let transitional_metadata = SandboxMetadata {
                    id: sandbox_id,
                    template_builder,
                    snapshot_id: image_ref,
                    snapshot_alias: None,
                    virtualization_mode: ConfigManager::global_config().virtualization_mode,
                    runtime_versions: configured_runtime_versions().await,
                    resources,
                    context,
                    image_configs: launch_image_configs,
                    timeout_action,
                    auto_resume,
                    user_metadata,
                    network_policy,
                    custom_extension_params,
                    volume_mounts,
                    secure,
                    ..Default::default()
                };

                self.launch_sandbox(LaunchPlan::for_create_fresh(
                    sandbox_id,
                    build_spec,
                    launch_config,
                    transitional_metadata,
                    NewTimeout::Set(timeout.unwrap_or(self.default_sandbox_timeout)),
                ))
                .await
            }
        };

        match result {
            Ok(metadata) => {
                self.counters.record_create_success(1);
                self.publish_sandbox_event(
                    SandboxLifecycleEventType::Create,
                    metadata.id,
                    metadata.resources,
                );
                Ok(metadata)
            }
            Err(err) => {
                self.counters.record_create_fail(1);
                Err(err)
            }
        }
    }

    /// Forks a running sandbox into multiple new sandboxes on the same node.
    pub async fn fork_sandbox(
        self: &Arc<Self>,
        source_sandbox_id: SandboxId,
        count: u32,
        new_timeout: NewTimeout,
    ) -> Result<Vec<SandboxForkOutcome>> {
        if self
            .store
            .get(&source_sandbox_id)
            .await?
            .is_some_and(|metadata| !metadata.volume_mounts.is_empty())
        {
            return Err(OrchestratorError::InternalError(
                "fork with volume mounts requires volume-aware child specs".to_string(),
            ));
        }
        let child_specs = (0..count)
            .map(|_| SandboxForkChildSpec {
                sandbox_id: SandboxId::new(),
                ..Default::default()
            })
            .collect();
        self.fork_sandbox_with_specs(source_sandbox_id, child_specs, new_timeout)
            .await
    }

    pub async fn fork_sandbox_with_specs(
        self: &Arc<Self>,
        source_sandbox_id: SandboxId,
        child_specs: Vec<SandboxForkChildSpec>,
        new_timeout: NewTimeout,
    ) -> Result<Vec<SandboxForkOutcome>> {
        let this = Arc::clone(self);
        self.run_cancellation_safe("fork", source_sandbox_id, async move {
            this.fork_sandbox_inner(source_sandbox_id, child_specs, new_timeout)
                .await
        })
        .await
    }

    #[tracing::instrument(
        name = "fork_sandbox",
        skip(self, child_specs),
        fields(
            source_sandbox_id = %source_sandbox_id,
            count = child_specs.len(),
            preloop_attrs = tracing::field::Empty
        )
    )]
    async fn fork_sandbox_inner(
        self: Arc<Self>,
        source_sandbox_id: SandboxId,
        child_specs: Vec<SandboxForkChildSpec>,
        new_timeout: NewTimeout,
    ) -> Result<Vec<SandboxForkOutcome>> {
        // Fork children reserve managed drives inside `backend.fork()` before
        // their handles exist. Hold registration for the entire operation so
        // owner reconciliation cannot see a pre-registration gap.
        let _drive_owner_guard = self.drive_owner_reconcile.read().await;
        self.ensure_accepting_lifecycle_operations()?;

        let count = u32::try_from(child_specs.len())
            .map_err(|_| OrchestratorError::InternalError("too many fork children".to_string()))?;
        let mut child_ids = HashSet::with_capacity(child_specs.len());
        for child in &child_specs {
            if child.sandbox_id == source_sandbox_id || !child_ids.insert(child.sandbox_id) {
                return Err(OrchestratorError::InternalError(
                    "fork child sandbox IDs must be unique and differ from the source".to_string(),
                ));
            }
            if self.store.get(&child.sandbox_id).await?.is_some() {
                return Err(OrchestratorError::InternalError(format!(
                    "fork child sandbox {} already exists",
                    child.sandbox_id
                )));
            }
        }
        info!("forking sandboxes");

        let source_handle = {
            let sandboxes = self.sandboxes.read().await;
            sandboxes.get(&source_sandbox_id).cloned()
        }
        .ok_or(OrchestratorError::SandboxNotFound(source_sandbox_id))?;

        let source_metadata = self
            .store
            .update_if_state(&source_sandbox_id, &[SandboxState::Running], |metadata| {
                metadata.state = SandboxState::Forking
            })
            .await
            .map_err(|err| match err {
                StoreError::StateConflict { actual_state, .. } => match actual_state {
                    SandboxState::Killing => OrchestratorError::SandboxNotFound(source_sandbox_id),
                    _ => OrchestratorError::InvalidSandboxState {
                        sandbox_id: source_sandbox_id,
                        state: actual_state,
                    },
                },
                err => OrchestratorError::from(err),
            })?
            .previous;
        record_lifecycle_attrs(&source_metadata);

        let backend_specs = child_specs
            .iter()
            .map(|child| SandboxForkSpec {
                sandbox_id: child.sandbox_id,
                envd_access_token: source_metadata
                    .secure
                    .then(|| self.access_tokens.generate(child.sandbox_id)),
                extra_drives: child.extra_drives.clone(),
                replace_drive_ids: child.replace_drive_ids.clone(),
            })
            .collect::<Vec<_>>();

        // Start to fork the sandbox.
        // This is a single operation that will return a list of results for each child sandbox.
        let fork_result = {
            let mut sandbox = source_handle.lock().await;
            sandbox.fork(&backend_specs).await
        };
        // A fork captures the source, which replaces its vsock broker even
        // when a child later fails to start. Republish the source's route so
        // proxy traffic does not keep dialing the retired broker; a terminal
        // failure tears the source down below instead.
        if fork_result
            .as_ref()
            .err()
            .is_none_or(|err| !err.is_terminal())
        {
            self.refresh_proxy_route(source_sandbox_id, &source_handle)
                .await;
        }
        let forked_backends = match fork_result {
            Ok(forked_backends) => forked_backends,
            Err(err) => {
                warn!(error = ?err, "failed to fork sandbox");
                self.counters.record_create_fail(u64::from(count));
                if err.is_terminal() {
                    self.detach_sandbox_handle_and_route(&source_sandbox_id)
                        .await;
                    let _ = {
                        let mut sandbox = source_handle.lock().await;
                        sandbox.stop().await
                    };
                    self.finalize_terminal_volumes(&source_metadata).await;
                    self.release_managed_drives(source_sandbox_id).await;
                    self.store.remove(&source_sandbox_id).await?;
                } else {
                    let _ = self
                        .store
                        .update_state_if_state(
                            &source_sandbox_id,
                            SandboxState::Running,
                            &[SandboxState::Forking],
                        )
                        .await;
                }
                return Err(OrchestratorError::SandboxOperationFailed {
                    sandbox_id: source_sandbox_id,
                    operation: SandboxOperation::Fork,
                    source: err.into(),
                });
            }
        };

        // Restore the source sandbox's state to Running.
        if let Err(err) = self
            .store
            .update_state_if_state(
                &source_sandbox_id,
                SandboxState::Running,
                &[SandboxState::Forking],
            )
            .await
        {
            warn!(error = ?err, "failed to restore source sandbox metadata after fork");
        }

        // Register each forked sandbox in the store and runtime, and publish events.
        let mut outcomes = Vec::with_capacity(child_specs.len());
        let mut successes = 0u64;
        let now = SystemTime::now();
        for (child, backend) in child_specs.into_iter().zip(forked_backends) {
            let sandbox_id = child.sandbox_id;
            let backend = match backend {
                Ok(backend) => backend,
                Err(err) => {
                    warn!(%sandbox_id, error = ?err, "failed to start forked sandbox");
                    outcomes.push(Err(Self::fork_child_error(sandbox_id, err)));
                    continue;
                }
            };

            let mut metadata = source_metadata.clone();
            metadata.id = sandbox_id;
            metadata.state = SandboxState::Running;
            metadata.created_at = now;
            metadata.paused_state = None;
            metadata.volume_mounts = child.volume_mounts;
            metadata.update_timeout(new_timeout);
            // A fork child gets the job-identity labels of its own claim, not the source's.
            metadata.user_metadata = without_preloop_attrs(metadata.user_metadata.as_ref());

            let proxy_target = match Self::proxy_target_from_sandbox(backend.as_ref()) {
                Ok(proxy_target) => proxy_target,
                Err(err) => {
                    Self::stop_failed_fork(backend, sandbox_id).await;
                    outcomes.push(Err(Self::fork_child_error(
                        sandbox_id,
                        anyhow::Error::new(err),
                    )));
                    continue;
                }
            };
            if let Err(err) = self.store.add(metadata.clone()).await {
                warn!(%sandbox_id, error = ?err, "failed to register forked sandbox");
                Self::stop_failed_fork(backend, sandbox_id).await;
                outcomes.push(Err(Self::fork_child_error(
                    sandbox_id,
                    anyhow::Error::new(err),
                )));
                continue;
            }
            self.sandboxes
                .write()
                .await
                .insert(metadata.id, Arc::new(Mutex::new(backend)));
            self.upsert_proxy_route(metadata.id, proxy_target).await;
            self.publish_sandbox_event(
                SandboxLifecycleEventType::Fork,
                metadata.id,
                metadata.resources,
            );
            successes += 1;
            outcomes.push(Ok(metadata));
        }

        self.counters.record_create_success(successes);
        self.counters
            .record_create_fail(u64::from(count) - successes);
        Ok(outcomes)
    }

    fn fork_child_error(sandbox_id: SandboxId, source: anyhow::Error) -> OrchestratorError {
        OrchestratorError::SandboxOperationFailed {
            sandbox_id,
            operation: SandboxOperation::Fork,
            source,
        }
    }

    async fn stop_failed_fork(mut backend: Box<dyn SandboxBackend>, sandbox_id: SandboxId) {
        // Stop the VM first: releasing ownership before the guest device is
        // closed would let another sandbox reserve the same backing device
        // while the failed child still holds it open.
        if let Err(err) = backend.stop().await {
            warn!(%sandbox_id, error = ?err, "failed to stop unsuccessful fork");
        }
        // The child never became a stored sandbox, so its reservations are
        // released here after its backend is stopped.
        if let Ok(manager) = crate::drive::DriveManager::global() {
            if let Err(error) = manager.release(&sandbox_id.to_string()).await {
                warn!(%sandbox_id, error = %error, "failed to release failed fork child drives");
            }
        }
    }

    /// Retrieves the metadata for a sandbox by its ID.
    #[tracing::instrument(skip(self), fields(sandbox_id = %sandbox_id))]
    pub async fn get_sandbox(&self, sandbox_id: &SandboxId) -> Result<Option<SandboxMetadata>> {
        Ok(self.store.get(sandbox_id).await?)
    }

    /// Lists all sandboxes with their metadata.
    ///
    /// Metadata is reference-counted: listing is a hot path (`GET /sandboxes`,
    /// `GET /v2/sandboxes`) and cloning every record per call dominated server
    /// CPU under load.
    #[tracing::instrument(skip(self))]
    pub async fn list_sandboxes(&self) -> Result<Vec<Arc<SandboxMetadata>>> {
        self.list_sandboxes_filtered(SandboxListFilter::matches_all())
            .await
    }

    /// Lists all sandbox IDs currently tracked by the store.
    pub async fn list_sandbox_ids(&self) -> Result<Vec<SandboxId>> {
        // Reserve builder routing while its image is resolving and while the
        // final template is publishing, even when no VM is currently running.
        let mut ids: HashSet<_> = self.store.list_ids().await?.into_iter().collect();
        ids.extend(self.template_build_ids.read().await.iter().copied());
        Ok(ids.into_iter().collect())
    }

    pub(crate) async fn register_template_build(&self, id: SandboxId) {
        self.template_build_ids.write().await.insert(id);
    }

    pub(crate) async fn unregister_template_build(&self, id: SandboxId) {
        self.template_build_ids.write().await.remove(&id);
    }

    /// Lists sandboxes that match the provided filter criteria:
    /// - If `states` is provided, only sandboxes in those states will be included.
    /// - If `user_metadata` is provided, only sandboxes whose user metadata contains
    ///   all the specified key-value pairs will be included.
    /// - If `started_after` is provided, only sandboxes created at or after that instant
    ///   will be included.
    /// - If `template` is provided, only sandboxes using the matching snapshot ID or alias
    ///   will be included.
    #[tracing::instrument(skip(self, filter))]
    pub async fn list_sandboxes_filtered(
        &self,
        mut filter: SandboxListFilter,
    ) -> Result<Vec<Arc<SandboxMetadata>>> {
        filter.exclude_template_builders = true;
        Ok(self.store.list_filtered(filter).await?)
    }

    /// Lists one page of sandboxes in `(created_at, id)` order without
    /// materializing the whole table.
    ///
    /// `after` is the exclusive cursor; listings always hide template-builder
    /// workers, so the filter carries that exclusion into the store.
    pub async fn list_sandbox_page(
        &self,
        mut filter: SandboxListFilter,
        descending: bool,
        after: Option<(SystemTime, SandboxId)>,
        limit: usize,
    ) -> Result<Vec<Arc<SandboxMetadata>>> {
        filter.exclude_template_builders = true;
        Ok(self
            .store
            .list_page(filter, descending, after, limit)
            .await?)
    }

    /// Counts sandboxes matching `filter`, hiding template-builder workers.
    pub async fn count_sandboxes_filtered(&self, mut filter: SandboxListFilter) -> Result<usize> {
        filter.exclude_template_builders = true;
        Ok(self.store.count_filtered(filter).await?)
    }

    pub fn get_envd_access_token(&self, metadata: &SandboxMetadata) -> Option<EnvdAccessToken> {
        metadata
            .secure
            .then(|| self.access_tokens.generate(metadata.id))
    }

    /// The token a clone of a sandbox-captured snapshot wakes up holding.
    ///
    /// envd keeps its token in memory and the snapshot is never given it
    /// (`envd_access_token` is not serialized), so it is re-derived from the
    /// source sandbox id with this node's seed. A source that ran without a
    /// token installed none; envd then accepts any `init` header, so deriving
    /// one unconditionally is safe. Snapshots captured on another node need
    /// the shared `access_token_hash_seed`.
    fn source_envd_access_token(&self, source: &SnapshotSource) -> Option<EnvdAccessToken> {
        match source {
            SnapshotSource::Sandbox {
                source_sandbox_id, ..
            } => SandboxId::parse_str(source_sandbox_id)
                .ok()
                .map(|id| self.access_tokens.generate(id)),
            SnapshotSource::Template { .. } => None,
        }
    }

    pub fn validate_envd_access_token(&self, sandbox_id: SandboxId, candidate: &str) -> bool {
        self.access_tokens.matches(sandbox_id, candidate)
    }

    pub fn traffic_access_token(&self, sandbox_id: SandboxId) -> String {
        self.access_tokens.generate_traffic(sandbox_id)
    }

    pub fn validate_traffic_access_token(&self, sandbox_id: SandboxId, candidate: &str) -> bool {
        self.access_tokens.matches_traffic(sandbox_id, candidate)
    }

    /// Resolves the current proxyability of a sandbox without touching the sandbox mutex.
    #[tracing::instrument(skip(self), fields(sandbox_id = %sandbox_id))]
    pub async fn proxy_lookup_for(&self, sandbox_id: &SandboxId) -> Result<ProxyLookupResult> {
        if let Some(route) = self.proxy_routes.read().await.route(sandbox_id).cloned() {
            trace!(
                version = route.version(),
                "resolved running proxy target from runtime table"
            );
            return Ok(ProxyLookupResult::Ready(route.target().clone()));
        }

        let metadata = self.store.get(sandbox_id).await?;
        Ok(match metadata {
            None => {
                debug!("sandbox has no runtime route or persisted metadata");
                ProxyLookupResult::NotFound
            }
            Some(metadata) if metadata.state == SandboxState::Running => {
                warn!("running sandbox is missing a runtime proxy route");
                ProxyLookupResult::RouteMissing
            }
            Some(metadata) if metadata.state == SandboxState::Paused => {
                debug!(auto_resume = metadata.auto_resume, "sandbox is paused");
                ProxyLookupResult::Paused {
                    auto_resume: metadata.auto_resume,
                }
            }
            Some(metadata) => {
                debug!(state = ?metadata.state, "sandbox exists but is not proxyable");
                ProxyLookupResult::Unavailable(metadata.state)
            }
        })
    }

    /// Updates the keep-alive timeout for a RUNNING sandbox.
    /// If `timeout` is `None`, default timeout will be applied.
    /// If `allow_shorter` is `false`, the update will be skipped if the new TTL is not longer than the existing TTL.
    ///
    /// When the sandbox is in a transitional state that may resolve to `Running`,
    /// this method waits for the transition to complete before re-evaluating the state.
    #[tracing::instrument(skip(self), fields(sandbox_id = %sandbox_id, allow_shorter = allow_shorter))]
    pub async fn keep_alive_for(
        &self,
        sandbox_id: SandboxId,
        timeout: Option<Duration>,
        allow_shorter: bool,
    ) -> Result<Option<SandboxMetadata>> {
        self.ensure_accepting_lifecycle_operations()?;

        if timeout.is_none() {
            debug!("applying default timeout for keep-alive");
        } else {
            debug!(?timeout, "updating keep-alive timeout");
        }
        let valid_timeout = timeout.unwrap_or(self.default_sandbox_timeout);

        let mut metadata = match self.store.get(&sandbox_id).await? {
            Some(metadata) => metadata,
            None => return Err(OrchestratorError::SandboxNotFound(sandbox_id)),
        };

        // If the sandbox is in a transitional state that may lead to Running,
        // wait for the transition to complete before checking whether the
        // keep-alive is applicable.
        if matches!(
            metadata.state,
            SandboxState::Creating
                | SandboxState::Resuming
                | SandboxState::Snapshotting
                | SandboxState::Forking
        ) {
            debug!(state = ?metadata.state, "sandbox in transitional state, waiting before applying keep-alive");
            metadata = self.wait_for_transition(sandbox_id, metadata.state).await?;
        }

        if metadata.state != SandboxState::Running {
            info!(state = ?metadata.state, "cannot update keep-alive timeout in non-running state");
            return Err(OrchestratorError::InvalidSandboxState {
                sandbox_id,
                state: metadata.state,
            });
        }

        let mut timeout_updated = false;
        let update_result = self
            .store
            .update_if_state(&sandbox_id, &[SandboxState::Running], |metadata| {
                let new_expire_time = SystemTime::now().checked_add(valid_timeout);
                if !allow_shorter {
                    if let Some(current_expire) = metadata.expires_at {
                        if let Some(new_expire) = new_expire_time {
                            if new_expire <= current_expire {
                                info!(
                                    current_expire = ?current_expire,
                                    new_expire = ?new_expire,
                                    "new timeout is not longer than current timeout, skipping update",
                                );
                                return;
                            }
                        }
                    }
                }

                metadata.set_timeout(Some(valid_timeout));
                timeout_updated = true;
            })
            .await
            .map_err(|err| match err {
                StoreError::StateConflict { actual_state, .. } => {
                    info!(state = ?actual_state, "keep-alive update failed due to state conflict");
                    OrchestratorError::InvalidSandboxState {
                        sandbox_id,
                        state: actual_state,
                    }
                }
                other => OrchestratorError::from(other),
            })?;
        if timeout_updated {
            info!(?valid_timeout, "sandbox keep-alive timeout updated");
        }

        Ok(Some(update_result.current))
    }

    /// Stops and deletes the sandbox with the given ID.
    ///
    /// If the sandbox is currently in a transitional state, this method waits for
    /// the in-progress operation to finish before proceeding with deletion, preventing
    /// races where an ongoing operation might overwrite the `Killing` state.
    pub async fn delete_sandbox(self: &Arc<Self>, sandbox_id: SandboxId) -> Result<()> {
        self.delete_sandbox_with_volume_policy(sandbox_id, false)
            .await
    }

    /// Stops and deletes a sandbox, optionally discarding exclusive volume
    /// uppers instead of sealing and publishing them.
    pub async fn delete_sandbox_with_volume_policy(
        self: &Arc<Self>,
        sandbox_id: SandboxId,
        discard_volumes: bool,
    ) -> Result<()> {
        let this = Arc::clone(self);
        self.run_cancellation_safe("delete", sandbox_id, async move {
            this.delete_sandbox_inner(sandbox_id, discard_volumes).await
        })
        .await
    }

    async fn deletion_progress(&self, sandbox_id: SandboxId) -> Arc<Mutex<DeleteProgress>> {
        self.deletions
            .lock()
            .await
            .entry(sandbox_id)
            .or_default()
            .clone()
    }

    #[tracing::instrument(
        name = "delete_sandbox",
        skip(self),
        fields(sandbox_id = %sandbox_id, preloop_attrs = tracing::field::Empty)
    )]
    async fn delete_sandbox_inner(
        self: &Arc<Self>,
        sandbox_id: SandboxId,
        discard_volumes: bool,
    ) -> Result<()> {
        info!("deleting sandbox");
        let deletion = self.deletion_progress(sandbox_id).await;
        let mut progress = deletion.lock().await;
        match *progress {
            DeleteProgress::Done => return Ok(()),
            DeleteProgress::Capture => {}
            _ => {
                return self
                    .delete_sandbox_impl(
                        sandbox_id,
                        SandboxState::Killing,
                        &mut progress,
                        discard_volumes,
                    )
                    .await
            }
        }

        // Attempt to transition to Killing, retrying after waiting whenever we
        // find the sandbox in a transitional state.
        let previous_state = loop {
            match self
                .store
                .update_state_if_state(
                    &sandbox_id,
                    SandboxState::Killing,
                    &[SandboxState::Running, SandboxState::Paused],
                )
                .await
            {
                Ok(previous_state) => break previous_state,
                Err(StoreError::StateConflict { actual_state, .. }) => match actual_state {
                    SandboxState::Killing => {
                        debug!("sandbox already in killing state, waiting for delete to finish");
                        match self
                            .wait_for_transition(sandbox_id, SandboxState::Killing)
                            .await
                        {
                            Ok(_) => {
                                // The in-flight delete rolled back to a stable state.
                                // Retry the Killing CAS rather than letting multiple
                                // deleters run concurrently.
                                continue;
                            }
                            Err(OrchestratorError::SandboxNotFound(_)) => {
                                info!("sandbox was deleted by a concurrent delete");
                                return Ok(());
                            }
                            Err(e) => return Err(e),
                        }
                    }
                    SandboxState::Creating
                    | SandboxState::Snapshotting
                    | SandboxState::Forking
                    | SandboxState::Pausing
                    | SandboxState::Resuming => {
                        // An in-progress operation is currently holding the sandbox in this
                        // transitional state.  Wait for it to finish so our Killing transition
                        // doesn't race with the final state write from that operation.
                        debug!(
                            state = ?actual_state,
                            "sandbox in transitional state, waiting before deletion"
                        );
                        match self.wait_for_transition(sandbox_id, actual_state).await {
                            Ok(_) => {
                                // Transition finished; retry the Killing CAS.
                                continue;
                            }
                            Err(OrchestratorError::SandboxNotFound(_)) => {
                                // Sandbox was removed while we waited (e.g. by
                                // another concurrent delete).
                                info!("sandbox was deleted while waiting for transitional state");
                                return Ok(());
                            }
                            Err(e) => return Err(e),
                        }
                    }
                    _ => {
                        return Err(OrchestratorError::from(StoreError::StateConflict {
                            sandbox_id,
                            expected_states: vec![SandboxState::Running, SandboxState::Paused],
                            actual_state,
                        }));
                    }
                },
                Err(err) => {
                    if matches!(err, StoreError::SandboxNotFound { .. }) {
                        self.deletions.lock().await.remove(&sandbox_id);
                    }
                    return Err(OrchestratorError::from(err));
                }
            }
        };

        self.delete_sandbox_impl(sandbox_id, previous_state, &mut progress, discard_volumes)
            .await
    }

    async fn claim_expired_running_sandbox(
        &self,
        sandbox_id: SandboxId,
        cutoff: SystemTime,
        claimed_state: SandboxState,
    ) -> Result<bool> {
        match self
            .store
            .update_if_state(&sandbox_id, &[SandboxState::Running], |metadata| {
                if metadata.is_expired(cutoff) {
                    metadata.state = claimed_state;
                }
            })
            .await
        {
            Ok(update) if update.current.state == claimed_state => Ok(true),
            Ok(update) => {
                debug!(
                    expires_at = ?update.current.expires_at,
                    ?cutoff,
                    "skipping auto-eviction because sandbox expiry was updated"
                );
                Ok(false)
            }
            Err(StoreError::StateConflict { actual_state, .. }) => {
                debug!(
                    state = ?actual_state,
                    "skipping auto-eviction because sandbox state changed"
                );
                Ok(false)
            }
            Err(StoreError::SandboxNotFound { .. }) => {
                debug!("skipping auto-eviction because sandbox no longer exists");
                Ok(false)
            }
            Err(err) => Err(OrchestratorError::from(err)),
        }
    }

    async fn delete_sandbox_impl(
        self: &Arc<Self>,
        sandbox_id: SandboxId,
        previous_state: SandboxState,
        progress: &mut DeleteProgress,
        discard_volumes: bool,
    ) -> Result<()> {
        let metadata = self.store.get(&sandbox_id).await?;
        let optional_cache = metadata
            .as_ref()
            .is_some_and(|record| record.template_builder);
        let volume_ids = metadata
            .map(|metadata| metadata.volume_mounts.into_values().collect::<Vec<_>>())
            .unwrap_or_default();
        let (handle, removed_route) = self.detach_sandbox_handle_and_route(&sandbox_id).await;
        let mut capture_error = None;

        if discard_volumes && matches!(progress, DeleteProgress::Capture) {
            // Stop the sandbox without freezing/restacking its writable
            // volume uppers; cleanup below drops those uppers locally.
            *progress = DeleteProgress::Stop {
                capture_failed: false,
            };
        } else if matches!(progress, DeleteProgress::Capture) {
            let mut volumes_frozen = false;
            let capture_result: std::result::Result<(), SandboxCaptureError> = async {
                if let Some(handle) = handle.as_ref() {
                    if previous_state == SandboxState::Running && !volume_ids.is_empty() {
                        handle.lock().await.freeze_and_snapshot_volumes().await?;
                        volumes_frozen = true;
                    }
                }
                self.publish_sandbox_volume_backings(sandbox_id, &volume_ids)
                    .await
                    .map_err(|error| SandboxCaptureError::recoverable(error.into()))
            }
            .await;
            if let Err(mut error) = capture_result {
                if volumes_frozen && !error.is_terminal() && !optional_cache {
                    if let Some(handle) = handle.as_ref() {
                        if let Err(thaw_error) = handle.lock().await.thaw_volumes().await {
                            error = SandboxCaptureError::terminal(anyhow::anyhow!(
                                "delete failed: {error}; thaw failed: {thaw_error:#}"
                            ));
                        }
                    }
                }
                // Builder caches are optional; still stop and release the worker on capture failure.
                if !error.is_terminal() && !optional_cache {
                    let live = handle.clone();
                    if let Some(handle) = handle {
                        self.sandboxes.write().await.insert(sandbox_id, handle);
                    }
                    self.restore_proxy_route(sandbox_id, removed_route, live.as_ref())
                        .await;
                    self.store
                        .update_state_if_state(
                            &sandbox_id,
                            previous_state,
                            &[SandboxState::Killing],
                        )
                        .await?;
                    return Err(OrchestratorError::SandboxOperationFailed {
                        sandbox_id,
                        operation: SandboxOperation::Stop,
                        source: error.into(),
                    });
                }
                warn!(
                    ?error,
                    "volume capture failed; stopping sandbox and failing its volumes"
                );
                capture_error = Some(error);
            }
            *progress = DeleteProgress::Stop {
                capture_failed: capture_error.is_some(),
            };
        }

        let cleanup: anyhow::Result<()> = async {
            if let DeleteProgress::Stop { capture_failed } = *progress {
                if let Some(handle) = handle.as_ref() {
                    handle.lock().await.stop().await?;
                }
                *progress = DeleteProgress::Release { capture_failed };
            }
            if let DeleteProgress::Release { capture_failed } = *progress {
                if let Some(manager) = self.volume_manager.as_ref() {
                    let owner = sandbox_id.to_string();
                    if discard_volumes {
                        manager.discard_volumes(&owner, &volume_ids).await?;
                    } else {
                        // An incomplete restack may leave image.json pointing at
                        // old layers. Never publish that backing as a successful
                        // capture.
                        if capture_failed {
                            manager.fail_backings(&owner, &volume_ids).await?;
                        }
                        manager.replace_owner_for(&owner, None, &volume_ids).await?;
                    }
                }
                self.release_managed_drives(sandbox_id).await;
                self.remove_deleted_sandbox(sandbox_id).await?;
                *progress = DeleteProgress::Done;
            }
            Ok(())
        }
        .await;
        if let Err(error) = cleanup {
            if matches!(progress, DeleteProgress::Stop { .. }) {
                if let Some(handle) = handle {
                    self.sandboxes.write().await.insert(sandbox_id, handle);
                }
            }
            warn!(?error, "sandbox deletion needs a cleanup retry");
            return Err(OrchestratorError::SandboxOperationFailed {
                sandbox_id,
                operation: SandboxOperation::Stop,
                source: error,
            });
        }
        if let Some(error) = capture_error.filter(|_| !optional_cache) {
            return Err(OrchestratorError::SandboxOperationFailed {
                sandbox_id,
                operation: SandboxOperation::Stop,
                source: error.into(),
            });
        }
        Ok(())
    }

    async fn remove_deleted_sandbox(&self, sandbox_id: SandboxId) -> Result<()> {
        let metadata = self.store.remove(&sandbox_id).await?;
        if let Some(metadata) = metadata {
            record_lifecycle_attrs(&metadata);
            self.publish_sandbox_event(
                SandboxLifecycleEventType::Delete,
                metadata.id,
                metadata.resources,
            );
        }
        if let Err(err) = self
            .persister
            .delete_record_and_artifacts(&sandbox_id)
            .await
        {
            warn!(error = ?err, "failed to delete persisted sandbox state");
        }
        self.release_managed_drives(sandbox_id).await;
        self.release_image_refs(RuntimeImageOwner::PausedSandbox(sandbox_id))
            .await;
        self.deletions.lock().await.remove(&sandbox_id);
        info!("sandbox deleted");

        Ok(())
    }

    /// Stops every known sandbox and tears down in-memory runtime state.
    ///
    /// This is single-flight: the first caller performs cleanup and subsequent
    /// callers wait for the same outcome rather than starting duplicate work.
    ///
    /// Cleanup itself is still best-effort: the executor keeps attempting
    /// remaining sandboxes even if individual deletions fail, then returns an
    /// error if any sandbox could not be cleaned up after several passes.
    #[tracing::instrument(skip(self))]
    pub async fn shutdown(self: &Arc<Self>) -> Result<()> {
        let was_already_shutting_down = self.is_shutting_down.swap(true, Ordering::AcqRel);
        let _ = self.shutdown_tx.send_replace(true);

        if !was_already_shutting_down {
            info!("orchestrator shutdown requested; stopping all sandboxes");
        }

        let this = Arc::clone(self);
        let outcome = self
            .shutdown_outcome
            .get_or_init(|| async move {
                ShutdownOutcome::from_result(this.run_shutdown_cleanup().await)
            })
            .await;

        outcome.as_result()
    }

    /// Pauses a running sandbox by taking a snapshot and stopping its VM.
    ///
    /// If another `pause_sandbox` call is already in progress for the same
    /// sandbox (`Pausing` state), this call waits for it to complete and then
    /// returns the outcome rather than duplicating the work.
    pub async fn pause_sandbox(self: &Arc<Self>, sandbox_id: SandboxId) -> Result<()> {
        let this = Arc::clone(self);
        self.run_cancellation_safe("pause", sandbox_id, async move {
            // Keep the owner registered from Pausing through paused-state
            // persistence (or terminal rollback). Reconcile must not see the
            // detached handle before the Paused record exists.
            let _drive_owner_guard = this.drive_owner_reconcile.read().await;
            this.pause_sandbox_inner(sandbox_id).await
        })
        .await
    }

    #[tracing::instrument(
        name = "pause_sandbox",
        skip(self),
        fields(sandbox_id = %sandbox_id, preloop_attrs = tracing::field::Empty)
    )]
    async fn pause_sandbox_inner(self: &Arc<Self>, sandbox_id: SandboxId) -> Result<()> {
        info!("pausing sandbox");
        match self
            .store
            .update_state_if_state(&sandbox_id, SandboxState::Pausing, &[SandboxState::Running])
            .await
        {
            Ok(_) => {}
            Err(StoreError::StateConflict { actual_state, .. }) => {
                return match actual_state {
                    // Another task is already performing the pause.  Wait for
                    // it to finish and then report the final outcome.
                    SandboxState::Pausing => self.join_concurrent_pause(sandbox_id).await,
                    SandboxState::Paused => Ok(()),
                    SandboxState::Killing => {
                        info!("sandbox is being deleted while pausing");
                        Err(OrchestratorError::SandboxNotFound(sandbox_id))
                    }
                    _ => {
                        info!(state = ?actual_state, "cannot pause sandbox in current state");
                        Err(OrchestratorError::InvalidSandboxState {
                            sandbox_id,
                            state: actual_state,
                        })
                    }
                };
            }
            Err(err) => return Err(OrchestratorError::from(err)),
        }

        self.pause_sandbox_impl(sandbox_id).await
    }

    /// Host-measured resource usage of a running sandbox.
    ///
    /// The backend takes a fresh sample before answering, so two calls
    /// bracket a billing period exactly. A sandbox that is not running has no
    /// live VMM process to measure: a caller collects the final reading while
    /// the sandbox is still running (and therefore before pausing or deleting
    /// it), which is what the `usage` field on the pause/destroy work item is
    /// for.
    pub async fn sandbox_usage(&self, sandbox_id: SandboxId) -> Result<SandboxUsage> {
        // Fast path: a live meter is read through its own lock from the
        // registry, never through the sandbox lock. A pause/snapshot/fork
        // holds that lock for seconds and must not stall a billing read.
        if let Some(source) = usage_source(sandbox_id) {
            if let Some(usage) = source.snapshot() {
                return Ok(usage);
            }
        }
        let handle = self.sandboxes.read().await.get(&sandbox_id).cloned();
        let Some(handle) = handle else {
            let state = self.store.get(&sandbox_id).await?.map(|m| m.state);
            return Err(match state {
                Some(state) => OrchestratorError::InvalidSandboxState { sandbox_id, state },
                None => OrchestratorError::SandboxNotFound(sandbox_id),
            });
        };
        let sandbox = handle.lock().await;
        sandbox
            .usage_snapshot()
            .ok_or_else(|| OrchestratorError::SandboxOperationFailed {
                sandbox_id,
                operation: SandboxOperation::ReadUsage,
                source: anyhow::anyhow!("sandbox has no usage meter"),
            })
    }

    /// One batch-route reading. Unlike [`Self::sandbox_usage`] this never
    /// waits for a sandbox lock: the batch serves every tenant on the node,
    /// and one sandbox busy pausing or snapshotting must not delay the rest.
    /// Any id without a live meter is reported as missing with a reason.
    pub(crate) async fn sandbox_usage_for_batch(
        &self,
        sandbox_id: SandboxId,
    ) -> std::result::Result<SandboxUsage, UsageReadFailure> {
        if let Some(source) = usage_source(sandbox_id) {
            if let Some(usage) = source.snapshot() {
                return Ok(usage);
            }
        }
        let state = match self.store.get(&sandbox_id).await {
            Ok(Some(metadata)) => metadata.state,
            Ok(None) => return Err(UsageReadFailure::NotFound),
            Err(error) => {
                warn!(%sandbox_id, %error, "failed to read sandbox state while collecting usage");
                return Err(UsageReadFailure::Error);
            }
        };
        if state != SandboxState::Running {
            return Err(UsageReadFailure::NotRunning(state));
        }
        Err(UsageReadFailure::Unmetered)
    }

    /// Live VMM-process memory for the sandbox-detail route, or `None` when
    /// the sandbox has no measurable host process (paused, stopped, or a
    /// backend without one).
    ///
    /// Two deterministic mappings, preferred in order: the usage meter this
    /// sandbox itself registered (fresh sample, pid pinned by `/proc` start
    /// time) and, when no meter is attached, the backend's own VMM reading —
    /// the Firecracker child pid, positively identified through the
    /// `--api-sock` path in `/proc/<pid>/cmdline`. Nothing here scans the
    /// process table, so two sandboxes can never attribute each other's
    /// memory.
    pub async fn sandbox_vmm_memory(&self, sandbox_id: SandboxId) -> Option<SandboxVmmMemory> {
        if let Some(source) = usage_source(sandbox_id) {
            if let Some(reading) = source.vmm_memory() {
                return Some(reading);
            }
        }
        let handle = self.sandboxes.read().await.get(&sandbox_id).cloned()?;
        let sandbox = handle.lock().await;
        sandbox.vmm_memory_stats()
    }

    async fn pause_sandbox_impl(self: &Arc<Self>, sandbox_id: SandboxId) -> Result<()> {
        // Pin paused runtime artifacts before detaching from the running set.
        let runtime_artifacts = {
            let handle = self.sandboxes.read().await.get(&sandbox_id).cloned();
            match handle {
                Some(handle) => {
                    let sandbox = handle.lock().await;
                    sandbox.runtime_info().runtime_artifacts
                }
                None => RuntimeArtifactSet::empty(),
            }
        };
        if let Err(error) = self
            .protect_image_refs(
                RuntimeImageOwner::PausedSandbox(sandbox_id),
                runtime_artifacts,
                "paused sandbox",
            )
            .await
        {
            warn!(error = %error, "failed to protect paused runtime artifacts; keeping sandbox Running");
            let _ = self
                .store
                .update_state_if_state(&sandbox_id, SandboxState::Running, &[SandboxState::Pausing])
                .await;
            return Err(error);
        }

        // Allocate persistence space while the running handle and route are
        // still attached. Allocation does not mutate the backend, so failure
        // only needs to restore metadata and release the temporary image refs.
        let artifact_root = match self.persister.allocate_artifact_root(&sandbox_id).await {
            Ok(artifact_root) => artifact_root,
            Err(err) => {
                warn!(error = ?err, "failed to allocate paused sandbox artifact root");
                self.release_image_refs(RuntimeImageOwner::PausedSandbox(sandbox_id))
                    .await;
                let _ = self
                    .store
                    .update_state_if_state(
                        &sandbox_id,
                        SandboxState::Running,
                        &[SandboxState::Pausing],
                    )
                    .await;
                return Err(OrchestratorError::from(err));
            }
        };

        let (handle, removed_proxy_route) = self.detach_sandbox_handle_and_route(&sandbox_id).await;

        let Some(handle) = handle else {
            warn!("sandbox handle not found while pausing, removing from store");
            self.release_image_refs(RuntimeImageOwner::PausedSandbox(sandbox_id))
                .await;
            if let Some(metadata) = self.store.get(&sandbox_id).await? {
                self.finalize_terminal_volumes(&metadata).await;
            }
            self.release_managed_drives(sandbox_id).await;
            self.store.remove(&sandbox_id).await?;
            return Err(OrchestratorError::SandboxNotFound(sandbox_id));
        };

        // Pause the sandbox and capture the paused state for resuming later.
        let paused_state_result = {
            let mut sandbox = handle.lock().await;
            sandbox.pause(artifact_root.as_deref()).await
        };

        // If pausing failed, attempt to put the sandbox back and return an error.
        let paused_state = match paused_state_result {
            Ok(s) => s,
            Err(err) => {
                warn!(error = ?err, "failed to pause sandbox");
                if err.is_terminal() {
                    // The handle was already detached from `self.sandboxes`
                    // before `pause()`. Do not reinsert it here: the live
                    // runtime may have been mutated and is no longer safe to
                    // keep serving as a running sandbox.
                    let stop_result = {
                        let mut sandbox = handle.lock().await;
                        sandbox.stop().await
                    };
                    if let Err(stop_err) = stop_result {
                        warn!(error = ?stop_err, "failed to stop sandbox after terminal pause failure");
                    }
                    if let Some(metadata) = self.store.get(&sandbox_id).await? {
                        self.finalize_terminal_volumes(&metadata).await;
                    }
                    self.release_managed_drives(sandbox_id).await;
                    self.store.remove(&sandbox_id).await?;
                } else {
                    self.sandboxes
                        .write()
                        .await
                        .insert(sandbox_id, Arc::clone(&handle));
                    self.restore_proxy_route(sandbox_id, removed_proxy_route, Some(&handle))
                        .await;
                    let _ = self
                        .store
                        .update_state_if_state(
                            &sandbox_id,
                            SandboxState::Running,
                            &[SandboxState::Pausing],
                        )
                        .await;
                }
                self.release_image_refs(RuntimeImageOwner::PausedSandbox(sandbox_id))
                    .await;
                return Err(OrchestratorError::SandboxOperationFailed {
                    sandbox_id,
                    operation: SandboxOperation::Pause,
                    source: err.into(),
                });
            }
        };

        let persisted_metadata = {
            let mut metadata = self
                .store
                .get(&sandbox_id)
                .await?
                .ok_or(OrchestratorError::SandboxNotFound(sandbox_id))?;
            metadata.state = SandboxState::Paused;
            metadata.paused_state = Some(paused_state.clone());
            metadata
        };
        record_lifecycle_attrs(&persisted_metadata);
        if let Err(err) = self
            .persister
            .persist_paused(
                &persisted_metadata,
                artifact_root.as_deref(),
                paused_state.as_ref(),
            )
            .await
        {
            warn!(error = ?err, "failed to persist paused sandbox state");
            let resume_result = {
                let mut sandbox = handle.lock().await;
                sandbox.resume().await
            };
            if let Err(resume_err) = resume_result {
                warn!(error = ?resume_err, "failed to resume sandbox after pause failure");
                let stop_result = {
                    let mut sandbox = handle.lock().await;
                    sandbox.stop().await
                };
                if let Err(stop_err) = stop_result {
                    warn!(error = ?stop_err, "failed to stop sandbox after pause failure");
                }
                if let Ok(Some(metadata)) = self.store.get(&sandbox_id).await {
                    self.finalize_terminal_volumes(&metadata).await;
                }
                self.release_managed_drives(sandbox_id).await;
                if let Err(error) = self.store.remove(&sandbox_id).await {
                    warn!(error = ?error, "failed to remove sandbox after pause failure");
                }
            } else {
                self.sandboxes
                    .write()
                    .await
                    .insert(sandbox_id, Arc::clone(&handle));
                self.restore_proxy_route(sandbox_id, removed_proxy_route, Some(&handle))
                    .await;
                let _ = self
                    .store
                    .update_state_if_state(
                        &sandbox_id,
                        SandboxState::Running,
                        &[SandboxState::Pausing],
                    )
                    .await;
            }
            self.release_image_refs(RuntimeImageOwner::PausedSandbox(sandbox_id))
                .await;
            return Err(OrchestratorError::InternalError(format!(
                "failed to persist paused sandbox state: {err:#}"
            )));
        }
        let resources = persisted_metadata.resources;
        self.store.update(persisted_metadata.clone()).await?;

        // Stop the sandbox to free up resources.
        let stop_result = {
            let mut sandbox = handle.lock().await;
            sandbox.stop().await
        };
        if let Err(err) = stop_result {
            warn!(error = ?err, "failed to stop sandbox after pausing");
        }
        self.publish_sandbox_event(SandboxLifecycleEventType::Pause, sandbox_id, resources);
        info!("sandbox paused");

        Ok(())
    }

    /// Resumes a paused sandbox from its snapshot.
    ///
    /// If another `resume_sandbox` call is already in progress (`Resuming`
    /// state), this call waits for the ongoing resume to finish and then
    /// returns the actual outcome (either `Running` or an error) rather than
    /// duplicating the work. On success the sandbox is ready for use when this
    /// method returns.
    pub async fn resume_sandbox(
        self: &Arc<Self>,
        sandbox_id: SandboxId,
        timeout: NewTimeout,
    ) -> Result<SandboxMetadata> {
        self.resume_sandbox_with_volumes_and_metadata(sandbox_id, timeout, None, None)
            .await
    }

    /// Resumes a paused sandbox, attaching volume mounts for this launch.
    ///
    /// `volumes` must be prepared by the caller: the drives are resolved and
    /// reserved before this call and are released by the caller when this
    /// method fails. A request whose mounts already match the sandbox's
    /// recorded mounts only needs the mount map (a paused sandbox with volumes
    /// rebinds the drives captured in its snapshot).
    pub async fn resume_sandbox_with_volumes(
        self: &Arc<Self>,
        sandbox_id: SandboxId,
        timeout: NewTimeout,
        volumes: Option<ResumeVolumeMounts>,
    ) -> Result<SandboxMetadata> {
        self.resume_sandbox_with_volumes_and_metadata(sandbox_id, timeout, volumes, None)
            .await
    }

    /// Resumes a paused sandbox with a replacement set of attribution labels.
    ///
    /// `metadata` is the claim's complete set of reserved `preloop.attr.*`
    /// labels: the stored keys under that prefix are replaced wholesale, while
    /// stored keys outside it keep their values. Any requested key outside the
    /// prefix is rejected. The labels are written in the resume's own record
    /// write, so a warm claim costs one durable update instead of a resume
    /// followed by a `PATCH /sandboxes/{id}/metadata`. `None` resumes with the
    /// sandbox's stored metadata unchanged.
    pub async fn resume_sandbox_with_volumes_and_metadata(
        self: &Arc<Self>,
        sandbox_id: SandboxId,
        timeout: NewTimeout,
        volumes: Option<ResumeVolumeMounts>,
        metadata: Option<HashMap<String, String>>,
    ) -> Result<SandboxMetadata> {
        let this = Arc::clone(self);
        self.run_cancellation_safe("resume", sandbox_id, async move {
            this.resume_sandbox_inner(sandbox_id, timeout, volumes, metadata)
                .await
        })
        .await
    }

    #[tracing::instrument(
        name = "resume_sandbox",
        skip(self, volumes, requested_metadata),
        fields(
            sandbox_id = %sandbox_id,
            timeout = ?timeout,
            preloop_attrs = tracing::field::Empty
        )
    )]
    async fn resume_sandbox_inner(
        self: Arc<Self>,
        sandbox_id: SandboxId,
        timeout: NewTimeout,
        volumes: Option<ResumeVolumeMounts>,
        requested_metadata: Option<HashMap<String, String>>,
    ) -> Result<SandboxMetadata> {
        let resume_started = std::time::Instant::now();
        self.ensure_accepting_lifecycle_operations()?;

        info!("resuming sandbox");
        let mut metadata = self
            .store
            .get(&sandbox_id)
            .await?
            .ok_or(OrchestratorError::SandboxNotFound(sandbox_id))?;
        record_template_id(&metadata.snapshot_id);
        // A request that replaces the attribution labels records the new set
        // after it is applied below; recording the stored labels at entry
        // would leave the previous claim's labels on the exported span.
        if requested_metadata.is_none() {
            record_preloop_attrs(metadata.user_metadata.as_ref());
        }

        // If another resume is in progress, wait for it to complete and
        // re-evaluate the resulting stable state.
        if metadata.state == SandboxState::Resuming {
            metadata = self
                .wait_for_transition(sandbox_id, SandboxState::Resuming)
                .await?;
        }

        match metadata.state {
            SandboxState::Killing => {
                return Err(OrchestratorError::SandboxNotFound(sandbox_id));
            }
            SandboxState::Running => {
                // Already running — apply any replacement labels and update
                // the timeout if requested, then return.
                return self
                    .maybe_update_resumed_running_timeout(
                        sandbox_id,
                        timeout,
                        volumes.as_ref(),
                        requested_metadata.as_ref(),
                    )
                    .await;
            }
            SandboxState::Paused => {}
            state => {
                return Err(OrchestratorError::InvalidSandboxState { sandbox_id, state });
            }
        }

        if let Some(volumes) = volumes.as_ref() {
            self.validate_resume_volume_mounts(&metadata, volumes)?;
        }

        let node_mode = ConfigManager::global_config().virtualization_mode;
        if metadata.virtualization_mode != node_mode {
            return Err(OrchestratorError::VirtualizationModeMismatch {
                resource: format!("paused sandbox {sandbox_id}"),
                resource_mode: metadata.virtualization_mode,
                node_mode,
            });
        }

        // Serialize against `merge_sandbox_metadata`: a paused-sandbox PATCH
        // merges, then persists the whole record under this lock. Holding it
        // across the resuming CAS and `mark_resuming` keeps a PATCH's earlier
        // snapshot from landing after the resuming mark and overwriting the
        // new labels (and the resuming lifecycle) on disk.
        let _metadata_merge = self.metadata_merge.lock().await;

        // Apply the request's attribution labels and the resuming mark in one
        // store update, so the in-memory metadata and the durable record agree
        // on the labels of the claim that is resuming the sandbox.
        let mut rejected = None;
        let resume_update = self
            .store
            .update_if_state(&sandbox_id, &[SandboxState::Paused], |stored| {
                if let Some(requested) = requested_metadata.as_ref() {
                    match replaced_attribution_metadata(
                        sandbox_id,
                        stored.user_metadata.as_ref(),
                        requested,
                    ) {
                        Ok(replaced) => stored.user_metadata = Some(replaced),
                        Err(error) => {
                            rejected = Some(error);
                            return;
                        }
                    }
                }
                stored.state = SandboxState::Resuming;
            })
            .await;

        let (resume_labels, previous_labels) = match resume_update {
            Ok(update) => {
                if let Some(error) = rejected {
                    return Err(error);
                }
                (
                    requested_metadata
                        .as_ref()
                        .and(update.current.user_metadata.clone()),
                    update.previous.user_metadata.clone(),
                )
            }
            Err(StoreError::StateConflict { actual_state, .. }) => {
                // The wait paths below run a whole second resume's duration;
                // release the metadata lock so PATCHes are not stalled on it.
                drop(_metadata_merge);
                return match actual_state {
                    SandboxState::Running => {
                        // Another task already completed the resume.
                        self.maybe_update_resumed_running_timeout(
                            sandbox_id,
                            timeout,
                            volumes.as_ref(),
                            requested_metadata.as_ref(),
                        )
                        .await
                    }
                    SandboxState::Resuming => {
                        // A second concurrent resume snuck in between our state
                        // read and CAS.  Wait for it and return the outcome.
                        self.join_concurrent_resume(
                            sandbox_id,
                            timeout,
                            volumes.as_ref(),
                            requested_metadata.as_ref(),
                        )
                        .await
                    }
                    SandboxState::Killing => {
                        info!("sandbox is being deleted while resuming");
                        Err(OrchestratorError::SandboxNotFound(sandbox_id))
                    }
                    _ => {
                        info!(state = ?actual_state, "cannot resume sandbox in current state");
                        Err(OrchestratorError::InvalidSandboxState {
                            sandbox_id,
                            state: actual_state,
                        })
                    }
                };
            }
            Err(err) => {
                drop(_metadata_merge);
                return Err(OrchestratorError::from(err));
            }
        };

        if let Err(err) = self
            .persister
            .mark_resuming(&sandbox_id, resume_labels.as_ref())
            .await
        {
            warn!(error = ?err, "failed to mark persisted sandbox record as resuming");
            let _ = self
                .store
                .update_if_state(&sandbox_id, &[SandboxState::Resuming], |stored| {
                    stored.state = SandboxState::Paused;
                    stored.user_metadata = previous_labels.clone();
                })
                .await;
            return Err(OrchestratorError::InternalError(format!(
                "failed to mark persisted sandbox record as resuming: {err:#}"
            )));
        }

        // The durable record now agrees with the store; PATCHes may proceed
        // while the launch runs.
        drop(_metadata_merge);

        if let Some(labels) = resume_labels.as_ref() {
            record_resumed_attrs(sandbox_id, labels);
        }

        let paused_state = metadata.paused_state.as_ref().ok_or_else(|| {
            warn!("missing paused state while resuming");
            OrchestratorError::InternalError("missing paused state".to_string())
        })?;

        let resumed = self
            .launch_sandbox(LaunchPlan::for_resume(
                sandbox_id,
                Arc::clone(paused_state),
                timeout,
                metadata.resources,
                metadata
                    .secure
                    .then(|| self.access_tokens.generate(metadata.id)),
                volumes,
            ))
            .await;
        let total_resume_ms = resume_started.elapsed().as_millis() as u64;
        match resumed.as_ref() {
            Ok(metadata) => {
                info!(
                    sandbox_id = %sandbox_id,
                    total_resume_ms,
                    volume_mount_count = metadata.volume_mounts.len(),
                    "sandbox resumed"
                );
                self.release_image_refs(RuntimeImageOwner::PausedSandbox(sandbox_id))
                    .await;
                self.publish_sandbox_event(
                    SandboxLifecycleEventType::Resume,
                    metadata.id,
                    metadata.resources,
                );
            }
            Err(error) => {
                warn!(
                    sandbox_id = %sandbox_id,
                    total_resume_ms,
                    error = %error,
                    "sandbox resume failed"
                );
            }
        }
        resumed
    }

    /// Rejects resume volume mounts that cannot be attached to this paused sandbox.
    fn validate_resume_volume_mounts(
        &self,
        metadata: &SandboxMetadata,
        volumes: &ResumeVolumeMounts,
    ) -> Result<()> {
        let sandbox_id = metadata.id;
        if volumes.mounts.is_empty() {
            return Err(OrchestratorError::InvalidVolumeMounts {
                sandbox_id,
                reason: "volumeMounts must not be empty when present".to_string(),
            });
        }
        let paused_state = metadata
            .paused_state
            .as_ref()
            .ok_or_else(|| OrchestratorError::InternalError("missing paused state".to_string()))?;
        if metadata.volume_mounts == volumes.mounts {
            // Mounts were already attached when the sandbox paused; the drives
            // in the paused state are reused, so no new drives may be supplied.
            if !volumes.drives.is_empty() {
                return Err(OrchestratorError::InvalidVolumeMounts {
                    sandbox_id,
                    reason:
                        "volume drives must not be supplied for mounts already captured in the paused state"
                            .to_string(),
                });
            }
            return Ok(());
        }
        if !metadata.volume_mounts.is_empty() {
            return Err(OrchestratorError::VolumeMountConflict {
                sandbox_id,
                reason: format!(
                    "sandbox is paused with volume mounts {:?} that must be repeated exactly or omitted",
                    metadata.volume_mounts
                ),
            });
        }
        if volumes.drives.len() != volumes.mounts.len() {
            return Err(OrchestratorError::InvalidVolumeMounts {
                sandbox_id,
                reason: format!(
                    "received {} prepared drives for {} volume mounts",
                    volumes.drives.len(),
                    volumes.mounts.len()
                ),
            });
        }
        let available = paused_state.available_volume_drive_slots();
        if volumes.drives.len() > available {
            return Err(OrchestratorError::InvalidVolumeMounts {
                sandbox_id,
                reason: format!(
                    "paused sandbox has {available} reserved volume drive slots but {} volumes were requested",
                    volumes.drives.len()
                ),
            });
        }
        Ok(())
    }

    /// Confirms requested mounts match the running sandbox exactly, applies
    /// any replacement attribution labels, then applies the timeout.
    async fn maybe_update_resumed_running_timeout(
        &self,
        sandbox_id: SandboxId,
        timeout: NewTimeout,
        volumes: Option<&ResumeVolumeMounts>,
        metadata: Option<&HashMap<String, String>>,
    ) -> Result<SandboxMetadata> {
        if let Some(volumes) = volumes {
            let metadata = self
                .store
                .get(&sandbox_id)
                .await?
                .ok_or(OrchestratorError::SandboxNotFound(sandbox_id))?;
            if metadata.volume_mounts != volumes.mounts {
                return Err(OrchestratorError::VolumeMountConflict {
                    sandbox_id,
                    reason: format!(
                        "sandbox is already running with volume mounts {:?} that do not match the request",
                        metadata.volume_mounts
                    ),
                });
            }
        }
        let Some(requested) = metadata else {
            return self.maybe_update_running_timeout(sandbox_id, timeout).await;
        };
        // The sandbox is already running, so the replacement labels live in
        // the in-memory metadata until its next pause persists them, exactly
        // like a PATCH on a running sandbox.
        let mut rejected = None;
        let update = self
            .store
            .update_if_state(&sandbox_id, &[SandboxState::Running], |stored| {
                match replaced_attribution_metadata(
                    sandbox_id,
                    stored.user_metadata.as_ref(),
                    requested,
                ) {
                    Ok(replaced) => stored.user_metadata = Some(replaced),
                    Err(error) => {
                        rejected = Some(error);
                        return;
                    }
                }
                stored.update_timeout(timeout);
            })
            .await
            .map_err(|err| match err {
                StoreError::StateConflict { actual_state, .. } => {
                    info!(state = ?actual_state, "cannot update timeout for sandbox in current state");
                    OrchestratorError::InvalidSandboxState {
                        sandbox_id,
                        state: actual_state,
                    }
                }
                other => OrchestratorError::from(other),
            })?;
        if let Some(error) = rejected {
            return Err(error);
        }
        record_resumed_attrs(sandbox_id, requested);
        Ok(update.current)
    }

    /// Captures a snapshot of a running sandbox.
    pub async fn capture_snapshot(
        self: &Arc<Self>,
        sandbox_id: SandboxId,
    ) -> Result<SnapshotCaptureResult> {
        let this = Arc::clone(self);
        self.run_cancellation_safe("snapshot", sandbox_id, async move {
            let _drive_owner_guard = this.drive_owner_reconcile.read().await;
            Arc::clone(&this).capture_snapshot_inner(sandbox_id).await
        })
        .await
    }

    async fn begin_snapshot_operation(&self, sandbox_id: SandboxId) -> Result<SandboxHandle> {
        self.ensure_accepting_lifecycle_operations()?;
        self.store
            .update_state_if_state(
                &sandbox_id,
                SandboxState::Snapshotting,
                &[SandboxState::Running],
            )
            .await
            .map_err(|error| match error {
                StoreError::StateConflict {
                    actual_state: SandboxState::Killing,
                    ..
                } => OrchestratorError::SandboxNotFound(sandbox_id),
                StoreError::StateConflict { actual_state, .. } => {
                    OrchestratorError::InvalidSandboxState {
                        sandbox_id,
                        state: actual_state,
                    }
                }
                error => OrchestratorError::from(error),
            })?;

        if let Some(handle) = self.sandboxes.read().await.get(&sandbox_id).cloned() {
            return Ok(handle);
        }
        warn!("sandbox handle not found while snapshotting, removing from store");
        self.detach_sandbox_handle_and_route(&sandbox_id).await;
        if let Some(metadata) = self.store.get(&sandbox_id).await? {
            self.finalize_terminal_volumes(&metadata).await;
        }
        self.release_managed_drives(sandbox_id).await;
        self.store.remove(&sandbox_id).await?;
        Err(OrchestratorError::SandboxNotFound(sandbox_id))
    }

    async fn fail_snapshot_operation<T>(
        &self,
        sandbox_id: SandboxId,
        handle: &SandboxHandle,
        error: SandboxCaptureError,
        operation: SandboxOperation,
    ) -> Result<T> {
        warn!(?error, ?operation, "sandbox snapshot operation failed");
        if error.is_terminal() {
            self.detach_sandbox_handle_and_route(&sandbox_id).await;
            if let Err(stop_error) = handle.lock().await.stop().await {
                warn!(
                    ?stop_error,
                    ?operation,
                    "failed to stop sandbox after terminal snapshot failure"
                );
            }
            if let Some(metadata) = self.store.get(&sandbox_id).await? {
                self.finalize_terminal_volumes(&metadata).await;
            }
            self.release_managed_drives(sandbox_id).await;
            self.store.remove(&sandbox_id).await?;
        } else {
            let _ = self
                .store
                .update_state_if_state(
                    &sandbox_id,
                    SandboxState::Running,
                    &[SandboxState::Snapshotting],
                )
                .await;
        }
        Err(OrchestratorError::SandboxOperationFailed {
            sandbox_id,
            operation,
            source: error.into(),
        })
    }

    async fn finish_snapshot_operation(&self, sandbox_id: SandboxId) -> Result<()> {
        self.store
            .update_state_if_state(
                &sandbox_id,
                SandboxState::Running,
                &[SandboxState::Snapshotting],
            )
            .await?;
        Ok(())
    }

    /// Seals writable persistent-volume uppers without capturing the VM's
    /// rootfs, memory, or device state so callers can clone them locally.
    pub async fn snapshot_volume_mounts(self: &Arc<Self>, sandbox_id: SandboxId) -> Result<()> {
        let this = Arc::clone(self);
        self.run_cancellation_safe("snapshot_volumes", sandbox_id, async move {
            let _drive_owner_guard = this.drive_owner_reconcile.read().await;
            Arc::clone(&this)
                .snapshot_volume_mounts_inner(sandbox_id)
                .await
        })
        .await
    }

    #[tracing::instrument(
        name = "snapshot_volume_mounts",
        skip(self),
        fields(sandbox_id = %sandbox_id)
    )]
    async fn snapshot_volume_mounts_inner(self: Arc<Self>, sandbox_id: SandboxId) -> Result<()> {
        let handle = self.begin_snapshot_operation(sandbox_id).await?;
        if let Err(error) = {
            let mut sandbox = handle.lock().await;
            sandbox.snapshot_volumes().await
        } {
            return self
                .fail_snapshot_operation(
                    sandbox_id,
                    &handle,
                    error,
                    SandboxOperation::SnapshotVolumes,
                )
                .await;
        }
        self.finish_snapshot_operation(sandbox_id).await
    }

    #[tracing::instrument(
        name = "capture_snapshot",
        skip(self),
        fields(sandbox_id = %sandbox_id, preloop_attrs = tracing::field::Empty)
    )]
    async fn capture_snapshot_inner(
        self: Arc<Self>,
        sandbox_id: SandboxId,
    ) -> Result<SnapshotCaptureResult> {
        info!("capturing sandbox snapshot");
        let handle = self.begin_snapshot_operation(sandbox_id).await?;
        let (result, probed_runtime_versions) = {
            let mut sandbox = handle.lock().await;
            // Probe while the guest is still running. `snapshot` pauses the
            // VM, and a resume never probes, so this is the only point where
            // the recorded kernel and tools-drive state can be observed.
            let probed_runtime_versions = sandbox.probe_capture_runtime_versions().await;
            let result = sandbox.snapshot().await;
            (result, probed_runtime_versions)
        };
        let captured_snapshot = match result {
            Ok(captured_snapshot) => captured_snapshot,
            Err(error) => {
                // A failed capture can leave the endpoint unchanged or shut
                // down; publish whatever target the sandbox now has so the
                // cached route never points at a dead broker.
                self.refresh_proxy_route(sandbox_id, &handle).await;
                return self
                    .fail_snapshot_operation(sandbox_id, &handle, error, SandboxOperation::Snapshot)
                    .await;
            }
        };

        // Capture replaces the sandbox's vsock endpoint. Republish the runtime
        // route so proxy traffic does not keep dialing the shut-down endpoint.
        self.refresh_proxy_route(sandbox_id, &handle).await;

        self.finish_snapshot_operation(sandbox_id).await?;
        let mut metadata = match self.store.get(&sandbox_id).await? {
            Some(metadata) => metadata,
            None => {
                warn!("sandbox disappeared after snapshotting");
                return Err(OrchestratorError::SandboxNotFound(sandbox_id));
            }
        };
        if let Some(runtime_versions) = probed_runtime_versions {
            debug!(
                kernel_version = %runtime_versions.kernel_version,
                vsock_relay = runtime_versions.vsock_relay,
                "recording capture-time runtime versions"
            );
            metadata.runtime_versions = runtime_versions;
        }
        record_lifecycle_attrs(&metadata);

        info!("snapshot captured");
        Ok(SnapshotCaptureResult {
            metadata,
            captured_snapshot,
        })
    }

    pub async fn replace_sandbox_network_policy(
        self: &Arc<Self>,
        sandbox_id: SandboxId,
        network_policy: SandboxNetworkPolicy,
    ) -> Result<()> {
        let this = Arc::clone(self);
        self.run_cancellation_safe("update_network", sandbox_id, async move {
            this.replace_sandbox_network_policy_inner(sandbox_id, network_policy)
                .await
        })
        .await
    }

    #[tracing::instrument(
        name = "replace_sandbox_network_policy",
        skip(self, network_policy),
        fields(sandbox_id = %sandbox_id))
    ]
    async fn replace_sandbox_network_policy_inner(
        &self,
        sandbox_id: SandboxId,
        mut network_policy: SandboxNetworkPolicy,
    ) -> Result<()> {
        let metadata = self
            .store
            .get(&sandbox_id)
            .await?
            .ok_or(OrchestratorError::SandboxNotFound(sandbox_id))?;
        if metadata.state != SandboxState::Running {
            return Err(OrchestratorError::InvalidSandboxState {
                sandbox_id,
                state: metadata.state,
            });
        }
        network_policy.allow_public_traffic = metadata.network_policy.allow_public_traffic;

        let sandbox = {
            let sandboxes = self.sandboxes.read().await;
            sandboxes.get(&sandbox_id).cloned()
        }
        .ok_or_else(|| OrchestratorError::SandboxOperationConflict {
            sandbox_id,
            operation: SandboxOperation::UpdateNetwork,
            detail: "sandbox is busy with another operation".to_string(),
        })?;

        let runtime_policy = network_policy.runtime_policy();

        let update_result = {
            let mut sandbox = sandbox.lock().await;
            sandbox.update_network_policy(runtime_policy).await
        };
        update_result.map_err(|source| OrchestratorError::SandboxOperationFailed {
            sandbox_id,
            operation: SandboxOperation::UpdateNetwork,
            source,
        })?;

        self.store
            .update_if_state(&sandbox_id, &[SandboxState::Running], |metadata| {
                metadata.network_policy = network_policy;
            })
            .await?;

        Ok(())
    }

    /// Merge user metadata into a sandbox. The keys in `remove` are deleted
    /// first, then the keys in `metadata` are set or overwritten, so a key in
    /// both ends up set. Keys in neither keep their values, so repeating the
    /// same request leaves the sandbox unchanged. The in-memory store is updated
    /// first so listings reflect the change immediately. A sandbox with a persisted
    /// record (that is, a paused one) then has that record rewritten with the
    /// persister's configured durability; if the write fails the in-memory
    /// change is rolled back, so a caller that sees an error never observes the
    /// update.
    ///
    /// Sandboxes in a transitional state are rejected with a conflict instead
    /// of being merged: pause, snapshot, fork, resume and delete all rewrite or
    /// remove the same record, and an update racing them would be lost.
    ///
    /// The merged map must hold at most the entry limit; the one exception is a
    /// request that only removes keys, which may shrink an over-limit map while
    /// the result is still over it, so a map that predates the limit can be
    /// repaired in batches.
    pub async fn merge_sandbox_metadata(
        &self,
        sandbox_id: SandboxId,
        metadata: &HashMap<String, String>,
        remove: &[String],
    ) -> Result<SandboxMetadata> {
        validate_remove_keys(remove)
            .map_err(|reason| OrchestratorError::InvalidMetadata { sandbox_id, reason })?;
        let _merge = self.metadata_merge.lock().await;
        // A request that only removes keys adds nothing to the map, so it may
        // leave a map that predates the entry limit still over the limit as
        // long as it shrinks it: batch removals can then repair the map instead
        // of failing on the unchanged validity of the result.
        let removal_only = metadata.is_empty() && !remove.is_empty();
        // `update_if_state` cannot fail the closure, so a rejected merge leaves
        // the stored metadata untouched and records why.
        let mut rejected = None;
        let update = self
            .store
            .update_if_state(&sandbox_id, METADATA_UPDATABLE_STATES, |stored| {
                let mut merged = stored.user_metadata.clone().unwrap_or_default();
                let previous_len = merged.len();
                for key in remove {
                    merged.remove(key);
                }
                merged.extend(
                    metadata
                        .iter()
                        .map(|(key, value)| (key.clone(), value.clone())),
                );
                match validate_user_metadata(&merged) {
                    Ok(()) => stored.user_metadata = Some(merged),
                    Err(_) if removal_only && merged.len() < previous_len => {
                        stored.user_metadata = Some(merged)
                    }
                    Err(reason) => rejected = Some(reason),
                }
            })
            .await
            .map_err(|error| metadata_store_error(sandbox_id, error))?;

        if let Some(reason) = rejected {
            return Err(OrchestratorError::InvalidMetadata { sandbox_id, reason });
        }

        if let Err(source) = self.persister.update_metadata(&update.current).await {
            self.rollback_metadata_merge(&sandbox_id, &update).await;
            return Err(OrchestratorError::SandboxOperationFailed {
                sandbox_id,
                operation: SandboxOperation::UpdateMetadata,
                source: source.into(),
            });
        }

        Ok(update.current)
    }

    /// Reverts an in-memory metadata merge whose persisted write failed.
    ///
    /// Only `user_metadata` is restored, and only when it still holds what this
    /// call wrote: a concurrent request may have merged further keys, and the
    /// sandbox may have left the updatable states. Both are logged instead of
    /// surfaced because the caller is already receiving the persistence error.
    async fn rollback_metadata_merge(&self, sandbox_id: &SandboxId, update: &MetadataUpdateResult) {
        let previous = update.previous.user_metadata.clone();
        let applied = update.current.user_metadata.clone();
        let rollback = self
            .store
            .update_if_state(sandbox_id, METADATA_UPDATABLE_STATES, |stored| {
                if stored.user_metadata == applied {
                    stored.user_metadata = previous;
                }
            })
            .await;
        if let Err(error) = rollback {
            warn!(
                sandbox_id = %sandbox_id,
                %error,
                "failed to roll back a metadata merge after a persistence failure"
            );
        }
    }

    /// Patch the custom extension params of a running sandbox.
    ///
    /// The patch document is passed through verbatim to the custom
    /// extension's patch-params hook, which returns the updated full params.
    /// On hook failure the sandbox keeps its previous params and the
    /// metadata store is left untouched. Returns the new full params (`None`
    /// means empty params).
    pub async fn patch_sandbox_custom_extension_params(
        self: &Arc<Self>,
        sandbox_id: SandboxId,
        patch: serde_json::Map<String, serde_json::Value>,
    ) -> Result<Option<CustomExtensionParams>> {
        let this = Arc::clone(self);
        self.run_cancellation_safe("patch_custom_extension_params", sandbox_id, async move {
            this.patch_sandbox_custom_extension_params_inner(sandbox_id, patch)
                .await
        })
        .await
    }

    #[tracing::instrument(
        name = "patch_sandbox_custom_extension_params",
        skip(self, patch),
        fields(sandbox_id = %sandbox_id))
    ]
    async fn patch_sandbox_custom_extension_params_inner(
        &self,
        sandbox_id: SandboxId,
        patch: serde_json::Map<String, serde_json::Value>,
    ) -> Result<Option<CustomExtensionParams>> {
        let metadata = self
            .store
            .get(&sandbox_id)
            .await?
            .ok_or(OrchestratorError::SandboxNotFound(sandbox_id))?;
        if metadata.state != SandboxState::Running {
            return Err(OrchestratorError::InvalidSandboxState {
                sandbox_id,
                state: metadata.state,
            });
        }

        let sandbox = {
            let sandboxes = self.sandboxes.read().await;
            sandboxes.get(&sandbox_id).cloned()
        }
        .ok_or_else(|| OrchestratorError::SandboxOperationConflict {
            sandbox_id,
            operation: SandboxOperation::PatchCustomExtensionParams,
            detail: "sandbox is busy with another operation".to_string(),
        })?;

        // Invoke the extension's patch-params hook here (the backend only
        // stores the approved value). The sandbox lock is not held during
        // the hook call so pause/stop are not blocked on extension latency.
        let client = CustomExtensionClient::global().ok_or_else(|| {
            OrchestratorError::SandboxOperationFailed {
                sandbox_id,
                operation: SandboxOperation::PatchCustomExtensionParams,
                source: anyhow::anyhow!(
                    "custom extension is not configured ([custom_extension].url is unset)"
                ),
            }
        })?;
        let new_params = client
            .hook_patch_params(sandbox_id, patch)
            .await
            .map_err(|source| OrchestratorError::SandboxOperationFailed {
                sandbox_id,
                operation: SandboxOperation::PatchCustomExtensionParams,
                source,
            })?;

        {
            let mut sandbox = sandbox.lock().await;
            sandbox.update_custom_extension_params(new_params.clone());
        }

        // NOTE: a concurrent pause may have transitioned the sandbox since the entry check,
        // so this may fail. But it's acceptable since extension state should be transient like network policy
        self.store
            .update_if_state(&sandbox_id, &[SandboxState::Running], |metadata| {
                metadata.custom_extension_params = new_params.clone();
            })
            .await
            .map_err(|err| match err {
                // Lost a race against a concurrent state transition (e.g.
                // pause): report it as a conflict instead of a 500.
                StoreError::StateConflict {
                    sandbox_id,
                    actual_state,
                    ..
                } => OrchestratorError::InvalidSandboxState {
                    sandbox_id,
                    state: actual_state,
                },
                other => OrchestratorError::from(other),
            })?;

        Ok(new_params)
    }

    /// Returns the current orchestrator metrics snapshot.
    ///
    /// Counter fields are read atomically; resource fields are aggregated by
    /// scanning the metadata store, so the returned snapshot is always
    /// consistent with the orchestrator's current set of sandboxes.
    pub async fn metrics_snapshot(&self) -> Result<OrchestratorMetrics> {
        let mut metrics = OrchestratorMetrics::default();
        self.store
            .list_with_callback(|metadata| {
                aggregate_resource_metrics(
                    &mut metrics,
                    SandboxContribution::new(metadata.state, metadata.resources),
                );
            })
            .await?;
        metrics.create_successes = self.counters.create_successes();
        metrics.create_fails = self.counters.create_fails();
        Ok(metrics)
    }

    pub fn subscribe_sandbox_events(&self) -> broadcast::Receiver<SandboxLifecycleEvent> {
        self.sandbox_event_tx.subscribe()
    }

    fn publish_sandbox_event(
        &self,
        event_type: SandboxLifecycleEventType,
        sandbox_id: SandboxId,
        resources: SandboxResources,
    ) {
        let event = SandboxLifecycleEvent {
            event_type,
            sandbox_id,
            resources,
        };
        let _ = self.sandbox_event_tx.send(event);
    }

    /// Waits for `sandbox_id` to leave `transitional_state`, then returns the
    /// resulting metadata. Returns `SandboxNotFound` if the sandbox is removed
    /// while waiting, or `InvalidSandboxState` if the sandbox is still in the
    /// transitional state after the [`WAIT_TRANSITION_TIMEOUT`] elapses.
    async fn wait_for_transition(
        &self,
        sandbox_id: SandboxId,
        transitional_state: SandboxState,
    ) -> Result<SandboxMetadata> {
        let states = [transitional_state];
        let wait = self.store.wait_while_in_states(&sandbox_id, &states);
        match tokio::time::timeout(WAIT_TRANSITION_TIMEOUT, wait).await {
            Ok(Ok(Some(m))) => Ok(m),
            Ok(Ok(None)) => Err(OrchestratorError::SandboxNotFound(sandbox_id)),
            Ok(Err(e)) => Err(OrchestratorError::from(e)),
            Err(_elapsed) => {
                warn!(
                    sandbox_id = %sandbox_id,
                    state = ?transitional_state,
                    "timed out waiting for sandbox to leave transitional state"
                );
                Err(OrchestratorError::InvalidSandboxState {
                    sandbox_id,
                    state: transitional_state,
                })
            }
        }
    }

    /// Applies `timeout` to `metadata` and persists the change if the sandbox
    /// is still `Running`. Returns the updated metadata. If `timeout` is `None`,
    /// the timeout will be cleared, which indicates no expiration.
    async fn maybe_update_running_timeout(
        &self,
        sandbox_id: SandboxId,
        timeout: NewTimeout,
    ) -> Result<SandboxMetadata> {
        let update_result = self
            .store
            .update_if_state(&sandbox_id, &[SandboxState::Running], |metadata| {
                metadata.update_timeout(timeout);
            })
            .await
            .map_err(|err| match err {
                StoreError::StateConflict { actual_state, .. } => {
                    info!(state = ?actual_state, "cannot update timeout for sandbox in current state");
                    OrchestratorError::InvalidSandboxState {
                        sandbox_id,
                        state: actual_state,
                    }
                }
                other => OrchestratorError::from(other),
            })?;
        Ok(update_result.current)
    }

    /// Joins a concurrent pause already in progress for the same sandbox.
    /// Waits for the `Pausing` state to resolve and maps the final state to
    /// the appropriate `Ok(())` / `Err(...)` result.
    async fn join_concurrent_pause(&self, sandbox_id: SandboxId) -> Result<()> {
        debug!("concurrent pause in progress, waiting for completion");
        let m = self
            .wait_for_transition(sandbox_id, SandboxState::Pausing)
            .await?;
        match m.state {
            SandboxState::Paused => {
                debug!("concurrent pause succeeded");
                Ok(())
            }
            SandboxState::Running => {
                info!("concurrent pause failed; sandbox returned to running state");
                Err(OrchestratorError::InvalidSandboxState {
                    sandbox_id,
                    state: SandboxState::Running,
                })
            }
            SandboxState::Killing => {
                info!("sandbox is being deleted after concurrent pause attempt");
                Err(OrchestratorError::SandboxNotFound(sandbox_id))
            }
            other => {
                info!(state = ?other, "unexpected state after waiting for concurrent pause");
                Err(OrchestratorError::InvalidSandboxState {
                    sandbox_id,
                    state: other,
                })
            }
        }
    }

    /// Joins a concurrent resume already in progress for the same sandbox.
    /// Waits for the `Resuming` state to resolve, then applies the replacement
    /// labels and `timeout` if the sandbox reached `Running`, and returns the
    /// final metadata.
    async fn join_concurrent_resume(
        &self,
        sandbox_id: SandboxId,
        timeout: NewTimeout,
        volumes: Option<&ResumeVolumeMounts>,
        metadata: Option<&HashMap<String, String>>,
    ) -> Result<SandboxMetadata> {
        debug!("concurrent resume in progress, waiting for completion");
        let m = self
            .wait_for_transition(sandbox_id, SandboxState::Resuming)
            .await?;
        match m.state {
            SandboxState::Running => {
                self.maybe_update_resumed_running_timeout(sandbox_id, timeout, volumes, metadata)
                    .await
            }
            SandboxState::Paused => {
                info!("concurrent resume failed; sandbox returned to paused state");
                Err(OrchestratorError::InvalidSandboxState {
                    sandbox_id,
                    state: SandboxState::Paused,
                })
            }
            SandboxState::Killing => {
                info!("sandbox is being deleted while resuming");
                Err(OrchestratorError::SandboxNotFound(sandbox_id))
            }
            state => {
                info!(state = ?state, "unexpected state after waiting for concurrent resume");
                Err(OrchestratorError::InvalidSandboxState { sandbox_id, state })
            }
        }
    }

    /// Automatically pauses or stops sandboxes whose timeout has expired.
    async fn evict_expired_sandboxes(self: &Arc<Self>) -> Result<Vec<SandboxId>> {
        if self.is_shutting_down() {
            debug!("skipping auto-evict because orchestrator is shutting down");
            return Ok(Vec::new());
        }

        let eviction_cutoff = SystemTime::now();
        let expired = self.store.list_expired(eviction_cutoff).await?;
        let mut evicted_ids = Vec::new();

        for metadata in expired {
            if metadata.state != SandboxState::Running {
                continue;
            }
            let claimed_state = match metadata.timeout_action {
                SandboxTimeoutAction::Pause => SandboxState::Pausing,
                SandboxTimeoutAction::Delete => SandboxState::Killing,
            };
            // Use the same operation lock as explicit deletion before claiming Killing.
            let deletion = self.deletion_progress(metadata.id).await;
            let mut progress = deletion.lock().await;
            let result = match self
                .claim_expired_running_sandbox(metadata.id, eviction_cutoff, claimed_state)
                .await
            {
                Ok(true) => {
                    // Auto-eviction runs in a background task with no request
                    // span, so give the work a span of its own and record the
                    // sandbox's labels on it: the pause or delete then logs and
                    // exports the same attribution an explicit API call does.
                    let span = tracing::info_span!(
                        "evict_expired_sandbox",
                        sandbox_id = %metadata.id,
                        action = ?metadata.timeout_action,
                        preloop_attrs = tracing::field::Empty,
                    );
                    record_preloop_attrs_on(&span, metadata.user_metadata.as_ref());
                    let evicted = async {
                        match metadata.timeout_action {
                            SandboxTimeoutAction::Pause => {
                                let _drive_owner_guard = self.drive_owner_reconcile.read().await;
                                self.pause_sandbox_impl(metadata.id).await
                            }
                            SandboxTimeoutAction::Delete => {
                                self.delete_sandbox_impl(
                                    metadata.id,
                                    SandboxState::Running,
                                    &mut progress,
                                    false,
                                )
                                .await
                            }
                        }
                    }
                    .instrument(span)
                    .await;
                    evicted.map(|_| true)
                }
                Ok(false) => Ok(false),
                Err(err) => Err(err),
            };
            match result {
                Ok(true) => evicted_ids.push(metadata.id),
                Ok(false) => continue,
                Err(err) => warn!(
                    sandbox_id = %metadata.id,
                    action = ?metadata.timeout_action,
                    error = ?err,
                    "failed to auto-evict expired sandbox"
                ),
            }
        }

        Ok(evicted_ids)
    }

    /// Starts a background task that periodically evicts expired sandboxes.
    /// The eviction policy is defined by the sandbox's [`timeout_action`](SandboxMetadata::timeout_action).
    fn start_auto_evict_task(
        this: Arc<Self>,
        evict_interval: Duration,
        mut shutdown_rx: watch::Receiver<bool>,
    ) {
        let Ok(runtime_handle) = tokio::runtime::Handle::try_current() else {
            warn!("auto-evict task not started: no Tokio runtime available");
            return;
        };

        let this = Arc::downgrade(&this);
        runtime_handle.spawn(async move {
            let mut ticker = tokio::time::interval(evict_interval);
            ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
            debug!("auto-evict task started with interval {:?}", evict_interval);

            loop {
                tokio::select! {
                    _ = shutdown_rx.changed() => {
                        if *shutdown_rx.borrow() {
                            debug!("auto-evict task stopping because orchestrator is shutting down");
                            break;
                        }
                    }
                    _ = ticker.tick() => {
                        let Some(this) = this.upgrade() else {
                            debug!("auto-evict task stopping because orchestrator was dropped");
                            break;
                        };
                        if let Err(err) = this.evict_expired_sandboxes().await {
                            warn!("auto-evict task failed: {err}");
                        }
                    }
                }
            }
        });
    }

    /// Starts a background task that periodically runs local image maintenance
    /// (capacity eviction + fail-closed GC) over the current running set.
    fn start_local_image_maintenance_task(
        this: Arc<Self>,
        interval: Duration,
        mut shutdown_rx: watch::Receiver<bool>,
    ) {
        let Ok(runtime_handle) = tokio::runtime::Handle::try_current() else {
            warn!("local image maintenance task not started: no Tokio runtime available");
            return;
        };

        let this = Arc::downgrade(&this);
        runtime_handle.spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
            info!(interval = ?interval, "local image maintenance task started");

            loop {
                tokio::select! {
                    _ = shutdown_rx.changed() => {
                        if *shutdown_rx.borrow() {
                            debug!("local image maintenance task stopping because orchestrator is shutting down");
                            break;
                        }
                    }
                    _ = ticker.tick() => {
                        let Some(this) = this.upgrade() else {
                            debug!("local image maintenance task stopping because orchestrator was dropped");
                            break;
                        };

                        let running = this.collect_running_artifacts().await;
                        if let Err(err) = this.image_refs.maintain_running(running).await {
                            warn!("local image maintenance pass failed: {err:#}");
                        }
                    }
                }
            }
        });
    }

    #[tracing::instrument(skip(self, plan))]
    async fn launch_sandbox(self: &Arc<Self>, plan: LaunchPlan) -> Result<SandboxMetadata> {
        // Cover the whole launch, from the first possible drive reservation
        // through handle publication and every failure rollback. A periodic
        // owner reconcile waits here, so it can neither release an in-flight
        // reservation nor use a keep-set snapshot taken before registration.
        let _drive_owner_guard = self.drive_owner_reconcile.read().await;
        self.ensure_accepting_lifecycle_operations()?;

        let sandbox_id = plan.sandbox_id();
        let transitional_state = plan.transitional_state();

        // Build and start the sandbox first, before making any state changes, so that we don't
        // have to roll back any persisted state if the build fails.
        // Meanwhile, the start process can be overlapped with the initial state persistence.
        let mut sandbox = match self.build_sandbox(&plan) {
            Ok(sandbox) => sandbox,
            Err(err) => {
                self.rollback_failed_launch_metadata(&plan, transitional_state)
                    .await;
                return Err(err);
            }
        };

        // Protect artifacts before the backend opens them.
        let startup_artifacts = sandbox.startup_artifacts();
        if let Err(err) = self
            .protect_image_refs(
                RuntimeImageOwner::StartingSandbox(sandbox_id),
                startup_artifacts,
                "starting sandbox",
            )
            .await
        {
            warn!(error = %format_args!("{err:#}"), "failed to protect starting runtime artifacts");
            self.rollback_failed_launch_metadata(&plan, transitional_state)
                .await;
            return Err(err);
        }
        // A DELETE of an asynchronous operation cancels the launch here and at
        // the readiness wait below; dropping the start future leaves the backend
        // in the same partly started state a failed start does, which `stop`
        // already cleans up.
        let started = tokio::select! {
            started = sandbox.start_nowait() => Some(started),
            () = crate::operation::cancelled() => None,
        };
        match started {
            Some(Ok(())) => {}
            Some(Err(source)) => {
                warn!(error = %format_args!("{source:#}"), "failed to start sandbox");
                if let Err(stop_err) = sandbox.stop().await {
                    warn!(error = %format_args!("{stop_err:#}"), "failed to stop sandbox after start failure");
                }
                self.rollback_failed_launch_metadata(&plan, transitional_state)
                    .await;
                return Err(OrchestratorError::SandboxOperationFailed {
                    sandbox_id,
                    operation: SandboxOperation::Start,
                    source,
                });
            }
            None => {
                info!("launch cancelled while starting the sandbox");
                if let Err(stop_err) = sandbox.stop().await {
                    warn!(error = %format_args!("{stop_err:#}"), "failed to stop cancelled sandbox");
                }
                self.rollback_failed_launch_metadata(&plan, transitional_state)
                    .await;
                return Err(OrchestratorError::OperationCancelled { sandbox_id });
            }
        }
        debug!("sandbox start requested");

        // If the orchestrator started shutting down, stop here before we persist any state.
        if self.is_shutting_down() {
            info!("orchestrator started shutting down just after starting the sandbox");
            if let Err(err) = sandbox.stop().await {
                warn!(error = %format_args!("{err:#}"), "failed to stop sandbox");
            }
            self.rollback_failed_launch_metadata(&plan, transitional_state)
                .await;
            return Err(OrchestratorError::ShuttingDown);
        }

        let runtime_resources =
            resources_with_runtime_info(plan.resources(), sandbox.runtime_info());
        let transitional_metadata = plan.transitional_metadata().map(|metadata| {
            let mut metadata = metadata.clone();
            metadata.resources = runtime_resources;
            metadata
        });

        // Store the sandbox handle in memory.
        let handle = Arc::new(Mutex::new(sandbox));
        self.sandboxes
            .write()
            .await
            .insert(sandbox_id, handle.clone());

        self.release_image_refs(RuntimeImageOwner::StartingSandbox(sandbox_id))
            .await;

        // Persist the sandbox metadata if needed (during creation).
        if let Some(metadata) = transitional_metadata.as_ref() {
            if let Err(err) = self.store.add(metadata.clone()).await {
                warn!(error = %format_args!("{err:#}"), "failed to persist sandbox metadata; cleaning up");
                self.cleanup_failed_launch(&plan, handle, FailedLaunchStage::Registered)
                    .await;
                return Err(OrchestratorError::from(err));
            }
        }

        // Check for shutdown again before we wait for the sandbox to become ready.
        if self.is_shutting_down() {
            info!("orchestrator started shutting down before sandbox became ready");
            self.cleanup_failed_launch(&plan, handle, FailedLaunchStage::TransitionalPersisted)
                .await;
            return Err(OrchestratorError::ShuttingDown);
        }

        // Wait for the sandbox to be ready
        let wait_result = {
            let sandbox = handle.lock().await;
            tokio::select! {
                result = sandbox.wait_for_ready() => Some(result),
                () = crate::operation::cancelled() => None,
            }
        };
        let Some(wait_result) = wait_result else {
            info!("launch cancelled while waiting for the sandbox to become ready");
            self.cleanup_failed_launch(&plan, handle, FailedLaunchStage::TransitionalPersisted)
                .await;
            return Err(OrchestratorError::OperationCancelled { sandbox_id });
        };
        if let Err(source) = wait_result {
            warn!(error = %format_args!("{source:#}"), "sandbox failed to become ready");
            self.cleanup_failed_launch(&plan, handle, FailedLaunchStage::TransitionalPersisted)
                .await;
            return Err(OrchestratorError::SandboxOperationFailed {
                sandbox_id,
                operation: SandboxOperation::WaitReady,
                source,
            });
        }

        // Check for shutdown again before we persist the final state and publish the proxy route.
        if self.is_shutting_down() {
            info!("orchestrator started shutting down while sandbox was becoming ready");
            self.cleanup_failed_launch(&plan, handle, FailedLaunchStage::TransitionalPersisted)
                .await;
            return Err(OrchestratorError::ShuttingDown);
        }

        let launch_timeout = plan.timeout();
        let resume_volume_mounts = plan.resume_volume_mounts().cloned();
        let final_metadata = match self
            .store
            .update_if_state(
                &sandbox_id,
                std::slice::from_ref(&transitional_state),
                move |metadata| {
                    metadata.resources = runtime_resources;
                    metadata.state = SandboxState::Running;
                    metadata.update_timeout(launch_timeout);
                    if let Some(mounts) = resume_volume_mounts {
                        metadata.volume_mounts = mounts;
                    }
                },
            )
            .await
        {
            Ok(update) => update.current,
            Err(err) => {
                warn!(error = %format_args!("{err:#}"), "failed to persist final sandbox metadata after launch");
                self.cleanup_failed_launch(&plan, handle, FailedLaunchStage::TransitionalPersisted)
                    .await;
                return Err(OrchestratorError::from(err));
            }
        };

        let proxy_target = {
            let sandbox = handle.lock().await;
            match Self::proxy_target_from_sandbox(sandbox.as_ref()) {
                Ok(proxy_target) => proxy_target,
                Err(err) => {
                    warn!(error = %format_args!("{err:#}"), "sandbox became ready without a proxy target; rolling back launch");
                    drop(sandbox);
                    self.cleanup_failed_launch(&plan, handle, FailedLaunchStage::RunningPersisted)
                        .await;
                    return Err(err);
                }
            }
        };
        if !self
            .upsert_proxy_route_if_current_handle(sandbox_id, &handle, proxy_target)
            .await
        {
            debug!("skipping runtime proxy route publication because sandbox handle is stale");
        }

        if matches!(plan, LaunchPlan::Resume(_)) {
            if let Err(err) = self.persister.delete_record(&sandbox_id).await {
                warn!(error = %format_args!("{err:#}"), "failed to delete persisted sandbox record after resume");
            }
        }

        info!("sandbox launch completed");
        Ok(final_metadata)
    }

    fn build_sandbox(&self, plan: &LaunchPlan) -> Result<Box<dyn SandboxBackend>> {
        let build_result = match plan {
            LaunchPlan::Create(plan) => match &plan.source {
                CreateLaunchSource::Snapshot { snapshot } => self
                    .factory
                    .build_from_snapshot(snapshot, plan.launch_config.clone()),
                CreateLaunchSource::Fresh { build_spec } => self
                    .factory
                    .build((**build_spec).clone(), plan.launch_config.clone()),
            },
            LaunchPlan::Resume(plan) => self.factory.build_from_paused_state(
                plan.sandbox_id,
                plan.paused_state.as_ref(),
                plan.launch_config(),
            ),
        };
        build_result.map_err(|source| {
            warn!(error = %format_args!("{source:#}"), "failed to build sandbox");
            OrchestratorError::SandboxOperationFailed {
                sandbox_id: plan.sandbox_id(),
                operation: SandboxOperation::Build,
                source,
            }
        })
    }

    async fn cleanup_failed_launch(
        &self,
        plan: &LaunchPlan,
        handle: SandboxHandle,
        stage: FailedLaunchStage,
    ) {
        let should_rollback_shared_state = self
            .detach_launch_runtime_if_current(
                &plan.sandbox_id(),
                &handle,
                stage.should_detach_proxy_route(),
                stage,
            )
            .await;

        // Stop the sandbox.
        let stop_result = {
            let mut sandbox = handle.lock().await;
            sandbox.stop().await
        };
        if let Err(err) = stop_result {
            warn!(error = %format_args!("{err:#}"), "failed to stop sandbox while rolling back launch");
        }

        if !should_rollback_shared_state {
            return;
        }

        if let Some(expected_state) = stage.rollback_expected_state(plan) {
            self.rollback_failed_launch_metadata(plan, expected_state)
                .await;
        }
    }

    async fn rollback_failed_launch_metadata(
        &self,
        plan: &LaunchPlan,
        expected_state: SandboxState,
    ) {
        self.release_image_refs(RuntimeImageOwner::StartingSandbox(plan.sandbox_id()))
            .await;
        match plan {
            LaunchPlan::Create(_) => {
                self.release_managed_drives(plan.sandbox_id()).await;
                if let Err(err) = self.store.remove(&plan.sandbox_id()).await {
                    warn!(error = %format_args!("{err:#}"), "failed to remove sandbox metadata during launch rollback");
                }
            }
            LaunchPlan::Resume(_) => {
                if let Err(err) = self
                    .store
                    .update_state_if_state(
                        &plan.sandbox_id(),
                        SandboxState::Paused,
                        std::slice::from_ref(&expected_state),
                    )
                    .await
                {
                    warn!(error = %format_args!("{err:#}"), "failed to restore sandbox metadata during launch rollback");
                }
                if let Err(err) = self.persister.rollback_resuming(&plan.sandbox_id()).await {
                    warn!(error = %format_args!("{err:#}"), "failed to restore persisted sandbox record lifecycle during launch rollback");
                }
            }
        }
    }

    async fn detach_launch_runtime_if_current(
        &self,
        sandbox_id: &SandboxId,
        handle: &SandboxHandle,
        detach_proxy_route: bool,
        stage: FailedLaunchStage,
    ) -> bool {
        let mut sandboxes = self.sandboxes.write().await;
        let Some(current_handle) = sandboxes.get(sandbox_id) else {
            return true;
        };

        if !Arc::ptr_eq(current_handle, handle) {
            warn!(
                stage = ?stage,
                "sandbox handle was replaced during failed launch cleanup; skipping shared state rollback"
            );
            return false;
        }

        sandboxes.remove(sandbox_id);

        if detach_proxy_route {
            let removed_route = self.proxy_routes.write().await.remove(sandbox_id);
            if let Some(route) = removed_route.as_ref() {
                debug!(version = route.version(), "removed runtime proxy route");
            }
        }

        drop(sandboxes);
        true
    }

    fn proxy_target_from_sandbox(sandbox: &dyn SandboxBackend) -> Result<ProxyTarget> {
        // Only envd proxy traffic rides vsock, and only when the operator opted
        // in: everything else keeps the interaction-network route.
        let vsock = crate::cfg::ConfigManager::global_config()
            .vsock
            .proxy_envd
            .then(|| sandbox.vsock_endpoint())
            .flatten();
        sandbox
            .host_interaction_ip()
            .map(|ip| ProxyTarget::new(ip).with_vsock(vsock))
            .ok_or_else(|| {
                warn!("sandbox started without an interaction IP");
                OrchestratorError::InternalError(
                    "sandbox missing host interaction IP after start".to_string(),
                )
            })
    }

    async fn upsert_proxy_route(&self, sandbox_id: SandboxId, target: ProxyTarget) {
        let version = self
            .next_proxy_route_version
            .fetch_add(1, Ordering::Relaxed);
        let route = self
            .proxy_routes
            .write()
            .await
            .upsert(sandbox_id, target, version);
        debug!(
            version = route.version(),
            updated_at = ?route.updated_at(),
            host_interaction_ip = %route.target().ip,
            "updated runtime proxy route"
        );
    }

    async fn upsert_proxy_route_if_current_handle(
        &self,
        sandbox_id: SandboxId,
        handle: &SandboxHandle,
        target: ProxyTarget,
    ) -> bool {
        // Keep the lock order aligned with detach_sandbox_handle_and_route:
        // sandboxes first, then proxy_routes.
        let sandboxes = self.sandboxes.write().await;
        let Some(current_handle) = sandboxes.get(&sandbox_id) else {
            return false;
        };

        if !Arc::ptr_eq(current_handle, handle) {
            return false;
        }

        let version = self
            .next_proxy_route_version
            .fetch_add(1, Ordering::Relaxed);
        let route = self
            .proxy_routes
            .write()
            .await
            .upsert(sandbox_id, target, version);
        drop(sandboxes);

        debug!(
            version = route.version(),
            updated_at = ?route.updated_at(),
            host_interaction_ip = %route.target().ip,
            "updated runtime proxy route"
        );
        true
    }

    /// Re-publishes a route detached for a lifecycle operation that was rolled
    /// back. The target is rebuilt from the live sandbox because capture-based
    /// operations replace its vsock broker, so the detached route can reference
    /// a retired one. Falls back to the detached target when the sandbox is
    /// gone or has no interaction address.
    async fn restore_proxy_route(
        &self,
        sandbox_id: SandboxId,
        route: Option<ProxyRoute>,
        live: Option<&SandboxHandle>,
    ) {
        let Some(route) = route else {
            return;
        };
        let live_target = match live {
            Some(handle) => {
                let sandbox = handle.lock().await;
                Self::proxy_target_from_sandbox(sandbox.as_ref()).ok()
            }
            None => None,
        };
        self.upsert_proxy_route(
            sandbox_id,
            live_target.unwrap_or_else(|| route.target().clone()),
        )
        .await;
    }

    /// Re-publishes the proxy route from the sandbox's live state. Capture-based
    /// operations (snapshot, fork) replace the sandbox's vsock broker, so a
    /// cached route can reference a retired one. A stale handle means the
    /// sandbox was replaced or removed meanwhile and nothing is published.
    async fn refresh_proxy_route(&self, sandbox_id: SandboxId, handle: &SandboxHandle) {
        let target = {
            let sandbox = handle.lock().await;
            Self::proxy_target_from_sandbox(sandbox.as_ref())
        };
        match target {
            Ok(target) => {
                if !self
                    .upsert_proxy_route_if_current_handle(sandbox_id, handle, target)
                    .await
                {
                    debug!("skipping proxy route refresh because sandbox handle is stale");
                }
            }
            Err(error) => {
                warn!(error = %format_args!("{error:#}"), "sandbox has no proxy target to refresh");
            }
        }
    }

    async fn detach_sandbox_handle_and_route(
        &self,
        sandbox_id: &SandboxId,
    ) -> (Option<SandboxHandle>, Option<ProxyRoute>) {
        // Keep the lock order aligned with upsert_proxy_route_if_current_handle:
        // sandboxes first, then proxy_routes.
        let mut sandboxes = self.sandboxes.write().await;
        let handle = sandboxes.remove(sandbox_id);

        let removed_route = self.proxy_routes.write().await.remove(sandbox_id);
        if let Some(route) = removed_route.as_ref() {
            debug!(version = route.version(), "removed runtime proxy route");
        }

        drop(sandboxes);
        (handle, removed_route)
    }

    async fn run_shutdown_cleanup(self: &Arc<Self>) -> Result<()> {
        const MAX_SHUTDOWN_PASSES: usize = 3;
        let mut last_failures = Vec::new();

        // Preserve recoverable sandboxes by pausing running VMs before process exit.
        for pass in 1..=MAX_SHUTDOWN_PASSES {
            let sandboxes = self
                .store
                .list_filtered(SandboxListFilter {
                    excluded_states: Some(vec![SandboxState::Paused]),
                    ..SandboxListFilter::matches_all()
                })
                .await?;
            if sandboxes.is_empty() {
                break;
            }
            last_failures.clear();

            info!(
                pass,
                remaining = sandboxes.len(),
                "preserving sandboxes during shutdown"
            );

            for metadata in sandboxes {
                let sandbox_id = metadata.id;
                match metadata.state {
                    SandboxState::Paused => {
                        unreachable!("paused sandboxes should have been filtered out")
                    }
                    SandboxState::Running => {
                        let result = if metadata.template_builder {
                            self.delete_sandbox_inner(sandbox_id, false).await
                        } else {
                            let _drive_owner_guard = self.drive_owner_reconcile.read().await;
                            self.pause_sandbox_inner(sandbox_id).await
                        };
                        if let Err(err) = result {
                            last_failures.push(format!("{sandbox_id}: {err}"));
                        }
                    }
                    SandboxState::Creating
                    | SandboxState::Snapshotting
                    | SandboxState::Forking
                    | SandboxState::Pausing
                    | SandboxState::Resuming
                    | SandboxState::Killing => {
                        match self.wait_for_transition(sandbox_id, metadata.state).await {
                            Ok(_) | Err(OrchestratorError::SandboxNotFound(_)) => {}
                            Err(err) => {
                                warn!(
                                    sandbox_id = %sandbox_id,
                                    error = ?err,
                                    pass,
                                    "failed to wait for sandbox transition during orchestrator shutdown"
                                );
                                last_failures.push(format!("{sandbox_id}: {err}"));
                            }
                        }
                    }
                }
            }

            if last_failures.is_empty() {
                continue;
            }

            warn!(
                pass,
                failures = last_failures.len(),
                max_passes = MAX_SHUTDOWN_PASSES,
                "shutdown preservation pass completed with failures"
            );
        }

        if !last_failures.is_empty() {
            return Err(OrchestratorError::InternalError(format!(
                "failed to preserve all sandboxes during shutdown after {MAX_SHUTDOWN_PASSES} passes: {}",
                last_failures.join(", ")
            )));
        }

        // Clean up remaining network resources.
        if let Some(manager) = crate::sandbox::NetworkManager::global_if_initialized() {
            if let Err(err) = manager.shutdown() {
                warn!(error = ?err, "failed to clean up network resources during orchestrator shutdown");
            }
        }

        info!("orchestrator shutdown completed");
        Ok(())
    }

    fn is_shutting_down(&self) -> bool {
        self.is_shutting_down.load(Ordering::Acquire)
    }

    fn ensure_accepting_lifecycle_operations(&self) -> Result<()> {
        if self.is_shutting_down() {
            info!("rejecting lifecycle operation because orchestrator is shutting down");
            return Err(OrchestratorError::ShuttingDown);
        }

        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn sandbox_logs(
        &self,
        id: SandboxId,
        cursor: Option<i64>,
        limit: usize,
        backward: bool,
        level: Option<LogLevel>,
        search: Option<String>,
    ) -> Result<Vec<SandboxLogEntry>> {
        let operation = async {
            let metadata = self
                .store
                .get(&id)
                .await?
                .ok_or(OrchestratorError::SandboxNotFound(id))?;
            if metadata.state != SandboxState::Running {
                return Err(OrchestratorError::InvalidSandboxState {
                    sandbox_id: id,
                    state: metadata.state,
                });
            }
            if limit > MAX_SANDBOX_LOG_LIMIT {
                return Err(OrchestratorError::InternalError(format!(
                    "sandbox log limit cannot exceed {MAX_SANDBOX_LOG_LIMIT}"
                )));
            }
            if limit == 0 {
                return Ok(Vec::new());
            }
            let (start, end) = log_query_window(cursor, backward);
            let start = start.max(metadata.created_at.into());
            let envd = self.running_envd(id).await?;
            envd.logs(start, end, limit, backward, level, search)
                .await
                .map_err(Into::into)
        };

        tokio::time::timeout(SANDBOX_LOG_QUERY_TIMEOUT, operation)
            .await
            .map_err(|_| OrchestratorError::InternalError("sandbox log query timed out".into()))?
    }

    /// Returns the envd API of a running sandbox for a request-time guest
    /// call. The runtime lock is held only while the API is taken, and the
    /// sandbox is confirmed to still be running under that lock.
    async fn running_envd(&self, id: SandboxId) -> Result<Arc<dyn EnvdApi>> {
        let handle = self
            .sandboxes
            .read()
            .await
            .get(&id)
            .cloned()
            .ok_or_else(|| {
                OrchestratorError::InternalError("sandbox runtime is transitioning; retry".into())
            })?;
        let sandbox = handle.lock().await;
        let current = self
            .store
            .get(&id)
            .await?
            .ok_or(OrchestratorError::SandboxNotFound(id))?;
        if current.state != SandboxState::Running {
            return Err(OrchestratorError::InvalidSandboxState {
                sandbox_id: id,
                state: current.state,
            });
        }
        sandbox.envd().ok_or_else(|| {
            OrchestratorError::InternalError("sandbox guest agent is not connected".into())
        })
    }
}

/// Whether a persisted sandbox still positively owns a managed drive.
///
/// Liveness is proven by an in-process backend handle. Paused state is
/// recoverable, so its reservation is retained. Everything else (notably a
/// `Running` record left by a crashed process, a `Killing` record whose
/// delete never completed, or a record removed as terminal) is not a live
/// owner. The drive backend detaches before publishing Ready, so attempting
/// release for an actually-still-running orphan VM fails EBUSY and keeps
/// the reservation.
fn managed_drive_owner_is_retained(
    metadata: &SandboxMetadata,
    live_ids: &HashSet<SandboxId>,
) -> bool {
    live_ids.contains(&metadata.id)
        || metadata.state == SandboxState::Paused
        || (metadata.state == SandboxState::Resuming && metadata.paused_state.is_some())
}

fn persisted_sandboxes_require_managed_seed(persisted: &[SandboxMetadata]) -> bool {
    persisted
        .iter()
        .any(|metadata| metadata.secure || !metadata.network_policy.allow_public_traffic)
}

#[cfg(test)]
impl<S, F, P> Orchestrator<S, F, P>
where
    S: MetadataStore + 'static,
    F: SandboxBackendFactory,
    P: SandboxPersister + 'static,
{
    pub(crate) async fn set_proxy_target_for_test(
        &self,
        sandbox_id: SandboxId,
        target: ProxyTarget,
        state: SandboxState,
    ) {
        self.set_metadata_state_for_test(sandbox_id, state)
            .await
            .expect("seed proxy metadata state for test");

        if state == SandboxState::Running {
            self.upsert_proxy_route(sandbox_id, target).await;
        } else {
            let _ = self.proxy_routes.write().await.remove(&sandbox_id);
        }
    }

    pub(crate) async fn set_metadata_state_for_test(
        &self,
        sandbox_id: SandboxId,
        state: SandboxState,
    ) -> Result<()> {
        let existing = self.store.get(&sandbox_id).await?;
        match existing {
            Some(mut metadata) => {
                metadata.state = state;
                self.store.update(metadata).await?;
            }
            None => {
                let metadata = SandboxMetadata {
                    id: sandbox_id,
                    state,
                    ..Default::default()
                };
                self.store.add(metadata.clone()).await?;
            }
        }

        Ok(())
    }

    pub(crate) async fn set_auto_resume_for_test(
        &self,
        sandbox_id: &SandboxId,
        auto_resume_enabled: bool,
    ) -> Result<()> {
        let Some(mut metadata) = self.store.get(sandbox_id).await? else {
            return Err(OrchestratorError::SandboxNotFound(*sandbox_id));
        };

        metadata.auto_resume = auto_resume_enabled;
        self.store.update(metadata).await?;

        Ok(())
    }

    pub(crate) async fn set_secure_for_test(
        &self,
        sandbox_id: &SandboxId,
        secure: bool,
    ) -> Result<()> {
        let Some(mut metadata) = self.store.get(sandbox_id).await? else {
            return Err(OrchestratorError::SandboxNotFound(*sandbox_id));
        };
        metadata.secure = secure;
        self.store.update(metadata).await?;
        Ok(())
    }

    pub(crate) async fn set_paused_state_for_test(
        &self,
        sandbox_id: &SandboxId,
        paused_state: Option<Arc<dyn PausedSandboxState>>,
    ) -> Result<()> {
        let Some(mut metadata) = self.store.get(sandbox_id).await? else {
            return Err(OrchestratorError::SandboxNotFound(*sandbox_id));
        };
        metadata.paused_state = paused_state;
        self.store.update(metadata).await?;
        Ok(())
    }

    pub(crate) async fn set_template_builder_for_test(&self, sandbox_id: &SandboxId) -> Result<()> {
        let Some(mut metadata) = self.store.get(sandbox_id).await? else {
            return Err(OrchestratorError::SandboxNotFound(*sandbox_id));
        };
        metadata.template_builder = true;
        self.store.update(metadata).await?;
        Ok(())
    }

    pub(crate) async fn set_allow_public_traffic_for_test(
        &self,
        sandbox_id: &SandboxId,
        allow_public_traffic: bool,
    ) -> Result<()> {
        let Some(mut metadata) = self.store.get(sandbox_id).await? else {
            return Err(OrchestratorError::SandboxNotFound(*sandbox_id));
        };
        metadata.network_policy.allow_public_traffic = allow_public_traffic;
        self.store.update(metadata).await?;
        Ok(())
    }

    pub(crate) async fn remove_proxy_route_for_test(&self, sandbox_id: &SandboxId) {
        let _ = self.proxy_routes.write().await.remove(sandbox_id);
    }
}

/// Machines a create request would produce. Compared as a stable JSON string
/// to decide whether a journaled create key belongs to the same request.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CreateRequestFingerprint<'a> {
    source: CreateSourceFingerprint<'a>,
    timeout_millis: Option<u64>,
    network_policy: &'a SandboxNetworkPolicy,
    env_vars: BTreeMap<&'a str, &'a str>,
    volume_mounts: BTreeMap<&'a str, &'a str>,
    secure: bool,
    auto_resume: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
enum CreateSourceFingerprint<'a> {
    Snapshot {
        snapshot_id: &'a crate::snapshot::SnapshotId,
        virtualization_mode: crate::virtualization::VirtualizationMode,
        resources: &'a SandboxResources,
    },
    Image {
        image_ref: &'a str,
        overlaybd_config_path: &'a std::path::Path,
        context: Box<ContextFingerprint<'a>>,
        resources: &'a SandboxResources,
        extra_drives: &'a [crate::sandbox::ExtraDrive],
        extra_boot_args: Option<&'a str>,
        image_configs: &'a ImageConfigs,
    },
}

/// Order-stable projection of [`crate::snapshot::CommandContext`], whose maps
/// iterate in random order.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ContextFingerprint<'a> {
    env_vars: BTreeMap<&'a str, &'a str>,
    workdir: &'a str,
    user: Option<&'a str>,
    exposed_ports: &'a [String],
    entrypoint: Option<&'a [String]>,
    cmd: Option<&'a [String]>,
    volumes: &'a [String],
    labels: BTreeMap<&'a str, &'a str>,
}

fn context_fingerprint(context: &crate::snapshot::CommandContext) -> ContextFingerprint<'_> {
    ContextFingerprint {
        env_vars: ordered_env(&context.env_vars),
        workdir: context.workdir.as_str(),
        user: context.user.as_deref(),
        exposed_ports: &context.exposed_ports,
        entrypoint: context.entrypoint.as_deref(),
        cmd: context.cmd.as_deref(),
        volumes: &context.volumes,
        labels: ordered_env(&context.labels),
    }
}

/// Fingerprints the create request fields that shape the resulting machine.
///
/// Maps are converted to ordered ones before serialization so the fingerprint
/// is stable across processes; `Debug` output is never used.
fn create_request_fingerprint(request: &CreateSandboxRequest) -> Result<String> {
    let source_resources = match &request.source {
        SandboxLaunchSource::Snapshot(snapshot) => *snapshot.resources(),
        SandboxLaunchSource::Image { resources, .. } => {
            resources.unwrap_or_else(default_fresh_sandbox_resources)
        }
    };
    let source = match &request.source {
        SandboxLaunchSource::Snapshot(snapshot) => CreateSourceFingerprint::Snapshot {
            snapshot_id: &snapshot.record().id,
            virtualization_mode: snapshot.committed().virtualization_mode,
            resources: &source_resources,
        },
        SandboxLaunchSource::Image {
            image_ref,
            overlaybd_config_path,
            context,
            extra_drives,
            extra_boot_args,
            image_configs,
            resources: _,
        } => CreateSourceFingerprint::Image {
            image_ref: image_ref.as_str(),
            overlaybd_config_path: overlaybd_config_path.as_path(),
            context: Box::new(context_fingerprint(context)),
            resources: &source_resources,
            extra_drives: extra_drives.as_slice(),
            extra_boot_args: extra_boot_args.as_deref(),
            image_configs,
        },
    };
    let fingerprint = CreateRequestFingerprint {
        source,
        timeout_millis: request.timeout.map(|timeout| timeout.as_millis() as u64),
        network_policy: &request.network_policy,
        env_vars: request
            .env_vars
            .as_ref()
            .map(ordered_env)
            .unwrap_or_default(),
        volume_mounts: ordered_env(&request.volume_mounts),
        secure: request.secure,
        auto_resume: request.auto_resume,
    };

    serde_json::to_string(&fingerprint).map_err(|error| {
        OrchestratorError::InternalError(format!("serialize create request fingerprint: {error}"))
    })
}

fn ordered_env(map: &std::collections::HashMap<String, String>) -> BTreeMap<&str, &str> {
    map.iter()
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect()
}

fn create_conflict(sandbox_id: SandboxId, detail: String) -> OrchestratorError {
    OrchestratorError::SandboxOperationConflict {
        sandbox_id,
        operation: SandboxOperation::Start,
        detail,
    }
}

/// States in which a sandbox's user metadata may be merged.
///
/// Every other state is transitional: the sandbox is being installed, its
/// record is being rewritten by pause, snapshot, fork or resume, or it is being
/// deleted. A merge racing those writes would be lost or would resurrect a
/// sandbox that is going away, so callers are rejected with a conflict.
const METADATA_UPDATABLE_STATES: &[SandboxState] = &[SandboxState::Running, SandboxState::Paused];

/// Upper bounds on the user metadata of one sandbox.
const MAX_USER_METADATA_ENTRIES: usize = 64;
const MAX_USER_METADATA_KEY_BYTES: usize = 128;
const MAX_USER_METADATA_VALUE_BYTES: usize = 1024;

/// Upper bound on a key in a merge's `remove` list. Removal adds nothing to the
/// metadata, so it accepts keys over the 128-byte key limit: a key stored before
/// the limits existed can still be deleted.
const MAX_REMOVE_KEY_BYTES: usize = 4096;

pub(crate) fn validate_user_metadata(
    metadata: &HashMap<String, String>,
) -> std::result::Result<(), String> {
    if metadata.len() > MAX_USER_METADATA_ENTRIES {
        return Err(format!(
            "metadata has {} entries, the limit is {MAX_USER_METADATA_ENTRIES}",
            metadata.len()
        ));
    }
    for (key, value) in metadata {
        if key.len() > MAX_USER_METADATA_KEY_BYTES {
            return Err(format!(
                "metadata key is {} bytes, the limit is {MAX_USER_METADATA_KEY_BYTES}",
                key.len()
            ));
        }
        if value.len() > MAX_USER_METADATA_VALUE_BYTES {
            return Err(format!(
                "metadata value for key '{key}' is {} bytes, the limit is {MAX_USER_METADATA_VALUE_BYTES}",
                value.len()
            ));
        }
    }
    Ok(())
}

/// Key prefix of the job-identity labels a claiming service stamps onto a
/// sandbox. They describe one claim, so fork children and snapshot records never
/// carry them; the lifecycle logs carry them for operator correlation.
const PRELOOP_ATTR_PREFIX: &str = "preloop.attr.";

fn is_preloop_attr(key: &str) -> bool {
    key.starts_with(PRELOOP_ATTR_PREFIX)
}

/// Checks the keys of a merge's `remove` list: at most
/// `MAX_USER_METADATA_ENTRIES` keys, each non-empty and at most
/// `MAX_REMOVE_KEY_BYTES` bytes.
fn validate_remove_keys(remove: &[String]) -> std::result::Result<(), String> {
    if remove.len() > MAX_USER_METADATA_ENTRIES {
        return Err(format!(
            "remove lists {} keys, the limit is {MAX_USER_METADATA_ENTRIES}",
            remove.len()
        ));
    }
    for key in remove {
        if key.is_empty() {
            return Err("remove key is empty".to_string());
        }
        if key.len() > MAX_REMOVE_KEY_BYTES {
            return Err(format!(
                "remove key is {} bytes, the limit is {MAX_REMOVE_KEY_BYTES}",
                key.len()
            ));
        }
    }
    Ok(())
}

/// `metadata` without its job-identity labels. Fork children and snapshot
/// records use this: each describes a different claim than the one that set
/// the labels.
pub(crate) fn without_preloop_attrs(
    metadata: Option<&HashMap<String, String>>,
) -> Option<HashMap<String, String>> {
    metadata.map(|metadata| {
        metadata
            .iter()
            .filter(|(key, _)| !is_preloop_attr(key))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect()
    })
}

/// Applies a resume request's attribution labels to `stored`.
///
/// The reserved `preloop.attr.*` namespace identifies the claim that holds a
/// sandbox, so a resume replaces it wholesale instead of merging the previous
/// claim's labels into the new one. Requested keys outside the namespace are
/// rejected: this route carries attribution labels only, and general metadata
/// changes stay with `merge_sandbox_metadata`. Keys of `stored` outside the
/// namespace keep their values, and the result is checked against the metadata
/// limits.
/// Validates a resume request's attribution labels without applying them.
///
/// The API layer calls this before accepting work: async resumes must reject
/// a foreign key with 400 up front rather than after the operation starts.
/// The key is rendered with `{:?}` so caller control characters cannot forge
/// a line where the error is logged verbatim.
pub(crate) fn validate_attribution_labels(
    sandbox_id: SandboxId,
    requested: &HashMap<String, String>,
) -> Result<()> {
    for key in requested.keys() {
        if !is_preloop_attr(key) {
            return Err(OrchestratorError::InvalidMetadata {
                sandbox_id,
                reason: format!(
                    "resume metadata key {key:?} is outside the reserved {PRELOOP_ATTR_PREFIX} namespace"
                ),
            });
        }
    }
    Ok(())
}

/// Applies a resume request's attribution labels to `stored`.
///
/// The reserved `preloop.attr.*` namespace identifies the claim that holds a
/// sandbox, so a resume replaces it wholesale instead of merging the previous
/// claim's labels into the new one. Requested keys outside the namespace are
/// rejected: this route carries attribution labels only, and general metadata
/// changes stay with `merge_sandbox_metadata`. Keys of `stored` outside the
/// namespace keep their values, and the result is checked against the metadata
/// limits.
pub(crate) fn replaced_attribution_metadata(
    sandbox_id: SandboxId,
    stored: Option<&HashMap<String, String>>,
    requested: &HashMap<String, String>,
) -> Result<HashMap<String, String>> {
    validate_attribution_labels(sandbox_id, requested)?;
    let mut replaced: HashMap<String, String> = stored
        .into_iter()
        .flatten()
        .filter(|(key, _)| !is_preloop_attr(key))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    replaced.extend(
        requested
            .iter()
            .map(|(key, value)| (key.clone(), value.clone())),
    );
    validate_user_metadata(&replaced)
        .map_err(|reason| OrchestratorError::InvalidMetadata { sandbox_id, reason })?;
    Ok(replaced)
}

/// Records the attribution labels a resume applied on the current span and
/// logs them, so the resume's own log line correlates the sandbox with the
/// claim that acquired it.
fn record_resumed_attrs(sandbox_id: SandboxId, labels: &HashMap<String, String>) {
    record_preloop_attrs(Some(labels));
    info!(
        sandbox_id = %sandbox_id,
        preloop_attrs = %preloop_attrs_log_value(
            labels.iter().map(|(key, value)| (key.as_str(), value.as_str()))
        )
        .unwrap_or_default(),
        "sandbox attribution labels replaced by resume"
    );
}

/// Renders the job-identity labels among `entries` as space-separated
/// `key=value` pairs sorted by key, or `None` when there are none. Other keys
/// never reach the logs.
///
/// Keys and values are caller-controlled, so each component is escaped first:
/// whitespace, `=` and control characters cannot make one label read as
/// several labels or forge a log line.
pub(crate) fn preloop_attrs_log_value<'a>(
    entries: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Option<String> {
    let mut attrs: Vec<(&str, &str)> = entries
        .into_iter()
        .filter(|(key, _)| is_preloop_attr(key))
        .collect();
    if attrs.is_empty() {
        return None;
    }
    attrs.sort_unstable();
    Some(
        attrs
            .iter()
            .map(|(key, value)| {
                format!(
                    "{}={}",
                    escape_preloop_attr_component(key),
                    escape_preloop_attr_component(value)
                )
            })
            .collect::<Vec<_>>()
            .join(" "),
    )
}

/// Escapes one label component (a key or a value) for the `preloop_attrs` log
/// field.
///
/// `escape_debug` covers control characters, newlines, quotes and backslashes;
/// the field's own separators (spaces and `=`) are escaped as well, so a label
/// cannot read as another label.
fn escape_preloop_attr_component(component: &str) -> String {
    let mut escaped = String::with_capacity(component.len());
    for character in component.chars() {
        match character {
            ' ' => escaped.push_str(r"\u{20}"),
            '=' => escaped.push_str(r"\u{3d}"),
            character => escaped.extend(character.escape_debug()),
        }
    }
    escaped
}

/// Records the job-identity labels of `metadata` on the current lifecycle
/// span, so the log lines the operation emits carry them, and as one
/// `preloop.attr.*` attribute each on the exported span. Spans without a
/// `preloop_attrs` field ignore the log record.
fn record_preloop_attrs(metadata: Option<&HashMap<String, String>>) {
    record_preloop_attrs_on(&tracing::Span::current(), metadata);
}

/// Records the job-identity labels of `metadata` on `span`.
///
/// Work that runs outside the lifecycle wrapper owning a sandbox passes its own
/// span here — the auto-eviction task has no request span — so its logs and
/// exported spans carry the same attribution an explicit API call logs.
fn record_preloop_attrs_on(span: &tracing::Span, metadata: Option<&HashMap<String, String>>) {
    let attrs = metadata.and_then(|metadata| {
        preloop_attrs_log_value(
            metadata
                .iter()
                .map(|(key, value)| (key.as_str(), value.as_str())),
        )
    });
    if let Some(attrs) = attrs {
        span.record("preloop_attrs", attrs.as_str());
    }
    if let Some(metadata) = metadata {
        trace_preloop_attrs(
            span,
            metadata
                .iter()
                .map(|(key, value)| (key.as_str(), value.as_str())),
        );
    }
}

/// Sets each `preloop.attr.*` label in `labels` as an attribute on `span`.
/// These are span attributes only, never metric labels.
pub(crate) fn trace_preloop_attrs<'a>(
    span: &tracing::Span,
    labels: impl IntoIterator<Item = (&'a str, &'a str)>,
) {
    if !agentenv_observability::otel::is_active() {
        return;
    }
    for (key, value) in labels.into_iter().filter(|(key, _)| is_preloop_attr(key)) {
        agentenv_observability::otel::set_attribute(span, key.to_owned(), value.to_owned());
    }
}

/// Records the sandbox's template on the current lifecycle span.
pub(crate) fn record_template_id(template_id: impl std::fmt::Display) {
    if agentenv_observability::otel::is_active() {
        agentenv_observability::otel::set_attribute(
            &tracing::Span::current(),
            "template_id",
            template_id.to_string(),
        );
    }
}

/// Records the template and job-identity labels of `metadata` on the current
/// lifecycle span.
fn record_lifecycle_attrs(metadata: &SandboxMetadata) {
    record_template_id(&metadata.snapshot_id);
    record_preloop_attrs(metadata.user_metadata.as_ref());
}

/// Maps a store rejection of a metadata merge. A sandbox that left the
/// updatable states is a conflict the caller can retry later; everything else
/// keeps its existing mapping.
fn metadata_store_error(sandbox_id: SandboxId, error: StoreError) -> OrchestratorError {
    match error {
        StoreError::StateConflict { actual_state, .. } => {
            OrchestratorError::SandboxOperationConflict {
                sandbox_id,
                operation: SandboxOperation::UpdateMetadata,
                detail: format!("sandbox is {actual_state:?}"),
            }
        }
        other => other.into(),
    }
}

fn default_fresh_sandbox_resources() -> SandboxResources {
    let config = ConfigManager::global_config();
    SandboxResources {
        cpu_count: config.machine.vcpu_count,
        memory_mib: config.machine.mem_size_mib,
        // Filled from backend runtime info after the rootfs device is created.
        disk_size_mib: 0,
    }
}

fn resources_with_runtime_info(
    mut resources: SandboxResources,
    runtime_info: SandboxRuntimeInfo,
) -> SandboxResources {
    // This API resource field tracks the rootfs block device size. Attached
    // drives are separately configured storage and are not folded into it.
    if let Some(size) = runtime_info.rootfs_virtual_size {
        resources.disk_size_mib = bytes_to_mib_ceil(size);
    }
    resources
}

async fn configured_runtime_versions() -> SnapshotRuntimeVersions {
    let config = ConfigManager::global_config();
    // The first read of a kernel image hashes it, so keep that off the runtime.
    let kernel = tokio::task::spawn_blocking(|| {
        crate::sandbox::DefaultKernel::resolve(ConfigManager::global_config())
    })
    .await
    .unwrap_or_default();
    SnapshotRuntimeVersions::new(
        kernel
            .release
            .unwrap_or_else(|| config.resolved_kernel_version().to_string()),
        config
            .firecracker
            .version
            .clone()
            .unwrap_or_else(|| config.bundled_firecracker_version().to_string()),
        config.envd.version.clone(),
        config.resolved_tools_version().to_string(),
    )
    .with_kernel_identity(kernel.deps_version, kernel.image_digest)
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
