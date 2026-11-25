use std::collections::{HashMap, HashSet, VecDeque};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::result::Result as StdResult;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::Instant;

use async_trait::async_trait;
use futures::future::BoxFuture;
use serde_json::json;
use tempfile::TempDir;
use tokio::sync::Mutex;
use tokio::time::{sleep, Duration};
use uuid::Uuid;

use super::super::launch_plan::LaunchPlan;
use super::super::persistence::{
    CreateReservation, DisabledSandboxPersister, FileBackedSandboxPersister, RecordingCall,
    RecordingPersister, SandboxPersister,
};
use super::super::types::SandboxLaunchSource;
use super::sandbox_metrics::metrics_concurrency;
use super::*;
use crate::cfg::ResolvedImageCacheConfig;
use crate::image::cache::test_support::{
    test_local_image_services_from_service, ImageCacheService, RecordingRuntimeImageRefs,
};
use crate::image::cache::{
    local_image_services_from_global_config, RuntimeImageOwner, RuntimeImageRefs,
};
use crate::sandbox::mock::{
    MockAction, MockBackendFactory, MockBehavior, MockOperation, MockSandboxBackend, MockSnapshot,
};
use crate::sandbox::{
    register_usage_source, BaseSandboxNetworkPolicy, GuestMetric, HostMetricReading,
    HostMetricSource, MeterStart, MetricsSource, PausedSandboxState, RuntimeArtifactSet,
    SandboxLaunchConfig, SandboxLogEntry, SandboxMetric, SandboxNetworkEgressPolicy,
    SandboxNetworkPolicy, SandboxRuntimeInfo, SandboxUsageMeter, UsageReadSource,
};
use crate::snapshot::{RunnableSnapshot, SnapshotRuntimeVersions};
use crate::types::{ImageConfigs, SandboxId, SandboxResources};

const STATE_POLL_INTERVAL: Duration = Duration::from_millis(50);

type TestOrchestrator<
    S = InMemoryMetadataStore,
    F = MockBackendFactory,
    P = DisabledSandboxPersister,
> = Orchestrator<S, F, P>;

fn setup() {
    crate::logging::init_for_tests();
}

fn test_runtime_image_refs() -> Arc<dyn RuntimeImageRefs> {
    local_image_services_from_global_config().runtime_refs
}

async fn make_orchestrator() -> Arc<TestOrchestrator> {
    Orchestrator::new_inner(
        InMemoryMetadataStore::new(),
        MockBackendFactory::new(),
        DisabledSandboxPersister,
        test_runtime_image_refs(),
    )
    .await
    .expect("in-memory orchestrator should not fail to construct")
}

async fn make_orchestrator_with_factory(factory: MockBackendFactory) -> Arc<TestOrchestrator> {
    Orchestrator::new_inner(
        InMemoryMetadataStore::new(),
        factory,
        DisabledSandboxPersister,
        test_runtime_image_refs(),
    )
    .await
    .expect("in-memory orchestrator should not fail to construct")
}

fn make_orchestrator_without_background<S: MetadataStore + 'static>(
    store: S,
) -> Arc<TestOrchestrator<S>> {
    make_orchestrator_without_background_with_factory(store, MockBackendFactory::new())
}

fn make_orchestrator_without_background_with_factory<
    S: MetadataStore + 'static,
    F: SandboxBackendFactory,
>(
    store: S,
    factory: F,
) -> Arc<TestOrchestrator<S, F>> {
    make_orchestrator_without_background_with_factory_and_persister(
        store,
        factory,
        DisabledSandboxPersister,
    )
}

fn make_orchestrator_without_background_with_factory_and_persister<
    S: MetadataStore + 'static,
    F: SandboxBackendFactory,
    P: SandboxPersister + 'static,
>(
    store: S,
    factory: F,
    persister: P,
) -> Arc<TestOrchestrator<S, F, P>> {
    let (sandbox_event_tx, _sandbox_event_rx) =
        tokio::sync::broadcast::channel(SANDBOX_EVENT_CHANNEL_CAPACITY);
    Arc::new(Orchestrator {
        store,
        factory,
        persister,
        sandboxes: RwLock::new(HashMap::new()),
        drive_owner_reconcile: RwLock::new(()),
        template_build_ids: RwLock::new(HashSet::new()),
        deletions: tokio::sync::Mutex::new(HashMap::new()),
        proxy_routes: RwLock::new(ProxyRouteTable::default()),
        next_proxy_route_version: AtomicU64::new(1),
        counters: Default::default(),
        sandbox_metrics: Mutex::new(SandboxMetrics::default()),
        sandbox_event_tx,
        default_sandbox_timeout: Duration::from_secs(15),
        is_shutting_down: std::sync::atomic::AtomicBool::new(false),
        shutdown_tx: tokio::sync::watch::channel(false).0,
        shutdown_outcome: tokio::sync::OnceCell::new(),
        image_refs: test_runtime_image_refs(),
        access_tokens: SandboxAccessTokenGenerator::new("orchestrator-test-seed").unwrap(),
        volume_manager: None,
        metadata_merge: Mutex::new(()),
    })
}

enum StoreAction {
    Delegate,
    Fail(StoreError),
}

type StoreHook = Arc<dyn Fn(&SandboxMetadata) + Send + Sync>;
type StoreHookSlot = StdMutex<Option<StoreHook>>;

#[derive(Clone)]
struct StoreClaimGate {
    claimed: Arc<tokio::sync::Barrier>,
    release: Arc<tokio::sync::Barrier>,
}

impl StoreClaimGate {
    fn new() -> Self {
        Self {
            claimed: Arc::new(tokio::sync::Barrier::new(2)),
            release: Arc::new(tokio::sync::Barrier::new(2)),
        }
    }
}

#[derive(Clone)]
struct StoreListGate {
    listed: Arc<tokio::sync::Barrier>,
    release: Arc<tokio::sync::Barrier>,
}

impl StoreListGate {
    fn new() -> Self {
        Self {
            listed: Arc::new(tokio::sync::Barrier::new(2)),
            release: Arc::new(tokio::sync::Barrier::new(2)),
        }
    }
}

#[derive(Default)]
struct ScriptedStoreControl {
    add_actions: StdMutex<VecDeque<StoreAction>>,
    update_if_state_actions: StdMutex<VecDeque<StoreAction>>,
    on_add: StoreHookSlot,
    claim_gate: StdMutex<Option<StoreClaimGate>>,
    list_gate: StdMutex<Option<StoreListGate>>,
}

impl ScriptedStoreControl {
    fn push_add_action(&self, action: StoreAction) {
        self.add_actions
            .lock()
            .expect("add actions mutex poisoned")
            .push_back(action);
    }

    fn push_update_if_state_action(&self, action: StoreAction) {
        self.update_if_state_actions
            .lock()
            .expect("update_if_state actions mutex poisoned")
            .push_back(action);
    }

    fn set_on_add(&self, hook: StoreHook) {
        *self.on_add.lock().expect("on_add mutex poisoned") = Some(hook);
    }

    fn set_claim_gate(&self, gate: StoreClaimGate) {
        *self.claim_gate.lock().expect("claim gate mutex poisoned") = Some(gate);
    }

    fn take_claim_gate(&self) -> Option<StoreClaimGate> {
        self.claim_gate
            .lock()
            .expect("claim gate mutex poisoned")
            .take()
    }

    fn set_list_gate(&self, gate: StoreListGate) {
        *self.list_gate.lock().expect("list gate mutex poisoned") = Some(gate);
    }

    fn list_gate(&self) -> Option<StoreListGate> {
        self.list_gate
            .lock()
            .expect("list gate mutex poisoned")
            .clone()
    }

    fn take_action(queue: &StdMutex<VecDeque<StoreAction>>) -> StoreAction {
        queue
            .lock()
            .expect("store action mutex poisoned")
            .pop_front()
            .unwrap_or(StoreAction::Delegate)
    }

    fn run_hook(slot: &StoreHookSlot, metadata: &SandboxMetadata) {
        if let Some(hook) = slot.lock().expect("store hook mutex poisoned").clone() {
            hook(metadata);
        }
    }
}

struct ScriptedStore {
    inner: InMemoryMetadataStore,
    control: Arc<ScriptedStoreControl>,
}

impl ScriptedStore {
    fn new(control: Arc<ScriptedStoreControl>) -> Self {
        Self {
            inner: InMemoryMetadataStore::new(),
            control,
        }
    }
}

#[async_trait]
impl MetadataStore for ScriptedStore {
    async fn add(&self, metadata: SandboxMetadata) -> StdResult<(), StoreError> {
        ScriptedStoreControl::run_hook(&self.control.on_add, &metadata);
        match ScriptedStoreControl::take_action(&self.control.add_actions) {
            StoreAction::Delegate => self.inner.add(metadata).await,
            StoreAction::Fail(err) => Err(err),
        }
    }

    async fn update(&self, metadata: SandboxMetadata) -> StdResult<(), StoreError> {
        self.inner.update(metadata).await
    }

    async fn update_state_if_state(
        &self,
        sandbox_id: &SandboxId,
        new_state: SandboxState,
        expected_states: &[SandboxState],
    ) -> StdResult<SandboxState, StoreError> {
        match ScriptedStoreControl::take_action(&self.control.update_if_state_actions) {
            StoreAction::Delegate => {
                self.inner
                    .update_state_if_state(sandbox_id, new_state, expected_states)
                    .await
            }
            StoreAction::Fail(err) => Err(err),
        }
    }

    async fn update_if_state<F>(
        &self,
        sandbox_id: &SandboxId,
        expected_states: &[SandboxState],
        update: F,
    ) -> StdResult<MetadataUpdateResult, StoreError>
    where
        F: FnOnce(&mut SandboxMetadata) + Send,
    {
        let result = match ScriptedStoreControl::take_action(&self.control.update_if_state_actions)
        {
            StoreAction::Delegate => {
                self.inner
                    .update_if_state(sandbox_id, expected_states, update)
                    .await
            }
            StoreAction::Fail(err) => Err(err),
        };

        if result.as_ref().is_ok_and(|update| {
            matches!(
                update.current.state,
                SandboxState::Pausing | SandboxState::Killing
            )
        }) {
            if let Some(gate) = self.control.take_claim_gate() {
                gate.claimed.wait().await;
                gate.release.wait().await;
            }
        }

        result
    }

    async fn get(&self, sandbox_id: &SandboxId) -> StdResult<Option<SandboxMetadata>, StoreError> {
        self.inner.get(sandbox_id).await
    }

    async fn remove(
        &self,
        sandbox_id: &SandboxId,
    ) -> StdResult<Option<SandboxMetadata>, StoreError> {
        self.inner.remove(sandbox_id).await
    }

    async fn list(&self) -> StdResult<Vec<std::sync::Arc<SandboxMetadata>>, StoreError> {
        self.inner.list().await
    }

    async fn list_with_callback<F>(&self, callback: F) -> StdResult<(), StoreError>
    where
        F: FnMut(&SandboxMetadata) + Send,
    {
        self.inner.list_with_callback(callback).await
    }

    async fn list_filtered(
        &self,
        filter: SandboxListFilter,
    ) -> StdResult<Vec<std::sync::Arc<SandboxMetadata>>, StoreError> {
        self.inner.list_filtered(filter).await
    }

    async fn count_filtered(&self, filter: SandboxListFilter) -> StdResult<usize, StoreError> {
        Ok(self.inner.count_filtered(filter).await?)
    }

    async fn list_expired(
        &self,
        now: std::time::SystemTime,
    ) -> StdResult<Vec<SandboxMetadata>, StoreError> {
        let expired = self.inner.list_expired(now).await?;
        if !expired.is_empty() {
            if let Some(gate) = self.control.list_gate() {
                gate.listed.wait().await;
                gate.release.wait().await;
            }
        }
        Ok(expired)
    }

    async fn list_ids(&self) -> StdResult<Vec<SandboxId>, StoreError> {
        self.inner.list_ids().await
    }

    async fn wait_while_in_states(
        &self,
        sandbox_id: &SandboxId,
        transitional_states: &[SandboxState],
    ) -> StdResult<Option<SandboxMetadata>, StoreError> {
        self.inner
            .wait_while_in_states(sandbox_id, transitional_states)
            .await
    }
}

enum WaitScript {
    Return(StdResult<Option<SandboxMetadata>, StoreError>),
}

struct ScriptedWaitStore {
    next_wait: Mutex<Option<WaitScript>>,
}

impl ScriptedWaitStore {
    fn with_wait(script: WaitScript) -> Self {
        Self {
            next_wait: Mutex::new(Some(script)),
        }
    }
}

struct ConflictOnUpdateStore {
    metadata: Mutex<Option<SandboxMetadata>>,
}

/// Mirrors `InMemoryMetadataStore::matches_filter` for the hand-rolled store
/// doubles below, so filtered listing/count tests exercise real semantics.
fn metadata_matches_filter(metadata: &SandboxMetadata, filter: &SandboxListFilter) -> bool {
    if filter.exclude_template_builders && metadata.template_builder {
        return false;
    }
    let state_matches = filter
        .states
        .as_ref()
        .is_none_or(|states| states.contains(&metadata.state));
    let excluded_state_matches = filter
        .excluded_states
        .as_ref()
        .is_some_and(|states| states.contains(&metadata.state));
    let started_after_matches = filter
        .started_after
        .is_none_or(|started_after| metadata.created_at >= started_after);
    let template_matches = filter.template.as_ref().is_none_or(|template| {
        metadata.snapshot_id == *template
            || metadata
                .snapshot_alias
                .as_deref()
                .is_some_and(|alias| alias == template)
    });
    let user_metadata_matches = filter.user_metadata.as_ref().is_none_or(|required| {
        metadata
            .user_metadata
            .as_ref()
            .is_some_and(|actual| required.iter().all(|(k, v)| actual.get(k) == Some(v)))
    });
    state_matches
        && !excluded_state_matches
        && started_after_matches
        && template_matches
        && user_metadata_matches
}

impl ConflictOnUpdateStore {
    fn new(metadata: SandboxMetadata) -> Self {
        Self {
            metadata: Mutex::new(Some(metadata)),
        }
    }
}

struct RaceBeforeUpdateStore {
    inner: InMemoryMetadataStore,
    injected: Mutex<bool>,
    injected_timeout: Duration,
}

impl RaceBeforeUpdateStore {
    fn new(injected_timeout: Duration) -> Self {
        Self {
            inner: InMemoryMetadataStore::new(),
            injected: Mutex::new(false),
            injected_timeout,
        }
    }
}

#[async_trait::async_trait]
impl MetadataStore for RaceBeforeUpdateStore {
    async fn add(&self, metadata: SandboxMetadata) -> StdResult<(), StoreError> {
        self.inner.add(metadata).await
    }

    async fn update(&self, metadata: SandboxMetadata) -> StdResult<(), StoreError> {
        self.inner.update(metadata).await
    }

    async fn update_state_if_state(
        &self,
        sandbox_id: &SandboxId,
        new_state: SandboxState,
        expected_states: &[SandboxState],
    ) -> StdResult<SandboxState, StoreError> {
        self.inner
            .update_state_if_state(sandbox_id, new_state, expected_states)
            .await
    }

    async fn update_if_state<F>(
        &self,
        sandbox_id: &SandboxId,
        expected_states: &[SandboxState],
        update: F,
    ) -> StdResult<MetadataUpdateResult, StoreError>
    where
        F: FnOnce(&mut SandboxMetadata) + Send,
    {
        let should_inject = {
            let mut injected = self.injected.lock().await;
            if *injected {
                false
            } else {
                *injected = true;
                true
            }
        };

        if should_inject {
            let injected_timeout = self.injected_timeout;
            self.inner
                .update_if_state(sandbox_id, expected_states, |metadata| {
                    metadata.set_timeout(Some(injected_timeout));
                })
                .await?;
        }

        self.inner
            .update_if_state(sandbox_id, expected_states, update)
            .await
    }

    async fn get(&self, sandbox_id: &SandboxId) -> StdResult<Option<SandboxMetadata>, StoreError> {
        self.inner.get(sandbox_id).await
    }

    async fn remove(
        &self,
        sandbox_id: &SandboxId,
    ) -> StdResult<Option<SandboxMetadata>, StoreError> {
        self.inner.remove(sandbox_id).await
    }

    async fn list_ids(&self) -> StdResult<Vec<SandboxId>, StoreError> {
        self.inner.list_ids().await
    }

    async fn list(&self) -> StdResult<Vec<std::sync::Arc<SandboxMetadata>>, StoreError> {
        self.inner.list().await
    }

    async fn list_with_callback<F>(&self, callback: F) -> StdResult<(), StoreError>
    where
        F: FnMut(&SandboxMetadata) + Send,
    {
        self.inner.list_with_callback(callback).await
    }

    async fn list_filtered(
        &self,
        filter: SandboxListFilter,
    ) -> StdResult<Vec<std::sync::Arc<SandboxMetadata>>, StoreError> {
        self.inner.list_filtered(filter).await
    }

    async fn count_filtered(&self, filter: SandboxListFilter) -> StdResult<usize, StoreError> {
        Ok(self.inner.count_filtered(filter).await?)
    }

    async fn list_expired(
        &self,
        now: std::time::SystemTime,
    ) -> StdResult<Vec<SandboxMetadata>, StoreError> {
        self.inner.list_expired(now).await
    }

    async fn wait_while_in_states(
        &self,
        sandbox_id: &SandboxId,
        transitional_states: &[SandboxState],
    ) -> StdResult<Option<SandboxMetadata>, StoreError> {
        self.inner
            .wait_while_in_states(sandbox_id, transitional_states)
            .await
    }
}

#[async_trait::async_trait]
impl MetadataStore for ConflictOnUpdateStore {
    async fn add(&self, metadata: SandboxMetadata) -> StdResult<(), StoreError> {
        *self.metadata.lock().await = Some(metadata);
        Ok(())
    }

    async fn update(&self, metadata: SandboxMetadata) -> StdResult<(), StoreError> {
        *self.metadata.lock().await = Some(metadata);
        Ok(())
    }

    async fn update_state_if_state(
        &self,
        _sandbox_id: &SandboxId,
        _new_state: SandboxState,
        _expected_states: &[SandboxState],
    ) -> StdResult<SandboxState, StoreError> {
        Err(StoreError::Backend {
            source: anyhow::anyhow!("unused in conflict test store"),
        })
    }

    async fn update_if_state<F>(
        &self,
        sandbox_id: &SandboxId,
        expected_states: &[SandboxState],
        _update: F,
    ) -> StdResult<MetadataUpdateResult, StoreError>
    where
        F: FnOnce(&mut SandboxMetadata) + Send,
    {
        let current =
            self.metadata
                .lock()
                .await
                .clone()
                .ok_or_else(|| StoreError::SandboxNotFound {
                    sandbox_id: *sandbox_id,
                })?;

        if !expected_states.contains(&current.state) {
            return Err(StoreError::StateConflict {
                sandbox_id: *sandbox_id,
                expected_states: expected_states.to_vec(),
                actual_state: current.state,
            });
        }

        Err(StoreError::StateConflict {
            sandbox_id: *sandbox_id,
            expected_states: expected_states.to_vec(),
            actual_state: SandboxState::Paused,
        })
    }

    async fn get(&self, _sandbox_id: &SandboxId) -> StdResult<Option<SandboxMetadata>, StoreError> {
        Ok(self.metadata.lock().await.clone())
    }

    async fn remove(
        &self,
        _sandbox_id: &SandboxId,
    ) -> StdResult<Option<SandboxMetadata>, StoreError> {
        Ok(self.metadata.lock().await.take())
    }

    async fn list_ids(&self) -> StdResult<Vec<SandboxId>, StoreError> {
        Ok(self
            .metadata
            .lock()
            .await
            .clone()
            .into_iter()
            .map(|metadata| metadata.id)
            .collect())
    }

    async fn list(&self) -> StdResult<Vec<std::sync::Arc<SandboxMetadata>>, StoreError> {
        Ok(self
            .metadata
            .lock()
            .await
            .clone()
            .into_iter()
            .map(std::sync::Arc::new)
            .collect())
    }

    async fn list_with_callback<F>(&self, mut callback: F) -> StdResult<(), StoreError>
    where
        F: FnMut(&SandboxMetadata) + Send,
    {
        if let Some(metadata) = self.metadata.lock().await.as_ref() {
            callback(metadata);
        }
        Ok(())
    }

    async fn list_filtered(
        &self,
        filter: SandboxListFilter,
    ) -> StdResult<Vec<std::sync::Arc<SandboxMetadata>>, StoreError> {
        Ok(self
            .metadata
            .lock()
            .await
            .clone()
            .into_iter()
            .filter(|metadata| metadata_matches_filter(metadata, &filter))
            .map(std::sync::Arc::new)
            .collect())
    }

    async fn count_filtered(&self, filter: SandboxListFilter) -> StdResult<usize, StoreError> {
        Ok(self.list_filtered(filter).await?.len())
    }

    async fn list_expired(
        &self,
        _now: std::time::SystemTime,
    ) -> StdResult<Vec<SandboxMetadata>, StoreError> {
        Ok(vec![])
    }

    async fn wait_while_in_states(
        &self,
        _sandbox_id: &SandboxId,
        _transitional_states: &[SandboxState],
    ) -> StdResult<Option<SandboxMetadata>, StoreError> {
        Ok(self.metadata.lock().await.clone())
    }
}

#[async_trait::async_trait]
impl MetadataStore for ScriptedWaitStore {
    async fn add(&self, _metadata: SandboxMetadata) -> StdResult<(), StoreError> {
        Ok(())
    }

    async fn update(&self, _metadata: SandboxMetadata) -> StdResult<(), StoreError> {
        Ok(())
    }

    async fn update_state_if_state(
        &self,
        _sandbox_id: &SandboxId,
        _new_state: SandboxState,
        _expected_states: &[SandboxState],
    ) -> StdResult<SandboxState, StoreError> {
        Err(StoreError::Backend {
            source: anyhow::anyhow!("unused in this test store"),
        })
    }

    async fn update_if_state<F>(
        &self,
        _sandbox_id: &SandboxId,
        _expected_states: &[SandboxState],
        _update: F,
    ) -> StdResult<MetadataUpdateResult, StoreError>
    where
        F: FnOnce(&mut SandboxMetadata) + Send,
    {
        Err(StoreError::Backend {
            source: anyhow::anyhow!("unused in this test store"),
        })
    }

    async fn get(&self, _sandbox_id: &SandboxId) -> StdResult<Option<SandboxMetadata>, StoreError> {
        Ok(None)
    }

    async fn remove(
        &self,
        _sandbox_id: &SandboxId,
    ) -> StdResult<Option<SandboxMetadata>, StoreError> {
        Ok(None)
    }

    async fn list_ids(&self) -> StdResult<Vec<SandboxId>, StoreError> {
        Ok(vec![])
    }

    async fn list(&self) -> StdResult<Vec<std::sync::Arc<SandboxMetadata>>, StoreError> {
        Ok(vec![])
    }

    async fn list_with_callback<F>(&self, _callback: F) -> StdResult<(), StoreError>
    where
        F: FnMut(&SandboxMetadata) + Send,
    {
        Ok(())
    }

    async fn list_filtered(
        &self,
        _filter: SandboxListFilter,
    ) -> StdResult<Vec<std::sync::Arc<SandboxMetadata>>, StoreError> {
        Ok(vec![])
    }

    async fn count_filtered(&self, filter: SandboxListFilter) -> StdResult<usize, StoreError> {
        Ok(self.list_filtered(filter).await?.len())
    }

    async fn list_expired(
        &self,
        _now: std::time::SystemTime,
    ) -> StdResult<Vec<SandboxMetadata>, StoreError> {
        Ok(vec![])
    }

    async fn wait_while_in_states(
        &self,
        _sandbox_id: &SandboxId,
        _transitional_states: &[SandboxState],
    ) -> StdResult<Option<SandboxMetadata>, StoreError> {
        let script = self
            .next_wait
            .lock()
            .await
            .take()
            .unwrap_or(WaitScript::Return(Ok(None)));
        match script {
            WaitScript::Return(result) => result,
        }
    }
}

#[tokio::test]
async fn with_in_memory_store_constructs_without_panic() {
    setup();
    let orchestrator = Orchestrator::with_in_memory_store().await;
    drop(orchestrator);
}

#[tokio::test]
async fn new_loads_persisted_sandboxes_into_store() -> Result<()> {
    setup();
    let sandbox_id = SandboxId::new();
    let mut paused = paused_resume_metadata(sandbox_id);
    paused.auto_resume = true;
    let persister = RecordingPersister::with_loaded(vec![paused.clone()]);

    let orchestrator = Orchestrator::new(
        InMemoryMetadataStore::new(),
        MockBackendFactory::new(),
        persister.clone(),
    )
    .await?;

    assert_eq!(persister.calls(), vec![RecordingCall::LoadAll]);
    let restored = orchestrator
        .get_sandbox(&sandbox_id)
        .await?
        .expect("persisted paused sandbox should be restored into metadata store");
    assert_eq!(restored.state, SandboxState::Paused);
    assert!(restored.paused_state.is_some());
    assert_eq!(
        orchestrator.proxy_lookup_for(&sandbox_id).await?,
        ProxyLookupResult::Paused { auto_resume: true }
    );
    assert_metrics_values(&orchestrator, 0, 0, 0, 0, 0, 0).await;
    Ok(())
}

#[test]
fn managed_seed_continuity_only_applies_to_token_protected_sandboxes() {
    let public_insecure = SandboxMetadata::default();
    assert!(!persisted_sandboxes_require_managed_seed(
        std::slice::from_ref(&public_insecure)
    ));

    let mut secure = public_insecure.clone();
    secure.secure = true;
    assert!(persisted_sandboxes_require_managed_seed(&[secure]));

    let mut private = public_insecure;
    private.network_policy.allow_public_traffic = false;
    assert!(persisted_sandboxes_require_managed_seed(&[private]));
}

#[tokio::test]
async fn new_returns_error_when_loading_persisted_sandboxes_fails() {
    setup();
    let persister = RecordingPersister::default();
    persister.fail_next(RecordingCall::LoadAll);

    let result = Orchestrator::new(
        InMemoryMetadataStore::new(),
        MockBackendFactory::new(),
        persister.clone(),
    )
    .await;

    let err = match result {
        Ok(_) => panic!("orchestrator construction should fail when persister load fails"),
        Err(err) => err,
    };
    assert!(matches!(
        err,
        OrchestratorError::SandboxPersistenceFailed(_)
    ));
    assert_eq!(persister.calls(), vec![RecordingCall::LoadAll]);
}

fn test_paused_state() -> &'static Arc<dyn PausedSandboxState> {
    static STATE: OnceLock<Arc<dyn PausedSandboxState>> = OnceLock::new();
    STATE.get_or_init(|| Arc::new(MockSnapshot::default()))
}

fn test_runnable_snapshot() -> &'static RunnableSnapshot {
    static SNAPSHOT: OnceLock<RunnableSnapshot> = OnceLock::new();
    SNAPSHOT.get_or_init(RunnableSnapshot::mock)
}

fn create_launch_plan_with_resources(sandbox_id: SandboxId) -> LaunchPlan {
    let transitional_metadata = SandboxMetadata {
        id: sandbox_id,
        state: SandboxState::Creating,
        ..Default::default()
    };
    LaunchPlan::for_create_from_snapshot(
        sandbox_id,
        Box::new(test_runnable_snapshot().clone()),
        SandboxLaunchConfig::default(),
        transitional_metadata,
        NewTimeout::Set(Duration::from_secs(15)),
    )
}

fn resume_launch_plan(sandbox_id: SandboxId) -> LaunchPlan {
    LaunchPlan::for_resume(
        sandbox_id,
        Arc::clone(test_paused_state()),
        NewTimeout::None,
        SandboxResources::default(),
        None,
        None,
    )
}

fn paused_resume_metadata(sandbox_id: SandboxId) -> SandboxMetadata {
    SandboxMetadata {
        id: sandbox_id,
        state: SandboxState::Paused,
        paused_state: Some(test_paused_state().clone()),
        ..Default::default()
    }
}

/// The expected `OrchestratorMetrics` snapshot for a state in which a single
/// `SandboxMetadata::default()`-shaped paused sandbox is the only entry in the
/// store: no active running / starting contributions, and one Paused sandbox
/// contributing its CPU / memory to the `paused_*` fields.
fn expected_metrics_with_one_paused_default() -> OrchestratorMetrics {
    let resources = SandboxResources::default();
    OrchestratorMetrics {
        paused_sandbox_count: 1,
        paused_allocated_cpu: resources.cpu_count,
        paused_allocated_memory_bytes: u64::from(resources.memory_mib) * 1024 * 1024,
        ..OrchestratorMetrics::default()
    }
}

async fn proxy_target_for<S, F, P>(
    orchestrator: &TestOrchestrator<S, F, P>,
    sandbox_id: &SandboxId,
) -> Result<Option<ProxyTarget>>
where
    S: MetadataStore + 'static,
    F: SandboxBackendFactory,
    P: SandboxPersister + 'static,
{
    Ok(match orchestrator.proxy_lookup_for(sandbox_id).await? {
        ProxyLookupResult::Ready(target) => Some(target),
        ProxyLookupResult::NotFound
        | ProxyLookupResult::Paused { .. }
        | ProxyLookupResult::Unavailable(_)
        | ProxyLookupResult::RouteMissing => None,
    })
}

async fn current_metrics<S, F, P>(orchestrator: &TestOrchestrator<S, F, P>) -> OrchestratorMetrics
where
    S: MetadataStore + 'static,
    F: SandboxBackendFactory,
    P: SandboxPersister + 'static,
{
    orchestrator
        .metrics_snapshot()
        .await
        .expect("metrics snapshot succeeds")
}

async fn assert_metrics_values<S, F, P>(
    orchestrator: &TestOrchestrator<S, F, P>,
    create_successes: u64,
    create_fails: u64,
    running_sandbox_count: u32,
    starting_sandbox_count: u32,
    allocated_cpu: u32,
    allocated_memory_mib: u32,
) where
    S: MetadataStore + 'static,
    F: SandboxBackendFactory,
    P: SandboxPersister + 'static,
{
    let metrics = current_metrics(orchestrator).await;
    assert_eq!(metrics.create_successes, create_successes);
    assert_eq!(metrics.create_fails, create_fails);
    assert_eq!(metrics.running_sandbox_count, running_sandbox_count);
    assert_eq!(metrics.starting_sandbox_count, starting_sandbox_count);
    assert_eq!(metrics.allocated_cpu, allocated_cpu);
    assert_eq!(
        metrics.allocated_memory_bytes,
        u64::from(allocated_memory_mib) * 1024 * 1024
    );
}

async fn assert_metrics_snapshot<S, F, P>(
    orchestrator: &TestOrchestrator<S, F, P>,
    expected: &OrchestratorMetrics,
) where
    S: MetadataStore + 'static,
    F: SandboxBackendFactory,
    P: SandboxPersister + 'static,
{
    assert_eq!(&current_metrics(orchestrator).await, expected);
}

#[tokio::test]
async fn proxy_target_for_only_returns_running_routes() {
    let orchestrator = make_orchestrator().await;
    let sandbox_id = SandboxId::new();
    let target = ProxyTarget::new(Ipv4Addr::new(10, 11, 0, 42));

    orchestrator
        .upsert_proxy_route(sandbox_id, target.clone())
        .await;
    assert_eq!(
        proxy_target_for(&orchestrator, &sandbox_id).await.unwrap(),
        Some(target)
    );
}

#[tokio::test]
async fn restore_proxy_route_republishes_running_target() {
    let orchestrator = make_orchestrator().await;
    let sandbox_id = SandboxId::new();
    let target = ProxyTarget::new(Ipv4Addr::new(10, 11, 0, 77));

    orchestrator
        .upsert_proxy_route(sandbox_id, target.clone())
        .await;

    let (_, removed) = orchestrator
        .detach_sandbox_handle_and_route(&sandbox_id)
        .await;
    assert!(proxy_target_for(&orchestrator, &sandbox_id)
        .await
        .unwrap()
        .is_none());

    orchestrator
        .restore_proxy_route(sandbox_id, removed, None)
        .await;
    assert_eq!(
        proxy_target_for(&orchestrator, &sandbox_id).await.unwrap(),
        Some(target)
    );
}

#[tokio::test]
async fn proxy_lookup_reports_route_missing_for_running_metadata_without_route() {
    let orchestrator = make_orchestrator().await;
    let sandbox_id = SandboxId::new();

    orchestrator
        .set_metadata_state_for_test(sandbox_id, SandboxState::Running)
        .await
        .unwrap();

    assert_eq!(
        orchestrator.proxy_lookup_for(&sandbox_id).await.unwrap(),
        ProxyLookupResult::RouteMissing
    );
}

#[tokio::test]
async fn proxy_lookup_reports_paused_for_paused_sandbox() {
    let orchestrator = make_orchestrator().await;
    let sandbox_id = SandboxId::new();

    orchestrator
        .set_metadata_state_for_test(sandbox_id, SandboxState::Paused)
        .await
        .unwrap();
    assert_eq!(
        orchestrator.proxy_lookup_for(&sandbox_id).await.unwrap(),
        ProxyLookupResult::Paused { auto_resume: false }
    );

    orchestrator
        .set_auto_resume_for_test(&sandbox_id, true)
        .await
        .unwrap();
    assert_eq!(
        orchestrator.proxy_lookup_for(&sandbox_id).await.unwrap(),
        ProxyLookupResult::Paused { auto_resume: true }
    );
}

#[tokio::test]
async fn cleanup_failed_launch_removes_created_running_metadata() {
    let orchestrator = make_orchestrator().await;
    let sandbox_id = SandboxId::new();
    let plan = create_launch_plan_with_resources(sandbox_id);
    let handle: SandboxHandle = Arc::new(Mutex::new(Box::new(MockSandboxBackend::new(Arc::new(
        MockBehavior::new(),
    )))));

    orchestrator
        .store
        .add(SandboxMetadata {
            id: sandbox_id,
            state: SandboxState::Running,
            ..Default::default()
        })
        .await
        .unwrap();

    orchestrator
        .cleanup_failed_launch(&plan, handle, FailedLaunchStage::RunningPersisted)
        .await;

    assert!(orchestrator.store.get(&sandbox_id).await.unwrap().is_none());
}

