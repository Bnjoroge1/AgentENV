//! In-process mock sandbox backend for unit testing.
//!
//! [`MockSandboxBackend`] immediately completes all lifecycle operations
//! without starting any real process. It is used by
//! [`MockBackendFactory`] to power Orchestrator unit tests that do not
//! need a real VM.

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use std::{sync::Mutex, thread};

use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use tokio::time::sleep;

use super::backend::{
    CapturedSandboxSnapshot, PausedSandboxState, SandboxBackend, SandboxBackendFactory,
    SandboxCaptureResult, SandboxForkResult, SandboxForkSpec, SandboxRuntimeInfo,
};
use super::{FreshSandboxBuildSpec, SandboxCaptureError, SandboxLaunchConfig};
use crate::sandbox::CustomExtensionParams;
use crate::snapshot::{RunnableSnapshot, SnapshotRuntimeVersions};
use crate::types::RuntimeArtifactSet;

#[derive(Debug, Default)]
pub struct MockSnapshot {
    /// Reserved launch-time volume drive slots reported to the orchestrator.
    pub available_volume_drive_slots: usize,
}

impl PausedSandboxState for MockSnapshot {
    fn encode(&self) -> Result<serde_json::Value> {
        Ok(serde_json::json!({
            "available_volume_drive_slots": self.available_volume_drive_slots,
        }))
    }

    fn available_volume_drive_slots(&self) -> usize {
        self.available_volume_drive_slots
    }

    fn runtime_artifacts(&self) -> RuntimeArtifactSet {
        RuntimeArtifactSet::empty()
    }
}