#[tokio::test]
async fn cleanup_failed_launch_restores_resume_metadata() {
    let orchestrator = make_orchestrator().await;
    let sandbox_id = SandboxId::new();
    let rollback_metadata = paused_resume_metadata(sandbox_id);
    let mut running_metadata = rollback_metadata.clone();
    running_metadata.state = SandboxState::Running;
    let plan = resume_launch_plan(sandbox_id);
    let handle: SandboxHandle = Arc::new(Mutex::new(Box::new(MockSandboxBackend::new(Arc::new(
        MockBehavior::new(),
    )))));

    orchestrator.store.add(running_metadata).await.unwrap();

    orchestrator
        .cleanup_failed_launch(&plan, handle, FailedLaunchStage::RunningPersisted)
        .await;

    assert_eq!(
        orchestrator
            .store
            .get(&sandbox_id)
            .await
            .unwrap()
            .unwrap()
            .state,
        SandboxState::Paused
    );
}

#[tokio::test]
async fn stale_handle_cannot_republish_running_proxy_route() {
    let orchestrator = make_orchestrator().await;
    let sandbox_id = SandboxId::new();
    let behavior = Arc::new(MockBehavior::new());
    let current_handle: SandboxHandle = Arc::new(Mutex::new(Box::new(MockSandboxBackend::new(
        behavior.clone(),
    ))));
    let stale_handle: SandboxHandle = Arc::new(Mutex::new(Box::new(MockSandboxBackend::new(
        behavior.clone(),
    ))));

    orchestrator
        .sandboxes
        .write()
        .await
        .insert(sandbox_id, current_handle);

    let published = orchestrator
        .upsert_proxy_route_if_current_handle(
            sandbox_id,
            &stale_handle,
            ProxyTarget::new(Ipv4Addr::new(10, 11, 0, 99)),
        )
        .await;

    assert!(!published);
    assert!(proxy_target_for(&orchestrator, &sandbox_id)
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn cleanup_failed_launch_does_not_remove_replacement_runtime_state() {
    let orchestrator = make_orchestrator().await;
    let sandbox_id = SandboxId::new();
    let plan = create_launch_plan_with_resources(sandbox_id);
    let stale_handle: SandboxHandle = Arc::new(Mutex::new(Box::new(MockSandboxBackend::new(
        Arc::new(MockBehavior::new()),
    ))));
    let replacement_handle: SandboxHandle = Arc::new(Mutex::new(Box::new(
        MockSandboxBackend::new(Arc::new(MockBehavior::new())),
    )));
    let replacement_target = ProxyTarget::new(Ipv4Addr::new(10, 11, 0, 42));

    orchestrator
        .store
        .add(SandboxMetadata {
            id: sandbox_id,
            state: SandboxState::Running,
            ..Default::default()
        })
        .await
        .unwrap();
    orchestrator
        .sandboxes
        .write()
        .await
        .insert(sandbox_id, replacement_handle.clone());
    orchestrator
        .upsert_proxy_route(sandbox_id, replacement_target.clone())
        .await;

    orchestrator
        .cleanup_failed_launch(&plan, stale_handle, FailedLaunchStage::RunningPersisted)
        .await;

    let current_handle = orchestrator
        .sandboxes
        .read()
        .await
        .get(&sandbox_id)
        .cloned()
        .expect("replacement handle should remain registered");
    assert!(Arc::ptr_eq(&current_handle, &replacement_handle));
    assert_eq!(
        proxy_target_for(&orchestrator, &sandbox_id).await.unwrap(),
        Some(replacement_target)
    );
    assert_eq!(
        orchestrator
            .store
            .get(&sandbox_id)
            .await
            .unwrap()
            .expect("running metadata should remain untouched")
            .state,
        SandboxState::Running
    );
}

fn create_request(
    timeout_secs: Option<u64>,
    user_metadata: &[(&str, &str)],
) -> CreateSandboxRequest {
    let user_metadata = if user_metadata.is_empty() {
        None
    } else {
        Some(
            user_metadata
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect::<HashMap<_, _>>(),
        )
    };

    CreateSandboxRequest {
        source: SandboxLaunchSource::Snapshot(Box::new(RunnableSnapshot::mock())),
        extra_drives: Vec::new(),
        captured_extra_drives: 0,
        timeout: timeout_secs.map(Duration::from_secs),
        timeout_action: SandboxTimeoutAction::Pause,
        user_metadata,
        env_vars: None,
        network_policy: SandboxNetworkPolicy::default(),
        custom_extension_params: None,
        volume_mounts: HashMap::new(),
        auto_resume: false,
        secure: false,
        request_key: None,
    }
}

fn write_local_commit_image_config(path: &Path, file: &Path, digest: &str, size: u64) {
    std::fs::create_dir_all(path.parent().expect("image config parent"))
        .expect("create image config dir");
    std::fs::write(
        path,
        serde_json::to_vec_pretty(&json!({
            "repoBlobUrl": "",
            "lowers": [{
                "file": file.display().to_string(),
                "digest": digest,
                "size": size
            }],
            "upper": {},
            "resultFile": ""
        }))
        .expect("serialize image config"),
    )
    .expect("write image config");
}

#[tokio::test]
async fn create_sandbox_from_image_uses_fresh_launch_metadata() -> Result<()> {
    setup();
    let behavior = Arc::new(MockBehavior::new());
    behavior.set_runtime_info(SandboxRuntimeInfo {
        rootfs_virtual_size: Some((3 * 1024 * 1024) + 1),
        ..Default::default()
    });
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(behavior)).await;
    let resources = SandboxResources {
        cpu_count: 2,
        memory_mib: 512,
        disk_size_mib: 1024,
    };
    let expected_resources = SandboxResources {
        disk_size_mib: 4,
        ..resources
    };
    let created = orchestrator
        .create_sandbox(CreateSandboxRequest {
            source: SandboxLaunchSource::Image {
                image_ref: "ubuntu:24.04".to_string(),
                overlaybd_config_path: PathBuf::from("/tmp/ubuntu-image.json"),
                context: Default::default(),
                resources: Some(resources),
                extra_drives: Vec::new(),
                extra_boot_args: None,
                image_configs: Box::new(ImageConfigs::new()),
            },
            extra_drives: Vec::new(),
            captured_extra_drives: 0,
            timeout: Some(Duration::from_secs(60)),
            timeout_action: SandboxTimeoutAction::Pause,
            user_metadata: None,
            env_vars: None,
            network_policy: SandboxNetworkPolicy::default(),
            custom_extension_params: None,
            volume_mounts: HashMap::new(),
            auto_resume: false,
            secure: false,
            request_key: None,
        })
        .await?;

    assert_eq!(created.state, SandboxState::Running);
    assert_eq!(created.snapshot_id, "ubuntu:24.04");
    assert_eq!(created.snapshot_alias, None);
    assert_eq!(created.resources, expected_resources);
    assert_proxy_ready(&orchestrator, &created.id).await?;
    Ok(())
}

type JournalOrchestrator =
    Orchestrator<InMemoryMetadataStore, MockBackendFactory, FileBackedSandboxPersister>;

fn make_orchestrator_with_create_journal(
    start_counter: Arc<AtomicUsize>,
) -> (Arc<JournalOrchestrator>, TempDir) {
    let temp = TempDir::new().expect("tempdir");
    let persister = FileBackedSandboxPersister::new_for_test(temp.path().to_path_buf());
    let behavior = Arc::new(MockBehavior::new());
    behavior.set_on_operation(
        MockOperation::StartNowait,
        Arc::new(move || {
            start_counter.fetch_add(1, Ordering::SeqCst);
        }),
    );
    let orchestrator = make_orchestrator_without_background_with_factory_and_persister(
        InMemoryMetadataStore::new(),
        MockBackendFactory::with_behavior(behavior),
        persister,
    );
    (orchestrator, temp)
}

fn keyed_create_request(key: &str, timeout_secs: u64) -> CreateSandboxRequest {
    let mut request = create_request(Some(timeout_secs), &[]);
    request.request_key = Some(key.to_string());
    request
}

#[tokio::test]
async fn idempotent_create_replay_returns_the_same_sandbox() -> Result<()> {
    setup();
    let starts = Arc::new(AtomicUsize::new(0));
    let (orchestrator, _temp) = make_orchestrator_with_create_journal(Arc::clone(&starts));
    let request = keyed_create_request("create-replay", 60);

    let first = orchestrator
        .create_sandbox_idempotent(request.clone())
        .await?;
    let replay = orchestrator.create_sandbox_idempotent(request).await?;

    assert_eq!(first.id, replay.id);
    assert_eq!(starts.load(Ordering::SeqCst), 1);
    assert_eq!(orchestrator.list_sandboxes().await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn idempotent_create_rejects_different_request_for_same_key() -> Result<()> {
    setup();
    let starts = Arc::new(AtomicUsize::new(0));
    let (orchestrator, _temp) = make_orchestrator_with_create_journal(Arc::clone(&starts));
    let mut request = keyed_create_request("create-conflict", 60);
    let first = orchestrator
        .create_sandbox_idempotent(request.clone())
        .await?;

    request.timeout = Some(Duration::from_secs(120));
    let error = orchestrator
        .create_sandbox_idempotent(request)
        .await
        .expect_err("a different request under the same key must conflict");

    assert!(matches!(
        error,
        OrchestratorError::CreateRequestShapeMismatch { .. }
    ));
    assert!(error
        .to_string()
        .contains("already journaled for a different request"));
    assert!(error.to_string().contains(first.id.to_string().as_str()));
    assert_eq!(starts.load(Ordering::SeqCst), 1);
    assert_eq!(orchestrator.list_sandboxes().await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn idempotent_create_does_not_relaunch_after_recorded_failure() -> Result<()> {
    setup();
    let temp = TempDir::new().expect("tempdir");
    let persister = FileBackedSandboxPersister::new_for_test(temp.path().to_path_buf());
    let starts = Arc::new(AtomicUsize::new(0));
    let behavior = Arc::new(MockBehavior::new());
    let counter = Arc::clone(&starts);
    behavior.set_on_operation(
        MockOperation::StartNowait,
        Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        }),
    );
    behavior.push_action(
        MockOperation::StartNowait,
        MockAction::Fail {
            message: "forced launch failure".to_string(),
        },
    );
    let orchestrator = make_orchestrator_without_background_with_factory_and_persister(
        InMemoryMetadataStore::new(),
        MockBackendFactory::with_behavior(behavior),
        persister,
    );
    let request = keyed_create_request("create-failed", 60);
    let fingerprint = create_request_fingerprint(&request)?;

    orchestrator
        .create_sandbox_idempotent(request.clone())
        .await
        .expect_err("launch failure should propagate");
    assert_eq!(starts.load(Ordering::SeqCst), 1);

    let replay = orchestrator
        .create_sandbox_idempotent(request)
        .await
        .expect_err("a failed create must not relaunch");
    assert!(matches!(
        replay,
        OrchestratorError::CreateRequestAlreadyFailed { .. }
    ));
    assert!(replay.to_string().contains("forced launch failure"));
    assert_eq!(starts.load(Ordering::SeqCst), 1);
    assert!(matches!(
        orchestrator
            .persister
            .reserve_create("create-failed", &fingerprint)
            .await?,
        CreateReservation::Failed { ref message, .. } if message.contains("forced launch failure")
    ));
    Ok(())
}

/// An in-flight duplicate is not a rejected request: retrying after the first
/// attempt settles either returns its sandbox or reports the recorded failure,
/// so it keeps the retryable operation conflict the API answers with 500.
#[tokio::test]
async fn idempotent_create_replay_while_launching_remains_an_operation_conflict() -> Result<()> {
    setup();
    let starts = Arc::new(AtomicUsize::new(0));
    let (orchestrator, _temp) = make_orchestrator_with_create_journal(Arc::clone(&starts));
    let request = keyed_create_request("create-launching", 60);
    let fingerprint = create_request_fingerprint(&request)?;
    let CreateReservation::Reserved { sandbox_id } = orchestrator
        .persister
        .reserve_create("create-launching", &fingerprint)
        .await?
    else {
        panic!("the first reservation must own the key");
    };
    orchestrator
        .persister
        .mark_create_launching("create-launching")
        .await?;

    let error = orchestrator
        .create_sandbox_idempotent(request)
        .await
        .expect_err("a create still in flight under the same key must conflict");

    assert!(matches!(
        error,
        OrchestratorError::SandboxOperationConflict { .. }
    ));
    assert!(error.to_string().contains(sandbox_id.to_string().as_str()));
    assert_eq!(starts.load(Ordering::SeqCst), 0);
    Ok(())
}

#[tokio::test]
async fn idempotent_create_replay_after_restart_launches_when_running_sandbox_was_lost(
) -> Result<()> {
    setup();
    let temp = TempDir::new().expect("tempdir");
    let records_root = temp.path().to_path_buf();
    // A crash leaves the running sandbox unpersisted, so the restarted process
    // has no sandbox for the journaled key.
    let first = {
        let orchestrator = make_orchestrator_without_background_with_factory_and_persister(
            InMemoryMetadataStore::new(),
            MockBackendFactory::new(),
            FileBackedSandboxPersister::new_for_test(records_root.clone()),
        );
        orchestrator
            .create_sandbox_idempotent(keyed_create_request("restart-running", 60))
            .await?
    };

    let restarted = Orchestrator::new(
        InMemoryMetadataStore::new(),
        MockBackendFactory::new(),
        FileBackedSandboxPersister::new_for_test(records_root),
    )
    .await?;
    assert!(restarted.get_sandbox(&first.id).await?.is_none());
    let replay = restarted
        .create_sandbox_idempotent(keyed_create_request("restart-running", 60))
        .await?;
    assert_ne!(replay.id, first.id);
    assert_eq!(replay.state, SandboxState::Running);
    Ok(())
}

#[tokio::test]
async fn idempotent_create_replay_after_restart_returns_restored_paused_sandbox() -> Result<()> {
    setup();
    let temp = TempDir::new().expect("tempdir");
    let records_root = temp.path().to_path_buf();
    // One request, so the replay fingerprints the same shape a second process
    // would deserialize from the same body.
    let request = keyed_create_request("restart-paused", 60);
    let first = {
        let orchestrator = make_orchestrator_without_background_with_factory_and_persister(
            InMemoryMetadataStore::new(),
            MockBackendFactory::new(),
            FileBackedSandboxPersister::new_for_test(records_root.clone()),
        );
        let created = orchestrator
            .create_sandbox_idempotent(request.clone())
            .await?;
        orchestrator.pause_sandbox(created.id).await?;
        created
    };

    let restarted = Orchestrator::new(
        InMemoryMetadataStore::new(),
        MockBackendFactory::new(),
        FileBackedSandboxPersister::new_for_test(records_root),
    )
    .await?;
    let replay = restarted.create_sandbox_idempotent(request).await?;
    assert_eq!(replay.id, first.id);
    assert_eq!(replay.state, SandboxState::Paused);
    Ok(())
}

#[tokio::test]
async fn idempotent_create_replay_after_restart_keeps_recorded_failure() -> Result<()> {
    setup();
    let temp = TempDir::new().expect("tempdir");
    let records_root = temp.path().to_path_buf();
    let request = keyed_create_request("restart-failed", 60);
    {
        let behavior = Arc::new(MockBehavior::new());
        behavior.push_action(
            MockOperation::StartNowait,
            MockAction::Fail {
                message: "forced launch failure".to_string(),
            },
        );
        let orchestrator = make_orchestrator_without_background_with_factory_and_persister(
            InMemoryMetadataStore::new(),
            MockBackendFactory::with_behavior(behavior),
            FileBackedSandboxPersister::new_for_test(records_root.clone()),
        );
        orchestrator
            .create_sandbox_idempotent(request.clone())
            .await
            .expect_err("launch failure should propagate");
    }

    let restarted = Orchestrator::new(
        InMemoryMetadataStore::new(),
        MockBackendFactory::new(),
        FileBackedSandboxPersister::new_for_test(records_root),
    )
    .await?;
    let replay = restarted
        .create_sandbox_idempotent(request)
        .await
        .expect_err("a failed create must not relaunch after a restart");
    assert!(matches!(
        replay,
        OrchestratorError::CreateRequestAlreadyFailed { .. }
    ));
    Ok(())
}

#[tokio::test]
async fn idempotent_create_replay_after_restart_relaunches_interrupted_creates() -> Result<()> {
    setup();
    let temp = TempDir::new().expect("tempdir");
    let records_root = temp.path().to_path_buf();
    // Journal entries left behind by a process that died mid-launch. Reusing the
    // requests keeps the fingerprint stable, as it is for one client body.
    let requests: Vec<CreateSandboxRequest> = ["restart-reserved", "restart-launching"]
        .into_iter()
        .map(|key| keyed_create_request(key, 60))
        .collect();
    {
        let orchestrator = make_orchestrator_without_background_with_factory_and_persister(
            InMemoryMetadataStore::new(),
            MockBackendFactory::new(),
            FileBackedSandboxPersister::new_for_test(records_root.clone()),
        );
        for request in &requests {
            let key = request.request_key.as_deref().expect("keyed request");
            let fingerprint = create_request_fingerprint(request)?;
            orchestrator
                .persister
                .reserve_create(key, &fingerprint)
                .await?;
        }
        orchestrator
            .persister
            .mark_create_launching("restart-launching")
            .await?;
    }

    let restarted = Orchestrator::new(
        InMemoryMetadataStore::new(),
        MockBackendFactory::new(),
        FileBackedSandboxPersister::new_for_test(records_root),
    )
    .await?;
    for request in requests {
        let sandbox = restarted.create_sandbox_idempotent(request).await?;
        assert_eq!(sandbox.state, SandboxState::Running);
    }
    Ok(())
}

#[tokio::test]
async fn idempotent_create_replay_after_delete_conflicts_until_restart() -> Result<()> {
    setup();
    let temp = TempDir::new().expect("tempdir");
    let records_root = temp.path().to_path_buf();
    let request = keyed_create_request("deleted-sandbox", 60);
    let orchestrator = make_orchestrator_without_background_with_factory_and_persister(
        InMemoryMetadataStore::new(),
        MockBackendFactory::new(),
        FileBackedSandboxPersister::new_for_test(records_root.clone()),
    );
    let created = orchestrator
        .create_sandbox_idempotent(request.clone())
        .await?;
    orchestrator.delete_sandbox(created.id).await?;
    // The journal still names the deleted sandbox, so the replay must not hand
    // it back; it is a conflict, not a fresh launch, until the next restart.
    let replay = orchestrator
        .create_sandbox_idempotent(request.clone())
        .await
        .expect_err("a replay must not return a deleted sandbox");
    assert!(matches!(
        replay,
        OrchestratorError::SandboxOperationConflict { .. }
    ));
    drop(orchestrator);

    let restarted = Orchestrator::new(
        InMemoryMetadataStore::new(),
        MockBackendFactory::new(),
        FileBackedSandboxPersister::new_for_test(records_root),
    )
    .await?;
    let fresh = restarted.create_sandbox_idempotent(request).await?;
    assert_ne!(fresh.id, created.id);
    assert_eq!(fresh.state, SandboxState::Running);
    Ok(())
}

#[tokio::test]
async fn pause_uses_runtime_config_when_source_config_was_evicted() -> Result<()> {
    setup();
    let temp = TempDir::new().expect("tempdir");
    let root_dir = temp.path().join("image-cache");
    let image_cache = Arc::new(ImageCacheService::from_resolved_config(
        ResolvedImageCacheConfig {
            commit_store: root_dir.join("commits"),
            remote_blocks_dir: root_dir.join("remote-blocks"),
            root_dir: root_dir.clone(),
            remote_blocks_size_gb: 10,
            capacity_bytes: None,
            open_evict_idle_secs: 600,
        },
    ));

    let source = temp.path().join("source.commit");
    std::fs::write(&source, b"paused").expect("write source commit");
    let commit_file = image_cache
        .import_hard_commit_trusted_descriptor(&source, "sha256:paused", 6)
        .await
        .expect("import paused commit");

    let source_config = root_dir.join("configs/source-image.json");
    let runtime_config = temp.path().join("runtime/image.json");
    write_local_commit_image_config(&source_config, &commit_file, "sha256:paused", 6);
    write_local_commit_image_config(&runtime_config, &commit_file, "sha256:paused", 6);

    let behavior = Arc::new(MockBehavior::new());
    behavior.set_source_config_paths(vec![source_config.clone()]);
    behavior.set_runtime_info(SandboxRuntimeInfo {
        runtime_artifacts: RuntimeArtifactSet::from_overlaybd_image_configs(vec![runtime_config]),
        ..Default::default()
    });
    let mut orchestrator = make_orchestrator_without_background_with_factory(
        InMemoryMetadataStore::new(),
        MockBackendFactory::with_behavior(behavior),
    );
    Arc::get_mut(&mut orchestrator)
        .expect("orchestrator should be uniquely owned")
        .image_refs = test_local_image_services_from_service(
        Arc::clone(&image_cache),
        None,
        Duration::from_secs(0),
    )
    .runtime_refs;

    let created = orchestrator
        .create_sandbox(create_request(Some(60), &[]))
        .await?;
    std::fs::remove_file(&source_config).expect("evict source config");

    orchestrator.pause_sandbox(created.id).await?;
    let running: Vec<(String, Vec<PathBuf>)> = orchestrator
        .collect_running_artifacts()
        .await
        .into_iter()
        .map(|(id, artifacts)| {
            (
                id.to_string(),
                artifacts.into_overlaybd_image_config_paths(),
            )
        })
        .collect();
    let summary = image_cache
        .run_maintenance(running, None, Duration::from_secs(0))
        .await
        .expect("run gc");

    assert_eq!(summary.collected, 0);
    assert!(commit_file.exists());
    assert!(
        summary.retained >= 1,
        "paused commit must be retained by its durable pin"
    );
    Ok(())
}

#[tokio::test]
async fn sandbox_network_policy_is_applied_and_persisted() -> Result<()> {
    setup();
    let behavior = Arc::new(MockBehavior::new());
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(Arc::clone(&behavior)))
            .await;
    let initial_policy = SandboxNetworkPolicy::new(
        false,
        BaseSandboxNetworkPolicy::Deny,
        SandboxNetworkEgressPolicy::new(
            Some(vec!["8.8.8.8".to_string()]),
            Some(vec!["203.0.113.0/24".to_string()]),
        )?,
    );
    let mut request = create_request(Some(60), &[]);
    request.network_policy = initial_policy.clone();

    let created = orchestrator.create_sandbox(request).await?;
    assert_eq!(created.network_policy, initial_policy);

    let updated_policy = SandboxNetworkPolicy::new(
        true,
        BaseSandboxNetworkPolicy::Allow,
        SandboxNetworkEgressPolicy::new(None, Some(vec!["198.51.100.0/24".to_string()]))?,
    );
    let expected_policy = SandboxNetworkPolicy::new(
        false,
        BaseSandboxNetworkPolicy::Allow,
        SandboxNetworkEgressPolicy::new(None, Some(vec!["198.51.100.0/24".to_string()]))?,
    );
    orchestrator
        .replace_sandbox_network_policy(created.id, updated_policy)
        .await?;
    assert_eq!(behavior.update_network_calls(), 1);

    let updated = orchestrator
        .get_sandbox(&created.id)
        .await?
        .expect("sandbox metadata should exist");
    assert_eq!(updated.network_policy, expected_policy);

    Ok(())
}

async fn wait_for_state(
    orchestrator: &Arc<TestOrchestrator>,
    sandbox_id: &SandboxId,
    expected: SandboxState,
) -> Result<SandboxMetadata> {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        let metadata = orchestrator
            .get_sandbox(sandbox_id)
            .await?
            .expect("sandbox metadata should exist while waiting for state");
        if metadata.state == expected {
            return Ok(metadata);
        }
        if std::time::Instant::now() >= deadline {
            return Err(anyhow::anyhow!(
                "sandbox {} did not reach {:?}, final state: {:?}",
                sandbox_id,
                expected,
                metadata.state
            )
            .into());
        }
        sleep(STATE_POLL_INTERVAL).await;
    }
}

async fn assert_proxy_ready<S, F, P>(
    orchestrator: &Arc<TestOrchestrator<S, F, P>>,
    sandbox_id: &SandboxId,
) -> Result<()>
where
    S: MetadataStore + 'static,
    F: SandboxBackendFactory,
    P: SandboxPersister + 'static,
{
    let lookup = orchestrator.proxy_lookup_for(sandbox_id).await?;
    assert!(
        matches!(lookup, ProxyLookupResult::Ready(_)),
        "expected proxy lookup Ready for sandbox {sandbox_id}, got {lookup:?}"
    );
    Ok(())
}

async fn assert_proxy_paused<S, F, P>(
    orchestrator: &Arc<TestOrchestrator<S, F, P>>,
    sandbox_id: &SandboxId,
) -> Result<()>
where
    S: MetadataStore + 'static,
    F: SandboxBackendFactory,
    P: SandboxPersister + 'static,
{
    let expected = ProxyLookupResult::Paused { auto_resume: false };
    let actual = orchestrator.proxy_lookup_for(sandbox_id).await?;
    assert_eq!(actual, expected);
    Ok(())
}

async fn assert_proxy_not_found<S, F, P>(
    orchestrator: &Arc<TestOrchestrator<S, F, P>>,
    sandbox_id: &SandboxId,
) -> Result<()>
where
    S: MetadataStore + 'static,
    F: SandboxBackendFactory,
    P: SandboxPersister + 'static,
{
    let actual = orchestrator.proxy_lookup_for(sandbox_id).await?;
    assert_eq!(actual, ProxyLookupResult::NotFound);
    Ok(())
}

#[tokio::test]
async fn wait_for_transition_maps_none_to_not_found() {
    setup();
    let orchestrator = make_orchestrator_without_background(ScriptedWaitStore::with_wait(
        WaitScript::Return(Ok(None)),
    ));
    let sandbox_id = SandboxId::new();

    let err = orchestrator
        .wait_for_transition(sandbox_id, SandboxState::Resuming)
        .await
        .expect_err("none from store wait should map to not found");
    assert!(matches!(err, OrchestratorError::SandboxNotFound(_)));
}

#[tokio::test]
async fn wait_for_transition_maps_store_error() {
    setup();
    let orchestrator = make_orchestrator_without_background(ScriptedWaitStore::with_wait(
        WaitScript::Return(Err(StoreError::Backend {
            source: anyhow::anyhow!("forced wait error"),
        })),
    ));
    let sandbox_id = SandboxId::new();

    let err = orchestrator
        .wait_for_transition(sandbox_id, SandboxState::Pausing)
        .await
        .expect_err("store wait error should bubble as store operation failure");
    assert!(matches!(err, OrchestratorError::StoreOperationFailed(_)));
}

#[tokio::test]
async fn join_concurrent_pause_maps_killing_to_not_found() {
    setup();
    let sandbox_id = SandboxId::new();
    let orchestrator = make_orchestrator_without_background(ScriptedWaitStore::with_wait(
        WaitScript::Return(Ok(Some(SandboxMetadata {
            id: sandbox_id,
            state: SandboxState::Killing,
            ..Default::default()
        }))),
    ));

    let err = orchestrator
        .join_concurrent_pause(sandbox_id)
        .await
        .expect_err("killing after joined pause should map to not found");
    assert!(matches!(err, OrchestratorError::SandboxNotFound(_)));
}

#[tokio::test]
async fn join_concurrent_resume_maps_unexpected_state() {
    setup();
    let sandbox_id = SandboxId::new();
    let orchestrator = make_orchestrator_without_background(ScriptedWaitStore::with_wait(
        WaitScript::Return(Ok(Some(SandboxMetadata {
            id: sandbox_id,
            state: SandboxState::Creating,
            ..Default::default()
        }))),
    ));

    let err = orchestrator
        .join_concurrent_resume(sandbox_id, NewTimeout::None, None, None)
        .await
        .expect_err("unexpected joined resume state should map to invalid state");
    assert!(matches!(
        err,
        OrchestratorError::InvalidSandboxState {
            state: SandboxState::Creating,
            ..
        }
    ));
}

#[tokio::test]
async fn pause_resume_transitions_and_is_idempotent() -> Result<()> {
    setup();
    let orchestrator = make_orchestrator().await;
    let case_id = Uuid::now_v7().to_string();
    let created = orchestrator
        .create_sandbox(create_request(Some(60), &[("case_id", case_id.as_str())]))
        .await?;
    let sandbox_id = created.id;
    assert_proxy_ready(&orchestrator, &sandbox_id).await?;
    assert_metrics_values(
        &orchestrator,
        1,
        0,
        1,
        0,
        created.resources.cpu_count,
        created.resources.memory_mib,
    )
    .await;

    orchestrator.pause_sandbox(sandbox_id).await?;
    assert_proxy_paused(&orchestrator, &sandbox_id).await?;

    let paused = orchestrator
        .get_sandbox(&sandbox_id)
        .await?
        .expect("sandbox metadata should exist after pause");
    assert_eq!(paused.state, SandboxState::Paused);
    assert_eq!(
        paused
            .user_metadata
            .as_ref()
            .and_then(|metadata| metadata.get("case_id"))
            .map(String::as_str),
        Some(case_id.as_str())
    );
    assert!(
        paused.paused_state.is_some(),
        "paused sandbox should persist paused state"
    );
    assert_metrics_values(&orchestrator, 1, 0, 0, 0, 0, 0).await;

    // Calling pause again while already paused should be idempotent.
    orchestrator.pause_sandbox(sandbox_id).await?;

    // keep_alive_for only supports RUNNING sandboxes.
    let keep_alive_error = orchestrator
        .keep_alive_for(sandbox_id, Some(Duration::from_secs(10)), true)
        .await
        .expect_err("keep_alive_for on paused sandbox should fail");
    assert!(matches!(
        keep_alive_error,
        OrchestratorError::InvalidSandboxState {
            state: SandboxState::Paused,
            ..
        }
    ));

    let resumed_metadata = orchestrator
        .resume_sandbox(sandbox_id, NewTimeout::Set(Duration::from_secs(90)))
        .await?;
    assert_eq!(resumed_metadata.state, SandboxState::Running);
    assert_eq!(resumed_metadata.timeout, Some(Duration::from_secs(90)));

    let resumed = orchestrator
        .get_sandbox(&sandbox_id)
        .await?
        .expect("sandbox metadata should exist after resume");
    assert_eq!(resumed.state, SandboxState::Running);
    assert_proxy_ready(&orchestrator, &sandbox_id).await?;
    assert_metrics_values(
        &orchestrator,
        1,
        0,
        1,
        0,
        created.resources.cpu_count,
        created.resources.memory_mib,
    )
    .await;

    // Calling resume again while already running should be idempotent.
    let resumed_metadata = orchestrator
        .resume_sandbox(sandbox_id, NewTimeout::Set(Duration::from_secs(120)))
        .await?;
    assert_eq!(resumed_metadata.state, SandboxState::Running);
    assert_eq!(resumed_metadata.timeout, Some(Duration::from_secs(120)));

    orchestrator.delete_sandbox(sandbox_id).await?;
    assert!(orchestrator.get_sandbox(&sandbox_id).await?.is_none());
    assert_proxy_not_found(&orchestrator, &sandbox_id).await?;
    assert_metrics_values(&orchestrator, 1, 0, 0, 0, 0, 0).await;

    Ok(())
}

#[tokio::test]
async fn pause_succeeds_and_releases_metrics_even_when_stop_fails_after_snapshot() -> Result<()> {
    setup();
    let behavior = Arc::new(MockBehavior::new());
    behavior.push_action(
        MockOperation::Stop,
        MockAction::Fail {
            message: "stop failed".to_string(),
        },
    );
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(behavior)).await;
    let created = orchestrator
        .create_sandbox(create_request(Some(60), &[]))
        .await?;

    orchestrator.pause_sandbox(created.id).await?;

    let paused = orchestrator
        .get_sandbox(&created.id)
        .await?
        .expect("sandbox should still exist after pause");
    assert_eq!(paused.state, SandboxState::Paused);

    // Resource metrics are derived from the current metadata state, so a
    // sandbox that is logically Paused no longer counts toward allocated
    // CPU/memory regardless of whether the backing VM `stop()` succeeded.
    assert_metrics_values(&orchestrator, 1, 0, 0, 0, 0, 0).await;
    Ok(())
}

#[tokio::test]
async fn pause_terminal_failure_removes_sandbox_and_metrics() -> Result<()> {
    setup();
    let behavior = Arc::new(MockBehavior::new());
    behavior.push_action(
        MockOperation::Pause,
        MockAction::FailTerminal {
            message: "restack succeeded but snapshot staging failed".to_string(),
        },
    );
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(behavior)).await;
    let created = orchestrator
        .create_sandbox(create_request(Some(60), &[]))
        .await?;
    let sandbox_id = created.id;

    let err = orchestrator
        .pause_sandbox(sandbox_id)
        .await
        .expect_err("pause should fail terminally");
    assert!(matches!(
        err,
        OrchestratorError::SandboxOperationFailed {
            operation: SandboxOperation::Pause,
            ..
        }
    ));

    assert!(
        orchestrator.get_sandbox(&sandbox_id).await?.is_none(),
        "terminal pause failure should remove sandbox metadata"
    );
    assert_proxy_not_found(&orchestrator, &sandbox_id).await?;
    assert_metrics_values(&orchestrator, 1, 0, 0, 0, 0, 0).await;
    Ok(())
}

#[tokio::test]
async fn pause_removes_handle_less_running_sandbox_and_releases_metrics() -> Result<()> {
    setup();
    let orchestrator = make_orchestrator().await;
    let created = orchestrator
        .create_sandbox(create_request(Some(60), &[("team", "missing-handle")]))
        .await?;
    let sandbox_id = created.id;

    assert_proxy_ready(&orchestrator, &sandbox_id).await?;
    assert_metrics_values(
        &orchestrator,
        1,
        0,
        1,
        0,
        created.resources.cpu_count,
        created.resources.memory_mib,
    )
    .await;

    let removed = orchestrator.sandboxes.write().await.remove(&sandbox_id);
    assert!(
        removed.is_some(),
        "created sandbox should have a registered runtime handle"
    );

    let err = orchestrator
        .pause_sandbox(sandbox_id)
        .await
        .expect_err("pause should fail when persisted running sandbox has no handle");
    assert!(matches!(err, OrchestratorError::SandboxNotFound(_)));

    assert!(
        orchestrator.get_sandbox(&sandbox_id).await?.is_none(),
        "handle-less running sandbox should be removed from the store"
    );
    assert_proxy_not_found(&orchestrator, &sandbox_id).await?;
    assert_metrics_values(&orchestrator, 1, 0, 0, 0, 0, 0).await;

    Ok(())
}