/// Payload captured by [`MockSandboxBackend::snapshot`].
///
/// Carries a synthetic artifact set so publishing a mock capture still
/// exercises the real repository rather than failing on a type mismatch.
#[derive(Debug)]
pub struct MockCapturedSnapshot {
    _root: Arc<crate::sandbox::firecracker::config::PersistentSnapshotRootGuard>,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum MockOperation {
    Build,
    BuildFromSnapshot,
    /// Rebuilding a backend from paused state (resume), distinct from a
    /// snapshot launch so fault injection can target either phase.
    BuildFromPausedState,
    Start,
    StartNowait,
    WaitForReady,
    Pause,
    Resume,
    Snapshot,
    CaptureToDir,
    SnapshotVolumes,
    ThawVolumes,
    Fork,
    ForkChild,
    Stop,
    UpdateNetwork,
}
/// Synthetic capture artifacts, written once per process.
///
/// Every snapshot must hand the publisher a real artifact set, but rewriting it
/// per capture measured ~15 file opens each and dominated the snapshot path
/// (load-testing §8.4) - benchmarking the mock's own bookkeeping rather than
/// the repository publish it is meant to exercise. The artifacts are
/// process-lifetime, so the guard is kept alive here instead of dropping with
/// the first capture.
fn mock_snapshot_artifacts() -> Result<(
    crate::snapshot::SandboxSnapshotManifest,
    Arc<crate::sandbox::firecracker::config::PersistentSnapshotRootGuard>,
)> {
    static ARTIFACTS: std::sync::OnceLock<
        Option<(
            crate::snapshot::SandboxSnapshotManifest,
            Arc<crate::sandbox::firecracker::config::PersistentSnapshotRootGuard>,
        )>,
    > = std::sync::OnceLock::new();
    ARTIFACTS
        .get_or_init(|| {
            let root = std::env::temp_dir().join(format!("aenv-mock-snap-{}", std::process::id()));
            let (_, _, manifest) = crate::snapshot::mock::write_mock_built_artifacts(&root).ok()?;
            let guard = crate::sandbox::firecracker::config::PersistentSnapshotRootGuard::new(root);
            Some((manifest, Arc::new(guard)))
        })
        .clone()
        .ok_or_else(|| anyhow!("failed to prepare mock snapshot artifacts"))
}

// ── Chaos policy ────────────────────────────────────────────────────────────

/// One weighted action choice from a [`ChaosPolicy`].
#[derive(Clone, Debug, serde::Deserialize)]
pub struct ChaosActionSpec {
    /// Relative weight among sibling choices.
    #[serde(default = "chaos_default_weight")]
    pub weight: f64,
    #[serde(flatten)]
    pub action: ChaosActionKind,
}

fn chaos_default_weight() -> f64 {
    1.0
}

/// A sampled action shape; delay ranges resolve uniformly per draw.
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ChaosActionKind {
    Succeed,
    SucceedAfter {
        min_ms: u64,
        max_ms: u64,
    },
    Fail {
        message: String,
    },
    FailTerminal {
        message: String,
    },
    FailAfter {
        min_ms: u64,
        max_ms: u64,
        message: String,
    },
}

fn chaos_parse_operation(name: &str) -> Option<MockOperation> {
    Some(match name {
        "build" => MockOperation::Build,
        "buildFromSnapshot" => MockOperation::BuildFromSnapshot,
        "buildFromPausedState" => MockOperation::BuildFromPausedState,
        "start" => MockOperation::Start,
        "startNowait" => MockOperation::StartNowait,
        "waitForReady" => MockOperation::WaitForReady,
        "pause" => MockOperation::Pause,
        "resume" => MockOperation::Resume,
        "snapshot" => MockOperation::Snapshot,
        "snapshotVolumes" => MockOperation::SnapshotVolumes,
        "thawVolumes" => MockOperation::ThawVolumes,
        "fork" => MockOperation::Fork,
        "forkChild" => MockOperation::ForkChild,
        "stop" => MockOperation::Stop,
        "updateNetwork" => MockOperation::UpdateNetwork,
        _ => return None,
    })
}

/// xorshift64* — small deterministic RNG; avoids pulling rand just for chaos.
struct XorShift(u64);

impl XorShift {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Uniform u64 in `[0, n)`; `n` must be > 0.
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    /// Uniform u64 in `[lo, hi]` inclusive (hi >= lo).
    fn range(&mut self, lo: u64, hi: u64) -> u64 {
        if lo == 0 && hi == u64::MAX {
            return self.next();
        }
        lo + self.below(hi - lo + 1)
    }
}

/// Stochastic fault policy consulted when `MockBehavior`'s scripted queue is
/// empty. Loaded from JSON; seeded so a failing run reproduces exactly.
pub struct ChaosPolicy {
    entries: HashMap<MockOperation, Vec<ChaosActionSpec>>,
    rng: Mutex<XorShift>,
}

impl ChaosPolicy {
    /// Parse `{ "seed": 42, "ops": { "start": [{"weight":9,"kind":"succeed"}, …] } }`.
    /// Unknown op names and all-zero weights are rejected.
    pub fn from_json(json: &str) -> Result<Self> {
        #[derive(serde::Deserialize)]
        struct Doc {
            #[serde(default)]
            seed: Option<u64>,
            #[serde(default)]
            ops: HashMap<String, Vec<ChaosActionSpec>>,
        }
        let doc: Doc = serde_json::from_str(json).context("parse chaos policy JSON")?;
        const DEFAULT_SEED: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut entries = HashMap::new();
        for (name, specs) in doc.ops {
            let op = chaos_parse_operation(&name)
                .ok_or_else(|| anyhow!("unknown chaos operation '{name}'"))?;
            anyhow::ensure!(
                specs
                    .iter()
                    .all(|spec| spec.weight.is_finite() && spec.weight >= 0.0),
                "invalid weight for '{name}'"
            );
            let total: f64 = specs.iter().map(|spec| spec.weight).sum();
            anyhow::ensure!(
                specs.iter().any(|spec| spec.weight > 0.0) && total.is_finite(),
                "no finite positive weight for '{name}'"
            );
            for spec in &specs {
                let range = match &spec.action {
                    ChaosActionKind::SucceedAfter { min_ms, max_ms }
                    | ChaosActionKind::FailAfter { min_ms, max_ms, .. } => Some((*min_ms, *max_ms)),
                    _ => None,
                };
                if let Some((min_ms, max_ms)) = range {
                    anyhow::ensure!(
                        min_ms <= max_ms,
                        "invalid delay range for '{name}': min_ms {min_ms} exceeds max_ms {max_ms}"
                    );
                }
            }
            entries.insert(op, specs);
        }
        let seed = doc.seed.filter(|seed| *seed != 0).unwrap_or(DEFAULT_SEED);
        Ok(Self {
            entries,
            rng: Mutex::new(XorShift(seed)),
        })
    }

    /// Draw one action for `op`; `Succeed` when the op has no entry.
    fn draw(&self, op: MockOperation) -> MockAction {
        let Some(specs) = self.entries.get(&op) else {
            return MockAction::Succeed;
        };
        let total: f64 = specs.iter().map(|s| s.weight).sum();
        if total <= 0.0 {
            return MockAction::Succeed;
        }
        let mut rng = self.rng.lock().expect("chaos rng mutex poisoned");
        let target = (rng.next() as f64) / (u64::MAX as f64) * total;
        let mut acc = 0.0;
        let mut chosen = &specs[specs.len() - 1];
        for spec in specs {
            acc += spec.weight;
            if target < acc {
                chosen = spec;
                break;
            }
        }
        let delay = |lo: u64, hi: u64, rng: &mut XorShift| Duration::from_millis(rng.range(lo, hi));
        match &chosen.action {
            ChaosActionKind::Succeed => MockAction::Succeed,
            ChaosActionKind::SucceedAfter { min_ms, max_ms } => {
                MockAction::SucceedAfter(delay(*min_ms, *max_ms, &mut rng))
            }
            ChaosActionKind::Fail { message } => MockAction::Fail {
                message: message.clone(),
            },
            ChaosActionKind::FailTerminal { message } => MockAction::FailTerminal {
                message: message.clone(),
            },
            ChaosActionKind::FailAfter {
                min_ms,
                max_ms,
                message,
            } => MockAction::FailAfter {
                delay: delay(*min_ms, *max_ms, &mut rng),
                message: message.clone(),
            },
        }
    }
}

#[derive(Clone, Debug)]
pub enum MockAction {
    Succeed,
    SucceedAfter(Duration),
    Fail { message: String },
    FailTerminal { message: String },
    FailAfter { delay: Duration, message: String },
}

#[derive(Default)]
pub struct MockBehavior {
    actions: Mutex<HashMap<MockOperation, VecDeque<MockAction>>>,
    on_operation: Mutex<HashMap<MockOperation, Arc<dyn Fn() + Send + Sync>>>,
    runtime_info: Mutex<SandboxRuntimeInfo>,
    /// Versions the capture probe returns. Unset keeps the default
    /// "no probe" behavior, so most tests see configured metadata.
    capture_runtime_versions: Mutex<Option<SnapshotRuntimeVersions>>,
    envd: Mutex<Option<Arc<dyn super::EnvdApi>>>,
    source_config_paths: Mutex<Vec<std::path::PathBuf>>,
    stop_calls: AtomicUsize,
    update_network_calls: AtomicUsize,
    /// Optional stochastic policy consulted when the scripted queue is empty.
    policy: std::sync::OnceLock<Arc<ChaosPolicy>>,
    paused_volume_slots: AtomicUsize,
}

impl MockBehavior {
    pub fn set_envd(&self, envd: Arc<dyn super::EnvdApi>) {
        *self.envd.lock().unwrap() = Some(envd);
    }

    pub fn new() -> Self {
        Self::default()
    }

    /// Reserved volume drive slots reported by `pause` for the paused state.
    pub fn set_available_volume_drive_slots(&self, slots: usize) {
        self.paused_volume_slots.store(slots, Ordering::SeqCst);
    }

    fn available_volume_drive_slots(&self) -> usize {
        self.paused_volume_slots.load(Ordering::SeqCst)
    }

    pub fn push_action(&self, operation: MockOperation, action: MockAction) {
        let mut actions = self.actions.lock().expect("mock behavior mutex poisoned");
        actions.entry(operation).or_default().push_back(action);
    }