#[tokio::test]
async fn pause_persists_before_publishing_paused_metadata() -> Result<()> {
    setup();
    let persister = RecordingPersister::default();
    let orchestrator = make_orchestrator_without_background_with_factory_and_persister(
        InMemoryMetadataStore::new(),
        MockBackendFactory::new(),
        persister.clone(),
    );
    let created = orchestrator
        .create_sandbox(create_request(Some(60), &[("team", "pause-persist")]))
        .await?;

    orchestrator.pause_sandbox(created.id).await?;

    assert_eq!(
        persister.calls(),
        vec![
            RecordingCall::AllocateArtifactRoot,
            RecordingCall::PersistPaused
        ]
    );
    let metadata = orchestrator
        .get_sandbox(&created.id)
        .await?
        .expect("metadata should remain after pause");
    assert_eq!(metadata.state, SandboxState::Paused);
    Ok(())
}

#[tokio::test]
async fn pause_persistence_failure_rolls_back_to_running() -> Result<()> {
    setup();
    let persister = RecordingPersister::default();
    persister.fail_next(RecordingCall::PersistPaused);
    let orchestrator = make_orchestrator_without_background_with_factory_and_persister(
        InMemoryMetadataStore::new(),
        MockBackendFactory::new(),
        persister.clone(),
    );
    let created = orchestrator
        .create_sandbox(create_request(Some(60), &[("team", "pause-persist-fail")]))
        .await?;

    let err = orchestrator
        .pause_sandbox(created.id)
        .await
        .expect_err("pause should fail when persisted paused state cannot be written");

    assert!(matches!(err, OrchestratorError::InternalError(_)));
    assert_eq!(
        persister.calls(),
        vec![
            RecordingCall::AllocateArtifactRoot,
            RecordingCall::PersistPaused
        ]
    );
    let metadata = orchestrator
        .get_sandbox(&created.id)
        .await?
        .expect("metadata should remain after pause persistence failure");
    assert_eq!(metadata.state, SandboxState::Running);
    assert!(metadata.paused_state.is_none());
    assert_proxy_ready(&orchestrator, &created.id).await?;
    assert_metrics_values(
        &orchestrator,
        1,
        0,
        1,
        0,
        created.resources.cpu_count,
        created.resources.memory_mib,
    )
    .await;
    Ok(())
}

#[tokio::test]
async fn merge_metadata_sets_overwrites_and_is_idempotent() -> Result<()> {
    setup();
    let persister = RecordingPersister::default();
    let orchestrator = make_orchestrator_without_background_with_factory_and_persister(
        InMemoryMetadataStore::new(),
        MockBackendFactory::new(),
        persister.clone(),
    );
    let created = orchestrator
        .create_sandbox(create_request(Some(60), &[("team", "pool")]))
        .await?;
    persister.clear_calls();
    let patch: HashMap<String, String> = HashMap::from([
        ("owner".to_string(), "preloop".to_string()),
        // Overwrites the value set at create time.
        ("team".to_string(), "claimed".to_string()),
    ]);

    let merged = orchestrator
        .merge_sandbox_metadata(created.id, &patch, &[])
        .await?;

    let expected = HashMap::from([
        ("owner".to_string(), "preloop".to_string()),
        ("team".to_string(), "claimed".to_string()),
    ]);
    assert_eq!(merged.user_metadata, Some(expected.clone()));
    assert_eq!(persister.calls(), vec![RecordingCall::UpdateMetadata]);

    // Replaying the same body changes nothing.
    let repeated = orchestrator
        .merge_sandbox_metadata(created.id, &patch, &[])
        .await?;
    assert_eq!(repeated.user_metadata, Some(expected.clone()));

    let stored = orchestrator
        .get_sandbox(&created.id)
        .await?
        .expect("sandbox should remain after a metadata merge");
    assert_eq!(stored.user_metadata, Some(expected.clone()));

    // The listing filter sees the merged keys immediately.
    let filtered = orchestrator
        .list_sandboxes_filtered(SandboxListFilter {
            user_metadata: Some(HashMap::from([(
                "owner".to_string(),
                "preloop".to_string(),
            )])),
            ..SandboxListFilter::matches_all()
        })
        .await?;
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].id, created.id);
    Ok(())
}

#[tokio::test]
async fn merge_metadata_on_a_paused_sandbox_survives_a_restart() -> Result<()> {
    setup();
    let temp = TempDir::new().expect("tempdir");
    let records_root = temp.path().to_path_buf();

    // Scoped so the first orchestrator, and the RocksDB handle its persister
    // holds, are dropped before the "restarted" process opens the same records.
    let sandbox_id = {
        let orchestrator = make_orchestrator_without_background_with_factory_and_persister(
            InMemoryMetadataStore::new(),
            MockBackendFactory::new(),
            FileBackedSandboxPersister::new_for_test(records_root.clone()),
        );
        let created = orchestrator
            .create_sandbox(create_request(Some(60), &[("team", "pool")]))
            .await?;
        orchestrator.pause_sandbox(created.id).await?;
        orchestrator
            .merge_sandbox_metadata(
                created.id,
                &HashMap::from([("owner".to_string(), "preloop".to_string())]),
                &[],
            )
            .await?;
        created.id
    };

    let restarted = Orchestrator::new(
        InMemoryMetadataStore::new(),
        MockBackendFactory::new(),
        FileBackedSandboxPersister::new_for_test(records_root),
    )
    .await?;
    let restored = restarted
        .get_sandbox(&sandbox_id)
        .await?
        .expect("paused sandbox should be restored after a restart");
    assert_eq!(restored.state, SandboxState::Paused);
    let metadata = restored.user_metadata.expect("restored metadata");
    assert_eq!(metadata.get("owner").map(String::as_str), Some("preloop"));
    assert_eq!(metadata.get("team").map(String::as_str), Some("pool"));
    Ok(())
}

#[tokio::test]
async fn merge_metadata_rolls_back_when_persistence_fails() -> Result<()> {
    setup();
    let persister = RecordingPersister::default();
    let orchestrator = make_orchestrator_without_background_with_factory_and_persister(
        InMemoryMetadataStore::new(),
        MockBackendFactory::new(),
        persister.clone(),
    );
    let created = orchestrator
        .create_sandbox(create_request(Some(60), &[("team", "pool")]))
        .await?;
    persister.clear_calls();
    persister.fail_next(RecordingCall::UpdateMetadata);

    let error = orchestrator
        .merge_sandbox_metadata(
            created.id,
            &HashMap::from([("owner".to_string(), "preloop".to_string())]),
            &[],
        )
        .await
        .expect_err("a metadata merge must fail when it cannot be persisted");

    assert!(matches!(
        error,
        OrchestratorError::SandboxOperationFailed {
            operation: SandboxOperation::UpdateMetadata,
            ..
        }
    ));
    assert_eq!(persister.calls(), vec![RecordingCall::UpdateMetadata]);
    let stored = orchestrator
        .get_sandbox(&created.id)
        .await?
        .expect("sandbox should remain after a failed metadata merge");
    assert_eq!(
        stored.user_metadata,
        Some(HashMap::from([("team".to_string(), "pool".to_string())])),
        "the in-memory merge should be rolled back"
    );
    Ok(())
}

#[tokio::test]
async fn merge_metadata_rejects_unknown_and_transitional_sandboxes() -> Result<()> {
    setup();
    let persister = RecordingPersister::default();
    let orchestrator = make_orchestrator_without_background_with_factory_and_persister(
        InMemoryMetadataStore::new(),
        MockBackendFactory::new(),
        persister.clone(),
    );
    let created = orchestrator
        .create_sandbox(create_request(Some(60), &[]))
        .await?;
    persister.clear_calls();
    let patch = HashMap::from([("owner".to_string(), "preloop".to_string())]);

    let missing = SandboxId::new();
    let error = orchestrator
        .merge_sandbox_metadata(missing, &patch, &[])
        .await
        .expect_err("an unknown sandbox cannot take metadata");
    assert!(matches!(error, OrchestratorError::SandboxNotFound(id) if id == missing));

    for state in [
        SandboxState::Creating,
        SandboxState::Resuming,
        SandboxState::Killing,
    ] {
        orchestrator
            .store
            .update_state_if_state(&created.id, state, &[SandboxState::Running])
            .await?;
        let error = orchestrator
            .merge_sandbox_metadata(created.id, &patch, &[])
            .await
            .expect_err("a transitional sandbox cannot take metadata");
        assert!(
            matches!(error, OrchestratorError::SandboxOperationConflict { .. }),
            "unexpected error for {state:?}: {error}"
        );
        orchestrator
            .store
            .update_state_if_state(&created.id, SandboxState::Running, &[state])
            .await?;
    }

    assert!(persister.calls().is_empty());
    Ok(())
}

#[tokio::test]
async fn merge_metadata_enforces_the_metadata_limits() -> Result<()> {
    setup();
    let persister = RecordingPersister::default();
    let orchestrator = make_orchestrator_without_background_with_factory_and_persister(
        InMemoryMetadataStore::new(),
        MockBackendFactory::new(),
        persister.clone(),
    );
    let created = orchestrator
        .create_sandbox(create_request(Some(60), &[]))
        .await?;

    // Boundary values are accepted: a 128-byte key with a 1024-byte value.
    let long_key = "k".repeat(128);
    orchestrator
        .merge_sandbox_metadata(
            created.id,
            &HashMap::from([(long_key, "v".repeat(1024))]),
            &[],
        )
        .await?;

    for (patch, expected) in [
        (
            HashMap::from([("k".repeat(129), "value".to_string())]),
            "metadata key is 129 bytes",
        ),
        (
            HashMap::from([("key".to_string(), "v".repeat(1025))]),
            "metadata value for key 'key' is 1025 bytes",
        ),
    ] {
        let error = orchestrator
            .merge_sandbox_metadata(created.id, &patch, &[])
            .await
            .expect_err("an over-limit metadata merge must be rejected");
        assert!(
            matches!(error, OrchestratorError::InvalidMetadata { .. }),
            "unexpected error: {error}"
        );
        assert!(error.to_string().contains(expected), "{error}");
    }

    // The 64th entry fits, the 65th does not.
    let fills_the_limit: HashMap<String, String> = (0..63)
        .map(|index| (format!("key-{index}"), "value".to_string()))
        .collect();
    orchestrator
        .merge_sandbox_metadata(created.id, &fills_the_limit, &[])
        .await?;
    let stored = orchestrator
        .get_sandbox(&created.id)
        .await?
        .expect("sandbox should remain");
    assert_eq!(
        stored.user_metadata.map(|metadata| metadata.len()),
        Some(64)
    );

    let error = orchestrator
        .merge_sandbox_metadata(
            created.id,
            &HashMap::from([("overflow".to_string(), "value".to_string())]),
            &[],
        )
        .await
        .expect_err("a metadata merge past the entry limit must be rejected");
    assert!(matches!(error, OrchestratorError::InvalidMetadata { .. }));
    assert!(error.to_string().contains("65 entries"), "{error}");
    Ok(())
}

#[tokio::test]
async fn merge_metadata_removes_keys_before_setting_them() -> Result<()> {
    setup();
    let orchestrator = make_orchestrator_without_background_with_factory_and_persister(
        InMemoryMetadataStore::new(),
        MockBackendFactory::new(),
        RecordingPersister::default(),
    );
    let created = orchestrator
        .create_sandbox(create_request(
            Some(60),
            &[("team", "pool"), ("owner", "old")],
        ))
        .await?;

    // A key listed in both `remove` and `metadata` ends up set.
    let merged = orchestrator
        .merge_sandbox_metadata(
            created.id,
            &HashMap::from([("owner".to_string(), "new".to_string())]),
            &["owner".to_string(), "team".to_string()],
        )
        .await?;

    assert_eq!(
        merged.user_metadata,
        Some(HashMap::from([("owner".to_string(), "new".to_string())]))
    );
    Ok(())
}

#[tokio::test]
async fn merge_metadata_ignores_removing_keys_that_are_not_set() -> Result<()> {
    setup();
    let orchestrator = make_orchestrator_without_background_with_factory_and_persister(
        InMemoryMetadataStore::new(),
        MockBackendFactory::new(),
        RecordingPersister::default(),
    );
    let created = orchestrator
        .create_sandbox(create_request(Some(60), &[("team", "pool")]))
        .await?;
    let expected = HashMap::from([("team".to_string(), "pool".to_string())]);

    for _ in 0..2 {
        let merged = orchestrator
            .merge_sandbox_metadata(created.id, &HashMap::new(), &["never-set".to_string()])
            .await?;
        assert_eq!(merged.user_metadata, Some(expected.clone()));
    }
    Ok(())
}

#[tokio::test]
async fn merge_metadata_validates_remove_keys() -> Result<()> {
    setup();
    let persister = RecordingPersister::default();
    let orchestrator = make_orchestrator_without_background_with_factory_and_persister(
        InMemoryMetadataStore::new(),
        MockBackendFactory::new(),
        persister.clone(),
    );
    let created = orchestrator
        .create_sandbox(create_request(Some(60), &[]))
        .await?;
    persister.clear_calls();

    // Removal keys must be non-empty and at most 4096 bytes. They are not held
    // to the 128-byte limit of stored keys, so an oversized key can be deleted.
    for (remove, expected) in [
        (vec![String::new()], "remove key is empty"),
        (
            vec!["k".repeat(4097)],
            "remove key is 4097 bytes, the limit is 4096",
        ),
    ] {
        let error = orchestrator
            .merge_sandbox_metadata(created.id, &HashMap::new(), &remove)
            .await
            .expect_err("an invalid remove key must be rejected");
        assert!(
            matches!(error, OrchestratorError::InvalidMetadata { .. }),
            "unexpected error: {error}"
        );
        assert!(error.to_string().contains(expected), "{error}");
    }
    assert!(
        persister.calls().is_empty(),
        "rejected removals must not persist"
    );

    // The bound itself is accepted, and a key that is not set is a no-op.
    orchestrator
        .merge_sandbox_metadata(created.id, &HashMap::new(), &["k".repeat(4096)])
        .await?;
    Ok(())
}

#[tokio::test]
async fn merge_metadata_caps_the_remove_list_at_the_entry_limit() -> Result<()> {
    setup();
    let orchestrator = make_orchestrator_without_background_with_factory_and_persister(
        InMemoryMetadataStore::new(),
        MockBackendFactory::new(),
        RecordingPersister::default(),
    );
    let created = orchestrator
        .create_sandbox(create_request(Some(60), &[]))
        .await?;
    let removals: Vec<String> = (0..65).map(|index| format!("key-{index}")).collect();

    let error = orchestrator
        .merge_sandbox_metadata(created.id, &HashMap::new(), &removals)
        .await
        .expect_err("a remove list past the entry limit must be rejected");
    assert!(matches!(error, OrchestratorError::InvalidMetadata { .. }));
    assert!(
        error.to_string().contains("remove lists 65 keys"),
        "{error}"
    );

    orchestrator
        .merge_sandbox_metadata(created.id, &HashMap::new(), &removals[..64])
        .await?;
    Ok(())
}

#[tokio::test]
async fn merge_metadata_removes_a_legacy_oversized_key_so_later_merges_succeed() -> Result<()> {
    setup();
    let orchestrator = make_orchestrator_without_background_with_factory_and_persister(
        InMemoryMetadataStore::new(),
        MockBackendFactory::new(),
        RecordingPersister::default(),
    );
    // Orchestrator create does not limit metadata; the API does. This sandbox
    // stands in for one created before the limits were enforced.
    let legacy_key = "legacy-".repeat(20);
    assert!(legacy_key.len() > 128);
    let created = orchestrator
        .create_sandbox(create_request(
            Some(60),
            &[(legacy_key.as_str(), "old"), ("team", "pool")],
        ))
        .await?;
    let owner = HashMap::from([("owner".to_string(), "preloop".to_string())]);

    let error = orchestrator
        .merge_sandbox_metadata(created.id, &owner, &[])
        .await
        .expect_err("merges fail while the oversized key is stored");
    assert!(
        matches!(error, OrchestratorError::InvalidMetadata { .. }),
        "unexpected error: {error}"
    );

    orchestrator
        .merge_sandbox_metadata(
            created.id,
            &HashMap::new(),
            std::slice::from_ref(&legacy_key),
        )
        .await?;

    let merged = orchestrator
        .merge_sandbox_metadata(created.id, &owner, &[])
        .await?;
    assert_eq!(
        merged.user_metadata,
        Some(HashMap::from([
            ("owner".to_string(), "preloop".to_string()),
            ("team".to_string(), "pool".to_string()),
        ]))
    );
    Ok(())
}

/// A map that predates the entry limit can be repaired even when one request
/// cannot bring it under the limit: removal-only requests may shrink it while
/// it is still over.
#[tokio::test]
async fn merge_metadata_shrinks_a_legacy_over_limit_map_in_batches() -> Result<()> {
    setup();
    let orchestrator = make_orchestrator().await;
    let legacy: HashMap<String, String> = (0..129)
        .map(|index| (format!("legacy-{index}"), "value".to_string()))
        .collect();
    let mut request = create_request(Some(60), &[]);
    request.user_metadata = Some(legacy);
    let created = orchestrator.create_sandbox(request).await?;
    orchestrator.pause_sandbox(created.id).await?;

    // A merge that leaves the map over the limit is still rejected.
    let err = orchestrator
        .merge_sandbox_metadata(
            created.id,
            &HashMap::from([("team".to_string(), "pool".to_string())]),
            &[],
        )
        .await
        .expect_err("a merge that keeps the map over the limit must be rejected");
    assert!(
        matches!(err, OrchestratorError::InvalidMetadata { .. }),
        "unexpected error: {err:?}"
    );

    // A removal-only request that removes nothing makes no progress.
    let err = orchestrator
        .merge_sandbox_metadata(created.id, &HashMap::new(), &["missing".to_string()])
        .await
        .expect_err("a removal-only request that removes nothing must be rejected");
    assert!(
        matches!(err, OrchestratorError::InvalidMetadata { .. }),
        "unexpected error: {err:?}"
    );

    // Two 64-key batches repair the 129-entry map, and the first of them ends
    // still above the 64-entry limit.
    let mut removed = 0;
    while removed < 129 {
        let batch: Vec<String> = (removed..(removed + 64).min(129))
            .map(|index| format!("legacy-{index}"))
            .collect();
        let merged = orchestrator
            .merge_sandbox_metadata(created.id, &HashMap::new(), &batch)
            .await?;
        removed += batch.len();
        assert_eq!(
            merged.user_metadata.as_ref().map(HashMap::len),
            Some(129 - removed)
        );
    }
    assert_eq!(
        orchestrator
            .get_sandbox(&created.id)
            .await?
            .expect("sandbox should remain after the removals")
            .user_metadata,
        Some(HashMap::new())
    );

    orchestrator.delete_sandbox(created.id).await?;
    Ok(())
}

#[tokio::test]
async fn merge_metadata_removal_survives_a_pause_and_restart() -> Result<()> {
    setup();
    let temp = TempDir::new().expect("tempdir");
    let records_root = temp.path().to_path_buf();

    let sandbox_id = {
        let orchestrator = make_orchestrator_without_background_with_factory_and_persister(
            InMemoryMetadataStore::new(),
            MockBackendFactory::new(),
            FileBackedSandboxPersister::new_for_test(records_root.clone()),
        );
        let created = orchestrator
            .create_sandbox(create_request(
                Some(60),
                &[("team", "pool"), ("preloop.attr.run", "run-1")],
            ))
            .await?;
        orchestrator.pause_sandbox(created.id).await?;
        orchestrator
            .merge_sandbox_metadata(
                created.id,
                &HashMap::new(),
                &["preloop.attr.run".to_string()],
            )
            .await?;
        created.id
    };

    let restarted = Orchestrator::new(
        InMemoryMetadataStore::new(),
        MockBackendFactory::new(),
        FileBackedSandboxPersister::new_for_test(records_root),
    )
    .await?;
    let restored = restarted
        .get_sandbox(&sandbox_id)
        .await?
        .expect("paused sandbox should be restored after a restart");
    assert_eq!(
        restored.user_metadata,
        Some(HashMap::from([("team".to_string(), "pool".to_string())]))
    );
    Ok(())
}

#[tokio::test]
async fn merge_metadata_counts_the_merged_map_after_removals() -> Result<()> {
    setup();
    let orchestrator = make_orchestrator_without_background_with_factory_and_persister(
        InMemoryMetadataStore::new(),
        MockBackendFactory::new(),
        RecordingPersister::default(),
    );
    let created = orchestrator
        .create_sandbox(create_request(Some(60), &[]))
        .await?;
    let fills_the_limit: HashMap<String, String> = (0..64)
        .map(|index| (format!("key-{index}"), "value".to_string()))
        .collect();
    orchestrator
        .merge_sandbox_metadata(created.id, &fills_the_limit, &[])
        .await?;

    let one_more = HashMap::from([("extra".to_string(), "value".to_string())]);
    let error = orchestrator
        .merge_sandbox_metadata(created.id, &one_more, &[])
        .await
        .expect_err("a 65th entry must be rejected");
    assert!(matches!(error, OrchestratorError::InvalidMetadata { .. }));

    // Removing a key in the same request makes room for the new one.
    let merged = orchestrator
        .merge_sandbox_metadata(created.id, &one_more, &["key-0".to_string()])
        .await?;
    assert_eq!(
        merged.user_metadata.map(|metadata| metadata.len()),
        Some(64)
    );
    Ok(())
}

#[tokio::test]
async fn fork_children_do_not_inherit_preloop_attr_labels() -> Result<()> {
    setup();
    let behavior = Arc::new(MockBehavior::new());
    behavior.push_action(MockOperation::Build, MockAction::Succeed);
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(Arc::clone(&behavior)))
            .await;
    let source = orchestrator
        .create_sandbox(create_request(Some(60), &[("team", "batch")]))
        .await?;
    orchestrator
        .merge_sandbox_metadata(
            source.id,
            &HashMap::from([
                ("preloop.attr.run".to_string(), "run-1".to_string()),
                ("preloop.attr.job".to_string(), "job-1".to_string()),
            ]),
            &[],
        )
        .await?;

    let outcomes = orchestrator
        .fork_sandbox(source.id, 2, NewTimeout::UseExisting)
        .await?;
    let children = outcomes.into_iter().collect::<StdResult<Vec<_>, _>>()?;
    assert_eq!(children.len(), 2);
    for child in &children {
        // Ordinary labels still follow the fork; the claim's labels do not.
        assert_eq!(
            child.user_metadata,
            Some(HashMap::from([("team".to_string(), "batch".to_string())]))
        );
    }

    let source_after = orchestrator
        .get_sandbox(&source.id)
        .await?
        .expect("source sandbox should remain after the fork");
    assert_eq!(
        source_after
            .user_metadata
            .as_ref()
            .and_then(|metadata| metadata.get("preloop.attr.run"))
            .map(String::as_str),
        Some("run-1")
    );
    Ok(())
}

#[test]
fn preloop_attr_labels_are_selected_by_prefix() {
    let metadata = HashMap::from([
        ("preloop.attr.run".to_string(), "run-1".to_string()),
        ("preloop.attr.attempt".to_string(), "2".to_string()),
        // Shares a stem with the prefix but is not under it.
        ("preloop.attributes".to_string(), "kept".to_string()),
        ("team".to_string(), "pool".to_string()),
    ]);

    assert_eq!(
        preloop_attrs_log_value(
            metadata
                .iter()
                .map(|(key, value)| (key.as_str(), value.as_str()))
        )
        .as_deref(),
        Some("preloop.attr.attempt=2 preloop.attr.run=run-1")
    );
    assert_eq!(
        preloop_attrs_log_value(std::iter::empty::<(&str, &str)>()),
        None
    );
    assert_eq!(
        without_preloop_attrs(Some(&metadata)),
        Some(HashMap::from([
            ("preloop.attributes".to_string(), "kept".to_string()),
            ("team".to_string(), "pool".to_string()),
        ]))
    );
    assert_eq!(without_preloop_attrs(None), None);
}

/// A caller-controlled label cannot read as several labels or as another log
/// line: the field's separators and control characters are escaped.
#[test]
fn preloop_attr_labels_escape_forged_separators() {
    let metadata = HashMap::from([
        (
            "preloop.attr.forged".to_string(),
            "value preloop.attr.other=injected".to_string(),
        ),
        (
            "preloop.attr.newline".to_string(),
            "value\nlevel=ERROR".to_string(),
        ),
    ]);

    assert_eq!(
        preloop_attrs_log_value(
            metadata
                .iter()
                .map(|(key, value)| (key.as_str(), value.as_str()))
        )
        .as_deref(),
        Some(
            r"preloop.attr.forged=value\u{20}preloop.attr.other\u{3d}injected preloop.attr.newline=value\nlevel\u{3d}ERROR"
        )
    );
}

#[tokio::test]
async fn merge_metadata_concurrent_merges_all_survive_a_restart() -> Result<()> {
    setup();
    let temp = TempDir::new().expect("tempdir");
    let records_root = temp.path().to_path_buf();

    let sandbox_id = {
        let orchestrator = make_orchestrator_without_background_with_factory_and_persister(
            InMemoryMetadataStore::new(),
            MockBackendFactory::new(),
            FileBackedSandboxPersister::new_for_test(records_root.clone()),
        );
        let created = orchestrator
            .create_sandbox(create_request(Some(60), &[("team", "pool")]))
            .await?;
        orchestrator.pause_sandbox(created.id).await?;

        // Each merge writes the record after updating memory. Serialized, the
        // last write holds every key; unserialized, an earlier write could land
        // last and drop keys from disk while memory still has them.
        let merges = (0..8).map(|index| {
            let patch = HashMap::from([(format!("key-{index}"), format!("value-{index}"))]);
            let orchestrator = &orchestrator;
            async move {
                orchestrator
                    .merge_sandbox_metadata(created.id, &patch, &[])
                    .await
            }
        });
        for merged in futures::future::join_all(merges).await {
            merged?;
        }
        let in_memory = orchestrator
            .get_sandbox(&created.id)
            .await?
            .and_then(|metadata| metadata.user_metadata)
            .expect("metadata should be present after merges");
        assert_eq!(in_memory.len(), 9);
        created.id
    };

    let restarted = Orchestrator::new(
        InMemoryMetadataStore::new(),
        MockBackendFactory::new(),
        FileBackedSandboxPersister::new_for_test(records_root),
    )
    .await?;
    let restored = restarted
        .get_sandbox(&sandbox_id)
        .await?
        .and_then(|metadata| metadata.user_metadata)
        .expect("metadata should survive the restart");
    for index in 0..8 {
        assert_eq!(
            restored.get(&format!("key-{index}")),
            Some(&format!("value-{index}"))
        );
    }
    assert_eq!(restored.get("team").map(String::as_str), Some("pool"));
    Ok(())
}

#[tokio::test]
async fn merge_metadata_on_a_running_sandbox_is_persisted_by_a_shutdown_pause() -> Result<()> {
    setup();
    let temp = TempDir::new().expect("tempdir");
    let records_root = temp.path().to_path_buf();

    let sandbox_id = {
        let orchestrator = make_orchestrator_without_background_with_factory_and_persister(
            InMemoryMetadataStore::new(),
            MockBackendFactory::new(),
            FileBackedSandboxPersister::new_for_test(records_root.clone()),
        );
        let created = orchestrator
            .create_sandbox(create_request(Some(60), &[("team", "pool")]))
            .await?;
        orchestrator
            .merge_sandbox_metadata(
                created.id,
                &HashMap::from([("owner".to_string(), "preloop".to_string())]),
                &[],
            )
            .await?;
        // A running sandbox has no persisted record of its own. Shutdown pauses
        // it, and that pause persists the merged metadata.
        orchestrator.shutdown().await?;
        created.id
    };

    let restarted = Orchestrator::new(
        InMemoryMetadataStore::new(),
        MockBackendFactory::new(),
        FileBackedSandboxPersister::new_for_test(records_root),
    )
    .await?;
    let restored = restarted
        .get_sandbox(&sandbox_id)
        .await?
        .expect("the shut-down sandbox should be restored as paused");
    assert_eq!(restored.state, SandboxState::Paused);
    let metadata = restored.user_metadata.expect("restored metadata");
    assert_eq!(metadata.get("owner").map(String::as_str), Some("preloop"));
    Ok(())
}

#[tokio::test]
async fn pause_artifact_root_allocation_failure_restores_running_for_retry() -> Result<()> {
    setup();
    let persister = RecordingPersister::default();
    persister.fail_next(RecordingCall::AllocateArtifactRoot);
    let runtime_artifacts =
        RuntimeArtifactSet::from_overlaybd_image_configs(vec![PathBuf::from("runtime/image.json")]);
    let behavior = Arc::new(MockBehavior::new());
    behavior.set_runtime_info(SandboxRuntimeInfo {
        runtime_artifacts: runtime_artifacts.clone(),
        ..Default::default()
    });
    let mut orchestrator = make_orchestrator_without_background_with_factory_and_persister(
        InMemoryMetadataStore::new(),
        MockBackendFactory::with_behavior(behavior),
        persister.clone(),
    );
    let image_refs = Arc::new(RecordingRuntimeImageRefs::default());
    Arc::get_mut(&mut orchestrator)
        .expect("orchestrator should be uniquely owned")
        .image_refs = image_refs.clone();

    let created = orchestrator
        .create_sandbox(create_request(Some(60), &[("team", "pause-allocate-fail")]))
        .await?;
    let sandbox_id = created.id;

    let err = orchestrator
        .pause_sandbox(sandbox_id)
        .await
        .expect_err("pause should fail when artifact-root allocation fails");
    assert!(matches!(
        err,
        OrchestratorError::SandboxPersistenceFailed(_)
    ));

    let running = orchestrator
        .get_sandbox(&sandbox_id)
        .await?
        .expect("metadata should remain after allocation failure");
    assert_eq!(running.state, SandboxState::Running);
    assert!(running.paused_state.is_none());
    assert!(
        orchestrator
            .sandboxes
            .read()
            .await
            .contains_key(&sandbox_id),
        "allocation failure must not detach the runtime handle"
    );
    assert_proxy_ready(&orchestrator, &sandbox_id).await?;
    assert_metrics_values(
        &orchestrator,
        1,
        0,
        1,
        0,
        created.resources.cpu_count,
        created.resources.memory_mib,
    )
    .await;
    assert_eq!(
        image_refs.pinned(),
        vec![
            (
                RuntimeImageOwner::StartingSandbox(sandbox_id),
                RuntimeArtifactSet::empty(),
            ),
            (
                RuntimeImageOwner::PausedSandbox(sandbox_id),
                runtime_artifacts.clone(),
            ),
        ]
    );
    assert_eq!(
        image_refs.unpinned(),
        vec![
            RuntimeImageOwner::StartingSandbox(sandbox_id),
            RuntimeImageOwner::PausedSandbox(sandbox_id),
        ]
    );
    assert_eq!(persister.calls(), vec![RecordingCall::AllocateArtifactRoot]);

    orchestrator.pause_sandbox(sandbox_id).await?;
    let paused = orchestrator
        .get_sandbox(&sandbox_id)
        .await?
        .expect("metadata should remain after retry");
    assert_eq!(paused.state, SandboxState::Paused);
    assert!(paused.paused_state.is_some());
    assert_proxy_paused(&orchestrator, &sandbox_id).await?;
    assert_eq!(
        persister.calls(),
        vec![
            RecordingCall::AllocateArtifactRoot,
            RecordingCall::AllocateArtifactRoot,
            RecordingCall::PersistPaused,
        ]
    );

    orchestrator.delete_sandbox(sandbox_id).await?;
    Ok(())
}

#[tokio::test]
async fn capture_snapshot_returns_snapshot_and_preserves_running_sandbox() -> Result<()> {
    setup();
    let orchestrator = make_orchestrator().await;
    let created = orchestrator
        .create_sandbox(create_request(Some(60), &[("team", "snapshot-success")]))
        .await?;
    let sandbox_id = created.id;

    let result = orchestrator.capture_snapshot(sandbox_id).await?;
    assert_eq!(result.metadata.id, sandbox_id);
    assert_eq!(result.metadata.state, SandboxState::Running);
    assert!(
        result
            .captured_snapshot
            .downcast_artifacts_ref::<crate::sandbox::mock::MockCapturedSnapshot>()
            .is_some(),
        "capture_snapshot should return the backend-provided snapshot payload"
    );

    let persisted = orchestrator
        .get_sandbox(&sandbox_id)
        .await?
        .expect("sandbox metadata should still exist after snapshot capture");
    assert_eq!(persisted.state, SandboxState::Running);
    assert_proxy_ready(&orchestrator, &sandbox_id).await?;
    assert_metrics_values(
        &orchestrator,
        1,
        0,
        1,
        0,
        created.resources.cpu_count,
        created.resources.memory_mib,
    )
    .await;

    orchestrator.delete_sandbox(sandbox_id).await?;
    Ok(())
}

#[tokio::test]
async fn configured_runtime_versions_uses_the_resolved_kernel_when_unset() {
    setup();
    let config = crate::cfg::ConfigManager::global_config();
    assert!(
        config.kernel.version.is_none(),
        "the bundled test config must leave [kernel] version unset"
    );
    let versions = super::configured_runtime_versions().await;
    let image = crate::sandbox::DefaultKernel::resolve(config);
    assert_eq!(
        versions.kernel_version,
        image
            .release
            .unwrap_or_else(|| config.resolved_kernel_version().to_string())
    );
    assert_ne!(versions.kernel_version, "unknown");
    assert_eq!(
        versions.firecracker_version,
        config.bundled_firecracker_version()
    );
    assert_ne!(versions.firecracker_version, "unknown");
}