    pub fn set_on_operation(&self, operation: MockOperation, hook: Arc<dyn Fn() + Send + Sync>) {
        self.on_operation
            .lock()
            .expect("on_operation mutex poisoned")
            .insert(operation, hook);
    }

    pub fn set_runtime_info(&self, runtime_info: SandboxRuntimeInfo) {
        *self
            .runtime_info
            .lock()
            .expect("runtime_info mutex poisoned") = runtime_info;
    }

    /// Make the next capture probe return `versions`. Used to test that a
    /// successful guest probe replaces configured capture metadata.
    pub fn set_capture_runtime_versions(&self, versions: SnapshotRuntimeVersions) {
        *self
            .capture_runtime_versions
            .lock()
            .expect("capture_runtime_versions mutex poisoned") = Some(versions);
    }

    fn capture_runtime_versions(&self) -> Option<SnapshotRuntimeVersions> {
        self.capture_runtime_versions
            .lock()
            .expect("capture_runtime_versions mutex poisoned")
            .clone()
    }

    fn runtime_info(&self) -> SandboxRuntimeInfo {
        self.runtime_info
            .lock()
            .expect("runtime_info mutex poisoned")
            .clone()
    }

    pub fn set_source_config_paths(&self, paths: Vec<std::path::PathBuf>) {
        *self
            .source_config_paths
            .lock()
            .expect("source_config_paths mutex poisoned") = paths;
    }

    fn source_config_paths(&self) -> Vec<std::path::PathBuf> {
        self.source_config_paths
            .lock()
            .expect("source_config_paths mutex poisoned")
            .clone()
    }

    pub fn stop_calls(&self) -> usize {
        self.stop_calls.load(Ordering::Relaxed)
    }

    pub fn update_network_calls(&self) -> usize {
        self.update_network_calls.load(Ordering::Relaxed)
    }

    fn pop_action(&self, operation: MockOperation) -> MockAction {
        let mut actions = self.actions.lock().expect("mock behavior mutex poisoned");
        if let Some(action) = actions.get_mut(&operation).and_then(VecDeque::pop_front) {
            return action;
        }
        drop(actions);
        self.policy
            .get()
            .map(|policy| policy.draw(operation))
            .unwrap_or(MockAction::Succeed)
    }

    /// Attach a stochastic policy used whenever the scripted queue is empty.
    /// Scripted actions always take precedence, preserving test determinism.
    pub fn set_policy(&self, policy: Arc<ChaosPolicy>) {
        let _ = self.policy.set(policy);
    }

    fn run_operation_hook(&self, operation: MockOperation) {
        if let Some(hook) = self
            .on_operation
            .lock()
            .expect("on_operation mutex poisoned")
            .get(&operation)
            .cloned()
        {
            hook();
        }
    }

    async fn run_async_action<E, F, G>(
        action: MockAction,
        fail: F,
        fail_terminal: G,
    ) -> std::result::Result<(), E>
    where
        F: FnOnce(String) -> E,
        G: FnOnce(String) -> E,
    {
        match action {
            MockAction::Succeed => Ok(()),
            MockAction::SucceedAfter(delay) => {
                sleep(delay).await;
                Ok(())
            }
            MockAction::Fail { message } => Err(fail(message)),
            MockAction::FailTerminal { message } => Err(fail_terminal(message)),
            MockAction::FailAfter { delay, message } => {
                sleep(delay).await;
                Err(fail(message))
            }
        }
    }

    fn run_sync_action<E, F, G>(
        action: MockAction,
        fail: F,
        fail_terminal: G,
    ) -> std::result::Result<(), E>
    where
        F: FnOnce(String) -> E,
        G: FnOnce(String) -> E,
    {
        match action {
            MockAction::Succeed => Ok(()),
            MockAction::SucceedAfter(delay) => {
                thread::sleep(delay);
                Ok(())
            }
            MockAction::Fail { message } => Err(fail(message)),
            MockAction::FailTerminal { message } => Err(fail_terminal(message)),
            MockAction::FailAfter { delay, message } => {
                thread::sleep(delay);
                Err(fail(message))
            }
        }
    }

    async fn apply_capture_result(&self, operation: MockOperation) -> SandboxCaptureResult<()> {
        self.run_operation_hook(operation);
        Self::run_async_action(
            self.pop_action(operation),
            |message| SandboxCaptureError::recoverable(anyhow!(message)),
            |message| SandboxCaptureError::terminal(anyhow!(message)),
        )
        .await
    }

    async fn apply_async(&self, operation: MockOperation) -> Result<()> {
        self.run_operation_hook(operation);
        match operation {
            MockOperation::Stop => {
                self.stop_calls.fetch_add(1, Ordering::Relaxed);
            }
            MockOperation::UpdateNetwork => {
                self.update_network_calls.fetch_add(1, Ordering::Relaxed);
            }
            _ => {}
        }

        Self::run_async_action(
            self.pop_action(operation),
            |message| anyhow!(message),
            |message| anyhow!(message),
        )
        .await
    }

    fn apply_sync(&self, operation: MockOperation) -> Result<()> {
        Self::run_sync_action(
            self.pop_action(operation),
            |message| anyhow!(message),
            |message| anyhow!(message),
        )
    }
}

// ── MockSandboxBackend ────────────────────────────────────────────────────────

/// A no-op sandbox backend for unit tests.
///
/// All lifecycle operations succeed immediately; no real processes are spawned.
pub struct MockSandboxBackend {
    behavior: Arc<MockBehavior>,
    host_ip: Option<std::net::Ipv4Addr>,
    volumes_frozen: bool,
}

impl MockSandboxBackend {
    pub fn new(behavior: Arc<MockBehavior>) -> Self {
        Self::new_with_host_ip(behavior, Some(std::net::Ipv4Addr::new(127, 0, 0, 1)))
    }

    pub fn new_with_host_ip(
        behavior: Arc<MockBehavior>,
        host_ip: Option<std::net::Ipv4Addr>,
    ) -> Self {
        Self {
            behavior,
            host_ip,
            volumes_frozen: false,
        }
    }
}

#[async_trait]
impl SandboxBackend for MockSandboxBackend {
    fn envd(&self) -> Option<Arc<dyn super::EnvdApi>> {
        self.behavior.envd.lock().unwrap().clone()
    }

    async fn start(&mut self) -> Result<()> {
        self.behavior.apply_async(MockOperation::Start).await
    }

    async fn start_nowait(&mut self) -> Result<()> {
        self.behavior.apply_async(MockOperation::StartNowait).await
    }

    async fn wait_for_ready(&self) -> Result<()> {
        self.behavior.apply_async(MockOperation::WaitForReady).await
    }

    async fn pause(
        &mut self,
        _artifact_root: Option<&Path>,
    ) -> SandboxCaptureResult<Arc<dyn PausedSandboxState>> {
        let pause_result = self
            .behavior
            .apply_capture_result(MockOperation::Pause)
            .await;
        if let Err(pause_err) = pause_result {
            if pause_err.is_terminal() {
                return Err(pause_err);
            }
            if let Err(resume_err) = self.behavior.apply_async(MockOperation::Resume).await {
                return Err(SandboxCaptureError::terminal(anyhow!(
                    "pause failed and sandbox could not be resumed: pause error: {pause_err}; resume error: {resume_err:#}"
                )));
            }
            return Err(pause_err);
        }
        Ok(Arc::new(MockSnapshot {
            available_volume_drive_slots: self.behavior.available_volume_drive_slots(),
        }))
    }

    async fn resume(&mut self) -> Result<()> {
        self.behavior.apply_async(MockOperation::Resume).await
    }

    async fn probe_capture_runtime_versions(
        &mut self,
    ) -> Option<crate::snapshot::SnapshotRuntimeVersions> {
        self.behavior.capture_runtime_versions()
    }

    async fn snapshot(&mut self) -> SandboxCaptureResult<CapturedSandboxSnapshot> {
        self.behavior
            .apply_capture_result(MockOperation::Snapshot)
            .await?;
        let (manifest, guard) =
            mock_snapshot_artifacts().map_err(SandboxCaptureError::recoverable)?;
        Ok(CapturedSandboxSnapshot::new(
            manifest,
            MockCapturedSnapshot { _root: guard },
        ))
    }