#[tokio::test]
async fn capture_snapshot_records_probed_runtime_versions() -> Result<()> {
    setup();
    let probed = SnapshotRuntimeVersions::new(
        "6.18.0-preloop3".to_string(),
        "1.16.1-preloop1".to_string(),
        "0.5.15".to_string(),
        "0.1.1".to_string(),
    )
    .with_vsock_relay(true);
    let behavior = Arc::new(MockBehavior::new());
    behavior.set_capture_runtime_versions(probed);
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(behavior)).await;
    let created = orchestrator
        .create_sandbox(create_request(None, &[("team", "capture-probe")]))
        .await?;

    let result = orchestrator.capture_snapshot(created.id).await?;
    assert_eq!(
        result.metadata.runtime_versions.kernel_version,
        "6.18.0-preloop3"
    );
    assert!(result.metadata.runtime_versions.vsock_relay);

    let mut manifest = result.captured_snapshot.manifest().clone();
    manifest.vsock = Some(crate::sandbox::vsock::VsockDevice::standard());
    crate::sandbox::vsock::policy::ensure_snapshot_supported(
        true,
        "6.18.0-preloop3",
        &manifest,
        &result.metadata.runtime_versions,
    )
    .expect("required-mode admission must accept probed capture metadata");

    orchestrator.delete_sandbox(created.id).await?;
    Ok(())
}

#[tokio::test]
async fn capture_snapshot_keeps_configured_versions_when_probe_returns_none() -> Result<()> {
    setup();
    let orchestrator = make_orchestrator().await;
    let created = orchestrator
        .create_sandbox(create_request(None, &[("team", "capture-probe-none")]))
        .await?;
    let expected = orchestrator
        .get_sandbox(&created.id)
        .await?
        .expect("sandbox metadata after create")
        .runtime_versions;

    let result = orchestrator.capture_snapshot(created.id).await?;
    assert_eq!(
        result.metadata.runtime_versions.kernel_version,
        expected.kernel_version
    );
    assert_eq!(
        result.metadata.runtime_versions.firecracker_version,
        expected.firecracker_version
    );
    assert_eq!(
        result.metadata.runtime_versions.envd_version,
        expected.envd_version
    );
    assert_eq!(
        result.metadata.runtime_versions.tools_drive_version,
        expected.tools_drive_version
    );
    assert!(!result.metadata.runtime_versions.vsock_relay);

    orchestrator.delete_sandbox(created.id).await?;
    Ok(())
}

#[tokio::test]
async fn capture_snapshot_recoverable_failure_rolls_back_to_running_and_allows_retry() -> Result<()>
{
    setup();
    let behavior = Arc::new(MockBehavior::new());
    behavior.push_action(
        MockOperation::Snapshot,
        MockAction::Fail {
            message: "snapshot staging failed".to_string(),
        },
    );
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(behavior)).await;
    let created = orchestrator
        .create_sandbox(create_request(Some(60), &[("team", "snapshot-retry")]))
        .await?;
    let sandbox_id = created.id;
    let baseline_metrics = current_metrics(&orchestrator).await;

    let err = orchestrator
        .capture_snapshot(sandbox_id)
        .await
        .expect_err("recoverable snapshot failure should be returned to the caller");
    assert!(matches!(
        err,
        OrchestratorError::SandboxOperationFailed {
            operation: SandboxOperation::Snapshot,
            ..
        }
    ));

    let persisted = orchestrator
        .get_sandbox(&sandbox_id)
        .await?
        .expect("sandbox metadata should remain after recoverable snapshot failure");
    assert_eq!(persisted.state, SandboxState::Running);
    assert_proxy_ready(&orchestrator, &sandbox_id).await?;
    assert_metrics_snapshot(&orchestrator, &baseline_metrics).await;

    let retry = orchestrator.capture_snapshot(sandbox_id).await?;
    assert_eq!(retry.metadata.state, SandboxState::Running);
    assert!(
        retry
            .captured_snapshot
            .downcast_artifacts_ref::<crate::sandbox::mock::MockCapturedSnapshot>()
            .is_some(),
        "retry should produce a captured snapshot"
    );

    orchestrator.delete_sandbox(sandbox_id).await?;
    Ok(())
}

#[tokio::test]
async fn capture_snapshot_terminal_failure_removes_sandbox_and_releases_metrics() -> Result<()> {
    setup();
    let behavior = Arc::new(MockBehavior::new());
    behavior.push_action(
        MockOperation::Snapshot,
        MockAction::FailTerminal {
            message: "snapshot capture became unrecoverable".to_string(),
        },
    );
    behavior.push_action(
        MockOperation::Stop,
        MockAction::Fail {
            message: "stop failed after terminal snapshot error".to_string(),
        },
    );
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(behavior)).await;
    let created = orchestrator
        .create_sandbox(create_request(Some(60), &[("team", "snapshot-terminal")]))
        .await?;
    let sandbox_id = created.id;

    let err = orchestrator
        .capture_snapshot(sandbox_id)
        .await
        .expect_err("terminal snapshot failure should fail the operation");
    assert!(matches!(
        err,
        OrchestratorError::SandboxOperationFailed {
            operation: SandboxOperation::Snapshot,
            ..
        }
    ));

    assert!(
        orchestrator.get_sandbox(&sandbox_id).await?.is_none(),
        "terminal snapshot failure should remove sandbox metadata"
    );
    assert_proxy_not_found(&orchestrator, &sandbox_id).await?;
    assert_metrics_values(&orchestrator, 1, 0, 0, 0, 0, 0).await;
    Ok(())
}

#[tokio::test]
async fn capture_snapshot_without_runtime_handle_removes_sandbox_and_releases_metrics() -> Result<()>
{
    setup();
    let orchestrator = make_orchestrator().await;
    let created = orchestrator
        .create_sandbox(create_request(
            Some(60),
            &[("team", "snapshot-missing-handle")],
        ))
        .await?;
    let sandbox_id = created.id;
    assert_proxy_ready(&orchestrator, &sandbox_id).await?;
    assert_metrics_values(
        &orchestrator,
        1,
        0,
        1,
        0,
        created.resources.cpu_count,
        created.resources.memory_mib,
    )
    .await;

    let removed = orchestrator.sandboxes.write().await.remove(&sandbox_id);
    assert!(
        removed.is_some(),
        "created sandbox should have a registered runtime handle"
    );

    let err = orchestrator
        .capture_snapshot(sandbox_id)
        .await
        .expect_err("capture_snapshot should fail when persisted running sandbox has no handle");
    assert!(matches!(err, OrchestratorError::SandboxNotFound(_)));

    assert!(
        orchestrator.get_sandbox(&sandbox_id).await?.is_none(),
        "handle-less running sandbox should be removed from the store"
    );
    assert_proxy_not_found(&orchestrator, &sandbox_id).await?;
    assert_metrics_values(&orchestrator, 1, 0, 0, 0, 0, 0).await;
    Ok(())
}

#[tokio::test]
async fn capture_snapshot_rejects_non_running_states() -> Result<()> {
    setup();
    let orchestrator = make_orchestrator().await;
    let created = orchestrator
        .create_sandbox(create_request(
            Some(60),
            &[("team", "snapshot-invalid-state")],
        ))
        .await?;
    let sandbox_id = created.id;
    orchestrator.pause_sandbox(sandbox_id).await?;

    let err = orchestrator
        .capture_snapshot(sandbox_id)
        .await
        .expect_err("capture_snapshot should reject paused sandboxes");
    assert!(matches!(
        err,
        OrchestratorError::InvalidSandboxState {
            sandbox_id: id,
            state: SandboxState::Paused,
        } if id == sandbox_id
    ));

    Ok(())
}

#[tokio::test]
async fn capture_snapshot_maps_killing_state_to_not_found() -> Result<()> {
    setup();
    let orchestrator = make_orchestrator().await;
    let sandbox_id = SandboxId::new();
    orchestrator
        .set_metadata_state_for_test(sandbox_id, SandboxState::Killing)
        .await?;

    let err = orchestrator
        .capture_snapshot(sandbox_id)
        .await
        .expect_err("capture_snapshot should treat killing sandboxes as gone");
    assert!(matches!(err, OrchestratorError::SandboxNotFound(id) if id == sandbox_id));

    Ok(())
}

#[tokio::test]
async fn resume_sandbox_build_failure_does_not_subtract_metrics_that_were_never_added() -> Result<()>
{
    setup();
    let behavior = Arc::new(MockBehavior::new());
    behavior.push_action(
        MockOperation::BuildFromPausedState,
        MockAction::Fail {
            message: "resume build failed".to_string(),
        },
    );
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(behavior)).await;

    let running = orchestrator
        .create_sandbox(create_request(Some(60), &[]))
        .await?;

    let paused_id = SandboxId::new();
    orchestrator
        .store
        .add(SandboxMetadata {
            id: paused_id,
            state: SandboxState::Paused,
            paused_state: Some(test_paused_state().clone()),
            ..Default::default()
        })
        .await?;

    // Capture the baseline *after* introducing the paused sandbox so the
    // expected snapshot reflects its paused_* contribution; the test then
    // asserts that a failed resume leaves both running and paused
    // contributions untouched.
    let baseline_metrics = current_metrics(&orchestrator).await;

    let err = orchestrator
        .resume_sandbox(paused_id, NewTimeout::None)
        .await
        .expect_err("resume should fail when building from paused state fails");
    assert!(matches!(
        err,
        OrchestratorError::SandboxOperationFailed {
            operation: SandboxOperation::Build,
            ..
        }
    ));

    assert_metrics_snapshot(&orchestrator, &baseline_metrics).await;

    let still_running = orchestrator
        .get_sandbox(&running.id)
        .await?
        .expect("baseline running sandbox should remain present");
    assert_eq!(still_running.state, SandboxState::Running);
    Ok(())
}

#[tokio::test]
async fn orchestrator_proxy_lookup_tracks_create_pause_resume_delete_lifecycle() -> Result<()> {
    setup();
    let orchestrator = make_orchestrator().await;
    let case_id = Uuid::now_v7().to_string();
    let created = orchestrator
        .create_sandbox(create_request(Some(60), &[("case_id", case_id.as_str())]))
        .await?;
    let sandbox_id = created.id;
    assert_metrics_values(
        &orchestrator,
        1,
        0,
        1,
        0,
        created.resources.cpu_count,
        created.resources.memory_mib,
    )
    .await;
    assert_proxy_ready(&orchestrator, &sandbox_id).await?;

    orchestrator.pause_sandbox(sandbox_id).await?;
    assert_metrics_values(&orchestrator, 1, 0, 0, 0, 0, 0).await;
    assert_proxy_paused(&orchestrator, &sandbox_id).await?;

    orchestrator
        .resume_sandbox(sandbox_id, NewTimeout::UseExisting)
        .await?;
    assert_metrics_values(
        &orchestrator,
        1,
        0,
        1,
        0,
        created.resources.cpu_count,
        created.resources.memory_mib,
    )
    .await;
    assert_proxy_ready(&orchestrator, &sandbox_id).await?;

    orchestrator.delete_sandbox(sandbox_id).await?;
    assert_metrics_values(&orchestrator, 1, 0, 0, 0, 0, 0).await;
    assert_proxy_not_found(&orchestrator, &sandbox_id).await?;

    Ok(())
}

// ── Concurrent state-modification tests ──────────────────────────────────────
//
// These tests exercise the wait-for-transitional-state logic in
// `pause_sandbox`, `resume_sandbox`, `delete_sandbox`, and `keep_alive_for`.
// Multiple tasks race to modify the same sandbox concurrently; the orchestrator
// must serialise the operations correctly and return consistent results to every
// caller rather than returning stale/incorrect states or errors.

/// Spawning N concurrent `pause_sandbox` calls on the same running sandbox
/// must result in every caller receiving `Ok(())` and the sandbox ending up in
/// the `Paused` state exactly once.
#[tokio::test]
async fn orchestrator_concurrent_pause_calls_all_succeed() -> Result<()> {
    setup();
    let behavior = Arc::new(MockBehavior::new());
    behavior.push_action(
        MockOperation::Pause,
        MockAction::SucceedAfter(Duration::from_millis(200)),
    );
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(behavior)).await;
    let case_id = Uuid::now_v7().to_string();
    let created = orchestrator
        .create_sandbox(create_request(Some(60), &[("case_id", case_id.as_str())]))
        .await?;
    let sandbox_id = created.id;
    assert_metrics_values(
        &orchestrator,
        1,
        0,
        1,
        0,
        created.resources.cpu_count,
        created.resources.memory_mib,
    )
    .await;

    // Spawn 3 concurrent pause calls.  At most one will win the
    // Running → Pausing CAS; the others will detect the Pausing state and
    // wait until the winner finishes, then observe Paused and return Ok(()).
    const N: usize = 3;
    let handles: Vec<_> = (0..N)
        .map(|_| {
            let orch = Arc::clone(&orchestrator);
            let id = sandbox_id;
            tokio::spawn(async move { orch.pause_sandbox(id).await })
        })
        .collect();

    for (i, handle) in handles.into_iter().enumerate() {
        handle
            .await
            .unwrap_or_else(|e| panic!("pause task {i} panicked: {e}"))
            .unwrap_or_else(|e| panic!("concurrent pause call {i} failed: {e}"));
    }

    // All callers returned Ok(()); the sandbox must now be Paused.
    let metadata = orchestrator
        .get_sandbox(&sandbox_id)
        .await?
        .expect("sandbox should still exist after concurrent pauses");
    assert_eq!(
        metadata.state,
        SandboxState::Paused,
        "sandbox should be Paused after all concurrent pause calls complete"
    );
    assert_metrics_values(&orchestrator, 1, 0, 0, 0, 0, 0).await;
    assert_proxy_paused(&orchestrator, &sandbox_id).await?;

    orchestrator.delete_sandbox(sandbox_id).await?;
    assert!(orchestrator.get_sandbox(&sandbox_id).await?.is_none());
    assert_metrics_values(&orchestrator, 1, 0, 0, 0, 0, 0).await;
    assert_proxy_not_found(&orchestrator, &sandbox_id).await?;

    Ok(())
}

/// Spawning N concurrent `resume_sandbox` calls on the same paused sandbox
/// must result in every caller receiving metadata with state `Running` and the
/// sandbox ending up running.
#[tokio::test]
async fn orchestrator_concurrent_resume_calls_all_return_running() -> Result<()> {
    setup();
    let behavior = Arc::new(MockBehavior::new());
    behavior.push_action(
        MockOperation::BuildFromPausedState,
        MockAction::SucceedAfter(Duration::from_millis(200)),
    );
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(behavior)).await;
    let case_id = Uuid::now_v7().to_string();
    let created = orchestrator
        .create_sandbox(create_request(Some(60), &[("case_id", case_id.as_str())]))
        .await?;
    let sandbox_id = created.id;
    assert_metrics_values(
        &orchestrator,
        1,
        0,
        1,
        0,
        created.resources.cpu_count,
        created.resources.memory_mib,
    )
    .await;

    // Put the sandbox into Paused state first.
    orchestrator.pause_sandbox(sandbox_id).await?;
    assert_metrics_values(&orchestrator, 1, 0, 0, 0, 0, 0).await;
    assert_eq!(
        orchestrator.get_sandbox(&sandbox_id).await?.unwrap().state,
        SandboxState::Paused
    );

    // Spawn 3 concurrent resume calls, each requesting the same timeout.
    const N: usize = 3;
    let handles: Vec<_> = (0..N)
        .map(|_| {
            let orch = Arc::clone(&orchestrator);
            let id = sandbox_id;
            tokio::spawn(async move { orch.resume_sandbox(id, NewTimeout::UseExisting).await })
        })
        .collect();

    for (i, handle) in handles.into_iter().enumerate() {
        let metadata = handle
            .await
            .unwrap_or_else(|e| panic!("resume task {i} panicked: {e}"))
            .unwrap_or_else(|e| panic!("concurrent resume call {i} failed: {e}"));

        assert!(
            matches!(metadata.state, SandboxState::Running),
            "resume call {i} should return running metadata"
        );
    }

    // The sandbox must be Running after all callers complete.
    let final_state = wait_for_state(&orchestrator, &sandbox_id, SandboxState::Running)
        .await?
        .state;
    assert_eq!(
        final_state,
        SandboxState::Running,
        "sandbox should be Running after all concurrent resume calls complete"
    );
    assert_metrics_values(
        &orchestrator,
        1,
        0,
        1,
        0,
        created.resources.cpu_count,
        created.resources.memory_mib,
    )
    .await;
    assert_proxy_ready(&orchestrator, &sandbox_id).await?;

    orchestrator.delete_sandbox(sandbox_id).await?;
    assert!(orchestrator.get_sandbox(&sandbox_id).await?.is_none());
    assert_metrics_values(&orchestrator, 1, 0, 0, 0, 0, 0).await;
    assert_proxy_not_found(&orchestrator, &sandbox_id).await?;

    Ok(())
}

/// Spawning N concurrent `delete_sandbox` calls on the same sandbox must
/// result in every caller returning `Ok(())` or `SandboxNotFound`, and
/// the sandbox being absent afterwards.
#[tokio::test]
async fn orchestrator_concurrent_delete_calls_are_idempotent() -> Result<()> {
    setup();
    let behavior = Arc::new(MockBehavior::new());
    behavior.push_action(
        MockOperation::Stop,
        MockAction::SucceedAfter(Duration::from_millis(200)),
    );
    let stopping = Arc::new(tokio::sync::Notify::new());
    let notify = stopping.clone();
    behavior.set_on_operation(MockOperation::Stop, Arc::new(move || notify.notify_one()));
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(behavior.clone())).await;
    let case_id = Uuid::now_v7().to_string();
    let mut request = create_request(Some(60), &[("case_id", case_id.as_str())]);
    request
        .volume_mounts
        .insert("/data".to_owned(), "volume".to_owned());
    let created = orchestrator.create_sandbox(request).await?;
    let sandbox_id = created.id;
    assert_metrics_values(
        &orchestrator,
        1,
        0,
        1,
        0,
        created.resources.cpu_count,
        created.resources.memory_mib,
    )
    .await;

    // Cancel the first request while stop is pending. Its owned cleanup must
    // finish, and other deleters must not remove metadata in the meantime.
    let first = {
        let orchestrator = orchestrator.clone();
        tokio::spawn(async move { orchestrator.delete_sandbox(sandbox_id).await })
    };
    tokio::time::timeout(Duration::from_secs(2), stopping.notified())
        .await
        .unwrap();
    first.abort();

    // Spawn 3 concurrent delete calls.
    const N: usize = 3;
    let handles: Vec<_> = (0..N)
        .map(|_| {
            let orch = Arc::clone(&orchestrator);
            let id = sandbox_id;
            tokio::spawn(async move { orch.delete_sandbox(id).await })
        })
        .collect();

    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(
        orchestrator.get_sandbox(&sandbox_id).await?.unwrap().state,
        SandboxState::Killing
    );
    for (i, handle) in handles.into_iter().enumerate() {
        let outcome = handle
            .await
            .unwrap_or_else(|e| panic!("delete task {i} panicked: {e}"));
        // The first caller performs the real teardown and returns Ok(()).
        // Later callers may find the sandbox already gone and receive
        // SandboxNotFound — that is also an acceptable outcome.
        assert!(
            outcome.is_ok() || matches!(outcome, Err(OrchestratorError::SandboxNotFound(_))),
            "concurrent delete {i} should succeed or report SandboxNotFound, got: {outcome:?}"
        );
    }

    // Sandbox must be gone after all callers complete.
    assert!(
        orchestrator.get_sandbox(&sandbox_id).await?.is_none(),
        "sandbox should be removed after concurrent deletes complete"
    );
    assert_metrics_values(&orchestrator, 1, 0, 0, 0, 0, 0).await;
    assert_proxy_not_found(&orchestrator, &sandbox_id).await?;
    assert_eq!(behavior.stop_calls(), 1);

    Ok(())
}

/// `keep_alive_for` called concurrently with `resume_sandbox` must never
/// surface transitional states to the caller.
///
/// Accepted outcomes:
/// - `Ok(_)` — `keep_alive_for` saw `Running` (or waited and observed
///   `Running` after the resume completed).
/// - `Err(InvalidSandboxState { state: Paused })` — `keep_alive_for` ran
///   before `resume_sandbox` had a chance to set `Resuming`; the sandbox was
///   still paused.
///
/// Forbidden outcome:
/// - `Err(InvalidSandboxState { state: Resuming })` — means `keep_alive_for`
///   returned without waiting.
#[tokio::test]
async fn orchestrator_keep_alive_during_resume_never_reports_resuming_state() -> Result<()> {
    setup();
    let behavior = Arc::new(MockBehavior::new());
    behavior.push_action(
        MockOperation::BuildFromPausedState,
        MockAction::SucceedAfter(Duration::from_millis(200)),
    );
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(behavior)).await;
    let case_id = Uuid::now_v7().to_string();
    let created = orchestrator
        .create_sandbox(create_request(Some(60), &[("case_id", case_id.as_str())]))
        .await?;
    let sandbox_id = created.id;

    orchestrator.pause_sandbox(sandbox_id).await?;
    assert_metrics_values(&orchestrator, 1, 0, 0, 0, 0, 0).await;

    // Race resume_sandbox against keep_alive_for.  The exact winner of the
    // race is non-deterministic, but the forbidden outcome is clear.
    let orch_resume = Arc::clone(&orchestrator);
    let orch_ka = Arc::clone(&orchestrator);

    let resume_handle = tokio::spawn(async move {
        orch_resume
            .resume_sandbox(sandbox_id, NewTimeout::UseExisting)
            .await
    });
    let keep_alive_handle = tokio::spawn(async move {
        orch_ka
            .keep_alive_for(sandbox_id, Some(Duration::from_secs(120)), true)
            .await
    });

    let (resume_result, ka_result) = tokio::join!(resume_handle, keep_alive_handle);

    resume_result
        .expect("resume task should not panic")
        .expect("resume_sandbox should always succeed");

    let ka_outcome = ka_result.expect("keep_alive task should not panic");

    // The one outcome that must NEVER happen: returning Resuming as the
    // conflicting state.  Without the fix this would be returned because
    // keep_alive_for did not wait for the Resuming transition.
    if let Err(ref e) = ka_outcome {
        assert!(
            !matches!(
                e,
                OrchestratorError::InvalidSandboxState {
                    state: SandboxState::Resuming,
                    ..
                }
            ),
            "keep_alive_for must not return InvalidSandboxState{{Resuming}}; \
             it should wait for the transition to complete instead"
        );
    }

    // After both futures settle the sandbox must be Running.
    let final_state = orchestrator
        .get_sandbox(&sandbox_id)
        .await?
        .expect("sandbox should still exist")
        .state;
    assert_eq!(
        final_state,
        SandboxState::Running,
        "sandbox must be Running after resume completes"
    );
    assert_metrics_values(
        &orchestrator,
        1,
        0,
        1,
        0,
        created.resources.cpu_count,
        created.resources.memory_mib,
    )
    .await;
    assert_proxy_ready(&orchestrator, &sandbox_id).await?;

    orchestrator.delete_sandbox(sandbox_id).await?;
    assert!(orchestrator.get_sandbox(&sandbox_id).await?.is_none());
    assert_metrics_values(&orchestrator, 1, 0, 0, 0, 0, 0).await;
    assert_proxy_not_found(&orchestrator, &sandbox_id).await?;

    Ok(())
}

/// Calling `delete_sandbox` concurrently with an in-progress `pause_sandbox`
/// must be safe: the delete waits for the pause to leave its `Pausing`
/// transitional state before acquiring `Killing`, so the two operations
/// never corrupt each other's state writes.
///
/// The invariant under test: regardless of which operation wins the race, the
/// sandbox is cleanly removed by the time both futures complete.
#[tokio::test]
async fn orchestrator_delete_during_pause_completes_cleanly() -> Result<()> {
    setup();
    let behavior = Arc::new(MockBehavior::new());
    behavior.push_action(
        MockOperation::Pause,
        MockAction::SucceedAfter(Duration::from_millis(200)),
    );
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(behavior)).await;
    let case_id = Uuid::now_v7().to_string();
    let created = orchestrator
        .create_sandbox(create_request(Some(60), &[("case_id", case_id.as_str())]))
        .await?;
    let sandbox_id = created.id;
    assert_metrics_values(
        &orchestrator,
        1,
        0,
        1,
        0,
        created.resources.cpu_count,
        created.resources.memory_mib,
    )
    .await;

    // Race pause and delete against each other.
    let orch_pause = Arc::clone(&orchestrator);
    let orch_delete = Arc::clone(&orchestrator);

    let pause_handle = tokio::spawn(async move { orch_pause.pause_sandbox(sandbox_id).await });
    let delete_handle = tokio::spawn(async move { orch_delete.delete_sandbox(sandbox_id).await });

    let (pause_result, delete_result) = tokio::join!(pause_handle, delete_handle);

    // The pause may succeed (if it finished before delete took over) or fail
    // with SandboxNotFound (if delete transitioned to Killing first).  Both
    // outcomes are acceptable — what matters is that neither panics and that
    // delete always succeeds.
    let pause_outcome = pause_result.expect("pause task should not panic");
    assert!(
        pause_outcome.is_ok()
            || matches!(
                pause_outcome,
                Err(OrchestratorError::SandboxNotFound(_))
            ),
        "pause during delete should either succeed or report SandboxNotFound, got: {pause_outcome:?}"
    );

    delete_result
        .expect("delete task should not panic")
        .expect("delete_sandbox must always succeed in this race");

    // The sandbox must be absent regardless of which operation won.
    assert!(
        orchestrator.get_sandbox(&sandbox_id).await?.is_none(),
        "sandbox should be removed after concurrent pause+delete complete"
    );
    assert_metrics_values(&orchestrator, 1, 0, 0, 0, 0, 0).await;
    assert_proxy_not_found(&orchestrator, &sandbox_id).await?;

    Ok(())
}

#[tokio::test]
async fn orchestrator_unknown_sandbox_behaviors() -> Result<()> {
    setup();
    let orchestrator = make_orchestrator().await;

    let missing_id = SandboxId::new();

    let got = orchestrator.get_sandbox(&missing_id).await?;
    assert!(
        got.is_none(),
        "get_sandbox should return None for unknown id"
    );

    let keep_alive_err = orchestrator
        .keep_alive_for(missing_id, Some(Duration::from_secs(10)), true)
        .await
        .expect_err("keep_alive_for should fail for unknown sandbox");
    assert!(matches!(
        keep_alive_err,
        OrchestratorError::SandboxNotFound(_)
    ));

    let pause_err = orchestrator
        .pause_sandbox(missing_id)
        .await
        .expect_err("pause_sandbox should fail for unknown sandbox");
    assert!(matches!(pause_err, OrchestratorError::SandboxNotFound(_)));

    let resume_err = orchestrator
        .resume_sandbox(missing_id, NewTimeout::None)
        .await
        .expect_err("resume_sandbox should fail for unknown sandbox");
    assert!(matches!(resume_err, OrchestratorError::SandboxNotFound(_)));

    let err = orchestrator
        .delete_sandbox(missing_id)
        .await
        .expect_err("deleting unknown sandbox should fail");

    assert!(matches!(err, OrchestratorError::SandboxNotFound(_)));

    Ok(())
}

#[tokio::test]
async fn orchestrator_list_empty_returns_empty() -> Result<()> {
    setup();
    let orchestrator = make_orchestrator().await;

    let all = orchestrator.list_sandboxes().await?;
    assert!(
        all.is_empty(),
        "empty store should return empty sandbox list"
    );

    let filtered = orchestrator
        .list_sandboxes_filtered(SandboxListFilter {
            states: Some(vec![SandboxState::Running]),
            ..SandboxListFilter::matches_all()
        })
        .await?;
    assert!(
        filtered.is_empty(),
        "empty store should return empty filtered sandbox list"
    );

    Ok(())
}

#[tokio::test]
async fn volume_deletion_stop_failure_preserves_runtime_for_retry() -> Result<()> {
    for builder in [false, true] {
        let behavior = Arc::new(MockBehavior::new());
        for _ in 0..2 {
            behavior.push_action(
                MockOperation::Stop,
                MockAction::Fail {
                    message: "stop failed".to_owned(),
                },
            );
        }
        let thawed = Arc::new(AtomicBool::new(false));
        let thawed_hook = thawed.clone();
        behavior.set_on_operation(
            MockOperation::ThawVolumes,
            Arc::new(move || {
                thawed_hook.store(true, Ordering::SeqCst);
            }),
        );
        let orchestrator =
            make_orchestrator_with_factory(MockBackendFactory::with_behavior(behavior)).await;
        let mut request = create_request(Some(60), &[]);
        request
            .volume_mounts
            .insert("/data".to_owned(), "volume".to_owned());
        let id = if builder {
            orchestrator
                .create_template_builder(SandboxId::new(), request)
                .await?
                .id
        } else {
            orchestrator.create_sandbox(request).await?.id
        };
        assert!(orchestrator.delete_sandbox(id).await.is_err());
        assert!(!thawed.load(Ordering::SeqCst));
        assert_eq!(
            orchestrator
                .get_sandbox(&id)
                .await?
                .expect("Killing record")
                .state,
            SandboxState::Killing
        );
        assert!(orchestrator.sandboxes.read().await.get(&id).is_some());
        assert!(orchestrator.delete_sandbox(id).await.is_err());
        assert_eq!(
            orchestrator
                .get_sandbox(&id)
                .await?
                .expect("Killing record")
                .state,
            SandboxState::Killing
        );
        orchestrator.delete_sandbox(id).await?;
        assert!(orchestrator.get_sandbox(&id).await?.is_none());
    }
    Ok(())
}

#[tokio::test]
async fn volume_deletion_capture_failure_preserves_runtime() -> Result<()> {
    let behavior = Arc::new(MockBehavior::new());
    behavior.push_action(
        MockOperation::SnapshotVolumes,
        MockAction::Fail {
            message: "freeze or seal failed".to_owned(),
        },
    );
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(behavior.clone())).await;
    let mut request = create_request(Some(60), &[]);
    request
        .volume_mounts
        .insert("/data".to_owned(), "volume".to_owned());
    let sandbox = orchestrator.create_sandbox(request).await?;
    let result = orchestrator.delete_sandbox(sandbox.id).await;
    assert!(result.is_err());
    assert_eq!(behavior.stop_calls(), 0);
    assert_eq!(
        orchestrator.get_sandbox(&sandbox.id).await?.unwrap().state,
        SandboxState::Running
    );
    assert!(matches!(
        orchestrator.proxy_lookup_for(&sandbox.id).await?,
        ProxyLookupResult::Ready(_)
    ));
    orchestrator.delete_sandbox(sandbox.id).await?;
    Ok(())
}

#[tokio::test]
async fn volume_deletion_publication_and_terminal_cleanup_failures_are_retryable(
) -> anyhow::Result<()> {
    use crate::snapshot::backends::{PosixFsBackend, PosixFsBackendConfig};
    use crate::volume::{VolumeCatalog, VolumeMode, VolumeRecord, VolumeStatus};

    let temp = TempDir::new()?;
    let backend = PosixFsBackend::new(PosixFsBackendConfig {
        root: temp.path().join("repository"),
        cache_root: Some(temp.path().join("cache")),
        runtime_cache_root: Some(temp.path().join("runtime")),
    })?;
    let repository = backend.repository();
    let volumes = Arc::new(
        VolumeManager::open_with_repository(temp.path().join("volumes"), repository.clone())
            .await?,
    );
    let behavior = Arc::new(MockBehavior::new());
    let thawed = Arc::new(AtomicBool::new(false));
    let thawed_hook = thawed.clone();
    behavior.set_on_operation(
        MockOperation::ThawVolumes,
        Arc::new(move || {
            thawed_hook.store(true, Ordering::SeqCst);
        }),
    );
    let orchestrator = TestOrchestrator::new_inner_with_volumes(
        InMemoryMetadataStore::new(),
        MockBackendFactory::with_behavior(behavior.clone()),
        DisabledSandboxPersister,
        test_runtime_image_refs(),
        Some(volumes.clone()),
    )
    .await?;
    let sandbox = orchestrator
        .create_sandbox(create_request(Some(60), &[]))
        .await?;
    let volume = VolumeRecord {
        id: "vol_missing_backing".to_owned(),
        name: "missing-backing".to_owned(),
        mode: VolumeMode::Exclusive,
        size_mb: 1024,
        status: VolumeStatus::Ready,
        reserved_by_sandbox_id: Some(sandbox.id.to_string()),
        backing_image_config: None,
        backing_layers: Vec::new(),
        read_only_mounts: Vec::new(),
        gc_when_unaliased: false,
        deleting: false,
        parent_volume_id: None,
        publish_state: crate::volume::VolumePublishState::Published,
    };
    repository.create_volume(volume.clone()).await?;
    let record_path = temp
        .path()
        .join("repository/volumes/records")
        .join(format!("{}.json", volume.id));
    let owner = sandbox.id.to_string();
    orchestrator
        .store
        .update_if_state(&sandbox.id, &[SandboxState::Running], |metadata| {
            metadata
                .volume_mounts
                .insert("/cache".to_owned(), volume.id.clone());
        })
        .await?;
    let deleted = orchestrator.delete_sandbox(sandbox.id).await;
    let record = volumes.get(&volume.id).await?;
    assert_eq!(record.status, VolumeStatus::Failed);
    assert!(deleted.is_err());
    assert!(thawed.load(Ordering::SeqCst));
    assert_eq!(behavior.stop_calls(), 0);
    assert_eq!(
        orchestrator.get_sandbox(&sandbox.id).await?.unwrap().state,
        SandboxState::Running
    );
    assert!(matches!(
        orchestrator.proxy_lookup_for(&sandbox.id).await?,
        ProxyLookupResult::Ready(_)
    ));
    assert!(orchestrator.store.get(&sandbox.id).await?.is_some());
    assert_eq!(
        record.reserved_by_sandbox_id.as_deref(),
        Some(sandbox.id.to_string().as_str())
    );
    // A subsequent terminal capture must not publish the incomplete backing.
    // Fail catalog access after stop to exercise cleanup retry without a runtime.
    behavior.push_action(
        MockOperation::SnapshotVolumes,
        MockAction::FailTerminal {
            message: "incomplete restack".to_owned(),
        },
    );
    let saved_path = record_path.with_extension("saved");
    let record_to_hide = record_path.clone();
    let saved_record = saved_path.clone();
    behavior.set_on_operation(
        MockOperation::Stop,
        Arc::new(move || {
            let record: VolumeRecord =
                serde_json::from_slice(&std::fs::read(&record_to_hide).unwrap()).unwrap();
            assert_eq!(
                record.reserved_by_sandbox_id.as_deref(),
                Some(owner.as_str()),
                "ownership must remain held until stop completes"
            );
            std::fs::rename(&record_to_hide, &saved_record).unwrap();
        }),
    );
    assert!(orchestrator.delete_sandbox(sandbox.id).await.is_err());
    assert_eq!(
        orchestrator.get_sandbox(&sandbox.id).await?.unwrap().state,
        SandboxState::Killing
    );
    assert!(orchestrator
        .sandboxes
        .read()
        .await
        .get(&sandbox.id)
        .is_none());
    assert_eq!(behavior.stop_calls(), 1);
    std::fs::rename(saved_path, record_path)?;
    assert_eq!(
        volumes.get(&volume.id).await?.reserved_by_sandbox_id,
        Some(sandbox.id.to_string())
    );
    orchestrator.delete_sandbox(sandbox.id).await?;
    assert_eq!(behavior.stop_calls(), 1, "cleanup must not stop twice");
    let record = volumes.get(&volume.id).await?;
    assert_eq!(record.status, VolumeStatus::Failed);
    assert!(record.reserved_by_sandbox_id.is_none());
    assert!(orchestrator.get_sandbox(&sandbox.id).await?.is_none());
    Ok(())
}

#[tokio::test]
async fn buildkit_workers_are_hidden_but_keep_scheduler_bindings() -> Result<()> {
    let orchestrator = make_orchestrator().await;
    let id = SandboxId::new();
    orchestrator.register_template_build(id).await;
    assert_eq!(orchestrator.list_sandbox_ids().await?, vec![id]);
    let metadata = orchestrator
        .create_template_builder(id, create_request(Some(60), &[]))
        .await?;
    assert!(metadata.template_builder);
    assert_eq!(orchestrator.list_sandbox_ids().await?, vec![id]);
    assert!(orchestrator.list_sandboxes().await?.is_empty());
    assert!(orchestrator
        .list_sandboxes_filtered(SandboxListFilter::matches_all())
        .await?
        .is_empty());
    orchestrator.delete_sandbox(id).await?;
    assert_eq!(orchestrator.list_sandbox_ids().await?, vec![id]);
    orchestrator.unregister_template_build(id).await;
    assert!(orchestrator.list_sandbox_ids().await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn buildkit_worker_shutdown_discards_vm_state() -> Result<()> {
    let behavior = Arc::new(MockBehavior::new());
    behavior.set_on_operation(
        MockOperation::Pause,
        Arc::new(|| panic!("disposable workers must not pause")),
    );
    let orchestrator = make_orchestrator_without_background_with_factory(
        InMemoryMetadataStore::new(),
        MockBackendFactory::with_behavior(behavior.clone()),
    );
    let mut request = create_request(Some(60), &[]);
    request
        .volume_mounts
        .insert("/var/lib/buildkit".to_owned(), "cache".to_owned());
    let id = SandboxId::new();
    orchestrator.create_template_builder(id, request).await?;
    orchestrator.shutdown().await?;
    assert!(orchestrator.get_sandbox(&id).await?.is_none());
    assert_eq!(behavior.stop_calls(), 1);
    Ok(())
}

#[tokio::test]
async fn buildkit_worker_seals_before_stop_without_pause() -> Result<()> {
    let behavior = Arc::new(MockBehavior::new());
    let calls = Arc::new(StdMutex::new(Vec::new()));
    for operation in [
        MockOperation::Stop,
        MockOperation::SnapshotVolumes,
        MockOperation::Pause,
    ] {
        let calls = calls.clone();
        behavior.set_on_operation(
            operation,
            Arc::new(move || {
                calls.lock().unwrap().push(operation);
            }),
        );
    }
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(behavior)).await;
    let mut request = create_request(Some(60), &[]);
    request
        .volume_mounts
        .insert("/var/lib/buildkit".to_owned(), "cache".to_owned());
    let metadata = orchestrator
        .create_template_builder(SandboxId::new(), request)
        .await?;
    let id = metadata.id;
    orchestrator.delete_sandbox(id).await?;
    assert_eq!(
        *calls.lock().unwrap(),
        vec![MockOperation::SnapshotVolumes, MockOperation::Stop]
    );
    assert!(orchestrator.get_sandbox(&id).await?.is_none());
    assert!(orchestrator.sandboxes.read().await.get(&id).is_none());
    Ok(())
}

#[tokio::test]
async fn buildkit_worker_eviction_skips_vm_snapshot() -> Result<()> {
    let behavior = Arc::new(MockBehavior::new());
    behavior.set_on_operation(
        MockOperation::Pause,
        Arc::new(|| panic!("deletion must not capture VM state")),
    );
    let orchestrator = make_orchestrator_without_background_with_factory(
        InMemoryMetadataStore::new(),
        MockBackendFactory::with_behavior(behavior.clone()),
    );
    let mut request = create_request(Some(60), &[]);
    request.timeout_action = SandboxTimeoutAction::Delete;
    request
        .volume_mounts
        .insert("/var/lib/buildkit".to_owned(), "cache".to_owned());
    let metadata = orchestrator
        .create_template_builder(SandboxId::new(), request)
        .await?;
    let id = metadata.id;
    orchestrator
        .store
        .update_if_state(&id, &[SandboxState::Running], |metadata| {
            metadata.expires_at = Some(SystemTime::now() - Duration::from_secs(1));
        })
        .await?;
    assert_eq!(orchestrator.evict_expired_sandboxes().await?, vec![id]);
    assert_eq!(behavior.stop_calls(), 1);
    Ok(())
}

#[tokio::test]
async fn buildkit_worker_capture_failure_discards_optional_cache() -> Result<()> {
    let behavior = Arc::new(MockBehavior::new());
    behavior.push_action(
        MockOperation::SnapshotVolumes,
        MockAction::Fail {
            message: "freeze or seal failed".to_owned(),
        },
    );
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(behavior.clone())).await;
    let mut request = create_request(Some(60), &[]);
    request
        .volume_mounts
        .insert("/data".to_owned(), "volume".to_owned());
    let sandbox = orchestrator
        .create_template_builder(SandboxId::new(), request)
        .await?;
    let result = orchestrator.delete_sandbox(sandbox.id).await;
    result?;
    assert_eq!(behavior.stop_calls(), 1);
    assert!(orchestrator.get_sandbox(&sandbox.id).await?.is_none());
    Ok(())
}

#[tokio::test]
async fn buildkit_cache_publication_failure_releases_worker_after_stop() -> anyhow::Result<()> {
    use crate::snapshot::backends::{PosixFsBackend, PosixFsBackendConfig};
    use crate::volume::{VolumeCatalog, VolumeMode, VolumeRecord, VolumeStatus};

    let temp = TempDir::new()?;
    let backend = PosixFsBackend::new(PosixFsBackendConfig {
        root: temp.path().join("repository"),
        cache_root: Some(temp.path().join("cache")),
        runtime_cache_root: Some(temp.path().join("runtime")),
    })?;
    let repository = backend.repository();
    let volumes = Arc::new(
        VolumeManager::open_with_repository(temp.path().join("volumes"), repository.clone())
            .await?,
    );
    let behavior = Arc::new(MockBehavior::new());
    let orchestrator = TestOrchestrator::new_inner_with_volumes(
        InMemoryMetadataStore::new(),
        MockBackendFactory::with_behavior(behavior.clone()),
        DisabledSandboxPersister,
        test_runtime_image_refs(),
        Some(volumes.clone()),
    )
    .await?;
    let sandbox = orchestrator
        .create_template_builder(SandboxId::new(), create_request(Some(60), &[]))
        .await?;
    let volume = VolumeRecord {
        id: "vol_missing_backing".to_owned(),
        name: "missing-backing".to_owned(),
        mode: VolumeMode::Exclusive,
        size_mb: 1024,
        status: VolumeStatus::Ready,
        reserved_by_sandbox_id: Some(sandbox.id.to_string()),
        backing_image_config: None,
        backing_layers: Vec::new(),
        read_only_mounts: Vec::new(),
        gc_when_unaliased: false,
        deleting: false,
        parent_volume_id: None,
        publish_state: crate::volume::VolumePublishState::Published,
    };
    repository.create_volume(volume.clone()).await?;
    let record_path = temp
        .path()
        .join("repository/volumes/records")
        .join(format!("{}.json", volume.id));
    let owner = sandbox.id.to_string();
    behavior.set_on_operation(
        MockOperation::Stop,
        Arc::new(move || {
            let record: VolumeRecord =
                serde_json::from_slice(&std::fs::read(&record_path).unwrap()).unwrap();
            assert_eq!(
                record.reserved_by_sandbox_id.as_deref(),
                Some(owner.as_str()),
                "ownership must remain held until stop completes"
            );
        }),
    );
    orchestrator
        .store
        .update_if_state(&sandbox.id, &[SandboxState::Running], |metadata| {
            metadata
                .volume_mounts
                .insert("/cache".to_owned(), volume.id.clone());
        })
        .await?;
    let deleted = orchestrator.delete_sandbox(sandbox.id).await;
    let record = volumes.get(&volume.id).await?;
    assert_eq!(record.status, VolumeStatus::Failed);
    deleted?;
    assert!(orchestrator.store.get(&sandbox.id).await?.is_none());
    assert!(record.reserved_by_sandbox_id.is_none());
    Ok(())
}

#[tokio::test]
async fn orchestrator_keep_alive_none_sets_default_timeout() -> Result<()> {
    setup();
    let orchestrator = make_orchestrator().await;
    let case_id = Uuid::now_v7().to_string();
    let created = orchestrator
        .create_sandbox(create_request(Some(45), &[("case_id", case_id.as_str())]))
        .await?;
    let sandbox_id = created.id;

    let updated = orchestrator
        .keep_alive_for(sandbox_id, None, true)
        .await?
        .expect("keep_alive_for should return updated metadata");
    assert_eq!(updated.timeout, Some(Duration::from_secs(15)));
    assert_ne!(
        updated.expires_at, created.expires_at,
        "expires_at should be updated when timeout is reset"
    );

    let fetched = orchestrator
        .get_sandbox(&sandbox_id)
        .await?
        .expect("sandbox metadata should exist after keep_alive_for");
    assert_eq!(fetched.timeout, Some(Duration::from_secs(15)));
    assert_eq!(
        fetched.expires_at, updated.expires_at,
        "get_sandbox should reflect updated expires_at"
    );

    orchestrator.delete_sandbox(sandbox_id).await?;
    Ok(())
}

#[tokio::test]
async fn keep_alive_skips_shorter_timeout_when_disallowed() -> Result<()> {
    setup();
    let orchestrator = make_orchestrator().await;
    let case_id = Uuid::now_v7().to_string();
    let created = orchestrator
        .create_sandbox(create_request(Some(90), &[("case_id", case_id.as_str())]))
        .await?;
    let sandbox_id = created.id;

    let skipped = orchestrator
        .keep_alive_for(sandbox_id, Some(Duration::from_secs(10)), false)
        .await
        .expect("shorter timeout should be skipped when allow_shorter=false")
        .expect("sandbox metadata should be returned when update is skipped");
    assert_eq!(skipped.timeout, created.timeout);
    assert_eq!(skipped.expires_at, created.expires_at);

    let fetched = orchestrator
        .get_sandbox(&sandbox_id)
        .await?
        .expect("sandbox metadata should still exist after skipped keep_alive_for");
    assert_eq!(fetched.timeout, created.timeout);
    assert_eq!(fetched.expires_at, created.expires_at);

    let updated = orchestrator
        .keep_alive_for(sandbox_id, Some(Duration::from_secs(10)), true)
        .await?
        .expect("allow_shorter=true should allow timeout decrease");
    assert_eq!(updated.timeout, Some(Duration::from_secs(10)));

    orchestrator.delete_sandbox(sandbox_id).await?;
    Ok(())
}

#[tokio::test]
async fn keep_alive_uses_latest_metadata_when_deciding_whether_to_shorten() -> Result<()> {
    setup();
    let sandbox_id = SandboxId::new();
    let mut metadata = SandboxMetadata {
        id: sandbox_id,
        state: SandboxState::Running,
        ..Default::default()
    };
    metadata.set_timeout(Some(Duration::from_secs(30)));

    let store = RaceBeforeUpdateStore::new(Duration::from_secs(300));
    store.add(metadata).await?;
    let orchestrator = make_orchestrator_without_background(store);

    let updated = orchestrator
        .keep_alive_for(sandbox_id, Some(Duration::from_secs(5)), false)
        .await?
        .expect("keep_alive_for should return sandbox metadata");
    assert_eq!(updated.timeout, Some(Duration::from_secs(300)));

    let fetched = orchestrator
        .get_sandbox(&sandbox_id)
        .await?
        .expect("sandbox metadata should still exist after keep-alive");
    assert_eq!(fetched.timeout, Some(Duration::from_secs(300)));
    assert_eq!(fetched.expires_at, updated.expires_at);
    Ok(())
}

#[tokio::test]
async fn keep_alive_maps_update_conflict_to_invalid_state() {
    setup();
    let sandbox_id = SandboxId::new();
    let mut metadata = SandboxMetadata {
        id: sandbox_id,
        state: SandboxState::Running,
        ..Default::default()
    };
    metadata.set_timeout(Some(Duration::from_secs(60)));

    let orchestrator = make_orchestrator_without_background(ConflictOnUpdateStore::new(metadata));

    let err = orchestrator
        .keep_alive_for(sandbox_id, Some(Duration::from_secs(120)), true)
        .await
        .expect_err("state conflict from store should map to invalid sandbox state");

    assert!(matches!(
        err,
        OrchestratorError::InvalidSandboxState {
            state: SandboxState::Paused,
            ..
        }
    ));
}

#[tokio::test]
async fn maybe_update_running_timeout_maps_conflict_to_invalid_state() {
    setup();
    let sandbox_id = SandboxId::new();
    let metadata = SandboxMetadata {
        id: sandbox_id,
        state: SandboxState::Running,
        ..Default::default()
    };
    let orchestrator = make_orchestrator_without_background(ConflictOnUpdateStore::new(metadata));

    let err = orchestrator
        .maybe_update_running_timeout(sandbox_id, NewTimeout::Set(Duration::from_secs(30)))
        .await
        .expect_err("state conflict should map to invalid sandbox state");

    assert!(matches!(
        err,
        OrchestratorError::InvalidSandboxState {
            state: SandboxState::Paused,
            ..
        }
    ));
}

#[tokio::test]
async fn auto_evict_sandboxes_skips_non_running_and_non_expired_and_continues_on_error(
) -> Result<()> {
    setup();
    let store = InMemoryMetadataStore::new();
    let now = std::time::SystemTime::now();

    let running_id = SandboxId::new();
    let paused_id = SandboxId::new();
    let non_expired_id = SandboxId::new();

    let running_expired = SandboxMetadata {
        id: running_id,
        state: SandboxState::Running,
        created_at: now,
        timeout: Some(Duration::from_secs(1)),
        expires_at: now.checked_sub(Duration::from_secs(1)),
        ..Default::default()
    };
    let paused_expired = SandboxMetadata {
        id: paused_id,
        state: SandboxState::Paused,
        created_at: now,
        timeout: Some(Duration::from_secs(1)),
        expires_at: now.checked_sub(Duration::from_secs(1)),
        ..Default::default()
    };
    let non_expired = SandboxMetadata {
        id: non_expired_id,
        state: SandboxState::Running,
        created_at: now,
        timeout: None,
        expires_at: None,
        ..Default::default()
    };

    store.add(running_expired).await?;
    store.add(paused_expired).await?;
    store.add(non_expired).await?;

    let orchestrator = make_orchestrator_without_background(store);
    let paused_ids = orchestrator.evict_expired_sandboxes().await?;
    assert!(
        paused_ids.is_empty(),
        "running sandbox pause should fail without handle and be skipped"
    );

    let running = orchestrator.get_sandbox(&running_id).await?;
    assert!(
        running.is_none(),
        "expired, handle-less running sandbox should be removed"
    );

    let paused = orchestrator
        .get_sandbox(&paused_id)
        .await?
        .expect("paused metadata should remain");
    assert_eq!(paused.state, SandboxState::Paused);

    let non_expired = orchestrator
        .get_sandbox(&non_expired_id)
        .await?
        .expect("non-expired metadata should remain");
    assert_eq!(non_expired.state, SandboxState::Running);

    Ok(())
}

#[tokio::test]
async fn auto_evict_revalidates_expiry_after_listing() -> Result<()> {
    setup();

    for timeout_action in [SandboxTimeoutAction::Pause, SandboxTimeoutAction::Delete] {
        let cutoff = std::time::SystemTime::now();
        let sandbox_id = SandboxId::new();
        // Inject a renewal immediately before auto-eviction's first metadata
        // CAS, after list_expired has returned its stale candidate.
        let store = RaceBeforeUpdateStore::new(Duration::from_secs(60));
        store
            .add(SandboxMetadata {
                id: sandbox_id,
                state: SandboxState::Running,
                created_at: cutoff,
                timeout: Some(Duration::from_secs(1)),
                expires_at: cutoff.checked_sub(Duration::from_secs(1)),
                timeout_action,
                ..Default::default()
            })
            .await?;

        let orchestrator = make_orchestrator_without_background(store);
        let evicted = orchestrator.evict_expired_sandboxes().await?;
        assert!(
            evicted.is_empty(),
            "renewed sandbox must not be reported as evicted for {timeout_action:?}"
        );

        let metadata = orchestrator
            .get_sandbox(&sandbox_id)
            .await?
            .expect("renewed sandbox metadata should remain");
        assert_eq!(metadata.state, SandboxState::Running);
        assert_eq!(metadata.timeout, Some(Duration::from_secs(60)));
        assert!(!metadata.is_expired(std::time::SystemTime::now()));
    }

    Ok(())
}

#[tokio::test]
async fn keep_alive_success_wins_against_inflight_auto_evict() -> Result<()> {
    setup();

    let control = Arc::new(ScriptedStoreControl::default());
    let orchestrator = make_orchestrator_without_background(ScriptedStore::new(control.clone()));
    let mut sandbox_ids = Vec::new();

    for timeout_action in [SandboxTimeoutAction::Pause, SandboxTimeoutAction::Delete] {
        let mut request = create_request(Some(60), &[]);
        request.timeout_action = timeout_action;
        let created = orchestrator.create_sandbox(request).await?;
        orchestrator
            .store
            .update_if_state(&created.id, &[SandboxState::Running], |metadata| {
                metadata.timeout = Some(Duration::from_secs(1));
                metadata.expires_at =
                    std::time::SystemTime::now().checked_sub(Duration::from_secs(1));
            })
            .await?;
        sandbox_ids.push(created.id);
    }

    let gate = StoreListGate::new();
    control.set_list_gate(gate.clone());
    let eviction = tokio::spawn({
        let orchestrator = orchestrator.clone();
        async move { orchestrator.evict_expired_sandboxes().await }
    });

    tokio::time::timeout(Duration::from_secs(5), gate.listed.wait())
        .await
        .expect("auto-eviction should capture the expired metadata snapshot");

    for sandbox_id in &sandbox_ids {
        let renewed = orchestrator
            .keep_alive_for(*sandbox_id, Some(Duration::from_secs(60)), true)
            .await?
            .expect("keep-alive should acknowledge the running sandbox renewal");
        assert_eq!(renewed.state, SandboxState::Running);
        assert!(!renewed.is_expired(std::time::SystemTime::now()));
    }

    tokio::time::timeout(Duration::from_secs(5), gate.release.wait())
        .await
        .expect("auto-eviction release barrier should complete");
    let evicted = tokio::time::timeout(Duration::from_secs(5), eviction)
        .await
        .expect("auto-eviction should finish after release")
        .expect("auto-eviction task should not panic")?;
    assert!(
        evicted.is_empty(),
        "sandboxes renewed after listing must not be evicted"
    );

    for sandbox_id in sandbox_ids {
        let metadata = orchestrator
            .get_sandbox(&sandbox_id)
            .await?
            .expect("renewed sandbox metadata should remain");
        assert_eq!(metadata.state, SandboxState::Running);
        assert_eq!(metadata.timeout, Some(Duration::from_secs(60)));
        assert!(!metadata.is_expired(std::time::SystemTime::now()));
        assert_proxy_ready(&orchestrator, &sandbox_id).await?;
        orchestrator.delete_sandbox(sandbox_id).await?;
    }

    Ok(())
}

#[tokio::test]
async fn auto_evict_revalidates_later_candidate_after_prior_claim() -> Result<()> {
    setup();

    for renewed_action in [SandboxTimeoutAction::Pause, SandboxTimeoutAction::Delete] {
        let control = Arc::new(ScriptedStoreControl::default());
        let orchestrator =
            make_orchestrator_without_background(ScriptedStore::new(control.clone()));

        let mut first_request = create_request(Some(60), &[]);
        first_request.timeout_action = SandboxTimeoutAction::Delete;
        let first = orchestrator.create_sandbox(first_request).await?;

        let mut renewed_request = create_request(Some(60), &[]);
        renewed_request.timeout_action = renewed_action;
        let renewed = orchestrator.create_sandbox(renewed_request).await?;

        let cutoff = std::time::SystemTime::now();
        for (sandbox_id, age) in [(first.id, 2), (renewed.id, 1)] {
            orchestrator
                .store
                .update_if_state(&sandbox_id, &[SandboxState::Running], |metadata| {
                    metadata.timeout = Some(Duration::from_secs(1));
                    metadata.expires_at = cutoff.checked_sub(Duration::from_secs(age));
                })
                .await?;
        }

        let gate = StoreClaimGate::new();
        control.set_claim_gate(gate.clone());
        let eviction = tokio::spawn({
            let orchestrator = orchestrator.clone();
            async move { orchestrator.evict_expired_sandboxes().await }
        });

        tokio::time::timeout(Duration::from_secs(5), gate.claimed.wait())
            .await
            .expect("auto-eviction should claim the first expired sandbox");
        let first_metadata = orchestrator
            .get_sandbox(&first.id)
            .await?
            .expect("first sandbox should still exist while delete is blocked");
        assert_eq!(first_metadata.state, SandboxState::Killing);

        orchestrator
            .keep_alive_for(renewed.id, Some(Duration::from_secs(60)), true)
            .await?
            .expect("later stale candidate should be renewed while the first delete is blocked");

        tokio::time::timeout(Duration::from_secs(5), gate.release.wait())
            .await
            .expect("first auto-eviction release barrier should complete");
        let evicted = tokio::time::timeout(Duration::from_secs(5), eviction)
            .await
            .expect("auto-eviction batch should finish after release")
            .expect("auto-eviction task should not panic")?;
        assert_eq!(evicted, vec![first.id]);

        let renewed_metadata = orchestrator
            .get_sandbox(&renewed.id)
            .await?
            .expect("renewed later candidate should remain");
        assert_eq!(renewed_metadata.state, SandboxState::Running);
        assert_eq!(renewed_metadata.timeout, Some(Duration::from_secs(60)));
        assert!(!renewed_metadata.is_expired(std::time::SystemTime::now()));
        assert_proxy_ready(&orchestrator, &renewed.id).await?;
        tokio::time::timeout(
            Duration::from_secs(5),
            orchestrator.delete_sandbox(renewed.id),
        )
        .await
        .expect("renewed sandbox cleanup should not block on the consumed claim gate")?;
    }

    Ok(())
}

#[tokio::test]
async fn auto_evict_claim_prevents_late_keep_alive_success() -> Result<()> {
    setup();

    for (timeout_action, claimed_state, with_volume) in [
        (SandboxTimeoutAction::Pause, SandboxState::Pausing, false),
        (SandboxTimeoutAction::Delete, SandboxState::Killing, false),
        (SandboxTimeoutAction::Delete, SandboxState::Killing, true),
    ] {
        let control = Arc::new(ScriptedStoreControl::default());
        let orchestrator =
            make_orchestrator_without_background(ScriptedStore::new(control.clone()));
        let mut request = create_request(Some(60), &[]);
        request.timeout_action = timeout_action;
        if with_volume {
            request
                .volume_mounts
                .insert("/mnt/data".to_owned(), "vol_test".to_owned());
        }
        let created = orchestrator.create_sandbox(request).await?;
        let sandbox_id = created.id;

        orchestrator
            .store
            .update_if_state(&sandbox_id, &[SandboxState::Running], |metadata| {
                metadata.timeout = Some(Duration::from_secs(1));
                metadata.expires_at =
                    std::time::SystemTime::now().checked_sub(Duration::from_secs(1));
            })
            .await?;

        let gate = StoreClaimGate::new();
        control.set_claim_gate(gate.clone());
        let eviction = tokio::spawn({
            let orchestrator = orchestrator.clone();
            async move { orchestrator.evict_expired_sandboxes().await }
        });

        tokio::time::timeout(Duration::from_secs(5), gate.claimed.wait())
            .await
            .expect("auto-eviction should atomically claim the expired sandbox");

        let error = orchestrator
            .keep_alive_for(sandbox_id, Some(Duration::from_secs(60)), true)
            .await
            .expect_err("keep-alive must not succeed after auto-eviction has claimed the sandbox");
        assert!(matches!(
            error,
            OrchestratorError::InvalidSandboxState { state, .. } if state == claimed_state
        ));

        tokio::time::timeout(Duration::from_secs(5), gate.release.wait())
            .await
            .expect("auto-eviction release barrier should complete");
        let evicted = tokio::time::timeout(Duration::from_secs(5), eviction)
            .await
            .expect("auto-eviction should finish after release")
            .expect("auto-eviction task should not panic")?;
        assert_eq!(evicted, vec![sandbox_id]);

        match timeout_action {
            SandboxTimeoutAction::Pause => {
                let metadata = orchestrator
                    .get_sandbox(&sandbox_id)
                    .await?
                    .expect("auto-paused sandbox metadata should remain");
                assert_eq!(metadata.state, SandboxState::Paused);
                tokio::time::timeout(
                    Duration::from_secs(5),
                    orchestrator.delete_sandbox(sandbox_id),
                )
                .await
                .expect("paused sandbox cleanup should not block on the consumed claim gate")?;
            }
            SandboxTimeoutAction::Delete => {
                assert!(orchestrator.get_sandbox(&sandbox_id).await?.is_none());
            }
        }
    }

    Ok(())
}

#[tokio::test]
async fn orchestrator_list_filtered_returns_empty_on_non_matching_metadata() -> Result<()> {
    setup();
    let orchestrator = make_orchestrator().await;
    let case_id = Uuid::now_v7().to_string();
    let created = orchestrator
        .create_sandbox(create_request(
            Some(30),
            &[
                ("team", "alpha"),
                ("owner", "alice"),
                ("case_id", case_id.as_str()),
            ],
        ))
        .await?;

    let mut required_metadata = HashMap::new();
    required_metadata.insert("team".to_string(), "beta".to_string());

    let filtered = orchestrator
        .list_sandboxes_filtered(SandboxListFilter {
            states: Some(vec![SandboxState::Running]),
            user_metadata: Some(required_metadata),
            ..SandboxListFilter::matches_all()
        })
        .await?;
    assert!(
        filtered.is_empty(),
        "non-matching metadata filter should return empty list"
    );

    orchestrator.delete_sandbox(created.id).await?;
    Ok(())
}

#[tokio::test]
async fn orchestrator_delete_paused_sandbox_removes_metadata() -> Result<()> {
    setup();
    let persister = RecordingPersister::default();
    let orchestrator = make_orchestrator_without_background_with_factory_and_persister(
        InMemoryMetadataStore::new(),
        MockBackendFactory::new(),
        persister.clone(),
    );
    let case_id = Uuid::now_v7().to_string();
    let created = orchestrator
        .create_sandbox(create_request(Some(60), &[("case_id", case_id.as_str())]))
        .await?;
    let sandbox_id = created.id;

    orchestrator.pause_sandbox(sandbox_id).await?;
    assert_metrics_values(&orchestrator, 1, 0, 0, 0, 0, 0).await;

    let paused = orchestrator
        .get_sandbox(&sandbox_id)
        .await?
        .expect("sandbox metadata should exist in paused state");
    assert_eq!(paused.state, SandboxState::Paused);
    assert_eq!(
        paused
            .user_metadata
            .as_ref()
            .and_then(|metadata| metadata.get("case_id"))
            .map(String::as_str),
        Some(case_id.as_str())
    );
    assert_proxy_paused(&orchestrator, &sandbox_id).await?;

    orchestrator.delete_sandbox(sandbox_id).await?;
    assert_eq!(
        persister.calls(),
        vec![
            RecordingCall::AllocateArtifactRoot,
            RecordingCall::PersistPaused,
            RecordingCall::DeleteRecordAndArtifacts
        ]
    );
    assert!(orchestrator.get_sandbox(&sandbox_id).await?.is_none());
    assert_metrics_values(&orchestrator, 1, 0, 0, 0, 0, 0).await;
    assert_proxy_not_found(&orchestrator, &sandbox_id).await?;

    Ok(())
}

#[tokio::test]
async fn pause_failure_rolls_back_to_running_and_preserves_handle() -> Result<()> {
    setup();
    let behavior = Arc::new(MockBehavior::new());
    let resume_calls = Arc::new(StdMutex::new(0usize));
    let resume_calls_for_hook = Arc::clone(&resume_calls);
    behavior.set_on_operation(
        MockOperation::Resume,
        Arc::new(move || {
            *resume_calls_for_hook
                .lock()
                .expect("resume call counter mutex poisoned") += 1;
        }),
    );
    behavior.push_action(
        MockOperation::Pause,
        MockAction::Fail {
            message: "forced pause failure".to_string(),
        },
    );
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(Arc::clone(&behavior)))
            .await;

    let created = orchestrator
        .create_sandbox(create_request(Some(60), &[("team", "pause-failure")]))
        .await?;
    let sandbox_id = created.id;
    assert_metrics_values(
        &orchestrator,
        1,
        0,
        1,
        0,
        created.resources.cpu_count,
        created.resources.memory_mib,
    )
    .await;

    let err = orchestrator
        .pause_sandbox(sandbox_id)
        .await
        .expect_err("pause should fail when backend pause fails");
    assert!(matches!(
        err,
        OrchestratorError::SandboxOperationFailed {
            operation: SandboxOperation::Pause,
            ..
        }
    ));

    let metadata = orchestrator
        .get_sandbox(&sandbox_id)
        .await?
        .expect("sandbox should still exist after failed pause");
    assert_eq!(metadata.state, SandboxState::Running);
    assert_metrics_values(
        &orchestrator,
        1,
        0,
        1,
        0,
        created.resources.cpu_count,
        created.resources.memory_mib,
    )
    .await;
    assert_eq!(
        *resume_calls
            .lock()
            .expect("resume call counter mutex poisoned"),
        1,
        "recoverable pause failure should resume the backend before returning"
    );

    orchestrator.delete_sandbox(sandbox_id).await?;
    Ok(())
}

#[tokio::test]
async fn pause_failure_with_failed_recovery_removes_sandbox() -> Result<()> {
    setup();
    let behavior = Arc::new(MockBehavior::new());
    behavior.push_action(
        MockOperation::Pause,
        MockAction::Fail {
            message: "forced pause failure".to_string(),
        },
    );
    behavior.push_action(
        MockOperation::Resume,
        MockAction::Fail {
            message: "forced resume failure".to_string(),
        },
    );
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(Arc::clone(&behavior)))
            .await;

    let created = orchestrator
        .create_sandbox(create_request(
            Some(60),
            &[("team", "pause-recovery-failure")],
        ))
        .await?;
    let sandbox_id = created.id;

    let err = orchestrator
        .pause_sandbox(sandbox_id)
        .await
        .expect_err("pause should fail terminally when the backend cannot recover");
    let message = format!("{err:#}");
    assert!(matches!(
        err,
        OrchestratorError::SandboxOperationFailed {
            operation: SandboxOperation::Pause,
            ..
        }
    ));
    assert!(message.contains("forced pause failure"), "{message}");
    assert!(message.contains("forced resume failure"), "{message}");

    assert!(orchestrator.get_sandbox(&sandbox_id).await?.is_none());
    assert_proxy_not_found(&orchestrator, &sandbox_id).await?;
    assert_eq!(behavior.stop_calls(), 1);
    assert_metrics_values(&orchestrator, 1, 0, 0, 0, 0, 0).await;
    Ok(())
}

#[tokio::test]
async fn concurrent_pause_when_leader_fails_maps_waiter_to_running_state() -> anyhow::Result<()> {
    setup();
    let behavior = Arc::new(MockBehavior::new());
    behavior.push_action(
        MockOperation::Pause,
        MockAction::FailAfter {
            delay: Duration::from_millis(150),
            message: "forced concurrent pause failure".to_string(),
        },
    );
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(behavior)).await;

    let created = orchestrator
        .create_sandbox(create_request(Some(60), &[("team", "pause-join-failure")]))
        .await?;
    let sandbox_id = created.id;
    assert_metrics_values(
        &orchestrator,
        1,
        0,
        1,
        0,
        created.resources.cpu_count,
        created.resources.memory_mib,
    )
    .await;

    let orch1 = Arc::clone(&orchestrator);
    let orch2 = Arc::clone(&orchestrator);

    let h1 = tokio::spawn(async move { orch1.pause_sandbox(sandbox_id).await });
    sleep(Duration::from_millis(20)).await;
    let h2 = tokio::spawn(async move { orch2.pause_sandbox(sandbox_id).await });

    let r1 = h1.await.expect("pause leader should not panic");
    let r2 = h2.await.expect("pause waiter should not panic");

    let mut saw_pause_failed = false;
    let mut saw_waiter_running = false;
    for result in [r1, r2] {
        match result {
            Err(OrchestratorError::SandboxOperationFailed {
                operation: SandboxOperation::Pause,
                ..
            }) => saw_pause_failed = true,
            Err(OrchestratorError::InvalidSandboxState {
                state: SandboxState::Running,
                ..
            }) => saw_waiter_running = true,
            other => anyhow::bail!("unexpected concurrent pause result: {other:?}"),
        }
    }

    assert!(
        saw_pause_failed,
        "one caller should observe backend pause failure"
    );
    assert!(
        saw_waiter_running,
        "one caller should map joined pause outcome to InvalidSandboxState::Running"
    );
    assert_metrics_values(
        &orchestrator,
        1,
        0,
        1,
        0,
        created.resources.cpu_count,
        created.resources.memory_mib,
    )
    .await;

    orchestrator.delete_sandbox(sandbox_id).await?;
    Ok(())
}