    async fn capture_to_dir(
        &mut self,
        at: &std::path::Path,
    ) -> SandboxCaptureResult<(
        crate::sandbox::SandboxSnapshotManifest,
        Option<Box<dyn std::any::Any + Send>>,
    )> {
        self.behavior
            .apply_capture_result(MockOperation::CaptureToDir)
            .await?;
        let (_, _, manifest) = crate::snapshot::mock::write_mock_built_artifacts(at)
            .map_err(SandboxCaptureError::recoverable)?;
        Ok((manifest, None))
    }

    async fn snapshot_volumes(&mut self) -> SandboxCaptureResult<()> {
        self.behavior
            .apply_capture_result(MockOperation::SnapshotVolumes)
            .await
    }

    async fn fork(
        &mut self,
        spec: &[SandboxForkSpec],
    ) -> SandboxCaptureResult<Vec<SandboxForkResult>> {
        self.behavior
            .apply_capture_result(MockOperation::Fork)
            .await?;
        Ok(spec
            .iter()
            .map(|_| {
                self.behavior
                    .apply_sync(MockOperation::ForkChild)
                    .map(|()| {
                        Box::new(Self::new_with_host_ip(
                            Arc::clone(&self.behavior),
                            self.host_ip,
                        )) as Box<dyn SandboxBackend>
                    })
            })
            .collect())
    }

    async fn stop(&mut self) -> Result<()> {
        self.behavior.apply_async(MockOperation::Stop).await?;
        self.volumes_frozen = false;
        Ok(())
    }

    async fn freeze_and_snapshot_volumes(&mut self) -> SandboxCaptureResult<()> {
        assert!(!self.volumes_frozen, "volumes already frozen");
        let result = self.snapshot_volumes().await;
        self.volumes_frozen = result
            .as_ref()
            .err()
            .is_none_or(|error| error.is_terminal());
        result
    }

    async fn thaw_volumes(&mut self) -> Result<()> {
        anyhow::ensure!(self.volumes_frozen, "volumes are not frozen");
        self.behavior
            .apply_async(MockOperation::ThawVolumes)
            .await?;
        self.volumes_frozen = false;
        Ok(())
    }

    fn host_interaction_ip(&self) -> Option<std::net::Ipv4Addr> {
        self.host_ip
    }

    fn runtime_info(&self) -> SandboxRuntimeInfo {
        self.behavior.runtime_info()
    }

    fn startup_artifacts(&self) -> RuntimeArtifactSet {
        RuntimeArtifactSet::from_overlaybd_image_configs(self.behavior.source_config_paths())
    }

    async fn update_network_policy(
        &mut self,
        _policy: Option<super::SandboxNetworkPolicy>,
    ) -> Result<()> {
        self.behavior
            .apply_async(MockOperation::UpdateNetwork)
            .await
    }

    fn update_custom_extension_params(&mut self, _params: Option<CustomExtensionParams>) {}
}

// ── MockBackendFactory ────────────────────────────────────────────────────────

/// Factory that produces [`MockSandboxBackend`] instances.
///
/// Produced backends use deterministic placeholder values suitable for
/// asserting against in tests.
pub struct MockBackendFactory {
    behavior: Arc<MockBehavior>,
    host_ip: Option<std::net::Ipv4Addr>,
}

impl MockBackendFactory {
    pub fn new() -> Self {
        Self::with_behavior(Arc::new(MockBehavior::new()))
    }

    pub fn with_behavior(behavior: Arc<MockBehavior>) -> Self {
        Self::with_behavior_and_host_ip(behavior, Some(std::net::Ipv4Addr::new(127, 0, 0, 1)))
    }