#[tokio::test]
async fn concurrent_resume_when_leader_build_fails_is_consistent() -> anyhow::Result<()> {
    setup();
    let behavior = Arc::new(MockBehavior::new());
    behavior.push_action(
        MockOperation::BuildFromPausedState,
        MockAction::FailAfter {
            delay: Duration::from_millis(250),
            message: "forced concurrent resume failure".to_string(),
        },
    );
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(behavior)).await;

    let created = orchestrator
        .create_sandbox(create_request(Some(60), &[("team", "resume-join-failure")]))
        .await?;
    let id = created.id;
    orchestrator.pause_sandbox(id).await?;
    assert_metrics_values(&orchestrator, 1, 0, 0, 0, 0, 0).await;

    let orch1 = Arc::clone(&orchestrator);
    let orch2 = Arc::clone(&orchestrator);

    let h1 = tokio::spawn(async move { orch1.resume_sandbox(id, NewTimeout::UseExisting).await });
    sleep(Duration::from_millis(100)).await;
    let h2 = tokio::spawn(async move { orch2.resume_sandbox(id, NewTimeout::UseExisting).await });

    let r1 = h1.await.expect("resume leader should not panic");
    let r2 = h2.await.expect("resume waiter should not panic");

    let mut saw_launch_build_failed = false;
    for result in [r1, r2] {
        match result {
            Err(OrchestratorError::SandboxOperationFailed {
                operation: SandboxOperation::Build,
                ..
            }) => saw_launch_build_failed = true,
            Err(OrchestratorError::InvalidSandboxState {
                state: SandboxState::Paused,
                ..
            }) => {}
            Ok(metadata) if metadata.state == SandboxState::Running => {}
            other => anyhow::bail!("unexpected concurrent resume result: {other:?}"),
        }
    }
    assert!(
        saw_launch_build_failed,
        "at least one caller should observe launch build failure"
    );

    let final_state = orchestrator
        .get_sandbox(&id)
        .await?
        .expect("sandbox should still exist")
        .state;
    assert!(
        matches!(final_state, SandboxState::Paused | SandboxState::Running),
        "final state after concurrent resume failure race should be Paused or Running"
    );
    match final_state {
        SandboxState::Paused => assert_metrics_values(&orchestrator, 1, 0, 0, 0, 0, 0).await,
        SandboxState::Running => {
            assert_metrics_values(
                &orchestrator,
                1,
                0,
                1,
                0,
                created.resources.cpu_count,
                created.resources.memory_mib,
            )
            .await
        }
        _ => unreachable!(),
    }

    orchestrator.delete_sandbox(id).await?;
    Ok(())
}

#[tokio::test]
async fn resume_sandbox_start_failure_from_launch_rolls_back_to_paused_and_allows_retry(
) -> Result<()> {
    setup();
    let behavior = Arc::new(MockBehavior::new());
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(behavior.clone())).await;

    let created = orchestrator
        .create_sandbox(create_request(
            Some(60),
            &[("team", "resume-start-failure")],
        ))
        .await?;
    let sandbox_id = created.id;
    orchestrator.pause_sandbox(sandbox_id).await?;
    let paused_metrics = current_metrics(&orchestrator).await;
    assert_metrics_values(&orchestrator, 1, 0, 0, 0, 0, 0).await;
    behavior.push_action(
        MockOperation::StartNowait,
        MockAction::Fail {
            message: "forced resume start_nowait failure".to_string(),
        },
    );

    let err = orchestrator
        .resume_sandbox(sandbox_id, NewTimeout::UseExisting)
        .await
        .expect_err("resume should fail when start_nowait fails after snapshot restore");
    assert!(matches!(
        err,
        OrchestratorError::SandboxOperationFailed {
            operation: SandboxOperation::Start,
            ..
        }
    ));

    let paused = orchestrator
        .get_sandbox(&sandbox_id)
        .await?
        .expect("sandbox metadata should remain after failed resume start");
    assert_eq!(paused.state, SandboxState::Paused);
    assert!(
        paused.paused_state.is_some(),
        "failed resume start should keep paused state for retry"
    );
    assert_metrics_snapshot(&orchestrator, &paused_metrics).await;

    let resumed = orchestrator
        .resume_sandbox(sandbox_id, NewTimeout::UseExisting)
        .await?;
    assert_eq!(resumed.state, SandboxState::Running);
    assert_metrics_values(
        &orchestrator,
        1,
        0,
        1,
        0,
        created.resources.cpu_count,
        created.resources.memory_mib,
    )
    .await;

    orchestrator.delete_sandbox(sandbox_id).await?;
    Ok(())
}

#[tokio::test]
async fn resume_sandbox_wait_ready_failure_from_launch_rolls_back_to_paused_and_allows_retry(
) -> Result<()> {
    setup();
    let behavior = Arc::new(MockBehavior::new());
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(behavior.clone())).await;

    let created = orchestrator
        .create_sandbox(create_request(
            Some(60),
            &[("team", "resume-ready-failure")],
        ))
        .await?;
    let sandbox_id = created.id;
    orchestrator.pause_sandbox(sandbox_id).await?;
    let paused_metrics = current_metrics(&orchestrator).await;
    assert_metrics_values(&orchestrator, 1, 0, 0, 0, 0, 0).await;
    behavior.push_action(
        MockOperation::WaitForReady,
        MockAction::Fail {
            message: "forced resume wait_for_ready failure".to_string(),
        },
    );

    let err = orchestrator
        .resume_sandbox(sandbox_id, NewTimeout::UseExisting)
        .await
        .expect_err("resume should fail when wait_for_ready fails after snapshot restore");
    assert!(matches!(
        err,
        OrchestratorError::SandboxOperationFailed {
            operation: SandboxOperation::WaitReady,
            ..
        }
    ));

    let paused = orchestrator
        .get_sandbox(&sandbox_id)
        .await?
        .expect("sandbox metadata should remain after failed resume readiness wait");
    assert_eq!(paused.state, SandboxState::Paused);
    assert!(
        paused.paused_state.is_some(),
        "failed resume readiness wait should keep paused state for retry"
    );
    assert_metrics_snapshot(&orchestrator, &paused_metrics).await;

    let resumed = orchestrator
        .resume_sandbox(sandbox_id, NewTimeout::UseExisting)
        .await?;
    assert_eq!(resumed.state, SandboxState::Running);
    assert_metrics_values(
        &orchestrator,
        1,
        0,
        1,
        0,
        created.resources.cpu_count,
        created.resources.memory_mib,
    )
    .await;

    orchestrator.delete_sandbox(sandbox_id).await?;
    Ok(())
}

#[tokio::test]
async fn resume_with_volume_mounts_attaches_drives_and_persists_mounts() -> Result<()> {
    setup();
    let behavior = Arc::new(MockBehavior::new());
    behavior.set_available_volume_drive_slots(2);
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(behavior)).await;

    let created = orchestrator
        .create_sandbox(create_request(Some(60), &[("team", "resume-volumes")]))
        .await?;
    orchestrator.pause_sandbox(created.id).await?;

    let mounts = HashMap::from([("/cache".to_string(), "vol_1".to_string())]);
    let resumed = orchestrator
        .resume_sandbox_with_volumes(
            created.id,
            NewTimeout::UseExisting,
            Some(ResumeVolumeMounts {
                mounts: mounts.clone(),
                drives: vec![test_volume_drive("vol_1", "/cache")],
            }),
        )
        .await?;
    assert_eq!(resumed.state, SandboxState::Running);
    assert_eq!(resumed.volume_mounts, mounts);

    let stored = orchestrator
        .get_sandbox(&created.id)
        .await?
        .expect("sandbox metadata should exist after resume");
    assert_eq!(stored.volume_mounts, mounts);

    // Retrying the same request against the already-running sandbox succeeds
    // and does not re-attach anything.
    let retried = orchestrator
        .resume_sandbox_with_volumes(
            created.id,
            NewTimeout::UseExisting,
            Some(ResumeVolumeMounts::restored(mounts.clone())),
        )
        .await?;
    assert_eq!(retried.state, SandboxState::Running);
    assert_eq!(retried.volume_mounts, mounts);

    // A different mount set on a running sandbox conflicts.
    let conflict = orchestrator
        .resume_sandbox_with_volumes(
            created.id,
            NewTimeout::UseExisting,
            Some(ResumeVolumeMounts::restored(HashMap::from([(
                "/data".to_string(),
                "vol_2".to_string(),
            )]))),
        )
        .await
        .expect_err("running sandbox must reject a different mount set");
    assert!(matches!(
        conflict,
        OrchestratorError::VolumeMountConflict { .. }
    ));

    orchestrator.delete_sandbox(created.id).await?;
    Ok(())
}

#[tokio::test]
async fn resume_with_volume_mounts_rejects_more_volumes_than_reserved_slots() -> Result<()> {
    setup();
    let orchestrator = make_orchestrator().await;
    let created = orchestrator
        .create_sandbox(create_request(Some(60), &[("team", "resume-no-slots")]))
        .await?;
    orchestrator.pause_sandbox(created.id).await?;

    let error = orchestrator
        .resume_sandbox_with_volumes(
            created.id,
            NewTimeout::UseExisting,
            Some(ResumeVolumeMounts {
                mounts: HashMap::from([("/cache".to_string(), "vol_1".to_string())]),
                drives: vec![test_volume_drive("vol_1", "/cache")],
            }),
        )
        .await
        .expect_err("paused state without reserved slots must reject new volumes");
    assert!(matches!(
        error,
        OrchestratorError::InvalidVolumeMounts { .. }
    ));

    let paused = orchestrator
        .get_sandbox(&created.id)
        .await?
        .expect("sandbox metadata should remain after rejected resume");
    assert_eq!(paused.state, SandboxState::Paused);
    assert!(paused.volume_mounts.is_empty());

    orchestrator.delete_sandbox(created.id).await?;
    Ok(())
}

#[tokio::test]
async fn resume_with_volume_mounts_requires_prepared_drives() -> Result<()> {
    setup();
    let behavior = Arc::new(MockBehavior::new());
    behavior.set_available_volume_drive_slots(1);
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(behavior)).await;
    let created = orchestrator
        .create_sandbox(create_request(Some(60), &[("team", "resume-no-drives")]))
        .await?;
    orchestrator.pause_sandbox(created.id).await?;

    let error = orchestrator
        .resume_sandbox_with_volumes(
            created.id,
            NewTimeout::UseExisting,
            Some(ResumeVolumeMounts {
                mounts: HashMap::from([("/cache".to_string(), "vol_1".to_string())]),
                drives: Vec::new(),
            }),
        )
        .await
        .expect_err("mounts without prepared drives must be rejected");
    assert!(matches!(
        error,
        OrchestratorError::InvalidVolumeMounts { .. }
    ));

    let empty = orchestrator
        .resume_sandbox_with_volumes(
            created.id,
            NewTimeout::UseExisting,
            Some(ResumeVolumeMounts::restored(HashMap::new())),
        )
        .await
        .expect_err("an empty mount set must be rejected");
    assert!(matches!(
        empty,
        OrchestratorError::InvalidVolumeMounts { .. }
    ));

    orchestrator.delete_sandbox(created.id).await?;
    Ok(())
}

#[tokio::test]
async fn resume_with_volume_mounts_rejects_changing_paused_mounts() -> Result<()> {
    setup();
    let behavior = Arc::new(MockBehavior::new());
    behavior.set_available_volume_drive_slots(2);
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(behavior)).await;
    let created = orchestrator
        .create_sandbox(create_request(Some(60), &[("team", "resume-remount")]))
        .await?;

    let first_mounts = HashMap::from([("/cache".to_string(), "vol_1".to_string())]);
    orchestrator.pause_sandbox(created.id).await?;
    orchestrator
        .resume_sandbox_with_volumes(
            created.id,
            NewTimeout::UseExisting,
            Some(ResumeVolumeMounts {
                mounts: first_mounts.clone(),
                drives: vec![test_volume_drive("vol_1", "/cache")],
            }),
        )
        .await?;
    orchestrator.pause_sandbox(created.id).await?;

    let conflict = orchestrator
        .resume_sandbox_with_volumes(
            created.id,
            NewTimeout::UseExisting,
            Some(ResumeVolumeMounts {
                mounts: HashMap::from([("/data".to_string(), "vol_2".to_string())]),
                drives: vec![test_volume_drive("vol_2", "/data")],
            }),
        )
        .await
        .expect_err("changing mounts of a paused sandbox must conflict");
    assert!(matches!(
        conflict,
        OrchestratorError::VolumeMountConflict { .. }
    ));
    let paused = orchestrator
        .get_sandbox(&created.id)
        .await?
        .expect("sandbox metadata should remain after conflicting resume");
    assert_eq!(paused.state, SandboxState::Paused);
    assert_eq!(paused.volume_mounts, first_mounts);

    // Repeating the paused sandbox's own mounts resumes without new drives.
    let resumed = orchestrator
        .resume_sandbox_with_volumes(
            created.id,
            NewTimeout::UseExisting,
            Some(ResumeVolumeMounts::restored(first_mounts.clone())),
        )
        .await?;
    assert_eq!(resumed.state, SandboxState::Running);
    assert_eq!(resumed.volume_mounts, first_mounts);

    orchestrator.delete_sandbox(created.id).await?;
    Ok(())
}

#[tokio::test]
async fn resume_with_volume_mounts_start_failure_keeps_paused_metadata_and_allows_retry(
) -> Result<()> {
    setup();
    let behavior = Arc::new(MockBehavior::new());
    behavior.set_available_volume_drive_slots(1);
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(behavior.clone())).await;
    let created = orchestrator
        .create_sandbox(create_request(
            Some(60),
            &[("team", "resume-vol-start-fail")],
        ))
        .await?;
    orchestrator.pause_sandbox(created.id).await?;
    behavior.push_action(
        MockOperation::StartNowait,
        MockAction::Fail {
            message: "forced resume start_nowait failure".to_string(),
        },
    );

    let error = orchestrator
        .resume_sandbox_with_volumes(
            created.id,
            NewTimeout::UseExisting,
            Some(ResumeVolumeMounts {
                mounts: HashMap::from([("/cache".to_string(), "vol_1".to_string())]),
                drives: vec![test_volume_drive("vol_1", "/cache")],
            }),
        )
        .await
        .expect_err("resume should fail when start_nowait fails");
    assert!(matches!(
        error,
        OrchestratorError::SandboxOperationFailed {
            operation: SandboxOperation::Start,
            ..
        }
    ));

    let paused = orchestrator
        .get_sandbox(&created.id)
        .await?
        .expect("sandbox metadata should remain after failed resume");
    assert_eq!(paused.state, SandboxState::Paused);
    assert!(paused.paused_state.is_some());
    assert!(
        paused.volume_mounts.is_empty(),
        "failed resume must not persist requested volume mounts"
    );

    let retried = orchestrator
        .resume_sandbox_with_volumes(
            created.id,
            NewTimeout::UseExisting,
            Some(ResumeVolumeMounts {
                mounts: HashMap::from([("/cache".to_string(), "vol_1".to_string())]),
                drives: vec![test_volume_drive("vol_1", "/cache")],
            }),
        )
        .await?;
    assert_eq!(retried.state, SandboxState::Running);
    assert_eq!(retried.volume_mounts.len(), 1);

    orchestrator.delete_sandbox(created.id).await?;
    Ok(())
}

#[tokio::test]
async fn resume_with_volume_mounts_wait_ready_failure_keeps_paused_metadata_and_allows_retry(
) -> Result<()> {
    setup();
    let behavior = Arc::new(MockBehavior::new());
    behavior.set_available_volume_drive_slots(1);
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(behavior.clone())).await;
    let created = orchestrator
        .create_sandbox(create_request(
            Some(60),
            &[("team", "resume-vol-ready-fail")],
        ))
        .await?;
    orchestrator.pause_sandbox(created.id).await?;
    behavior.push_action(
        MockOperation::WaitForReady,
        MockAction::Fail {
            message: "forced resume wait_for_ready failure".to_string(),
        },
    );

    let error = orchestrator
        .resume_sandbox_with_volumes(
            created.id,
            NewTimeout::UseExisting,
            Some(ResumeVolumeMounts {
                mounts: HashMap::from([("/cache".to_string(), "vol_1".to_string())]),
                drives: vec![test_volume_drive("vol_1", "/cache")],
            }),
        )
        .await
        .expect_err("resume should fail when wait_for_ready fails");
    assert!(matches!(
        error,
        OrchestratorError::SandboxOperationFailed {
            operation: SandboxOperation::WaitReady,
            ..
        }
    ));

    let paused = orchestrator
        .get_sandbox(&created.id)
        .await?
        .expect("sandbox metadata should remain after failed resume");
    assert_eq!(paused.state, SandboxState::Paused);
    assert!(paused.volume_mounts.is_empty());

    orchestrator.delete_sandbox(created.id).await?;
    Ok(())
}

#[tokio::test]
async fn resume_without_volume_mounts_leaves_persisted_mounts_untouched() -> Result<()> {
    setup();
    let behavior = Arc::new(MockBehavior::new());
    behavior.set_available_volume_drive_slots(1);
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(behavior)).await;
    let created = orchestrator
        .create_sandbox(create_request(Some(60), &[("team", "resume-no-mounts")]))
        .await?;
    orchestrator.pause_sandbox(created.id).await?;

    let resumed = orchestrator
        .resume_sandbox(created.id, NewTimeout::UseExisting)
        .await?;
    assert_eq!(resumed.state, SandboxState::Running);
    assert!(resumed.volume_mounts.is_empty());

    orchestrator.delete_sandbox(created.id).await?;
    Ok(())
}

fn test_volume_drive(volume_id: &str, mount_path: &str) -> crate::sandbox::ExtraDrive {
    crate::sandbox::ExtraDrive::try_new_overlaybd_with_mount_path(
        volume_id.to_string(),
        PathBuf::from(format!("/tmp/{volume_id}/image.json")),
        false,
        PathBuf::from(mount_path),
        None::<PathBuf>,
    )
    .expect("test volume drive should be valid")
}

#[tokio::test]
async fn resume_marks_resuming_and_deletes_record_after_success() -> Result<()> {
    setup();
    let persister = RecordingPersister::default();
    let orchestrator = make_orchestrator_without_background_with_factory_and_persister(
        InMemoryMetadataStore::new(),
        MockBackendFactory::new(),
        persister.clone(),
    );
    let created = orchestrator
        .create_sandbox(create_request(Some(60), &[("team", "resume-persist")]))
        .await?;
    orchestrator.pause_sandbox(created.id).await?;
    persister.clear_calls();

    orchestrator
        .resume_sandbox(created.id, NewTimeout::UseExisting)
        .await?;

    assert_eq!(
        persister.calls(),
        vec![RecordingCall::MarkResuming, RecordingCall::DeleteRecord]
    );
    let metadata = orchestrator
        .get_sandbox(&created.id)
        .await?
        .expect("metadata should remain after resume");
    assert_eq!(metadata.state, SandboxState::Running);
    persister.clear_calls();

    orchestrator.delete_sandbox(created.id).await?;
    assert_eq!(
        persister.calls(),
        vec![RecordingCall::DeleteRecordAndArtifacts]
    );
    Ok(())
}

#[tokio::test]
async fn resume_mark_resuming_failure_restores_paused_metadata() -> Result<()> {
    setup();
    let persister = RecordingPersister::default();
    let orchestrator = make_orchestrator_without_background_with_factory_and_persister(
        InMemoryMetadataStore::new(),
        MockBackendFactory::new(),
        persister.clone(),
    );
    let created = orchestrator
        .create_sandbox(create_request(Some(60), &[("team", "resume-mark-fail")]))
        .await?;
    orchestrator.pause_sandbox(created.id).await?;
    persister.clear_calls();
    persister.fail_next(RecordingCall::MarkResuming);

    let err = orchestrator
        .resume_sandbox(created.id, NewTimeout::UseExisting)
        .await
        .expect_err("resume should fail when persister cannot mark record resuming");

    assert!(matches!(err, OrchestratorError::InternalError(_)));
    assert_eq!(persister.calls(), vec![RecordingCall::MarkResuming]);
    let metadata = orchestrator
        .get_sandbox(&created.id)
        .await?
        .expect("metadata should remain after resume mark failure");
    assert_eq!(metadata.state, SandboxState::Paused);
    assert!(metadata.paused_state.is_some());
    assert_proxy_paused(&orchestrator, &created.id).await?;
    assert_metrics_values(&orchestrator, 1, 0, 0, 0, 0, 0).await;
    Ok(())
}

#[tokio::test]
async fn resume_launch_failure_rolls_back_resuming_record() -> Result<()> {
    setup();
    let persister = RecordingPersister::default();
    let behavior = Arc::new(MockBehavior::new());
    let orchestrator = make_orchestrator_without_background_with_factory_and_persister(
        InMemoryMetadataStore::new(),
        MockBackendFactory::with_behavior(behavior.clone()),
        persister.clone(),
    );
    let created = orchestrator
        .create_sandbox(create_request(Some(60), &[("team", "resume-launch-fail")]))
        .await?;
    orchestrator.pause_sandbox(created.id).await?;
    persister.clear_calls();
    behavior.push_action(
        MockOperation::WaitForReady,
        MockAction::Fail {
            message: "forced resume wait failure".to_string(),
        },
    );

    let err = orchestrator
        .resume_sandbox(created.id, NewTimeout::UseExisting)
        .await
        .expect_err("resume should fail when restored sandbox does not become ready");

    assert!(matches!(
        err,
        OrchestratorError::SandboxOperationFailed {
            operation: SandboxOperation::WaitReady,
            ..
        }
    ));
    assert_eq!(
        persister.calls(),
        vec![RecordingCall::MarkResuming, RecordingCall::RollbackResuming]
    );
    let metadata = orchestrator
        .get_sandbox(&created.id)
        .await?
        .expect("metadata should remain after resume launch failure");
    assert_eq!(metadata.state, SandboxState::Paused);
    assert_proxy_paused(&orchestrator, &created.id).await?;
    assert_metrics_values(&orchestrator, 1, 0, 0, 0, 0, 0).await;
    Ok(())
}

/// A resume that carries attribution labels replaces the reserved
/// `preloop.attr.*` keys wholesale, keeps foreign keys, and writes the labels
/// in the resuming mark's own record write — never a follow-up metadata write.
#[tokio::test]
async fn resume_with_metadata_replaces_attribution_labels_in_one_record_write() -> Result<()> {
    setup();
    let persister = RecordingPersister::default();
    let orchestrator = make_orchestrator_without_background_with_factory_and_persister(
        InMemoryMetadataStore::new(),
        MockBackendFactory::new(),
        persister.clone(),
    );
    let created = orchestrator
        .create_sandbox(create_request(
            Some(60),
            &[
                ("team", "infra"),
                ("preloop.attr.run", "run-1"),
                ("preloop.attr.job", "job-1"),
            ],
        ))
        .await?;
    orchestrator.pause_sandbox(created.id).await?;
    persister.clear_calls();

    let resumed = orchestrator
        .resume_sandbox_with_volumes_and_metadata(
            created.id,
            NewTimeout::UseExisting,
            None,
            Some(HashMap::from([(
                "preloop.attr.run".to_string(),
                "run-2".to_string(),
            )])),
        )
        .await?;

    // The response carries the stored metadata: the new claim's reserved keys
    // replace the previous claim's wholesale, foreign keys are untouched.
    assert_eq!(resumed.state, SandboxState::Running);
    let expected = HashMap::from([
        ("team".to_string(), "infra".to_string()),
        ("preloop.attr.run".to_string(), "run-2".to_string()),
    ]);
    assert_eq!(resumed.user_metadata.as_ref(), Some(&expected));

    // GET and the metadata-filtered list report the same labels.
    let stored = orchestrator
        .get_sandbox(&created.id)
        .await?
        .expect("sandbox should remain after resume");
    assert_eq!(stored.user_metadata.as_ref(), Some(&expected));
    let listed = orchestrator
        .list_sandboxes_filtered(SandboxListFilter {
            user_metadata: Some(HashMap::from([(
                "preloop.attr.run".to_string(),
                "run-2".to_string(),
            )])),
            ..SandboxListFilter::matches_all()
        })
        .await?;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, created.id);

    // One record write: the resuming mark already carries the labels, so the
    // acquire path issues no separate metadata update.
    assert_eq!(
        persister.calls(),
        vec![RecordingCall::MarkResuming, RecordingCall::DeleteRecord]
    );
    assert_eq!(persister.resumed_metadata(), vec![Some(expected)]);

    // A second resume on the now-running sandbox replaces the labels again,
    // in memory only: a running sandbox has no record until it pauses.
    let rerun = orchestrator
        .resume_sandbox_with_volumes_and_metadata(
            created.id,
            NewTimeout::UseExisting,
            None,
            Some(HashMap::from([(
                "preloop.attr.run".to_string(),
                "run-3".to_string(),
            )])),
        )
        .await?;
    assert_eq!(
        rerun
            .user_metadata
            .as_ref()
            .and_then(|metadata| metadata.get("preloop.attr.run"))
            .map(String::as_str),
        Some("run-3")
    );
    assert_eq!(
        rerun
            .user_metadata
            .as_ref()
            .and_then(|metadata| metadata.get("preloop.attr.job")),
        None,
        "the replaced claim's other labels must not come back"
    );
    assert_eq!(
        persister.calls(),
        vec![RecordingCall::MarkResuming, RecordingCall::DeleteRecord]
    );

    orchestrator.delete_sandbox(created.id).await?;
    Ok(())
}

/// A resume without `metadata` leaves the stored labels alone, and the merged
/// `PATCH /metadata` route keeps merging afterwards.
#[tokio::test]
async fn resume_without_metadata_keeps_stored_attribution_labels() -> Result<()> {
    setup();
    let persister = RecordingPersister::default();
    let orchestrator = make_orchestrator_without_background_with_factory_and_persister(
        InMemoryMetadataStore::new(),
        MockBackendFactory::new(),
        persister.clone(),
    );
    let created = orchestrator
        .create_sandbox(create_request(
            Some(60),
            &[("team", "infra"), ("preloop.attr.run", "run-1")],
        ))
        .await?;
    orchestrator.pause_sandbox(created.id).await?;
    persister.clear_calls();

    let resumed = orchestrator
        .resume_sandbox(created.id, NewTimeout::UseExisting)
        .await?;
    assert_eq!(
        resumed
            .user_metadata
            .as_ref()
            .and_then(|metadata| metadata.get("preloop.attr.run"))
            .map(String::as_str),
        Some("run-1"),
        "a resume without metadata must leave the stored labels alone"
    );
    assert_eq!(
        persister.resumed_metadata(),
        vec![None],
        "the record keeps its own metadata when the resume carries none"
    );

    // The PATCH route still merges, so a correction can add keys without
    // replacing the claim's set.
    orchestrator
        .merge_sandbox_metadata(
            created.id,
            &HashMap::from([("preloop.attr.job".to_string(), "job-2".to_string())]),
            &[],
        )
        .await?;
    let merged = orchestrator
        .get_sandbox(&created.id)
        .await?
        .expect("sandbox should remain after merge")
        .user_metadata
        .expect("merged metadata");
    assert_eq!(
        merged.get("preloop.attr.run").map(String::as_str),
        Some("run-1")
    );
    assert_eq!(
        merged.get("preloop.attr.job").map(String::as_str),
        Some("job-2")
    );

    orchestrator.delete_sandbox(created.id).await?;
    Ok(())
}

/// Resume metadata is attribution-only: foreign keys are rejected, an empty
/// map clears the reserved keys, and the merged map obeys the metadata limits.
#[tokio::test]
async fn resume_metadata_rejects_foreign_keys_and_over_limit_maps() -> Result<()> {
    setup();
    let persister = RecordingPersister::default();
    let orchestrator = make_orchestrator_without_background_with_factory_and_persister(
        InMemoryMetadataStore::new(),
        MockBackendFactory::new(),
        persister.clone(),
    );
    let created = orchestrator
        .create_sandbox(create_request(
            Some(60),
            &[("team", "infra"), ("preloop.attr.run", "run-1")],
        ))
        .await?;
    orchestrator.pause_sandbox(created.id).await?;
    persister.clear_calls();

    let err = orchestrator
        .resume_sandbox_with_volumes_and_metadata(
            created.id,
            NewTimeout::UseExisting,
            None,
            Some(HashMap::from([(
                "owner".to_string(),
                "preloop".to_string(),
            )])),
        )
        .await
        .expect_err("a key outside the reserved namespace must be rejected");
    assert!(
        matches!(err, OrchestratorError::InvalidMetadata { .. }),
        "unexpected error: {err:?}"
    );
    assert_eq!(
        persister.calls(),
        Vec::<RecordingCall>::new(),
        "a rejected resume must not touch persistence"
    );
    let paused = orchestrator
        .get_sandbox(&created.id)
        .await?
        .expect("sandbox should remain paused after rejection");
    assert_eq!(paused.state, SandboxState::Paused);

    // An empty map is a valid replacement: the reserved keys are cleared and
    // foreign keys stay.
    let cleared = orchestrator
        .resume_sandbox_with_volumes_and_metadata(
            created.id,
            NewTimeout::UseExisting,
            None,
            Some(HashMap::new()),
        )
        .await?;
    assert_eq!(
        cleared.user_metadata,
        Some(HashMap::from([("team".to_string(), "infra".to_string())]))
    );
    orchestrator.delete_sandbox(created.id).await?;

    // The limits apply to the merged result: 64 stored foreign keys plus one
    // label exceed the entry limit.
    let stored: HashMap<String, String> = (0..64)
        .map(|index| (format!("key-{index}"), "value".to_string()))
        .collect();
    let mut request = create_request(Some(60), &[]);
    request.user_metadata = Some(stored);
    let created = orchestrator.create_sandbox(request).await?;
    orchestrator.pause_sandbox(created.id).await?;
    let err = orchestrator
        .resume_sandbox_with_volumes_and_metadata(
            created.id,
            NewTimeout::UseExisting,
            None,
            Some(HashMap::from([(
                "preloop.attr.run".to_string(),
                "run-2".to_string(),
            )])),
        )
        .await
        .expect_err("the merged map must not exceed the entry limit");
    assert!(
        matches!(err, OrchestratorError::InvalidMetadata { .. }),
        "unexpected error: {err:?}"
    );
    let oversized = HashMap::from([(format!("preloop.attr.{}", "k".repeat(120)), "v".to_string())]);
    let err = orchestrator
        .resume_sandbox_with_volumes_and_metadata(
            created.id,
            NewTimeout::UseExisting,
            None,
            Some(oversized),
        )
        .await
        .expect_err("an oversized reserved key must be rejected");
    assert!(
        matches!(err, OrchestratorError::InvalidMetadata { .. }),
        "unexpected error: {err:?}"
    );

    orchestrator.delete_sandbox(created.id).await?;
    Ok(())
}

/// A failed resuming mark leaves the in-memory metadata with the labels the
/// sandbox had before the request.
#[tokio::test]
async fn resume_mark_resuming_failure_restores_previous_attribution_labels() -> Result<()> {
    setup();
    let persister = RecordingPersister::default();
    let orchestrator = make_orchestrator_without_background_with_factory_and_persister(
        InMemoryMetadataStore::new(),
        MockBackendFactory::new(),
        persister.clone(),
    );
    let created = orchestrator
        .create_sandbox(create_request(
            Some(60),
            &[("team", "infra"), ("preloop.attr.run", "run-1")],
        ))
        .await?;
    orchestrator.pause_sandbox(created.id).await?;
    persister.clear_calls();
    persister.fail_next(RecordingCall::MarkResuming);

    let err = orchestrator
        .resume_sandbox_with_volumes_and_metadata(
            created.id,
            NewTimeout::UseExisting,
            None,
            Some(HashMap::from([(
                "preloop.attr.run".to_string(),
                "run-2".to_string(),
            )])),
        )
        .await
        .expect_err("resume should fail when the resuming mark cannot be written");

    assert!(matches!(err, OrchestratorError::InternalError(_)));
    assert_eq!(persister.calls(), vec![RecordingCall::MarkResuming]);
    let metadata = orchestrator
        .get_sandbox(&created.id)
        .await?
        .expect("metadata should remain after resume mark failure")
        .user_metadata
        .expect("stored metadata");
    assert_eq!(
        metadata.get("preloop.attr.run").map(String::as_str),
        Some("run-1"),
        "the labels of a failed resume must not stick"
    );
    assert_eq!(metadata.get("team").map(String::as_str), Some("infra"));
    Ok(())
}

/// The labels a resume writes reach the persisted record through the resuming
/// mark's single write: a failed resume followed by a restart restores the
/// sandbox with them, without any metadata PATCH.
#[tokio::test]
async fn resume_metadata_is_durable_in_the_resuming_record() -> Result<()> {
    setup();
    let temp = TempDir::new().expect("tempdir");
    let records_root = temp.path().to_path_buf();

    // Scoped so the first orchestrator, and the RocksDB handle its persister
    // holds, are dropped before the "restarted" process opens the same records.
    let sandbox_id = {
        let behavior = Arc::new(MockBehavior::new());
        let orchestrator = make_orchestrator_without_background_with_factory_and_persister(
            InMemoryMetadataStore::new(),
            MockBackendFactory::with_behavior(behavior.clone()),
            FileBackedSandboxPersister::new_for_test(records_root.clone()),
        );
        let created = orchestrator
            .create_sandbox(create_request(
                Some(60),
                &[("team", "pool"), ("preloop.attr.run", "run-1")],
            ))
            .await?;
        orchestrator.pause_sandbox(created.id).await?;
        // Fail after the resuming mark: the claim's labels are in the record,
        // and the rollback returns it to a loadable paused record carrying
        // them.
        behavior.push_action(
            MockOperation::WaitForReady,
            MockAction::Fail {
                message: "forced resume wait failure".to_string(),
            },
        );
        orchestrator
            .resume_sandbox_with_volumes_and_metadata(
                created.id,
                NewTimeout::UseExisting,
                None,
                Some(HashMap::from([
                    ("preloop.attr.run".to_string(), "run-2".to_string()),
                    ("preloop.attr.job".to_string(), "job-2".to_string()),
                ])),
            )
            .await
            .expect_err("resume should fail when the restored sandbox is not ready");
        created.id
    };

    let restarted = Orchestrator::new(
        InMemoryMetadataStore::new(),
        MockBackendFactory::new(),
        FileBackedSandboxPersister::new_for_test(records_root),
    )
    .await?;
    let restored = restarted
        .get_sandbox(&sandbox_id)
        .await?
        .expect("paused sandbox should be restored after a restart");
    assert_eq!(restored.state, SandboxState::Paused);
    let metadata = restored.user_metadata.expect("restored metadata");
    assert_eq!(
        metadata.get("preloop.attr.run").map(String::as_str),
        Some("run-2")
    );
    assert_eq!(
        metadata.get("preloop.attr.job").map(String::as_str),
        Some("job-2")
    );
    assert_eq!(metadata.get("team").map(String::as_str), Some("pool"));
    Ok(())
}

#[tokio::test]
async fn delete_when_stop_fails_returns_error_and_allows_retry() -> Result<()> {
    setup();
    let behavior = Arc::new(MockBehavior::new());
    behavior.push_action(
        MockOperation::Stop,
        MockAction::Fail {
            message: "forced stop failure".to_string(),
        },
    );
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(behavior)).await;

    let created = orchestrator
        .create_sandbox(create_request(Some(60), &[("team", "delete-stop-failure")]))
        .await?;
    let sandbox_id = created.id;
    assert_metrics_values(
        &orchestrator,
        1,
        0,
        1,
        0,
        created.resources.cpu_count,
        created.resources.memory_mib,
    )
    .await;

    let err = orchestrator
        .delete_sandbox(sandbox_id)
        .await
        .expect_err("delete should fail when backend stop fails");
    assert!(matches!(
        err,
        OrchestratorError::SandboxOperationFailed {
            operation: SandboxOperation::Stop,
            ..
        }
    ));

    assert_eq!(
        orchestrator
            .get_sandbox(&sandbox_id)
            .await?
            .expect("Killing record")
            .state,
        SandboxState::Killing
    );
    orchestrator.delete_sandbox(sandbox_id).await?;
    assert!(orchestrator.get_sandbox(&sandbox_id).await?.is_none());
    assert_metrics_values(&orchestrator, 1, 0, 0, 0, 0, 0).await;
    Ok(())
}

#[tokio::test]
async fn resume_running_with_none_timeout_clears_timeout() -> Result<()> {
    setup();
    let orchestrator = make_orchestrator().await;
    let created = orchestrator
        .create_sandbox(create_request(
            Some(77),
            &[("team", "resume-running-none-timeout")],
        ))
        .await?;
    let sandbox_id = created.id;
    assert_metrics_values(
        &orchestrator,
        1,
        0,
        1,
        0,
        created.resources.cpu_count,
        created.resources.memory_mib,
    )
    .await;

    let resumed = orchestrator
        .resume_sandbox(sandbox_id, NewTimeout::None)
        .await?;
    assert_eq!(resumed.state, SandboxState::Running);
    assert_eq!(resumed.timeout, None);
    assert_metrics_values(
        &orchestrator,
        1,
        0,
        1,
        0,
        created.resources.cpu_count,
        created.resources.memory_mib,
    )
    .await;

    orchestrator.delete_sandbox(sandbox_id).await?;
    Ok(())
}

#[tokio::test]
async fn resume_rejects_paused_sandbox_from_other_virtualization_mode_without_mutation() {
    use crate::virtualization::VirtualizationMode;

    setup();
    let sandbox_id = SandboxId::new();
    let node_mode = ConfigManager::global_config().virtualization_mode;
    let sandbox_mode = match node_mode {
        VirtualizationMode::Kvm => VirtualizationMode::Pvm,
        VirtualizationMode::Pvm => VirtualizationMode::Kvm,
    };
    let persister = RecordingPersister::with_loaded(vec![SandboxMetadata {
        id: sandbox_id,
        state: SandboxState::Paused,
        virtualization_mode: sandbox_mode,
        paused_state: None,
        ..Default::default()
    }]);
    let orchestrator = Orchestrator::new_inner(
        InMemoryMetadataStore::new(),
        MockBackendFactory::new(),
        persister.clone(),
        test_runtime_image_refs(),
    )
    .await
    .expect("orchestrator should retain incompatible paused metadata");

    let listed = orchestrator.list_sandboxes().await.expect("list metadata");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, sandbox_id);
    assert_eq!(listed[0].virtualization_mode, sandbox_mode);

    let error = orchestrator
        .resume_sandbox(sandbox_id, NewTimeout::UseExisting)
        .await
        .expect_err("cross-mode paused sandbox must not resume");

    assert!(matches!(
        error,
        OrchestratorError::VirtualizationModeMismatch {
            resource,
            resource_mode,
            node_mode: actual_node_mode,
        } if resource == format!("paused sandbox {sandbox_id}")
            && resource_mode == sandbox_mode
            && actual_node_mode == node_mode
    ));
    let metadata = orchestrator
        .get_sandbox(&sandbox_id)
        .await
        .expect("get metadata")
        .expect("metadata remains visible");
    assert_eq!(metadata.state, SandboxState::Paused);
    assert_eq!(metadata.virtualization_mode, sandbox_mode);
    assert!(metadata.paused_state.is_none());
    assert_eq!(persister.calls(), vec![RecordingCall::LoadAll]);
}

#[tokio::test]
async fn auto_evict_expired_sandbox() -> anyhow::Result<()> {
    setup();
    let orchestrator = make_orchestrator().await;
    let case_id = Uuid::now_v7().to_string();
    let pause_request = create_request(Some(1), &[("case_id", case_id.as_str())]);
    let mut delete_request = pause_request.clone();
    delete_request.timeout_action = SandboxTimeoutAction::Delete;

    let to_pause = orchestrator.create_sandbox(pause_request).await?;
    let to_delete = orchestrator.create_sandbox(delete_request).await?;

    assert!(orchestrator.get_sandbox(&to_pause.id).await?.is_some());
    assert!(orchestrator.get_sandbox(&to_delete.id).await?.is_some());
    assert_metrics_values(
        &orchestrator,
        2,
        0,
        2,
        0,
        to_pause.resources.cpu_count + to_delete.resources.cpu_count,
        to_pause.resources.memory_mib + to_delete.resources.memory_mib,
    )
    .await;

    let auto_evict_timeout = Duration::from_secs(20);
    let poll_interval = Duration::from_millis(100);
    let deadline = std::time::Instant::now() + auto_evict_timeout;

    let mut paused = false;
    let mut deleted = false;
    while !(paused && deleted) {
        if !paused {
            let metadata = orchestrator
                .get_sandbox(&to_pause.id)
                .await?
                .expect("sandbox metadata should exist while waiting for auto-evict");

            if metadata.state == SandboxState::Paused {
                paused = true;
            }

            if std::time::Instant::now() >= deadline {
                orchestrator.delete_sandbox(to_pause.id).await?;
                return Err(anyhow::anyhow!(
                    "sandbox was not auto-paused before timeout, final state: {:?}",
                    metadata.state
                ));
            }
        }
        if !deleted {
            if orchestrator.get_sandbox(&to_delete.id).await?.is_none() {
                deleted = true;
            } else if std::time::Instant::now() >= deadline {
                orchestrator.delete_sandbox(to_delete.id).await?;
                return Err(anyhow::anyhow!(
                    "sandbox was not auto-deleted before timeout"
                ));
            }
        }

        sleep(poll_interval).await;
    }

    let paused_sandbox = orchestrator
        .get_sandbox(&to_pause.id)
        .await?
        .expect("sandbox should still exist after auto-pause");
    assert_eq!(paused_sandbox.state, SandboxState::Paused);
    assert_metrics_values(&orchestrator, 2, 0, 0, 0, 0, 0).await;
    assert_proxy_paused(&orchestrator, &to_pause.id).await?;

    orchestrator.delete_sandbox(to_pause.id).await?;
    assert!(orchestrator.get_sandbox(&to_pause.id).await?.is_none());
    assert_metrics_values(&orchestrator, 2, 0, 0, 0, 0, 0).await;
    assert_proxy_not_found(&orchestrator, &to_pause.id).await?;

    Ok(())
}

#[tokio::test]
async fn auto_evict_task_does_not_keep_orchestrator_alive() -> anyhow::Result<()> {
    setup();
    let orchestrator = make_orchestrator().await;
    let weak = Arc::downgrade(&orchestrator);

    drop(orchestrator);
    tokio::task::yield_now().await;

    assert!(weak.upgrade().is_none());
    Ok(())
}

#[tokio::test]
async fn shutdown_pauses_running_sandboxes_and_rejects_new_lifecycle_operations() -> Result<()> {
    setup();
    let persister = RecordingPersister::default();
    let orchestrator = make_orchestrator_without_background_with_factory_and_persister(
        InMemoryMetadataStore::new(),
        MockBackendFactory::new(),
        persister.clone(),
    );
    let first = orchestrator
        .create_sandbox(create_request(Some(60), &[("team", "shutdown-all-1")]))
        .await?;
    let second = orchestrator
        .create_sandbox(create_request(Some(60), &[("team", "shutdown-all-2")]))
        .await?;
    assert_metrics_values(
        &orchestrator,
        2,
        0,
        2,
        0,
        first.resources.cpu_count + second.resources.cpu_count,
        first.resources.memory_mib + second.resources.memory_mib,
    )
    .await;

    orchestrator.shutdown().await?;

    let sandboxes = orchestrator.list_sandboxes().await?;
    assert_eq!(sandboxes.len(), 2);
    assert!(sandboxes
        .iter()
        .all(|metadata| metadata.state == SandboxState::Paused));
    assert_metrics_values(&orchestrator, 2, 0, 0, 0, 0, 0).await;
    assert_proxy_paused(&orchestrator, &first.id).await?;
    assert_proxy_paused(&orchestrator, &second.id).await?;
    assert_eq!(
        persister.calls(),
        vec![
            RecordingCall::AllocateArtifactRoot,
            RecordingCall::PersistPaused,
            RecordingCall::AllocateArtifactRoot,
            RecordingCall::PersistPaused
        ]
    );

    let err = orchestrator
        .create_sandbox(create_request(Some(60), &[("team", "shutdown-reject")]))
        .await
        .expect_err("shutdown orchestrator should reject new sandbox creation");
    assert!(matches!(err, OrchestratorError::ShuttingDown));
    assert_metrics_values(&orchestrator, 2, 1, 0, 0, 0, 0).await;

    Ok(())
}

#[tokio::test]
async fn shutdown_succeeds_when_stop_after_pause_fails() -> Result<()> {
    setup();
    let behavior = Arc::new(MockBehavior::new());
    behavior.push_action(
        MockOperation::Stop,
        MockAction::Fail {
            message: "shutdown stop failure 1".to_string(),
        },
    );
    behavior.push_action(
        MockOperation::Stop,
        MockAction::Fail {
            message: "shutdown stop failure 2".to_string(),
        },
    );
    behavior.push_action(
        MockOperation::Stop,
        MockAction::Fail {
            message: "shutdown stop failure 3".to_string(),
        },
    );
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(behavior)).await;

    let created = orchestrator
        .create_sandbox(create_request(
            Some(60),
            &[("team", "shutdown-stop-failure")],
        ))
        .await?;
    let sandbox_id = created.id;

    orchestrator.shutdown().await?;

    let metadata = orchestrator
        .get_sandbox(&sandbox_id)
        .await?
        .expect("paused sandbox metadata should remain after shutdown");
    assert_eq!(metadata.state, SandboxState::Paused);

    orchestrator.delete_sandbox(sandbox_id).await?;
    Ok(())
}

#[tokio::test]
async fn shutdown_retries_pause_failures_and_preserves_sandbox_on_success() -> Result<()> {
    setup();
    let behavior = Arc::new(MockBehavior::new());
    behavior.push_action(
        MockOperation::Pause,
        MockAction::Fail {
            message: "shutdown pause failure".to_string(),
        },
    );
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(behavior)).await;

    let created = orchestrator
        .create_sandbox(create_request(
            Some(60),
            &[("team", "shutdown-pause-retry")],
        ))
        .await?;
    let sandbox_id = created.id;

    orchestrator.shutdown().await?;

    let metadata = orchestrator
        .get_sandbox(&sandbox_id)
        .await?
        .expect("sandbox metadata should remain after shutdown retry succeeds");
    assert_eq!(metadata.state, SandboxState::Paused);

    Ok(())
}

#[tokio::test]
async fn shutdown_returns_error_after_exhausting_pause_retries() -> Result<()> {
    setup();
    let behavior = Arc::new(MockBehavior::new());
    for pass in 1..=3 {
        behavior.push_action(
            MockOperation::Pause,
            MockAction::Fail {
                message: format!("shutdown pause failure pass {pass}"),
            },
        );
    }
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(behavior)).await;

    let created = orchestrator
        .create_sandbox(create_request(
            Some(60),
            &[("team", "shutdown-pause-failure")],
        ))
        .await?;

    let err = orchestrator
        .shutdown()
        .await
        .expect_err("shutdown should fail after exhausting pause retries");
    assert!(matches!(err, OrchestratorError::InternalError(_)));

    let metadata = orchestrator
        .get_sandbox(&created.id)
        .await?
        .expect("running sandbox metadata should remain after failed shutdown pause");
    assert_eq!(metadata.state, SandboxState::Running);

    Ok(())
}

#[tokio::test]
async fn shutdown_reuses_recorded_success_instead_of_running_cleanup_again() -> Result<()> {
    setup();
    let behavior = Arc::new(MockBehavior::new());
    behavior.push_action(
        MockOperation::Stop,
        MockAction::Fail {
            message: "shutdown memoized failure 1".to_string(),
        },
    );
    behavior.push_action(
        MockOperation::Stop,
        MockAction::Fail {
            message: "shutdown memoized failure 2".to_string(),
        },
    );
    behavior.push_action(
        MockOperation::Stop,
        MockAction::Fail {
            message: "shutdown memoized failure 3".to_string(),
        },
    );
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(behavior)).await;

    let created = orchestrator
        .create_sandbox(create_request(
            Some(60),
            &[("team", "shutdown-memoized-failure")],
        ))
        .await?;
    let sandbox_id = created.id;

    orchestrator.shutdown().await?;
    orchestrator.shutdown().await?;

    let metadata = orchestrator
        .get_sandbox(&sandbox_id)
        .await?
        .expect("paused sandbox metadata should remain after shutdown");
    assert_eq!(metadata.state, SandboxState::Paused);

    Ok(())
}

#[tokio::test]
async fn launch_sandbox_rejects_when_orchestrator_is_already_shutting_down() -> Result<()> {
    setup();
    let orchestrator = make_orchestrator_without_background_with_factory(
        InMemoryMetadataStore::new(),
        MockBackendFactory::new(),
    );
    orchestrator.is_shutting_down.store(true, Ordering::Release);

    let err = Arc::clone(&orchestrator)
        .launch_sandbox(create_launch_plan_with_resources(SandboxId::new()))
        .await
        .expect_err("launch_sandbox should reject when shutdown has already begun");

    assert!(matches!(err, OrchestratorError::ShuttingDown));
    assert!(orchestrator.store.list().await?.is_empty());
    assert_eq!(
        current_metrics(orchestrator.as_ref()).await,
        OrchestratorMetrics::default()
    );
    Ok(())
}

#[tokio::test]
async fn launch_sandbox_create_add_failure_stops_backend_and_reverts_metrics() -> Result<()> {
    setup();
    let store_control = Arc::new(ScriptedStoreControl::default());
    store_control.push_add_action(StoreAction::Fail(StoreError::Backend {
        source: anyhow::anyhow!("forced add failure"),
    }));
    let backend_control = Arc::new(MockBehavior::new());
    let orchestrator = make_orchestrator_without_background_with_factory(
        ScriptedStore::new(store_control),
        MockBackendFactory::with_behavior(backend_control.clone()),
    );

    let err = Arc::clone(&orchestrator)
        .launch_sandbox(create_launch_plan_with_resources(SandboxId::new()))
        .await
        .expect_err("launch_sandbox should fail when persisting creating metadata fails");

    assert!(matches!(err, OrchestratorError::StoreOperationFailed(_)));
    assert_eq!(backend_control.stop_calls(), 1);
    assert!(orchestrator.sandboxes.read().await.is_empty());
    assert!(orchestrator.store.list().await?.is_empty());
    assert_eq!(
        current_metrics(orchestrator.as_ref()).await,
        OrchestratorMetrics::default()
    );
    Ok(())
}

#[tokio::test]
async fn launch_sandbox_create_starts_timeout_after_ready() -> Result<()> {
    setup();
    let store_control = Arc::new(ScriptedStoreControl::default());
    let saw_creating_expiry = Arc::new(StdMutex::new(None));
    let saw_creating_expiry_for_hook = Arc::clone(&saw_creating_expiry);
    store_control.set_on_add(Arc::new(move |metadata| {
        *saw_creating_expiry_for_hook
            .lock()
            .expect("creating expiry mutex poisoned") = Some(metadata.expires_at);
    }));
    let orchestrator = make_orchestrator_without_background(ScriptedStore::new(store_control));

    let created = Arc::clone(&orchestrator)
        .launch_sandbox(create_launch_plan_with_resources(SandboxId::new()))
        .await?;

    assert_eq!(
        *saw_creating_expiry
            .lock()
            .expect("creating expiry mutex poisoned"),
        Some(None),
        "creating metadata should not start the timeout clock"
    );
    assert_eq!(created.timeout, Some(Duration::from_secs(15)));
    assert!(
        created.expires_at.is_some(),
        "running metadata should start the timeout clock"
    );

    orchestrator.delete_sandbox(created.id).await?;
    Ok(())
}

#[tokio::test]
async fn launch_sandbox_shutdown_just_after_start_stops_without_persisting_state() -> Result<()> {
    setup();
    let backend_control = Arc::new(MockBehavior::new());
    backend_control.push_action(
        MockOperation::StartNowait,
        MockAction::SucceedAfter(Duration::from_millis(10)),
    );
    let orchestrator = make_orchestrator_without_background_with_factory(
        InMemoryMetadataStore::new(),
        MockBackendFactory::with_behavior(backend_control.clone()),
    );
    let orchestrator_weak = Arc::downgrade(&orchestrator);
    backend_control.set_on_operation(
        MockOperation::StartNowait,
        Arc::new(move || {
            if let Some(orchestrator) = orchestrator_weak.upgrade() {
                orchestrator.is_shutting_down.store(true, Ordering::Release);
            }
        }),
    );

    let err = Arc::clone(&orchestrator)
        .launch_sandbox(create_launch_plan_with_resources(SandboxId::new()))
        .await
        .expect_err("launch_sandbox should stop after start if shutdown begins immediately");

    assert!(matches!(err, OrchestratorError::ShuttingDown));
    assert_eq!(backend_control.stop_calls(), 1);
    assert!(orchestrator.sandboxes.read().await.is_empty());
    assert!(orchestrator.store.list().await?.is_empty());
    assert_eq!(
        current_metrics(orchestrator.as_ref()).await,
        OrchestratorMetrics::default()
    );
    Ok(())
}

#[tokio::test]
async fn launch_sandbox_shutdown_before_wait_for_ready_rolls_back_create_state() -> Result<()> {
    setup();
    let store_control = Arc::new(ScriptedStoreControl::default());
    let backend_control = Arc::new(MockBehavior::new());
    let orchestrator = make_orchestrator_without_background_with_factory(
        ScriptedStore::new(store_control.clone()),
        MockBackendFactory::with_behavior(backend_control.clone()),
    );
    let orchestrator_weak = Arc::downgrade(&orchestrator);
    store_control.set_on_add(Arc::new(move |_| {
        if let Some(orchestrator) = orchestrator_weak.upgrade() {
            orchestrator.is_shutting_down.store(true, Ordering::Release);
        }
    }));

    let err = Arc::clone(&orchestrator)
        .launch_sandbox(create_launch_plan_with_resources(SandboxId::new()))
        .await
        .expect_err("launch_sandbox should roll back if shutdown starts before readiness wait");

    assert!(matches!(err, OrchestratorError::ShuttingDown));
    assert_eq!(backend_control.stop_calls(), 1);
    assert!(orchestrator.sandboxes.read().await.is_empty());
    assert!(orchestrator.store.list().await?.is_empty());
    assert_eq!(
        current_metrics(orchestrator.as_ref()).await,
        OrchestratorMetrics::default()
    );
    Ok(())
}

#[tokio::test]
async fn launch_sandbox_shutdown_after_ready_rolls_back_create_state() -> Result<()> {
    setup();
    let backend_control = Arc::new(MockBehavior::new());
    backend_control.push_action(
        MockOperation::WaitForReady,
        MockAction::SucceedAfter(Duration::from_millis(10)),
    );
    let orchestrator = make_orchestrator_without_background_with_factory(
        InMemoryMetadataStore::new(),
        MockBackendFactory::with_behavior(backend_control.clone()),
    );
    let orchestrator_weak = Arc::downgrade(&orchestrator);
    backend_control.set_on_operation(
        MockOperation::WaitForReady,
        Arc::new(move || {
            if let Some(orchestrator) = orchestrator_weak.upgrade() {
                orchestrator.is_shutting_down.store(true, Ordering::Release);
            }
        }),
    );

    let err = Arc::clone(&orchestrator)
        .launch_sandbox(create_launch_plan_with_resources(SandboxId::new()))
        .await
        .expect_err("launch_sandbox should roll back if shutdown starts after readiness");

    assert!(matches!(err, OrchestratorError::ShuttingDown));
    assert_eq!(backend_control.stop_calls(), 1);
    assert!(orchestrator.sandboxes.read().await.is_empty());
    assert!(orchestrator.store.list().await?.is_empty());
    assert_eq!(
        current_metrics(orchestrator.as_ref()).await,
        OrchestratorMetrics::default()
    );
    Ok(())
}

#[tokio::test]
async fn launch_sandbox_create_running_metadata_persist_failure_rolls_back() -> Result<()> {
    setup();
    let store_control = Arc::new(ScriptedStoreControl::default());
    store_control.push_update_if_state_action(StoreAction::Fail(StoreError::Backend {
        source: anyhow::anyhow!("forced running update failure"),
    }));
    let backend_control = Arc::new(MockBehavior::new());
    let orchestrator = make_orchestrator_without_background_with_factory(
        ScriptedStore::new(store_control),
        MockBackendFactory::with_behavior(backend_control.clone()),
    );

    let err = Arc::clone(&orchestrator)
        .launch_sandbox(create_launch_plan_with_resources(SandboxId::new()))
        .await
        .expect_err("launch_sandbox should fail when persisting running metadata fails");

    assert!(matches!(err, OrchestratorError::StoreOperationFailed(_)));
    assert_eq!(backend_control.stop_calls(), 1);
    assert!(orchestrator.sandboxes.read().await.is_empty());
    assert!(orchestrator.store.list().await?.is_empty());
    assert_eq!(
        current_metrics(orchestrator.as_ref()).await,
        OrchestratorMetrics::default()
    );
    Ok(())
}

#[tokio::test]
async fn launch_sandbox_create_missing_proxy_target_rolls_back_running_state() -> Result<()> {
    setup();
    let backend_control = Arc::new(MockBehavior::new());
    let orchestrator = make_orchestrator_without_background_with_factory(
        InMemoryMetadataStore::new(),
        MockBackendFactory::with_behavior_and_host_ip(backend_control.clone(), None),
    );

    let err = Arc::clone(&orchestrator)
        .launch_sandbox(create_launch_plan_with_resources(SandboxId::new()))
        .await
        .expect_err("launch_sandbox should roll back if ready sandbox has no proxy target");

    match err {
        OrchestratorError::InternalError(message) => {
            assert!(message.contains("missing host interaction IP"));
        }
        other => panic!("expected internal error for missing proxy target, got {other:?}"),
    }
    assert_eq!(backend_control.stop_calls(), 1);
    assert!(orchestrator.sandboxes.read().await.is_empty());
    assert!(orchestrator.store.list().await?.is_empty());
    assert_eq!(
        current_metrics(orchestrator.as_ref()).await,
        OrchestratorMetrics::default()
    );
    Ok(())
}

#[tokio::test]
async fn launch_sandbox_create_with_stale_handle_skips_proxy_route_publication() -> Result<()> {
    setup();
    let sandbox_id = SandboxId::new();
    let backend_control = Arc::new(MockBehavior::new());
    backend_control.push_action(
        MockOperation::WaitForReady,
        MockAction::SucceedAfter(Duration::from_millis(10)),
    );
    let orchestrator = make_orchestrator_without_background_with_factory(
        InMemoryMetadataStore::new(),
        MockBackendFactory::with_behavior(backend_control.clone()),
    );
    let replacement_control = Arc::new(MockBehavior::new());
    let replacement_handle: SandboxHandle =
        Arc::new(Mutex::new(Box::new(MockSandboxBackend::new_with_host_ip(
            replacement_control,
            Some(Ipv4Addr::new(127, 0, 0, 2)),
        ))));
    let sandbox_id_for_hook = sandbox_id;
    let replacement_for_hook = replacement_handle.clone();
    let orchestrator_weak = Arc::downgrade(&orchestrator);
    backend_control.set_on_operation(
        MockOperation::WaitForReady,
        Arc::new(move || {
            if let Some(orchestrator) = orchestrator_weak.upgrade() {
                let sandbox_id = sandbox_id_for_hook;
                let replacement = replacement_for_hook.clone();
                tokio::spawn(async move {
                    orchestrator
                        .sandboxes
                        .write()
                        .await
                        .insert(sandbox_id, replacement);
                });
            }
        }),
    );

    let metadata = Arc::clone(&orchestrator)
        .launch_sandbox(create_launch_plan_with_resources(sandbox_id))
        .await?;

    assert_eq!(metadata.state, SandboxState::Running);
    assert_eq!(
        orchestrator.proxy_lookup_for(&sandbox_id).await?,
        ProxyLookupResult::RouteMissing
    );
    let persisted = orchestrator
        .store
        .get(&sandbox_id)
        .await?
        .expect("running metadata should remain persisted");
    assert_eq!(persisted.state, SandboxState::Running);
    assert_eq!(
        current_metrics(orchestrator.as_ref())
            .await
            .running_sandbox_count,
        1
    );
    Ok(())
}

#[tokio::test]
async fn launch_sandbox_resume_running_metadata_persist_failure_restores_paused_state() -> Result<()>
{
    setup();
    let sandbox_id = SandboxId::new();
    let paused_metadata = paused_resume_metadata(sandbox_id);
    let mut resuming_metadata = paused_metadata.clone();
    resuming_metadata.state = SandboxState::Resuming;

    let store_control = Arc::new(ScriptedStoreControl::default());
    store_control.push_update_if_state_action(StoreAction::Fail(StoreError::Backend {
        source: anyhow::anyhow!("forced running update failure on resume"),
    }));
    let backend_control = Arc::new(MockBehavior::new());
    let orchestrator = make_orchestrator_without_background_with_factory(
        ScriptedStore::new(store_control),
        MockBackendFactory::with_behavior(backend_control.clone()),
    );
    orchestrator.store.add(resuming_metadata).await?;

    let err = Arc::clone(&orchestrator)
        .launch_sandbox(resume_launch_plan(sandbox_id))
        .await
        .expect_err("resume launch should fail when running metadata update fails");

    assert!(matches!(err, OrchestratorError::StoreOperationFailed(_)));
    assert_eq!(backend_control.stop_calls(), 1);
    assert!(orchestrator.sandboxes.read().await.is_empty());
    let restored = orchestrator
        .store
        .get(&sandbox_id)
        .await?
        .expect("resume failure should restore paused metadata");
    assert_eq!(restored.state, SandboxState::Paused);
    assert!(restored.paused_state.is_some());
    assert_proxy_paused(&orchestrator, &sandbox_id).await?;
    // The rolled-back paused sandbox still exists in the store, so derived
    // metrics include its paused_* contribution; only the runtime fields are
    // zero.
    assert_eq!(
        current_metrics(orchestrator.as_ref()).await,
        expected_metrics_with_one_paused_default()
    );
    Ok(())
}

#[tokio::test]
async fn launch_sandbox_resume_missing_proxy_target_restores_paused_state() -> Result<()> {
    setup();
    let sandbox_id = SandboxId::new();
    let paused_metadata = paused_resume_metadata(sandbox_id);
    let mut resuming_metadata = paused_metadata.clone();
    resuming_metadata.state = SandboxState::Resuming;

    let backend_control = Arc::new(MockBehavior::new());
    let orchestrator = make_orchestrator_without_background_with_factory(
        InMemoryMetadataStore::new(),
        MockBackendFactory::with_behavior_and_host_ip(backend_control.clone(), None),
    );
    orchestrator.store.add(resuming_metadata).await?;

    let err = Arc::clone(&orchestrator)
        .launch_sandbox(resume_launch_plan(sandbox_id))
        .await
        .expect_err("resume launch should fail when restored sandbox has no proxy target");

    match err {
        OrchestratorError::InternalError(message) => {
            assert!(message.contains("missing host interaction IP"));
        }
        other => panic!("expected internal error for missing proxy target, got {other:?}"),
    }
    assert_eq!(backend_control.stop_calls(), 1);
    assert!(orchestrator.sandboxes.read().await.is_empty());
    let restored = orchestrator
        .store
        .get(&sandbox_id)
        .await?
        .expect("resume failure should restore paused metadata");
    assert_eq!(restored.state, SandboxState::Paused);
    assert!(restored.paused_state.is_some());
    assert_proxy_paused(&orchestrator, &sandbox_id).await?;
    // See the analogous assertion in
    // launch_sandbox_resume_running_metadata_persist_failure_restores_paused_state.
    assert_eq!(
        current_metrics(orchestrator.as_ref()).await,
        expected_metrics_with_one_paused_default()
    );
    Ok(())
}

#[tokio::test]
async fn create_sandbox_records_failed_create_when_launch_start_fails() -> Result<()> {
    setup();
    let behavior = Arc::new(MockBehavior::new());
    behavior.push_action(
        MockOperation::StartNowait,
        MockAction::FailAfter {
            delay: Duration::from_millis(10),
            message: "forced start_nowait failure".to_string(),
        },
    );
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(behavior)).await;

    let err = orchestrator
        .create_sandbox(create_request(
            Some(30),
            &[("team", "create-start-failure")],
        ))
        .await
        .expect_err("create_sandbox should fail when start_nowait fails");

    assert!(matches!(
        err,
        OrchestratorError::SandboxOperationFailed {
            operation: SandboxOperation::Start,
            ..
        }
    ));

    assert!(
        orchestrator.list_sandboxes().await?.is_empty(),
        "failed create must not leave persisted sandbox metadata"
    );

    Ok(())
}

#[tokio::test]
async fn create_sandbox_records_failed_create_when_launch_wait_ready_fails() -> Result<()> {
    setup();
    let behavior = Arc::new(MockBehavior::new());
    behavior.push_action(
        MockOperation::WaitForReady,
        MockAction::Fail {
            message: "forced wait_for_ready failure".to_string(),
        },
    );
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(behavior.clone())).await;

    let err = orchestrator
        .create_sandbox(create_request(
            Some(30),
            &[("team", "create-ready-failure")],
        ))
        .await
        .expect_err("create_sandbox should fail when wait_for_ready fails");

    assert!(matches!(
        err,
        OrchestratorError::SandboxOperationFailed {
            operation: SandboxOperation::WaitReady,
            ..
        }
    ));

    assert!(
        orchestrator.list_sandboxes().await?.is_empty(),
        "failed readiness must clean up in-memory handle and metadata"
    );
    assert_eq!(
        behavior.stop_calls(),
        1,
        "a failed launch is stopped once, releasing its drive reservations"
    );

    Ok(())
}

#[tokio::test]
async fn create_sandbox_reports_build_failure_and_leaves_store_empty() -> Result<()> {
    setup();
    let behavior = Arc::new(MockBehavior::new());
    behavior.push_action(
        MockOperation::BuildFromSnapshot,
        MockAction::Fail {
            message: "forced build failure".to_string(),
        },
    );
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(behavior)).await;

    let err = orchestrator
        .create_sandbox(create_request(
            Some(30),
            &[("team", "create-build-failure")],
        ))
        .await
        .expect_err("create_sandbox should fail when build fails");

    assert!(matches!(
        err,
        OrchestratorError::SandboxOperationFailed {
            operation: SandboxOperation::Build,
            ..
        }
    ));
    assert!(orchestrator.list_sandboxes().await?.is_empty());

    Ok(())
}

#[tokio::test]
async fn fork_sandbox_creates_running_children_from_one_source() -> Result<()> {
    setup();
    let behavior = Arc::new(MockBehavior::new());
    behavior.push_action(MockOperation::Build, MockAction::Succeed);
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(Arc::clone(&behavior)))
            .await;
    let mut request = create_request(Some(60), &[("team", "batch-fork-source")]);
    request.secure = true;
    let source = orchestrator.create_sandbox(request).await?;
    assert!(source.secure);
    let source_token = orchestrator
        .get_envd_access_token(&source)
        .expect("secure source has a token");
    behavior.push_action(
        MockOperation::Build,
        MockAction::Fail {
            message: "fork should not use the fresh build path".to_string(),
        },
    );

    let outcomes = orchestrator
        .fork_sandbox(source.id, 3, NewTimeout::UseExisting)
        .await?;
    let children = outcomes.into_iter().collect::<StdResult<Vec<_>, _>>()?;

    assert_eq!(children.len(), 3);
    let mut child_tokens = Vec::with_capacity(children.len());
    for child in &children {
        assert_ne!(child.id, source.id);
        assert_eq!(child.state, SandboxState::Running);
        assert_eq!(child.snapshot_id, source.snapshot_id);
        assert_eq!(child.user_metadata, source.user_metadata);
        assert_eq!(child.timeout, source.timeout);
        assert!(child.secure);
        let child_token = orchestrator
            .get_envd_access_token(child)
            .expect("secure child has a token");
        assert_ne!(child_token, source_token);
        assert!(!child_tokens.contains(&child_token));
        child_tokens.push(child_token);
        assert_proxy_ready(&orchestrator, &child.id).await?;
    }
    let source_after = orchestrator
        .get_sandbox(&source.id)
        .await?
        .expect("source sandbox should remain after batch fork");
    assert_eq!(source_after.state, SandboxState::Running);
    assert_eq!(source_after.timeout, source.timeout);
    assert_proxy_ready(&orchestrator, &source.id).await?;
    assert_metrics_values(
        &orchestrator,
        4,
        0,
        4,
        0,
        source_after.resources.cpu_count * 4,
        source_after.resources.memory_mib * 4,
    )
    .await;

    for child in children {
        orchestrator.delete_sandbox(child.id).await?;
    }
    orchestrator.delete_sandbox(source.id).await?;
    Ok(())
}