    pub fn with_behavior_and_host_ip(
        behavior: Arc<MockBehavior>,
        host_ip: Option<std::net::Ipv4Addr>,
    ) -> Self {
        Self { behavior, host_ip }
    }
}

impl Default for MockBackendFactory {
    fn default() -> Self {
        Self::new()
    }
}

impl SandboxBackendFactory for MockBackendFactory {
    fn build(
        &self,
        _build_spec: FreshSandboxBuildSpec,
        _launch_config: SandboxLaunchConfig,
    ) -> Result<Box<dyn SandboxBackend>> {
        self.behavior.apply_sync(MockOperation::Build)?;
        Ok(Box::new(MockSandboxBackend::new_with_host_ip(
            Arc::clone(&self.behavior),
            self.host_ip,
        )))
    }

    fn build_from_snapshot(
        &self,
        _snapshot: &RunnableSnapshot,
        _launch_config: SandboxLaunchConfig,
    ) -> Result<Box<dyn SandboxBackend>> {
        self.behavior.apply_sync(MockOperation::BuildFromSnapshot)?;
        Ok(Box::new(MockSandboxBackend::new_with_host_ip(
            Arc::clone(&self.behavior),
            self.host_ip,
        )))
    }

    fn build_from_paused_state(
        &self,
        _sandbox_id: crate::types::SandboxId,
        _state: &dyn PausedSandboxState,
        _launch_config: SandboxLaunchConfig,
    ) -> Result<Box<dyn SandboxBackend>> {
        self.behavior
            .apply_sync(MockOperation::BuildFromPausedState)?;
        Ok(Box::new(MockSandboxBackend::new_with_host_ip(
            Arc::clone(&self.behavior),
            self.host_ip,
        )))
    }

    fn decode_paused_state(
        &self,
        _artifact_root: std::path::PathBuf,
        _state: serde_json::Value,
    ) -> Result<Arc<dyn PausedSandboxState>> {
        Ok(Arc::new(MockSnapshot {
            available_volume_drive_slots: self.behavior.available_volume_drive_slots(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_from_snapshot_uses_its_own_chaos_operation() {
        let behavior = Arc::new(MockBehavior::new());
        behavior.push_action(
            MockOperation::BuildFromSnapshot,
            MockAction::Fail {
                message: "snapshot build failed".to_string(),
            },
        );
        let factory = MockBackendFactory::with_behavior(behavior);

        let error = match factory
            .build_from_snapshot(&RunnableSnapshot::mock(), SandboxLaunchConfig::default())
        {
            Ok(_) => panic!("snapshot build policy should apply"),
            Err(error) => error,
        };

        assert!(error.to_string().contains("snapshot build failed"));
    }

    #[test]
    fn chaos_policy_rejects_inverted_delay_ranges() {
        let error = match ChaosPolicy::from_json(
            r#"{
                "ops": {
                    "start": [
                        {"kind":"succeedAfter","min_ms":10,"max_ms":1}
                    ]
                }
            }"#,
        ) {
            Ok(_) => panic!("inverted delay range should fail"),
            Err(error) => error,
        };

        assert!(error.to_string().contains("start"));
    }

    #[test]
    fn zero_seed_still_produces_a_nonconstant_sequence() {
        let policy = ChaosPolicy::from_json(
            r#"{
                "seed": 0,
                "ops": {
                    "start": [
                        {"weight":1,"kind":"succeed"},
                        {"weight":1,"kind":"fail","message":"boom"}
                    ]
                }
            }"#,
        )
        .expect("policy");

        let actions = (0..32)
            .map(|_| matches!(policy.draw(MockOperation::Start), MockAction::Fail { .. }))
            .collect::<Vec<_>>();

        assert!(actions.iter().any(|failed| *failed));
        assert!(actions.iter().any(|failed| !*failed));
    }

    #[test]
    fn chaos_policy_handles_the_full_u64_delay_range() {
        let policy = ChaosPolicy::from_json(
            r#"{
                "seed": 42,
                "ops": {
                    "start": [
                        {"kind":"succeedAfter","min_ms":0,"max_ms":18446744073709551615}
                    ]
                }
            }"#,
        )
        .expect("policy");

        assert!(matches!(
            policy.draw(MockOperation::Start),
            MockAction::SucceedAfter(_)
        ));
    }
}