#[tokio::test]
async fn fork_sandbox_keeps_successful_siblings_when_one_start_fails() -> Result<()> {
    setup();
    let behavior = Arc::new(MockBehavior::new());
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(Arc::clone(&behavior)))
            .await;
    let source = orchestrator
        .create_sandbox(create_request(Some(60), &[("team", "partial-fork")]))
        .await?;

    behavior.push_action(MockOperation::ForkChild, MockAction::Succeed);
    behavior.push_action(
        MockOperation::ForkChild,
        MockAction::Fail {
            message: "injected child start failure".to_string(),
        },
    );
    behavior.push_action(MockOperation::ForkChild, MockAction::Succeed);

    let outcomes = orchestrator
        .fork_sandbox(source.id, 3, NewTimeout::Set(Duration::from_secs(30)))
        .await?;

    assert_eq!(outcomes.len(), 3);
    assert_eq!(outcomes.iter().filter(|outcome| outcome.is_ok()).count(), 2);
    let failed_child_id = match outcomes
        .iter()
        .find_map(|outcome| outcome.as_ref().err())
        .expect("one fork should fail")
    {
        OrchestratorError::SandboxOperationFailed {
            sandbox_id,
            operation: SandboxOperation::Fork,
            source,
        } => {
            assert!(source
                .chain()
                .any(|cause| cause.to_string().contains("injected child start failure")));
            *sandbox_id
        }
        err => panic!("unexpected fork outcome error: {err:?}"),
    };

    let successful_children = outcomes
        .into_iter()
        .filter_map(std::result::Result::ok)
        .collect::<Vec<_>>();
    assert!(successful_children
        .iter()
        .all(|child| child.id != failed_child_id));
    for child in &successful_children {
        assert_eq!(child.state, SandboxState::Running);
        assert_eq!(child.timeout, Some(Duration::from_secs(30)));
        assert_proxy_ready(&orchestrator, &child.id).await?;
    }
    let source_after = orchestrator
        .get_sandbox(&source.id)
        .await?
        .expect("source should remain after a child start failure");
    assert_eq!(source_after.state, SandboxState::Running);
    assert_eq!(source_after.timeout, source.timeout);
    assert_proxy_ready(&orchestrator, &source.id).await?;
    assert_metrics_values(
        &orchestrator,
        3,
        1,
        3,
        0,
        source_after.resources.cpu_count * 3,
        source_after.resources.memory_mib * 3,
    )
    .await;

    for child in successful_children {
        orchestrator.delete_sandbox(child.id).await?;
    }
    orchestrator.delete_sandbox(source.id).await?;
    Ok(())
}

// fork failure metrics tests
//
// These tests cover creation counters and live resource metrics when fork
// fails before child startup or when an individual child cannot be registered.

/// A recoverable pre-start failure records each requested child as failed while
/// leaving live resource metrics with only the source sandbox.
#[tokio::test]
async fn fork_sandbox_recoverable_failure_cleans_up_metrics() -> Result<()> {
    setup();
    let behavior = Arc::new(MockBehavior::new());
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(Arc::clone(&behavior)))
            .await;
    let source = orchestrator
        .create_sandbox(create_request(Some(60), &[("team", "fork-recoverable")]))
        .await?;

    // Make the fork fail recoverably.
    behavior.push_action(
        MockOperation::Fork,
        MockAction::Fail {
            message: "recoverable fork failure".to_string(),
        },
    );

    let err = orchestrator
        .fork_sandbox(source.id, 3, NewTimeout::Set(Duration::from_secs(15)))
        .await
        .expect_err("fork should fail when backend fork fails");
    assert!(matches!(
        err,
        OrchestratorError::SandboxOperationFailed {
            operation: SandboxOperation::Fork,
            ..
        }
    ));

    // Source sandbox must still be Running and metrics must be back to baseline.
    let source_after = orchestrator
        .get_sandbox(&source.id)
        .await?
        .expect("source sandbox should survive a recoverable fork failure");
    assert_eq!(source_after.state, SandboxState::Running);
    assert_proxy_ready(&orchestrator, &source.id).await?;
    assert_metrics_values(
        &orchestrator,
        1,
        3,
        1,
        0,
        source_after.resources.cpu_count,
        source_after.resources.memory_mib,
    )
    .await;

    orchestrator.delete_sandbox(source.id).await?;
    Ok(())
}

/// A terminal pre-start failure records each requested child as failed and
/// releases the source sandbox's resource contribution.
#[tokio::test]
async fn fork_sandbox_terminal_failure_removes_source_and_cleans_up_metrics() -> Result<()> {
    setup();
    let behavior = Arc::new(MockBehavior::new());
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(Arc::clone(&behavior)))
            .await;
    let source = orchestrator
        .create_sandbox(create_request(Some(60), &[("team", "fork-terminal")]))
        .await?;

    // Make the fork fail terminally.
    behavior.push_action(
        MockOperation::Fork,
        MockAction::FailTerminal {
            message: "terminal fork failure".to_string(),
        },
    );

    let err = orchestrator
        .fork_sandbox(source.id, 3, NewTimeout::Set(Duration::from_secs(15)))
        .await
        .expect_err("fork should fail terminally when backend fork is terminal");
    assert!(matches!(
        err,
        OrchestratorError::SandboxOperationFailed {
            operation: SandboxOperation::Fork,
            ..
        }
    ));

    // Source sandbox must be gone and all metrics zeroed.
    assert!(
        orchestrator.get_sandbox(&source.id).await?.is_none(),
        "source sandbox must be removed after a terminal fork failure"
    );
    assert_proxy_not_found(&orchestrator, &source.id).await?;
    assert_metrics_values(&orchestrator, 1, 3, 0, 0, 0, 0).await;

    Ok(())
}

/// A failure during one child registration is reported for that child without
/// rolling back a sibling that was registered successfully.
#[tokio::test]
async fn fork_sandbox_register_failure_cleans_up_metrics() -> Result<()> {
    setup();
    let control = Arc::new(ScriptedStoreControl::default());
    let store = ScriptedStore::new(Arc::clone(&control));
    let orchestrator =
        make_orchestrator_without_background_with_factory(store, MockBackendFactory::new());

    let source = orchestrator
        .create_sandbox(create_request(Some(60), &[("team", "fork-register-fail")]))
        .await?;
    let baseline = current_metrics(&orchestrator).await;

    // Inject a store failure for the first child registration add.
    control.push_add_action(StoreAction::Fail(StoreError::Backend {
        source: anyhow::anyhow!("injected store failure during child registration"),
    }));

    let outcomes = orchestrator
        .fork_sandbox(source.id, 2, NewTimeout::Set(Duration::from_secs(15)))
        .await?;
    assert_eq!(outcomes.len(), 2);
    assert!(matches!(
        &outcomes[0],
        Err(OrchestratorError::SandboxOperationFailed {
            operation: SandboxOperation::Fork,
            source,
            ..
        }) if source.chain().any(|cause| cause.to_string().contains(
            "injected store failure during child registration"
        ))
    ));
    let child = outcomes[1]
        .as_ref()
        .expect("the sibling should remain successful after registration failure");

    // Source sandbox must still be Running.
    let source_after = orchestrator
        .get_sandbox(&source.id)
        .await?
        .expect("source sandbox should survive a register failure");
    assert_eq!(source_after.state, SandboxState::Running);

    // The failed registration is counted without rolling back the sibling.
    assert_metrics_values(
        &orchestrator,
        baseline.create_successes + 1,
        baseline.create_fails + 1,
        2,
        0,
        source_after.resources.cpu_count + child.resources.cpu_count,
        source_after.resources.memory_mib + child.resources.memory_mib,
    )
    .await;

    orchestrator.delete_sandbox(child.id).await?;
    orchestrator.delete_sandbox(source.id).await?;
    Ok(())
}

#[test]
fn managed_drive_owner_retention_uses_live_handles_and_recoverable_pause() {
    let live_id = SandboxId::new();
    let paused_id = SandboxId::new();
    let resuming_id = SandboxId::new();
    let orphan_running_id = SandboxId::new();
    let killing_id = SandboxId::new();

    let mut live_ids = std::collections::HashSet::new();
    live_ids.insert(live_id);

    let metadata = |id, state| SandboxMetadata {
        id,
        state,
        ..Default::default()
    };

    assert!(
        managed_drive_owner_is_retained(&metadata(live_id, SandboxState::Running), &live_ids),
        "an in-process handle proves liveness even for a Running record"
    );
    assert!(
        managed_drive_owner_is_retained(&metadata(paused_id, SandboxState::Paused), &live_ids),
        "paused sandboxes are recoverable and must keep their reservation"
    );
    assert!(
        !managed_drive_owner_is_retained(
            &metadata(orphan_running_id, SandboxState::Running),
            &live_ids
        ),
        "a Running record left by a crashed process without a live handle must not keep its drive reserved"
    );

    let mut resuming = paused_resume_metadata(resuming_id);
    resuming.state = SandboxState::Resuming;
    assert!(
        managed_drive_owner_is_retained(&resuming, &live_ids),
        "a persisted paused_state is recoverable even mid-resume"
    );
    let mut killing = paused_resume_metadata(killing_id);
    killing.state = SandboxState::Killing;
    assert!(
        !managed_drive_owner_is_retained(&killing, &live_ids),
        "an interrupted delete must not keep its drive reserved forever, even with stale paused state"
    );
}

fn sandbox_metric_sample(timestamp: i64) -> SandboxMetric {
    SandboxMetric {
        timestamp: chrono::DateTime::from_timestamp(timestamp, 0).unwrap(),
        cpu_count: 2,
        mem_total: 8_000_000_000,
        host_cpu_usec: 1_000_000,
        host_cpu_pct: Some(25.0),
        host_mem_resident: 4_000_000_000,
        host_mem_private: 3_000_000_000,
        host_mem_resident_peak: 4_500_000_000,
        guest_mem_used: Some(2_000_000_000),
        guest_mem_used_peak: Some(2_500_000_000),
        guest_mem_cache: Some(500_000_000),
        guest_oom_kills: Some(0),
        guest_alloc_stalls: Some(0),
        guest_cpu_pct: Some(25.0),
        guest_disk_used: Some(9_000_000_000),
        guest_disk_total: Some(20_000_000_000),
    }
}

fn guest_metric_sample() -> GuestMetric {
    GuestMetric {
        cpu_used_pct: 25.0,
        disk_used: 9_000_000_000,
        disk_total: 20_000_000_000,
    }
}

/// Host source whose reading tests can change between collections.
struct FakeHostSource {
    reading: std::sync::Mutex<HostMetricReading>,
}

impl FakeHostSource {
    fn new(reading: HostMetricReading) -> Arc<Self> {
        Arc::new(Self {
            reading: std::sync::Mutex::new(reading),
        })
    }

    fn set(&self, reading: HostMetricReading) {
        *self.reading.lock().unwrap() = reading;
    }
}

impl HostMetricSource for FakeHostSource {
    fn take_host_reading(&self) -> Option<HostMetricReading> {
        Some(*self.reading.lock().unwrap())
    }
}

type FakeEnvdMetrics =
    Box<dyn Fn() -> BoxFuture<'static, anyhow::Result<GuestMetric>> + Send + Sync>;
type FakeEnvdLogs = Box<
    dyn Fn(
            chrono::DateTime<chrono::Utc>,
        ) -> BoxFuture<'static, anyhow::Result<Vec<SandboxLogEntry>>>
        + Send
        + Sync,
>;

/// Envd stand-in whose calls run test closures. Calls without one fail.
#[derive(Default)]
struct FakeEnvd {
    metrics: Option<FakeEnvdMetrics>,
    logs: Option<FakeEnvdLogs>,
}

#[async_trait]
impl crate::sandbox::EnvdApi for FakeEnvd {
    async fn metrics(&self) -> anyhow::Result<GuestMetric> {
        match &self.metrics {
            Some(metrics) => metrics().await,
            None => anyhow::bail!("fake envd has no metrics"),
        }
    }

    async fn logs(
        &self,
        start: chrono::DateTime<chrono::Utc>,
        _end: chrono::DateTime<chrono::Utc>,
        _limit: usize,
        _backward: bool,
        _level: Option<crate::logging::LogLevel>,
        _search: Option<String>,
    ) -> anyhow::Result<Vec<SandboxLogEntry>> {
        match &self.logs {
            Some(logs) => logs(start).await,
            None => anyhow::bail!("fake envd has no logs"),
        }
    }
}

fn fake_envd_metrics(
    metrics: impl Fn() -> BoxFuture<'static, anyhow::Result<GuestMetric>> + Send + Sync + 'static,
) -> Arc<dyn crate::sandbox::EnvdApi> {
    Arc::new(FakeEnvd {
        metrics: Some(Box::new(metrics)),
        ..Default::default()
    })
}

fn fake_envd_logs(
    logs: impl Fn(
            chrono::DateTime<chrono::Utc>,
        ) -> BoxFuture<'static, anyhow::Result<Vec<SandboxLogEntry>>>
        + Send
        + Sync
        + 'static,
) -> Arc<dyn crate::sandbox::EnvdApi> {
    Arc::new(FakeEnvd {
        logs: Some(Box::new(logs)),
        ..Default::default()
    })
}

async fn add_metrics_runtime(
    orchestrator: &TestOrchestrator,
    id: SandboxId,
    behavior: Arc<MockBehavior>,
) -> (
    crate::sandbox::MetricsSourceRegistration,
    Arc<FakeHostSource>,
) {
    orchestrator
        .store
        .add(SandboxMetadata {
            id,
            state: SandboxState::Running,
            ..Default::default()
        })
        .await
        .unwrap();
    orchestrator.sandboxes.write().await.insert(
        id,
        Arc::new(Mutex::new(Box::new(MockSandboxBackend::new(behavior)))),
    );
    orchestrator.proxy_routes.write().await.upsert(
        id,
        ProxyTarget::new(std::net::Ipv4Addr::LOCALHOST),
        1,
    );
    let host = FakeHostSource::new(HostMetricReading {
        cpu_usage_usec: 1_000_000,
        resident_bytes: 1_000_000_000,
        private_bytes: 800_000_000,
        resident_peak_bytes: 1_200_000_000,
    });
    let source = MetricsSource::new(2, 4 * 1024 * 1024 * 1024);
    source.set_host(Some(host.clone()));
    let registration = crate::sandbox::register_metrics_source(id, source);
    (registration, host)
}

#[tokio::test]
async fn managed_drive_owner_keep_set_reflects_live_and_paused_sandboxes() -> Result<()> {
    setup();
    let orchestrator = make_orchestrator().await;

    // A real live sandbox: its in-process handle alone proves liveness.
    let live = orchestrator
        .create_sandbox(create_request(None, &[]))
        .await?;

    // A real paused sandbox: no live handle once paused, but its persisted
    // state is recoverable so the reservation must be retained.
    let paused = orchestrator
        .create_sandbox(create_request(None, &[]))
        .await?;
    orchestrator.pause_sandbox(paused.id).await?;

    // A crash-orphaned record: `Running` in the persisted store with no
    // in-process handle, exactly what a process restart leaves behind when
    // the VM itself did not survive. It must never be treated as live.
    let orphan_id = SandboxId::new();
    orchestrator
        .store
        .add(SandboxMetadata {
            id: orphan_id,
            state: SandboxState::Running,
            ..Default::default()
        })
        .await?;

    let keep = orchestrator.managed_drive_owner_keep_set().await?;
    assert!(
        keep.contains(&live.id.to_string()),
        "a live handle must keep its drive reservation"
    );
    assert!(
        keep.contains(&paused.id.to_string()),
        "a paused sandbox must keep its drive reservation"
    );
    assert!(
        !keep.contains(&orphan_id.to_string()),
        "a crash-orphaned Running record without a live handle must not keep its drive reservation"
    );
    Ok(())
}

#[tokio::test]
async fn sandbox_metrics_history_latest_pause_generation_and_retention() {
    let orchestrator = make_orchestrator_without_background(InMemoryMetadataStore::new());
    let id = SandboxId::new();
    let (_registration, _host) =
        add_metrics_runtime(&orchestrator, id, Arc::new(MockBehavior::new())).await;
    let now = Instant::now();
    for timestamp in [10, 30, 20] {
        orchestrator.sandbox_metrics.lock().await.insert(
            id,
            1,
            now,
            sandbox_metric_sample(timestamp),
        );
    }
    let history = orchestrator
        .sandbox_metrics_history(id, Some(20), Some(30))
        .await
        .unwrap();
    assert_eq!(
        history
            .iter()
            .map(|sample| sample.timestamp.timestamp())
            .collect::<Vec<_>>(),
        vec![20, 30]
    );
    assert_eq!(
        orchestrator
            .latest_sandbox_metrics(&[id, SandboxId::new()])
            .await
            .unwrap()
            .len(),
        1
    );

    let mut metadata = orchestrator.store.get(&id).await.unwrap().unwrap();
    metadata.state = SandboxState::Paused;
    orchestrator.store.update(metadata.clone()).await.unwrap();
    assert!(orchestrator
        .latest_sandbox_metrics(&[id])
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        orchestrator
            .sandbox_metrics_history(id, None, None)
            .await
            .unwrap()
            .len(),
        3
    );

    metadata.state = SandboxState::Running;
    orchestrator.store.update(metadata).await.unwrap();
    orchestrator.proxy_routes.write().await.upsert(
        id,
        ProxyTarget::new(std::net::Ipv4Addr::LOCALHOST),
        2,
    );
    assert!(orchestrator
        .latest_sandbox_metrics(&[id])
        .await
        .unwrap()
        .is_empty());

    orchestrator
        .sandbox_metrics
        .lock()
        .await
        .prune(now + Duration::from_secs(61), Duration::from_secs(60));
    assert!(orchestrator
        .sandbox_metrics_history(id, None, None)
        .await
        .unwrap()
        .is_empty());
    assert!(matches!(
        orchestrator
            .sandbox_metrics_history(SandboxId::new(), None, None)
            .await,
        Err(OrchestratorError::SandboxNotFound(_))
    ));
}

#[test]
fn metrics_parallelism_matches_running_sandbox_count() {
    for (running, expected) in [(0, 0), (1, 1), (5, 1), (6, 2), (10, 2), (11, 3)] {
        assert_eq!(metrics_concurrency(running), expected);
    }
}

#[tokio::test]
async fn sandbox_metrics_collects_without_holding_runtime_lock_and_discards_old_response() {
    let orchestrator = make_orchestrator_without_background(InMemoryMetadataStore::new());
    let id = SandboxId::new();
    let behavior = Arc::new(MockBehavior::new());
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    behavior.set_envd(fake_envd_metrics({
        let entered = entered.clone();
        let release = release.clone();
        move || {
            let entered = entered.clone();
            let release = release.clone();
            Box::pin(async move {
                entered.notify_one();
                release.notified().await;
                Ok(guest_metric_sample())
            })
        }
    }));
    let (_registration, host) = add_metrics_runtime(&orchestrator, id, behavior.clone()).await;
    let task = tokio::spawn({
        let orchestrator = orchestrator.clone();
        async move {
            orchestrator.collect_sandbox_metrics(None).await;
        }
    });
    tokio::time::timeout(Duration::from_secs(1), entered.notified())
        .await
        .unwrap();
    let handle = orchestrator.sandboxes.read().await[&id].clone();
    assert!(
        handle.try_lock().is_ok(),
        "HTTP sampling must not hold the runtime lock"
    );
    orchestrator.proxy_routes.write().await.upsert(
        id,
        ProxyTarget::new(std::net::Ipv4Addr::LOCALHOST),
        2,
    );
    release.notify_one();
    task.await.unwrap();
    assert!(orchestrator
        .sandbox_metrics_history(id, None, None)
        .await
        .unwrap()
        .is_empty());

    behavior.set_envd(fake_envd_metrics(|| {
        Box::pin(async { Ok(guest_metric_sample()) })
    }));
    host.set(HostMetricReading {
        cpu_usage_usec: 2_000_000,
        resident_bytes: 1_100_000_000,
        private_bytes: 900_000_000,
        resident_peak_bytes: 1_300_000_000,
    });
    orchestrator.collect_sandbox_metrics(None).await;
    let latest = orchestrator.latest_sandbox_metrics(&[id]).await.unwrap()[&id].clone();
    assert_eq!(latest.host_cpu_usec, 2_000_000);
    assert_eq!(latest.host_mem_resident, 1_100_000_000);
    assert_eq!(latest.guest_cpu_pct, Some(25.0));
    assert_eq!(
        latest.host_cpu_pct, None,
        "the first sample of a generation has no previous reading to difference"
    );

    host.set(HostMetricReading {
        cpu_usage_usec: 3_000_000,
        resident_bytes: 1_200_000_000,
        private_bytes: 900_000_000,
        resident_peak_bytes: 1_300_000_000,
    });
    orchestrator.collect_sandbox_metrics(None).await;
    let latest = orchestrator.latest_sandbox_metrics(&[id]).await.unwrap()[&id].clone();
    assert!(
        latest.host_cpu_pct.is_some_and(|pct| pct > 0.0),
        "the second reading differences the host CPU counter"
    );
}

#[tokio::test]
async fn sandbox_metrics_keep_host_fields_when_envd_fails_and_paused_guests_are_not_polled() {
    let orchestrator = make_orchestrator_without_background(InMemoryMetadataStore::new());
    let id = SandboxId::new();
    let calls = Arc::new(AtomicUsize::new(0));
    let behavior = Arc::new(MockBehavior::new());
    behavior.set_envd(fake_envd_metrics({
        let calls = calls.clone();
        move || {
            calls.fetch_add(1, Ordering::Relaxed);
            Box::pin(async { anyhow::bail!("unreachable guest") })
        }
    }));
    let (_registration, _host) = add_metrics_runtime(&orchestrator, id, behavior).await;
    orchestrator.collect_sandbox_metrics(None).await;
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    let samples = orchestrator
        .sandbox_metrics_history(id, None, None)
        .await
        .unwrap();
    assert_eq!(
        samples.len(),
        1,
        "an unreachable guest must not drop the host half of the sample"
    );
    let sample = &samples[0];
    assert_eq!(sample.cpu_count, 2);
    assert_eq!(sample.mem_total, 4 * 1024 * 1024 * 1024);
    assert_eq!(sample.host_cpu_usec, 1_000_000);
    assert_eq!(sample.host_mem_resident, 1_000_000_000);
    assert_eq!(sample.host_mem_resident_peak, 1_200_000_000);
    assert_eq!(sample.guest_cpu_pct, None);
    assert_eq!(sample.guest_disk_used, None);
    assert_eq!(sample.guest_disk_total, None);
    assert_eq!(
        sample.guest_mem_used, None,
        "no balloon statistics means the guest-memory field is absent, not zero"
    );
    assert_eq!(sample.guest_mem_used_peak, None);

    let mut metadata = orchestrator.store.get(&id).await.unwrap().unwrap();
    metadata.state = SandboxState::Paused;
    let expiration = metadata.expires_at;
    orchestrator.store.update(metadata).await.unwrap();
    orchestrator.collect_sandbox_metrics(None).await;
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    let metadata = orchestrator.store.get(&id).await.unwrap().unwrap();
    assert_eq!(metadata.state, SandboxState::Paused);
    assert_eq!(metadata.expires_at, expiration);
}

#[tokio::test]
async fn sandbox_logs_query_live_guest_and_reject_paused_sandbox() -> Result<()> {
    use crate::logging::LogLevel;
    use crate::sandbox::SandboxLogEntry;
    let behavior = Arc::new(MockBehavior::new());
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(behavior.clone())).await;
    let metadata = orchestrator
        .create_sandbox(create_request(Some(60), &[]))
        .await?;
    let entry = SandboxLogEntry {
        timestamp: chrono::Utc::now(),
        level: LogLevel::Warn,
        message: "guest message".into(),
        fields: Default::default(),
    };
    behavior.set_envd(fake_envd_logs({
        let entry = entry.clone();
        move |_| {
            let entry = entry.clone();
            Box::pin(async move { Ok(vec![entry]) })
        }
    }));
    assert_eq!(
        orchestrator
            .sandbox_logs(metadata.id, None, 1000, false, None, None)
            .await?,
        vec![entry]
    );
    let error = orchestrator
        .sandbox_logs(metadata.id, None, 1001, false, None, None)
        .await
        .unwrap_err();
    assert!(error
        .to_string()
        .contains("sandbox log limit cannot exceed 1000"));

    orchestrator.pause_sandbox(metadata.id).await?;
    behavior.set_envd(fake_envd_logs(|_| {
        panic!("paused query must not contact guest")
    }));
    let error = orchestrator
        .sandbox_logs(metadata.id, None, 1000, false, None, None)
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        OrchestratorError::InvalidSandboxState {
            state: SandboxState::Paused,
            ..
        }
    ));
    orchestrator.delete_sandbox(metadata.id).await?;
    Ok(())
}

#[tokio::test]
async fn sandbox_logs_filters_inherited_history_and_does_not_hold_runtime_lock() -> Result<()> {
    use crate::logging::LogLevel;
    use crate::sandbox::SandboxLogEntry;
    let orchestrator = make_orchestrator_without_background(InMemoryMetadataStore::new());
    let id = SandboxId::new();
    let behavior = Arc::new(MockBehavior::new());
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    behavior.set_envd(fake_envd_logs({
        let entered = entered.clone();
        let release = release.clone();
        move |start| {
            let entered = entered.clone();
            let release = release.clone();
            Box::pin(async move {
                entered.notify_one();
                release.notified().await;
                let inherited = SandboxLogEntry {
                    timestamp: chrono::Utc::now() - chrono::Duration::hours(1),
                    level: LogLevel::Info,
                    message: "parent sandbox".into(),
                    fields: Default::default(),
                };
                Ok((inherited.timestamp >= start)
                    .then_some(inherited)
                    .into_iter()
                    .collect())
            })
        }
    }));
    let _registration = add_metrics_runtime(&orchestrator, id, behavior).await.0;
    let task = tokio::spawn({
        let orchestrator = orchestrator.clone();
        async move {
            orchestrator
                .sandbox_logs(id, None, 1000, true, None, None)
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(1), entered.notified())
        .await
        .unwrap();
    assert!(
        orchestrator.sandboxes.try_write().is_ok(),
        "network I/O must release the runtime map lock"
    );
    let handle = orchestrator.sandboxes.read().await[&id].clone();
    assert!(
        handle.try_lock().is_ok(),
        "network I/O must release the backend lock"
    );
    release.notify_one();
    assert!(task.await.unwrap()?.is_empty());
    Ok(())
}

#[tokio::test]
async fn batch_usage_reads_bypass_a_held_sandbox_lock() -> Result<()> {
    let orchestrator = make_orchestrator_without_background(InMemoryMetadataStore::default());
    let held = SandboxId::new();
    let other = SandboxId::new();
    for id in [held, other] {
        orchestrator
            .store
            .add(SandboxMetadata {
                id,
                state: SandboxState::Running,
                ..Default::default()
            })
            .await?;
    }
    let handle: SandboxHandle = Arc::new(Mutex::new(Box::new(MockSandboxBackend::new(Arc::new(
        MockBehavior::default(),
    )))));
    orchestrator
        .sandboxes
        .write()
        .await
        .insert(held, handle.clone());

    // One real /proc-readable process backs both meters.
    let mut child = std::process::Command::new("sh")
        .arg("-c")
        .arg("sleep 30")
        .spawn()
        .map_err(anyhow::Error::from)?;
    let pid = nix::unistd::Pid::from_raw(i32::try_from(child.id()).map_err(anyhow::Error::from)?);
    let mut registrations = Vec::new();
    for id in [held, other] {
        let meter =
            SandboxUsageMeter::spawn(id, pid, Duration::from_millis(100), MeterStart::Fresh)
                .expect("meter starts on the test process");
        let source = Arc::new(UsageReadSource::new(id, 2, 1024));
        source.set_meter(Some(meter.host_handle()));
        registrations.push(register_usage_source(id, source));
    }

    // Holding a sandbox's backend lock is what a pause/snapshot does for
    // seconds; the batch must answer both ids from the meter registry anyway.
    let guard = handle.lock().await;
    let (held_usage, other_usage) = tokio::time::timeout(Duration::from_secs(1), async {
        tokio::join!(
            orchestrator.sandbox_usage_for_batch(held),
            orchestrator.sandbox_usage_for_batch(other)
        )
    })
    .await
    .expect("batch reads must never wait for a held sandbox lock");

    assert!(
        held_usage.is_ok(),
        "the held sandbox still reports its meter"
    );
    assert!(other_usage.is_ok(), "another tenant is not delayed");
    drop(guard);
    drop(registrations);
    let _ = child.kill();
    let _ = child.wait();
    Ok(())
}

fn async_create_operation() -> crate::operation::OperationHandle {
    let registry = crate::operation::OperationRegistry::in_memory();
    match registry.begin(crate::operation::NewOperation {
        sandbox_id: SandboxId::new(),
        kind: crate::operation::OperationKind::Create,
        request_key: None,
        template_id: "mock".to_string(),
        cpu_count: 0,
        memory_mib: 0,
        disk_size_mib: 0,
    }) {
        crate::operation::Begin::Started(handle) => handle,
        crate::operation::Begin::Existing(_) => unreachable!("fresh registry"),
    }
}

#[tokio::test]
async fn an_async_create_reports_stages_from_inside_the_launch() -> Result<()> {
    setup();
    let behavior = Arc::new(MockBehavior::new());
    // The hook runs inside the backend's start, two task hops below the caller.
    behavior.set_on_operation(
        MockOperation::StartNowait,
        Arc::new(|| crate::operation::stage("boot")),
    );
    behavior.set_on_operation(
        MockOperation::WaitForReady,
        Arc::new(|| crate::operation::stage("wait_guest_agent")),
    );
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(behavior)).await;
    let operation = async_create_operation();
    let sandbox_id = operation.sandbox_id();

    let metadata = crate::operation::scope(
        operation.clone(),
        orchestrator.create_sandbox_with_id(sandbox_id, create_request(Some(60), &[]), None),
    )
    .await?;

    assert_eq!(metadata.id, sandbox_id);
    assert_eq!(metadata.state, SandboxState::Running);
    assert_eq!(
        operation.record().stage.as_deref(),
        Some("wait_guest_agent")
    );
    Ok(())
}

#[tokio::test]
async fn cancelling_an_async_create_while_it_starts_rolls_the_launch_back() -> Result<()> {
    setup();
    let behavior = Arc::new(MockBehavior::new());
    behavior.push_action(
        MockOperation::StartNowait,
        MockAction::SucceedAfter(Duration::from_secs(60)),
    );
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(Arc::clone(&behavior)))
            .await;
    let operation = async_create_operation();
    let sandbox_id = operation.sandbox_id();

    let launch = tokio::spawn(crate::operation::scope(operation.clone(), {
        let orchestrator = Arc::clone(&orchestrator);
        async move {
            orchestrator
                .create_sandbox_with_id(sandbox_id, create_request(Some(60), &[]), None)
                .await
        }
    }));
    sleep(Duration::from_millis(100)).await;
    operation.cancel();

    let error = tokio::time::timeout(Duration::from_secs(10), launch)
        .await
        .expect("a cancelled launch must not wait out the slow start")
        .expect("launch task")
        .expect_err("the launch was cancelled");
    assert!(matches!(
        error,
        OrchestratorError::OperationCancelled { .. }
    ));
    assert!(orchestrator.get_sandbox(&sandbox_id).await?.is_none());
    assert_eq!(behavior.stop_calls(), 1);
    Ok(())
}

#[tokio::test]
async fn cancelling_an_async_create_while_it_waits_for_the_guest_rolls_the_launch_back(
) -> Result<()> {
    setup();
    let behavior = Arc::new(MockBehavior::new());
    behavior.push_action(
        MockOperation::WaitForReady,
        MockAction::SucceedAfter(Duration::from_secs(60)),
    );
    let orchestrator =
        make_orchestrator_with_factory(MockBackendFactory::with_behavior(Arc::clone(&behavior)))
            .await;
    let operation = async_create_operation();
    let sandbox_id = operation.sandbox_id();

    let launch = tokio::spawn(crate::operation::scope(operation.clone(), {
        let orchestrator = Arc::clone(&orchestrator);
        async move {
            orchestrator
                .create_sandbox_with_id(sandbox_id, create_request(Some(60), &[]), None)
                .await
        }
    }));
    sleep(Duration::from_millis(100)).await;
    // The sandbox exists, still creating, while the guest is awaited.
    assert_eq!(
        orchestrator
            .get_sandbox(&sandbox_id)
            .await?
            .map(|metadata| metadata.state),
        Some(SandboxState::Creating)
    );
    operation.cancel();

    let error = tokio::time::timeout(Duration::from_secs(10), launch)
        .await
        .expect("a cancelled launch must not wait out the guest")
        .expect("launch task")
        .expect_err("the launch was cancelled");
    assert!(matches!(
        error,
        OrchestratorError::OperationCancelled { .. }
    ));
    assert!(orchestrator.get_sandbox(&sandbox_id).await?.is_none());
    assert_eq!(behavior.stop_calls(), 1);
    Ok(())
}

#[tokio::test]
async fn a_reserved_create_id_is_journaled_and_replays_as_ready() -> Result<()> {
    setup();
    let temp = TempDir::new().expect("tempdir");
    let persister = FileBackedSandboxPersister::new_for_test(temp.path().to_path_buf());
    let orchestrator = make_orchestrator_without_background_with_factory_and_persister(
        InMemoryMetadataStore::new(),
        MockBackendFactory::new(),
        persister,
    );

    let CreateReservation::Reserved { sandbox_id } = orchestrator
        .reserve_create("async-key", "fingerprint")
        .await?
    else {
        panic!("a new key is reserved");
    };
    let metadata = orchestrator
        .create_sandbox_with_id(
            sandbox_id,
            create_request(Some(60), &[]),
            Some("async-key".to_string()),
        )
        .await?;
    assert_eq!(metadata.id, sandbox_id);

    assert!(matches!(
        orchestrator.reserve_create("async-key", "fingerprint").await?,
        CreateReservation::Ready { sandbox_id: ready } if ready == sandbox_id
    ));
    assert!(matches!(
        orchestrator.reserve_create("async-key", "other").await?,
        CreateReservation::Conflict { .. }
    ));
    Ok(())
}
