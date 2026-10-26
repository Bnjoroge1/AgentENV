//! Managed drives: dm-thin backed, host-side LUKS2, durable ownership.
//!
//! A drive resource owns one dm-thin device and one LUKS2 container on top of
//! it. The LUKS header UUID is bound to the drive UUID so attach/delete can
//! verify that a numeric thin id still names the expected volume. The random
//! LUKS passphrase is wrapped with AES-256-GCM under an engine master key
//! stored by [`crate::managed_secret`]; plaintext keys never reach state files,
//! argv, logs, or temporary files. Plaintext drives are rejected because they
//! have no verifiable on-device identity.
//!
//! Creation, deletion, and reservation transitions are written and fsynced
//! before their device side effects. Releasing a persistent drive detaches the
//! device while ownership is still persisted, then publishes `Ready`; a crash
//! between those steps is repaired by reconciliation, and a live VM makes the
//! detach fail without ever losing exclusive ownership. Reservations are
//! exclusive, including read-only attachments, and are retained across
//! pause/resume. Startup reconciliation repairs crashes without releasing
//! reservations whose sandbox liveness is unknown.

mod crypto;
mod engine;
mod state;

#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::runtime::Handle;
use tokio::sync::{Mutex, OwnedMutexGuard};
use tracing::{debug, info, warn};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::cfg::{ConfigManager, DriveConfig};
use crate::local_store::LocalKvStore;
use crate::managed_secret::{self, CreateOutcome};

use engine::{DmCryptEngine, DriveEngine, PoolUsage};
use state::{AllocationStage, StateFile, StoredDrive};

const MIB: u64 = 1024 * 1024;
const LUKS_OVERHEAD_BYTES: u64 = 32 * MIB;
const MAX_OWNER_LEN: usize = 128;

/// Canonical managed-drive identifier.
///
/// Stored and serialized as the lowercase hyphenated UUID; `Deref<Target =
/// str>` lets callers pass `&DriveId` where a drive id string is expected.
#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct DriveId(String);

impl DriveId {
    pub fn new() -> Self {
        Self(Uuid::now_v7().hyphenated().to_string())
    }

    pub fn parse(value: &str) -> Result<Self, DriveError> {
        state::canonical_uuid(value)?;
        Ok(Self(value.trim().to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn uuid(&self) -> Uuid {
        Uuid::parse_str(&self.0).expect("DriveId is validated at construction")
    }
}

impl Default for DriveId {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Display for DriveId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::str::FromStr for DriveId {
    type Err = DriveError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::parse(value)
    }
}

impl From<Uuid> for DriveId {
    fn from(uuid: Uuid) -> Self {
        Self(uuid.hyphenated().to_string())
    }
}

impl From<DriveId> for String {
    fn from(id: DriveId) -> Self {
        id.0
    }
}

impl TryFrom<String> for DriveId {
    type Error = DriveError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl Deref for DriveId {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for DriveId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DriveFilesystem {
    #[default]
    Ext4,
    None,
}

impl DriveFilesystem {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ext4 => "ext4",
            Self::None => "none",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DriveState {
    Creating,
    #[default]
    Ready,
    Reserved,
    Attached,
    Deleting,
    Failed,
}

impl DriveState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Creating => "creating",
            Self::Ready => "ready",
            Self::Reserved => "reserved",
            Self::Attached => "attached",
            Self::Deleting => "deleting",
            Self::Failed => "failed",
        }
    }
}

/// Public drive metadata. Secret key material is never part of this type.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DriveRecord {
    pub id: String,
    pub size_mb: u64,
    pub encrypted: bool,
    pub filesystem: DriveFilesystem,
    pub ephemeral: bool,
    pub state: DriveState,
    pub created_at: DateTime<Utc>,
    pub sandbox_id: Option<String>,
    pub read_only: bool,
    pub lease_id: Option<String>,
    pub status_message: Option<String>,
}

/// Smallest drive that can hold a LUKS2 header plus a filesystem.
///
/// LUKS2 reserves the leading 16 MiB of the backing device for its header, so
/// a smaller volume cannot be opened by `cryptsetup luksOpen` at all.
pub(crate) const MIN_DRIVE_SIZE_MB: u64 = 32;

/// Request for a new drive resource.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DriveCreateRequest {
    pub size_mb: u64,
    #[serde(default = "default_encrypted")]
    pub encrypted: bool,
    #[serde(default)]
    pub filesystem: DriveFilesystem,
    #[serde(default)]
    pub ephemeral: bool,
}

fn default_encrypted() -> bool {
    true
}

impl Default for DriveCreateRequest {
    fn default() -> Self {
        Self {
            size_mb: 0,
            encrypted: true,
            filesystem: DriveFilesystem::Ext4,
            ephemeral: false,
        }
    }
}

#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum DriveError {
    #[error("invalid drive request: {0}")]
    Invalid(String),
    #[error("drive not found: {0}")]
    NotFound(String),
    #[error("drive conflict: {0}")]
    Conflict(String),
    /// The subsystem is not configured or is temporarily unavailable. The
    /// message is safe to return to API clients.
    #[error("managed drives are unavailable: {0}")]
    Unavailable(String),
    /// Internal failure. `Display` is deliberately sanitized so host paths,
    /// device names, and tool stderr never reach an API response; use
    /// [`DriveError::detail`] for server-side diagnostics only.
    #[error("managed drive backend failure")]
    Backend(String),
}

impl DriveError {
    pub fn status_code(&self) -> u16 {
        match self {
            Self::Invalid(_) => 400,
            Self::NotFound(_) => 404,
            Self::Conflict(_) => 409,
            Self::Backend(_) => 500,
            Self::Unavailable(_) => 503,
        }
    }

    /// Full internal detail for server-side logs only. Never serialize this
    /// into an API response: it may contain host paths and tool diagnostics.
    pub fn detail(&self) -> &str {
        match self {
            Self::Invalid(message)
            | Self::NotFound(message)
            | Self::Conflict(message)
            | Self::Unavailable(message)
            | Self::Backend(message) => message,
        }
    }

    /// Message suitable for an HTTP response body.
    pub fn public_message(&self) -> String {
        self.to_string()
    }
}

/// Engine-resolved attachment returned by [`DriveManager::reserve`].
#[derive(Clone, Debug)]
pub struct DriveLease {
    pub drive_id: DriveId,
    pub sandbox_id: String,
    pub lease_id: String,
    pub backing_path: PathBuf,
    pub read_only: bool,
    pub encrypted: bool,
    pub filesystem: DriveFilesystem,
    pub size_mb: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DriveReconcileFailure {
    pub drive_id: String,
    pub message: String,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DriveReconcileReport {
    pub checked: usize,
    pub repaired: Vec<String>,
    pub failed: Vec<DriveReconcileFailure>,
    /// Ephemeral drives that are ready and unowned. They are reported, never
    /// auto-deleted, because their sandbox may still be live on restart.
    pub orphaned_ephemeral: Vec<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct DriveLimits {
    pub max_size_mb: u64,
    pub max_total_size_mb: u64,
    pub max_drives: usize,
    pub max_drives_per_sandbox: usize,
    pub data_usage_limit_percent: u8,
    pub metadata_usage_limit_percent: u8,
    pub metadata_reserve_blocks: u64,
    pub minimum_free_bytes: u64,
}

impl DriveLimits {
    fn from_config(config: &DriveConfig) -> Result<Self, DriveError> {
        let limits = Self {
            max_size_mb: config.max_size_mb,
            max_total_size_mb: config.max_total_size_mb,
            max_drives: config.max_drives,
            max_drives_per_sandbox: config.max_drives_per_sandbox,
            data_usage_limit_percent: config.data_usage_limit_percent,
            metadata_usage_limit_percent: config.metadata_usage_limit_percent,
            metadata_reserve_blocks: config.metadata_reserve_blocks,
            minimum_free_bytes: config.minimum_free_bytes,
        };
        limits.validate()?;
        Ok(limits)
    }

    fn validate(&self) -> Result<(), DriveError> {
        if self.max_size_mb == 0 {
            return Err(DriveError::Backend(
                "drive.max_size_mb must be greater than zero".to_owned(),
            ));
        }
        if self.max_drives == 0 {
            return Err(DriveError::Backend(
                "drive.max_drives must be greater than zero".to_owned(),
            ));
        }
        if self.max_drives_per_sandbox == 0 || self.max_drives_per_sandbox > self.max_drives {
            return Err(DriveError::Backend(
                "drive.max_drives_per_sandbox must be between 1 and drive.max_drives".to_owned(),
            ));
        }
        if !(1..=100).contains(&self.data_usage_limit_percent) {
            return Err(DriveError::Backend(
                "drive.data_usage_limit_percent must be between 1 and 100".to_owned(),
            ));
        }
        if !(1..=100).contains(&self.metadata_usage_limit_percent) {
            return Err(DriveError::Backend(
                "drive.metadata_usage_limit_percent must be between 1 and 100".to_owned(),
            ));
        }
        Ok(())
    }
}

struct DriveManagerInner {
    root: PathBuf,
    limits: DriveLimits,
    engine: Arc<dyn DriveEngine>,
    pool_binding: String,
    master_key: Zeroizing<Vec<u8>>,
    /// RocksDB-backed drive catalog at `root/catalog.db`. `state` below is
    /// an in-memory cache of its rows; every mutation is written through
    /// here before the in-memory copy is published.
    catalog: LocalKvStore,
    state: Mutex<StateFile>,
    admission: Mutex<()>,
    inflight: StdMutex<HashMap<String, usize>>,
    operations: StdMutex<HashMap<String, Arc<Mutex<()>>>>,
    generations: StdMutex<HashMap<String, u64>>,
    ledger: Mutex<()>,
}

impl DriveManagerInner {
    fn is_inflight(&self, drive_id: &str) -> bool {
        self.inflight
            .lock()
            .map(|drives| drives.contains_key(drive_id))
            .unwrap_or(false)
    }
}

/// Serializes transitions for one drive without serializing unrelated catalog
/// operations. The catalog mutex is deliberately not part of this guard.
struct DriveOperationGuard {
    _guard: OwnedMutexGuard<()>,
    drive_id: String,
    generation: u64,
}

impl DriveOperationGuard {
    fn check(&self, manager: &DriveManager) -> Result<(), DriveError> {
        if manager.generation_matches(&self.drive_id, self.generation) {
            Ok(())
        } else {
            Err(DriveError::Conflict(format!(
                "drive {} changed during the operation",
                self.drive_id
            )))
        }
    }

    fn advance(&mut self, manager: &DriveManager) {
        self.generation = manager.advance_generation(&self.drive_id);
    }
}

/// Tracks a create operation until its catalog row reaches a terminal state.
/// DELETE and reconcile consult this set so they cannot race in-flight dm/LUKS
/// side effects.
struct InflightCreateGuard {
    inner: Arc<DriveManagerInner>,
    drive_id: String,
}

impl InflightCreateGuard {
    fn new(inner: Arc<DriveManagerInner>, drive_id: String) -> Self {
        *inner
            .inflight
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .entry(drive_id.clone())
            .or_insert(0) += 1;
        Self { inner, drive_id }
    }
}

impl Drop for InflightCreateGuard {
    fn drop(&mut self) {
        let mut inflight = self
            .inner
            .inflight
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let remove = match inflight.get_mut(&self.drive_id) {
            Some(count) => {
                *count -= 1;
                *count == 0
            }
            None => false,
        };
        if remove {
            inflight.remove(&self.drive_id);
        }
    }
}

/// Process-wide manager. Clone is cheap and shares one durable catalog.
#[derive(Clone)]
pub struct DriveManager {
    inner: Arc<DriveManagerInner>,
}

static GLOBAL_MANAGER: OnceLock<Arc<DriveManager>> = OnceLock::new();

impl DriveManager {
    /// Return the shared manager configured from [`crate::cfg`].
    ///
    /// Returns [`DriveError::Backend`] when drives are disabled, the thin pool
    /// is unset, the state directory/master key is unusable, or the host tools
    /// are missing. Successful initialization is cached; errors are retried.
    pub fn global() -> Result<Arc<Self>, DriveError> {
        if let Some(manager) = GLOBAL_MANAGER.get() {
            return Ok(Arc::clone(manager));
        }
        let config = ConfigManager::global_config().drive.clone();
        let manager = Arc::new(Self::from_config(&config)?);
        match GLOBAL_MANAGER.set(Arc::clone(&manager)) {
            Ok(()) => Ok(manager),
            Err(_) => Ok(GLOBAL_MANAGER.get().map(Arc::clone).unwrap_or(manager)),
        }
    }

    fn from_config(config: &DriveConfig) -> Result<Self, DriveError> {
        if !config.enabled {
            return Err(DriveError::Unavailable(
                "set [drive].enabled=true".to_owned(),
            ));
        }
        let pool = config
            .thin_pool
            .as_deref()
            .map(str::trim)
            .filter(|pool| !pool.is_empty())
            .ok_or_else(|| DriveError::Unavailable("configure [drive].thin_pool".to_owned()))?;
        let limits = DriveLimits::from_config(config)?;
        let engine: Arc<dyn DriveEngine> = Arc::new(DmCryptEngine::new(
            pool.to_owned(),
            config.luks_iter_time_ms,
        )?);
        Self::open(config.state_dir.clone(), engine, limits)
    }

    pub(crate) fn open(
        root: PathBuf,
        engine: Arc<dyn DriveEngine>,
        limits: DriveLimits,
    ) -> Result<Self, DriveError> {
        limits.validate()?;
        state::ensure_private_dir(&root)?;
        // The catalog directory gets the same private-directory treatment
        // (owned, 0700, not a symlink) as the state directory itself,
        // reusing `ensure_private_dir` instead of trusting RocksDB's
        // `create_if_missing` default permissions.
        let catalog_dir = state::catalog_path(&root);
        state::ensure_private_dir(&catalog_dir)?;
        let catalog = state::open_catalog_blocking(&catalog_dir)?;
        // Opening the catalog auto-creates an empty RocksDB database if one
        // did not already exist, so "is the schema version marker present"
        // (not directory existence) is what tells a genuinely initialized
        // catalog apart from one that is absent or was lost.
        let catalog_present = state::is_initialized_blocking(&catalog)?;
        let mut state = if catalog_present {
            state::load_blocking(&catalog)?
        } else {
            StateFile::default()
        };
        let key_path = master_key_path(&root);
        let key_present = std::fs::symlink_metadata(&key_path).is_ok();
        let identity_present = std::fs::symlink_metadata(state::identity_path(&root)).is_ok();

        // The pool binding includes the configured pool name and its dm UUID,
        // so a state directory copied to another pool fails closed.
        let pool_binding = engine.pool_binding()?;
        // The in-pool ledger is authoritative proof that this pool was used
        // before. Read it BEFORE manufacturing a fresh catalog or key.
        let ledger = engine.read_ledger(&pool_binding)?;
        if !catalog_present && (key_present || identity_present || ledger.is_some()) {
            return Err(DriveError::Backend(
                "managed drive catalog is missing while engine identity exists; refusing to reuse thin device ids or regenerate state (restore the catalog or explicitly reinitialize the pool)".to_owned(),
            ));
        }
        if !catalog_present {
            // Pair a fresh catalog with key creation so a crash between the
            // two steps can never look like catalog loss with live drive data.
            state = state::init_blocking(&catalog)?;
        }
        let records_present = !state.drives.is_empty();
        state::ensure_pool_identity(&root, &pool_binding, !records_present)?;

        // A stale catalog whose next id is behind the ledger is advanced
        // instead of reusing a newer volume's dev id.
        match ledger {
            Some(last_allocated) => {
                if state.next_thin_id <= last_allocated {
                    state.next_thin_id = last_allocated.checked_add(1).ok_or_else(|| {
                        DriveError::Backend("dm-thin device id space exhausted".to_owned())
                    })?;
                    state::put_next_thin_id_blocking(&catalog, state.next_thin_id)?;
                }
            }
            None => {
                if records_present {
                    return Err(DriveError::Backend(
                        "managed drive ledger is missing while drive records exist; refusing to attach or delete unknown pool volumes".to_owned(),
                    ));
                }
                engine.initialize_ledger(&pool_binding)?;
            }
        }

        let master_key = load_master_key(&root, records_present)?;
        Ok(Self {
            inner: Arc::new(DriveManagerInner {
                root,
                limits,
                engine,
                pool_binding,
                master_key,
                catalog,
                state: Mutex::new(state),
                admission: Mutex::new(()),
                inflight: StdMutex::new(HashMap::new()),
                operations: StdMutex::new(HashMap::new()),
                generations: StdMutex::new(HashMap::new()),
                ledger: Mutex::new(()),
            }),
        })
    }

    fn operation_lock(&self, drive_id: &str) -> Arc<Mutex<()>> {
        let mut operations = self
            .inner
            .operations
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        Arc::clone(
            operations
                .entry(drive_id.to_owned())
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    }

    fn current_generation(&self, drive_id: &str) -> u64 {
        let mut generations = self
            .inner
            .generations
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        *generations.entry(drive_id.to_owned()).or_insert(0)
    }

    fn generation_matches(&self, drive_id: &str, expected: u64) -> bool {
        self.inner
            .generations
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .get(drive_id)
            .copied()
            .unwrap_or(0)
            == expected
    }

    fn advance_generation(&self, drive_id: &str) -> u64 {
        let mut generations = self
            .inner
            .generations
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let generation = generations.entry(drive_id.to_owned()).or_insert(0);
        *generation = generation.saturating_add(1);
        *generation
    }

    async fn drive_operation(&self, drive_id: &str) -> DriveOperationGuard {
        let lock = self.operation_lock(drive_id);
        let guard = lock.lock_owned().await;
        let generation = self.current_generation(drive_id);
        DriveOperationGuard {
            _guard: guard,
            drive_id: drive_id.to_owned(),
            generation,
        }
    }

    pub async fn create(&self, request: DriveCreateRequest) -> Result<DriveRecord, DriveError> {
        self.validate_create(&request)?;
        // Provisioning is irreversible and must not be abandoned when the
        // HTTP future is dropped. The detached task owns the whole operation;
        // cancellation before the first persisted side effect aborts cleanly.
        let manager = self.clone();
        let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut guard = CreateCancellationGuard::new(Arc::clone(&cancelled));
        let handle = tokio::spawn(async move { manager.create_inner(request, cancelled).await });
        match handle.await {
            Ok(result) => {
                guard.disarm();
                result
            }
            Err(error) => Err(DriveError::Backend(format!(
                "managed drive create task failed: {error}"
            ))),
        }
    }

    async fn create_inner(
        &self,
        request: DriveCreateRequest,
        cancelled: Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<DriveRecord, DriveError> {
        use std::sync::atomic::Ordering;

        self.validate_create(&request)?;
        if cancelled.load(Ordering::SeqCst) {
            return Err(DriveError::Backend(
                "managed drive create was cancelled".to_owned(),
            ));
        }

        // Pool admission is an engine operation, so never hold the catalog
        // mutex while querying it.
        let admission_guard = self.inner.admission.lock().await;
        self.ensure_host_space()?;
        let usage = self.engine_call(|engine| engine.pool_usage()).await?;
        admit_create(
            &usage,
            request.size_mb,
            request.encrypted,
            &self.inner.limits,
        )?;
        if cancelled.load(Ordering::SeqCst) {
            return Err(DriveError::Backend(
                "managed drive create was cancelled".to_owned(),
            ));
        }

        let id = DriveId::new();
        let (key, envelope) = if request.encrypted {
            let key = crypto::generate_drive_key()?;
            let envelope = crypto::wrap_drive_key(
                self.inner.master_key.as_slice(),
                id.as_str(),
                key.as_slice(),
            )?;
            (Some(key), Some(envelope))
        } else {
            (None, None)
        };
        let mut operation = self.drive_operation(id.as_str()).await;
        let _inflight = InflightCreateGuard::new(Arc::clone(&self.inner), id.to_string());

        let record = {
            let mut state = self.inner.state.lock().await;
            // Cancellation before this first durable row is safe to abort.
            // Once the row is persisted, the detached task completes it.
            if cancelled.load(Ordering::SeqCst) {
                return Err(DriveError::Backend(
                    "managed drive create was cancelled".to_owned(),
                ));
            }
            let limits = &self.inner.limits;
            if state.drives.len() >= limits.max_drives {
                return Err(DriveError::Conflict(format!(
                    "drive count quota reached ({} drives)",
                    limits.max_drives
                )));
            }
            let total_mb = state.drives.iter().fold(0_u128, |total, drive| {
                total.saturating_add(drive.size_mb as u128)
            });
            if total_mb + request.size_mb as u128 > limits.max_total_size_mb as u128 {
                return Err(DriveError::Conflict(format!(
                    "drive total size quota reached ({} MiB)",
                    limits.max_total_size_mb
                )));
            }
            let next_thin_id_before = state.next_thin_id;
            let thin_id = state.allocate_thin_id()?;
            let record = StoredDrive {
                id: id.to_string(),
                size_mb: request.size_mb,
                encrypted: request.encrypted,
                filesystem: request.filesystem,
                ephemeral: request.ephemeral,
                state: DriveState::Creating,
                created_at: Utc::now(),
                sandbox_id: None,
                read_only: false,
                lease_id: None,
                status_message: None,
                thin_id,
                key: envelope,
                allocation_stage: AllocationStage::None,
            };
            state.drives.push(record.clone());
            if let Err(error) = self.persist_insert(&record, state.next_thin_id).await {
                state.drives.pop();
                state.next_thin_id = next_thin_id_before;
                return Err(error);
            }
            operation.advance(self);
            record
        };

        info!(drive_id = %record.id, thin_id = record.thin_id, size_mb = record.size_mb, encrypted = record.encrypted, "creating managed drive");

        // The catalog row is durable before ledger/device side effects. The
        // ledger itself is durable before provisioning allocates the volume.
        let binding = self.inner.pool_binding.clone();
        let thin_id = record.thin_id;
        let ledger_result = {
            // Ledger read/advance is a compare-and-persist sequence. Serialize
            // only ledger updates, not the catalog or unrelated drive engines.
            let _ledger_guard = self.inner.ledger.lock().await;
            self.engine_call(move |engine| engine.write_ledger(&binding, thin_id))
                .await
        };
        drop(admission_guard);
        let provision_result = match ledger_result {
            Ok(()) => {
                let blocking_inflight =
                    InflightCreateGuard::new(Arc::clone(&self.inner), record.id.clone());
                self.provision(record.clone(), key, blocking_inflight).await
            }
            Err(error) => Err(ProvisionFailure {
                error,
                cleanup_ok: true,
            }),
        };

        match provision_result {
            Ok(()) => {
                operation.check(self)?;
                let mut state = self.inner.state.lock().await;
                let Some(index) = state.find(&record.id) else {
                    drop(state);
                    let _ = self.deprovision(record.clone()).await;
                    return Err(DriveError::Backend(
                        "drive record disappeared while provisioning".to_owned(),
                    ));
                };
                if state.drives[index].state != DriveState::Creating {
                    return Err(DriveError::Conflict(format!(
                        "drive {} changed while provisioning",
                        record.id
                    )));
                }
                let original = state.drives[index].clone();
                state.drives[index].state = DriveState::Ready;
                state.drives[index].status_message = None;
                if let Err(error) = self.persist(&state).await {
                    state.drives[index] = original;
                    return Err(error);
                }
                operation.advance(self);
                Ok(state.drives[index].record())
            }
            Err(failure) => {
                warn!(
                    drive_id = %record.id,
                    error = %failure.error.detail(),
                    cleanup_ok = failure.cleanup_ok,
                    "managed drive provisioning failed"
                );
                operation.check(self)?;
                let mut state = self.inner.state.lock().await;
                let Some(index) = state.find(&record.id) else {
                    return Err(failure.error);
                };
                if failure.cleanup_ok {
                    let mut next = state.clone();
                    next.drives.remove(index);
                    if let Err(error) = self.persist(&next).await {
                        state.drives[index].status_message = Some(format!(
                            "provisioning failed and cleanup state could not be persisted: {error}"
                        ));
                        return Err(failure.error);
                    }
                    *state = next;
                    operation.advance(self);
                } else {
                    let original = state.drives[index].clone();
                    state.drives[index].state = DriveState::Failed;
                    state.drives[index].status_message = Some(failure.error.to_string());
                    if let Err(error) = self.persist(&state).await {
                        state.drives[index] = original;
                        warn!(
                            drive_id = %record.id,
                            error = %error.detail(),
                            "failed to persist managed drive failed state"
                        );
                    } else {
                        operation.advance(self);
                    }
                }
                Err(failure.error)
            }
        }
    }

    pub async fn list(&self) -> Result<Vec<DriveRecord>, DriveError> {
        let state = self.inner.state.lock().await;
        let mut records: Vec<DriveRecord> = state.drives.iter().map(StoredDrive::record).collect();
        records.sort_by(|left, right| {
            left.created_at
                .cmp(&right.created_at)
                .then_with(|| left.id.cmp(&right.id))
        });
        Ok(records)
    }

    pub async fn get(&self, drive_id: &str) -> Result<DriveRecord, DriveError> {
        let id = DriveId::parse(drive_id)?;
        let state = self.inner.state.lock().await;
        state
            .find(id.as_str())
            .map(|index| state.drives[index].record())
            .ok_or_else(|| DriveError::NotFound(id.to_string()))
    }

    pub async fn delete(&self, drive_id: &str) -> Result<(), DriveError> {
        let id = DriveId::parse(drive_id)?;
        {
            let state = self.inner.state.lock().await;
            let index = state
                .find(id.as_str())
                .ok_or_else(|| DriveError::NotFound(id.to_string()))?;
            let original = &state.drives[index];
            if original.state == DriveState::Creating && self.inner.is_inflight(&original.id) {
                return Err(DriveError::Conflict(format!(
                    "drive {id} is still being created"
                )));
            }
            if matches!(original.state, DriveState::Reserved | DriveState::Attached) {
                return Err(DriveError::Conflict(format!(
                    "drive {id} is attached to sandbox {}",
                    original.sandbox_id.as_deref().unwrap_or("unknown")
                )));
            }
        }

        let mut operation = self.drive_operation(id.as_str()).await;
        let deleting = {
            let mut state = self.inner.state.lock().await;
            operation.check(self)?;
            let index = state
                .find(id.as_str())
                .ok_or_else(|| DriveError::NotFound(id.to_string()))?;
            let original = state.drives[index].clone();
            if original.state == DriveState::Creating && self.inner.is_inflight(&original.id) {
                return Err(DriveError::Conflict(format!(
                    "drive {id} is still being created"
                )));
            }
            if matches!(original.state, DriveState::Reserved | DriveState::Attached) {
                return Err(DriveError::Conflict(format!(
                    "drive {id} is attached to sandbox {}",
                    original.sandbox_id.as_deref().unwrap_or("unknown")
                )));
            }
            state.drives[index].state = DriveState::Deleting;
            state.drives[index].status_message = None;
            let deleting = state.drives[index].clone();
            if let Err(error) = self.persist(&state).await {
                state.drives[index] = original;
                return Err(error);
            }
            operation.advance(self);
            deleting
        };

        // Deprovision outside the catalog mutex. The durable Deleting state
        // lets a later retry/reconcile resume after an engine failure.
        self.deprovision(deleting.clone()).await?;
        operation.check(self)?;

        let mut state = self.inner.state.lock().await;
        let index = state.find(id.as_str()).ok_or_else(|| {
            DriveError::Backend("drive record disappeared during deletion".to_owned())
        })?;
        if state.drives[index].state != DriveState::Deleting
            || state.drives[index].sandbox_id.is_some()
        {
            return Err(DriveError::Conflict(format!(
                "drive {id} changed during deletion"
            )));
        }
        let mut next = state.clone();
        next.drives.remove(index);
        self.persist(&next).await?;
        *state = next;
        operation.advance(self);
        info!(drive_id = %id, "deleted managed drive");
        Ok(())
    }

    /// Reserve a ready drive for one sandbox.
    ///
    /// The reservation is persisted before the device is opened. The call is
    /// idempotent for the same `(drive_id, sandbox_id, read_only)` while the
    /// reservation exists, returning the same deterministic backing path.
    /// Attachments are exclusive even when `read_only` is true.
    pub async fn reserve(
        &self,
        drive_id: &str,
        sandbox_id: &str,
        read_only: bool,
    ) -> Result<DriveLease, DriveError> {
        let id = DriveId::parse(drive_id)?;
        validate_owner(sandbox_id)?;
        let mut operation = self.drive_operation(id.as_str()).await;

        let existing = {
            let state = self.inner.state.lock().await;
            let index = state
                .find(id.as_str())
                .ok_or_else(|| DriveError::NotFound(id.to_string()))?;
            state.drives[index].clone()
        };

        if matches!(existing.state, DriveState::Reserved | DriveState::Attached)
            && existing.sandbox_id.as_deref() == Some(sandbox_id)
        {
            if existing.read_only != read_only {
                return Err(DriveError::Conflict(format!(
                    "drive {id} is already reserved with read_only={}",
                    existing.read_only
                )));
            }
            // Reopening/identity verification is an engine operation and
            // intentionally runs without the catalog mutex.
            let path = self.ensure_backing(&existing).await?;
            operation.check(self)?;
            return lease_from(&existing, path);
        }
        if existing.state != DriveState::Ready {
            return Err(DriveError::Conflict(format!(
                "drive {id} is not ready (state {})",
                existing.state.as_str()
            )));
        }

        {
            let state = self.inner.state.lock().await;
            let owned = state
                .drives
                .iter()
                .filter(|drive| {
                    drive.sandbox_id.as_deref() == Some(sandbox_id)
                        && matches!(drive.state, DriveState::Reserved | DriveState::Attached)
                })
                .count();
            if owned >= self.inner.limits.max_drives_per_sandbox {
                return Err(DriveError::Conflict(format!(
                    "sandbox {sandbox_id} already owns {} managed drives",
                    self.inner.limits.max_drives_per_sandbox
                )));
            }
        }

        // Fail closed before persisting ownership or touching the device if
        // the pool needs a metadata check or is already over its watermark.
        let usage = self.engine_call(|engine| engine.pool_usage()).await?;
        admit_existing(&usage, &self.inner.limits)?;

        let lease_id = Uuid::now_v7().hyphenated().to_string();
        let record = {
            let mut state = self.inner.state.lock().await;
            operation.check(self)?;
            let index = state
                .find(id.as_str())
                .ok_or_else(|| DriveError::NotFound(id.to_string()))?;
            if state.drives[index].state != DriveState::Ready {
                return Err(DriveError::Conflict(format!(
                    "drive {id} is not ready (state {})",
                    state.drives[index].state.as_str()
                )));
            }
            let owned = state
                .drives
                .iter()
                .filter(|drive| {
                    drive.sandbox_id.as_deref() == Some(sandbox_id)
                        && matches!(drive.state, DriveState::Reserved | DriveState::Attached)
                })
                .count();
            if owned >= self.inner.limits.max_drives_per_sandbox {
                return Err(DriveError::Conflict(format!(
                    "sandbox {sandbox_id} already owns {} managed drives",
                    self.inner.limits.max_drives_per_sandbox
                )));
            }
            state.drives[index].state = DriveState::Reserved;
            state.drives[index].sandbox_id = Some(sandbox_id.to_owned());
            state.drives[index].read_only = read_only;
            state.drives[index].lease_id = Some(lease_id.clone());
            state.drives[index].status_message = None;
            let record = state.drives[index].clone();
            if let Err(error) = self.persist(&state).await {
                clear_owner(&mut state.drives[index]);
                return Err(error);
            }
            operation.advance(self);
            record
        };

        let mut guard = ReservationCleanupGuard::new(
            self.clone(),
            record.id.clone(),
            sandbox_id.to_owned(),
            lease_id.clone(),
        );
        let key = match self.unwrap_key(&record) {
            Ok(key) => key,
            Err(error) => {
                let rollback = self
                    .clear_reservation_exact(&record.id, sandbox_id, &lease_id, &mut operation)
                    .await;
                guard.disarm();
                return match rollback {
                    Ok(()) => Err(error),
                    Err(rollback_error) => Err(DriveError::Backend(format!(
                        "{error}; failed to persist reservation rollback: {rollback_error}"
                    ))),
                };
            }
        };
        match self.open_backing(record.clone(), key, read_only).await {
            Ok(path) => {
                operation.check(self)?;
                guard.disarm();
                lease_from(&record, path)
            }
            Err(error) => {
                let rollback = self
                    .clear_reservation_exact(&record.id, sandbox_id, &lease_id, &mut operation)
                    .await;
                guard.disarm();
                match rollback {
                    Ok(()) => Err(error),
                    Err(rollback_error) => Err(DriveError::Backend(format!(
                        "{error}; failed to persist reservation rollback: {rollback_error}"
                    ))),
                }
            }
        }
    }

    /// Mark a previously reserved drive as attached after the VM started.
    pub async fn activate(
        &self,
        drive_id: &str,
        sandbox_id: &str,
    ) -> Result<DriveRecord, DriveError> {
        let id = DriveId::parse(drive_id)?;
        validate_owner(sandbox_id)?;
        let mut operation = self.drive_operation(id.as_str()).await;
        let mut state = self.inner.state.lock().await;
        operation.check(self)?;
        let index = state
            .find(id.as_str())
            .ok_or_else(|| DriveError::NotFound(id.to_string()))?;
        let record = &state.drives[index];
        if record.sandbox_id.as_deref() != Some(sandbox_id) {
            return Err(DriveError::Conflict(format!(
                "drive {id} is not reserved by sandbox {sandbox_id}"
            )));
        }
        match record.state {
            DriveState::Attached => return Ok(record.record()),
            DriveState::Reserved => {}
            _ => {
                return Err(DriveError::Conflict(format!(
                    "drive {id} cannot be activated from state {}",
                    record.state.as_str()
                )));
            }
        }
        let original = record.clone();
        state.drives[index].state = DriveState::Attached;
        state.drives[index].status_message = None;
        if let Err(error) = self.persist(&state).await {
            state.drives[index] = original;
            return Err(error);
        }
        operation.advance(self);
        Ok(state.drives[index].record())
    }

    /// Release every reservation/attachment owned by one sandbox.
    ///
    /// Used on delete, timeout, and failed start. Idempotent: an unknown or
    /// already-released sandbox yields an empty list. Pausing must not call
    /// this; paused sandboxes retain their reservation.
    pub async fn release(&self, sandbox_id: &str) -> Result<Vec<DriveId>, DriveError> {
        validate_owner(sandbox_id)?;
        let candidates: Vec<(String, String)> = {
            let state = self.inner.state.lock().await;
            state
                .drives
                .iter()
                .filter(|drive| {
                    drive.sandbox_id.as_deref() == Some(sandbox_id)
                        && matches!(drive.state, DriveState::Reserved | DriveState::Attached)
                })
                .map(|drive| (drive.id.clone(), sandbox_id.to_owned()))
                .collect()
        };
        if candidates.is_empty() {
            return Ok(Vec::new());
        }

        // Each drive is detached under its own short state transition. This
        // avoids holding the global catalog lock while cryptsetup/dmsetup run
        // for unrelated drives.
        let mut released = Vec::with_capacity(candidates.len());
        let mut failures = Vec::new();
        for (drive_id, owner) in candidates {
            match self.release_one(&drive_id, &owner).await {
                Ok(()) => match DriveId::parse(&drive_id) {
                    Ok(id) => released.push(id),
                    Err(error) => failures.push(format!("{drive_id}: {error}")),
                },
                Err(error) => failures.push(format!("{drive_id}: {}", error.detail())),
            }
        }
        if failures.is_empty() {
            debug!(
                sandbox_id,
                released = released.len(),
                "released managed drives"
            );
            Ok(released)
        } else {
            Err(DriveError::Backend(format!(
                "failed to finish drive detachment: {}",
                failures.join("; ")
            )))
        }
    }

    /// Release one drive owned by a sandbox. Idempotent.
    pub async fn release_one(&self, drive_id: &str, sandbox_id: &str) -> Result<(), DriveError> {
        let id = DriveId::parse(drive_id)?;
        validate_owner(sandbox_id)?;
        self.release_owned(&id, sandbox_id, None).await
    }

    async fn release_owned(
        &self,
        id: &DriveId,
        sandbox_id: &str,
        expected_lease: Option<&str>,
    ) -> Result<(), DriveError> {
        let mut operation = self.drive_operation(id.as_str()).await;
        let record = {
            let state = self.inner.state.lock().await;
            operation.check(self)?;
            let Some(index) = state.find(id.as_str()) else {
                return Ok(());
            };
            state.drives[index].clone()
        };

        if record.state == DriveState::Deleting && record.sandbox_id.is_none() {
            return self.complete_deletion(&mut operation, &record).await;
        }
        if record.state == DriveState::Ready {
            return Ok(());
        }
        if record.sandbox_id.as_deref() != Some(sandbox_id)
            || !matches!(record.state, DriveState::Reserved | DriveState::Attached)
        {
            if expected_lease.is_some() {
                return Err(DriveError::Conflict(format!(
                    "drive {id} is not held by this lease"
                )));
            }
            return Ok(());
        }
        if let Some(expected_lease) = expected_lease {
            if record.lease_id.as_deref() != Some(expected_lease) {
                return Err(DriveError::Conflict(format!(
                    "drive {id} is not held by this lease"
                )));
            }
        }

        if record.ephemeral {
            let deleting = {
                let mut state = self.inner.state.lock().await;
                operation.check(self)?;
                let index = state
                    .find(id.as_str())
                    .ok_or_else(|| DriveError::NotFound(id.to_string()))?;
                if state.drives[index].sandbox_id.as_deref() != Some(sandbox_id)
                    || !matches!(
                        state.drives[index].state,
                        DriveState::Reserved | DriveState::Attached
                    )
                    || expected_lease
                        .is_some_and(|lease| state.drives[index].lease_id.as_deref() != Some(lease))
                {
                    return Err(DriveError::Conflict(format!(
                        "drive {id} changed before release"
                    )));
                }
                clear_owner(&mut state.drives[index]);
                state.drives[index].state = DriveState::Deleting;
                let deleting = state.drives[index].clone();
                if let Err(error) = self.persist(&state).await {
                    state.drives[index] = record;
                    return Err(error);
                }
                operation.advance(self);
                deleting
            };
            return self.complete_deletion(&mut operation, &deleting).await;
        }

        // Detach before publishing Ready so a still-live VM (close/remove
        // EBUSY) cannot lose ownership while its device remains open.
        self.release_backing(record.clone()).await?;
        operation.check(self)?;
        let mut state = self.inner.state.lock().await;
        let index = state.find(id.as_str()).ok_or_else(|| {
            DriveError::Backend("drive record disappeared during release".to_owned())
        })?;
        if state.drives[index].sandbox_id.as_deref() != Some(sandbox_id)
            || !matches!(
                state.drives[index].state,
                DriveState::Reserved | DriveState::Attached
            )
            || expected_lease
                .is_some_and(|lease| state.drives[index].lease_id.as_deref() != Some(lease))
        {
            return Err(DriveError::Conflict(format!(
                "drive {id} changed during release"
            )));
        }
        let original = state.drives[index].clone();
        clear_owner(&mut state.drives[index]);
        if let Err(error) = self.persist(&state).await {
            state.drives[index] = original;
            return Err(error);
        }
        operation.advance(self);
        Ok(())
    }

    async fn complete_deletion(
        &self,
        operation: &mut DriveOperationGuard,
        record: &StoredDrive,
    ) -> Result<(), DriveError> {
        // The Deleting row remains durable while this slow operation runs.
        self.deprovision(record.clone()).await?;
        operation.check(self)?;
        let mut state = self.inner.state.lock().await;
        let index = state.find(&record.id).ok_or_else(|| {
            DriveError::Backend("drive record disappeared during deletion".to_owned())
        })?;
        if state.drives[index].state != DriveState::Deleting
            || state.drives[index].sandbox_id.is_some()
        {
            return Err(DriveError::Conflict(format!(
                "drive {} changed during deletion",
                record.id
            )));
        }
        let mut next = state.clone();
        next.drives.remove(index);
        self.persist(&next).await?;
        *state = next;
        operation.advance(self);
        Ok(())
    }

    /// Roll back a reservation by lease id.
    ///
    /// This is the explicit cancellation/failed-start path. A stale lease for a
    /// drive that has since become ready is a no-op; a stale lease for a drive
    /// re-reserved by someone else is a conflict.
    pub async fn rollback(&self, lease: &DriveLease) -> Result<(), DriveError> {
        validate_owner(&lease.sandbox_id)?;
        self.rollback_by_lease(lease.drive_id.as_str(), &lease.sandbox_id, &lease.lease_id)
            .await
    }

    /// Release reservations owned by sandboxes that the orchestrator has
    /// proven are not live/recoverable.
    ///
    /// Unlike [`Self::reconcile`], this method is only called with an explicit
    /// owner-liveness set. Owners outside the set are terminal: persistent
    /// drives are detached then published ready; ephemeral drives are deleted.
    /// A detach failure (for example EBUSY from a genuinely live orphan VM)
    /// leaves the reservation intact and is reported as failed.
    pub async fn reconcile_owners(
        &self,
        keep_owners: &HashSet<String>,
    ) -> Result<DriveReconcileReport, DriveError> {
        let snapshot = self.reservation_snapshot().await?;
        self.reconcile_owners_from(&snapshot, keep_owners).await
    }

    /// Snapshot every currently `Reserved`/`Attached` `(drive_id, owner)`
    /// pair under one short catalog-mutex critical section.
    ///
    /// Pairs with [`Self::reconcile_owners_from`] so a caller (the
    /// orchestrator's owner-reconcile pass) can hold its own liveness lock
    /// only around taking the snapshot and computing `keep_owners`, then
    /// release that lock before the slow per-drive detach/release work in
    /// `reconcile_owners_from` runs, instead of holding it for the whole
    /// operation.
    pub async fn reservation_snapshot(&self) -> Result<Vec<(String, String)>, DriveError> {
        let state = self.inner.state.lock().await;
        Ok(state
            .drives
            .iter()
            .filter(|drive| matches!(drive.state, DriveState::Reserved | DriveState::Attached))
            .filter_map(|drive| {
                drive
                    .sandbox_id
                    .clone()
                    .map(|owner| (drive.id.clone(), owner))
            })
            .collect())
    }

    /// Release only `snapshot` members whose owner is absent from
    /// `keep_owners`.
    ///
    /// Unlike [`Self::reconcile_owners`], this acts on the exact `snapshot`
    /// passed in rather than re-reading the live catalog, so the keep-set
    /// decision and the release both apply to one consistent point in time
    /// even though the slow release work below runs without holding the
    /// caller's liveness lock. Each snapshot pair is released at most once
    /// through [`Self::release_one`], which is itself idempotent; a detach
    /// failure (for example EBUSY from a genuinely live orphan VM) leaves
    /// the reservation intact and is reported as failed, and persistent
    /// drives are always detached before being published `Ready`.
    pub async fn reconcile_owners_from(
        &self,
        snapshot: &[(String, String)],
        keep_owners: &HashSet<String>,
    ) -> Result<DriveReconcileReport, DriveError> {
        let candidates: Vec<(String, String)> = snapshot
            .iter()
            .filter(|(_, owner)| !keep_owners.contains(owner))
            .cloned()
            .collect();
        let mut report = DriveReconcileReport {
            checked: candidates.len(),
            ..DriveReconcileReport::default()
        };
        for (drive_id, owner) in candidates {
            match self.release_one(&drive_id, &owner).await {
                Ok(()) => report.repaired.push(drive_id),
                Err(error) => report.failed.push(DriveReconcileFailure {
                    drive_id,
                    message: error.to_string(),
                }),
            }
        }
        Ok(report)
    }

    /// Repair crash leftovers without releasing unknown-live reservations.
    ///
    /// `Creating` and `Deleting` transitions are completed or rolled back.
    /// `Ready` drives are validated and any stray device mapping is removed.
    /// `Reserved`/`Attached` ownership is always retained (their sandbox may be
    /// live even though this process just started); only their device mapping
    /// is recreated if it is missing.
    pub async fn reconcile(&self) -> Result<DriveReconcileReport, DriveError> {
        let (checked, records) = {
            let state = self.inner.state.lock().await;
            (state.drives.len(), state.drives.clone())
        };
        let mut report = DriveReconcileReport {
            checked,
            ..DriveReconcileReport::default()
        };

        for snapshot in records {
            if self.inner.is_inflight(&snapshot.id) {
                continue;
            }
            let mut operation = self.drive_operation(&snapshot.id).await;
            let Some(record) = ({
                let state = self.inner.state.lock().await;
                operation.check(self)?;
                state
                    .find(&snapshot.id)
                    .map(|index| state.drives[index].clone())
            }) else {
                continue;
            };

            match record.state {
                DriveState::Creating | DriveState::Deleting => {
                    // A detached create task owns its row until it reaches a
                    // terminal state. Reconcile must not deprovision beneath
                    // that task.
                    if self.inner.is_inflight(&record.id) {
                        continue;
                    }
                    match self.deprovision(record.clone()).await {
                        Ok(()) => {
                            operation.check(self)?;
                            let mut state = self.inner.state.lock().await;
                            let Some(index) = state.find(&record.id) else {
                                continue;
                            };
                            if state.drives[index].state != record.state {
                                continue;
                            }
                            let mut next = state.clone();
                            next.drives.remove(index);
                            if let Err(error) = self.persist(&next).await {
                                report.failed.push(DriveReconcileFailure {
                                    drive_id: record.id,
                                    message: error.to_string(),
                                });
                            } else {
                                *state = next;
                                operation.advance(self);
                                report.repaired.push(record.id);
                            }
                        }
                        Err(error) => {
                            if record.state == DriveState::Creating {
                                if let Err(persist_error) = self
                                    .mark_failed(&mut operation, &record.id, error.to_string())
                                    .await
                                {
                                    report.failed.push(DriveReconcileFailure {
                                        drive_id: record.id.clone(),
                                        message: format!(
                                            "{error}; failed to persist failed state: {persist_error}"
                                        ),
                                    });
                                    continue;
                                }
                            }
                            report.failed.push(DriveReconcileFailure {
                                drive_id: record.id,
                                message: error.to_string(),
                            });
                        }
                    }
                }
                DriveState::Ready => {
                    let mut failures = Vec::new();
                    if let Err(error) = self.verify_key(&record) {
                        failures.push(error.to_string());
                    }
                    if failures.is_empty() {
                        if let Err(error) = self.verify_ready_backing(record.clone()).await {
                            failures.push(error.to_string());
                        }
                    }
                    if failures.is_empty() {
                        continue;
                    }
                    let message = failures.join("; ");
                    if let Err(error) = self
                        .mark_failed(&mut operation, &record.id, message.clone())
                        .await
                    {
                        report.failed.push(DriveReconcileFailure {
                            drive_id: record.id,
                            message: format!("{message}; failed to persist failed state: {error}"),
                        });
                    } else {
                        report.failed.push(DriveReconcileFailure {
                            drive_id: record.id,
                            message,
                        });
                    }
                }
                DriveState::Reserved | DriveState::Attached => {
                    if let Err(error) = self.ensure_backing(&record).await {
                        report.failed.push(DriveReconcileFailure {
                            drive_id: record.id,
                            message: error.to_string(),
                        });
                    }
                }
                DriveState::Failed => {
                    report.failed.push(DriveReconcileFailure {
                        drive_id: record.id,
                        message: record
                            .status_message
                            .clone()
                            .unwrap_or_else(|| "drive is marked failed".to_owned()),
                    });
                }
            }
        }

        let state = self.inner.state.lock().await;
        report.orphaned_ephemeral = state
            .drives
            .iter()
            .filter(|drive| drive.ephemeral && drive.state == DriveState::Ready)
            .map(|drive| drive.id.clone())
            .collect();
        Ok(report)
    }

    fn validate_create(&self, request: &DriveCreateRequest) -> Result<(), DriveError> {
        if request.size_mb == 0 {
            return Err(DriveError::Invalid(
                "drive sizeMB must be greater than zero".to_owned(),
            ));
        }
        // The LUKS2 header alone occupies the leading 16 MiB of the backing
        // device, so a smaller volume cannot be opened at all. Reject it here
        // rather than failing inside cryptsetup with a backend error.
        if request.size_mb < MIN_DRIVE_SIZE_MB {
            return Err(DriveError::Invalid(format!(
                "drive sizeMB must be at least {MIN_DRIVE_SIZE_MB} (LUKS2 header size)"
            )));
        }
        if request.size_mb > self.inner.limits.max_size_mb {
            return Err(DriveError::Invalid(format!(
                "drive sizeMB exceeds the configured maximum of {} MiB",
                self.inner.limits.max_size_mb
            )));
        }
        if !request.encrypted {
            // A plaintext volume has no verifiable on-device identity, so a
            // stale catalog could attach or delete a newer foreign volume.
            // Managed drives therefore require host-side LUKS2, whose header
            // UUID is bound to the drive UUID.
            return Err(DriveError::Invalid(
                "managed drives require encryption; encrypted=false is not supported".to_owned(),
            ));
        }
        Ok(())
    }

    fn ensure_host_space(&self) -> Result<(), DriveError> {
        if self.inner.limits.minimum_free_bytes == 0 {
            return Ok(());
        }
        let stats = nix::sys::statvfs::statvfs(&self.inner.root).map_err(|error| {
            DriveError::Backend(format!(
                "read free space for managed drive state directory {}: {error:?}",
                self.inner.root.display()
            ))
        })?;
        let available = stats
            .blocks_available()
            .saturating_mul(stats.fragment_size());
        if available < self.inner.limits.minimum_free_bytes {
            return Err(DriveError::Conflict(format!(
                "managed drive state filesystem has {available} free bytes, below the configured minimum of {}",
                self.inner.limits.minimum_free_bytes
            )));
        }
        Ok(())
    }

    fn unwrap_key(&self, record: &StoredDrive) -> Result<Option<Zeroizing<Vec<u8>>>, DriveError> {
        if !record.encrypted {
            return Err(DriveError::Backend(
                "managed drive catalog contains an unencrypted record".to_owned(),
            ));
        }
        let envelope = record.key.as_ref().ok_or_else(|| {
            DriveError::Backend(format!(
                "drive {} is encrypted but has no wrapped key",
                record.id
            ))
        })?;
        crypto::unwrap_drive_key(self.inner.master_key.as_slice(), &record.id, envelope).map(Some)
    }

    fn verify_key(&self, record: &StoredDrive) -> Result<(), DriveError> {
        self.unwrap_key(record).map(|_| ())
    }

    async fn persist(&self, state: &StateFile) -> Result<(), DriveError> {
        state::persist(&self.inner.catalog, state).await
    }

    /// Insert a new row and its advanced allocator counter in one atomic
    /// batch, so a crash can never leave the counter behind a durable row.
    async fn persist_insert(
        &self,
        record: &StoredDrive,
        next_thin_id: u32,
    ) -> Result<(), DriveError> {
        state::insert_row(&self.inner.catalog, record, next_thin_id).await
    }

    async fn engine_call<T, F>(&self, operation: F) -> Result<T, DriveError>
    where
        T: Send + 'static,
        F: FnOnce(&dyn DriveEngine) -> Result<T, DriveError> + Send + 'static,
    {
        let engine = Arc::clone(&self.inner.engine);
        tokio::task::spawn_blocking(move || operation(engine.as_ref()))
            .await
            .map_err(|error| {
                DriveError::Backend(format!("managed drive engine task failed: {error}"))
            })?
    }

    async fn provision(
        &self,
        record: StoredDrive,
        key: Option<Zeroizing<Vec<u8>>>,
        inflight: InflightCreateGuard,
    ) -> Result<(), ProvisionFailure> {
        let engine = Arc::clone(&self.inner.engine);
        let inner = Arc::clone(&self.inner);
        tokio::task::spawn_blocking(move || {
            let drive_id = record.id.clone();
            let mark_stage =
                move |stage: AllocationStage| persist_allocation_stage(&inner, &drive_id, stage);
            provision_blocking(engine, record, key, Some(inflight), &mark_stage)
        })
        .await
        .map_err(|error| ProvisionFailure {
            error: DriveError::Backend(format!("managed drive provisioning task failed: {error}")),
            cleanup_ok: false,
        })?
    }

    async fn deprovision(&self, record: StoredDrive) -> Result<(), DriveError> {
        let binding = self.inner.pool_binding.clone();
        self.engine_call(move |engine| deprovision_blocking(engine, &record, &binding))
            .await
    }

    async fn release_backing(&self, record: StoredDrive) -> Result<(), DriveError> {
        self.engine_call(move |engine| release_blocking(engine, &record))
            .await
    }

    async fn verify_ready_backing(&self, record: StoredDrive) -> Result<(), DriveError> {
        self.engine_call(move |engine| verify_ready_blocking(engine, &record))
            .await
    }

    async fn open_backing(
        &self,
        record: StoredDrive,
        key: Option<Zeroizing<Vec<u8>>>,
        read_only: bool,
    ) -> Result<PathBuf, DriveError> {
        self.engine_call(move |engine| open_blocking(engine, &record, key.as_ref(), read_only))
            .await
    }

    async fn ensure_backing(&self, record: &StoredDrive) -> Result<PathBuf, DriveError> {
        if !record.encrypted {
            return Err(DriveError::Backend(
                "managed drive catalog contains an unencrypted record".to_owned(),
            ));
        }
        // Always authenticate the wrapped key, even when the mapper is already
        // open, so a corrupted envelope fails closed instead of resurfacing
        // only after the drive is detached.
        let key = self.unwrap_key(record)?;
        if self.backing_present(record).await? {
            self.verify_backing_identity(record).await?;
            return backing_path(self.inner.engine.as_ref(), record);
        }
        self.open_backing(record.clone(), key, record.read_only)
            .await
    }

    async fn verify_backing_identity(&self, record: &StoredDrive) -> Result<(), DriveError> {
        let record = record.clone();
        self.engine_call(move |engine| {
            let thin_name = record.thin_name()?;
            if !engine.thin_exists(&thin_name)? {
                return Err(DriveError::Backend(
                    "drive backing is missing; refusing to reuse the reservation".to_owned(),
                ));
            }
            verify_luks_identity(engine, &engine.thin_path(&thin_name), &record.id)
        })
        .await
    }

    async fn backing_present(&self, record: &StoredDrive) -> Result<bool, DriveError> {
        let record = record.clone();
        self.engine_call(move |engine| {
            let thin_name = record.thin_name()?;
            if !engine.thin_exists(&thin_name)? {
                return Ok(false);
            }
            let mapper = record.mapper_name()?;
            engine.mapper_exists(&mapper)
        })
        .await
    }

    async fn clear_reservation_exact(
        &self,
        drive_id: &str,
        sandbox_id: &str,
        lease_id: &str,
        operation: &mut DriveOperationGuard,
    ) -> Result<(), DriveError> {
        operation.check(self)?;
        let mut state = self.inner.state.lock().await;
        let index = state
            .find(drive_id)
            .ok_or_else(|| DriveError::NotFound(drive_id.to_owned()))?;
        if state.drives[index].sandbox_id.as_deref() != Some(sandbox_id)
            || state.drives[index].lease_id.as_deref() != Some(lease_id)
            || !matches!(
                state.drives[index].state,
                DriveState::Reserved | DriveState::Attached
            )
        {
            return Err(DriveError::Conflict(format!(
                "drive {drive_id} changed before reservation rollback"
            )));
        }
        let original = state.drives[index].clone();
        clear_owner(&mut state.drives[index]);
        if let Err(error) = self.persist(&state).await {
            state.drives[index] = original;
            return Err(error);
        }
        operation.advance(self);
        Ok(())
    }

    async fn rollback_by_lease(
        &self,
        drive_id: &str,
        sandbox_id: &str,
        lease_id: &str,
    ) -> Result<(), DriveError> {
        let id = DriveId::parse(drive_id)?;
        self.release_owned(&id, sandbox_id, Some(lease_id)).await
    }

    async fn mark_failed(
        &self,
        operation: &mut DriveOperationGuard,
        drive_id: &str,
        message: String,
    ) -> Result<(), DriveError> {
        operation.check(self)?;
        let mut state = self.inner.state.lock().await;
        let index = state
            .find(drive_id)
            .ok_or_else(|| DriveError::NotFound(drive_id.to_owned()))?;
        if matches!(
            state.drives[index].state,
            DriveState::Reserved | DriveState::Attached
        ) {
            return Ok(());
        }
        let original = state.drives[index].clone();
        state.drives[index].state = DriveState::Failed;
        state.drives[index].status_message = Some(message);
        if let Err(error) = self.persist(&state).await {
            state.drives[index] = original;
            return Err(error);
        }
        operation.advance(self);
        Ok(())
    }
}

struct ProvisionFailure {
    error: DriveError,
    cleanup_ok: bool,
}

fn provision_blocking(
    engine: Arc<dyn DriveEngine>,
    record: StoredDrive,
    key: Option<Zeroizing<Vec<u8>>>,
    inflight: Option<InflightCreateGuard>,
    mark_stage: &dyn Fn(AllocationStage) -> Result<(), DriveError>,
) -> Result<(), ProvisionFailure> {
    // Keep the operation visible to DELETE/reconcile for the entire blocking
    // lifetime, even if the awaiting task is dropped by runtime shutdown.
    let _inflight = inflight;
    let thin_name = record.thin_name().map_err(|error| ProvisionFailure {
        error,
        cleanup_ok: true,
    })?;
    let mapper = record.mapper_name().map_err(|error| ProvisionFailure {
        error,
        cleanup_ok: true,
    })?;
    let thin_path = engine.thin_path(&thin_name);
    let mapper_path = engine.mapper_path(&mapper);
    let sectors = size_to_sectors(record.size_mb).map_err(|error| ProvisionFailure {
        error,
        cleanup_ok: true,
    })?;

    let mut thin_created = false;
    let mut volume_allocated = false;
    let outcome = {
        let mut steps = || -> Result<(), DriveError> {
            // Formatting is only ever performed after the engine has durably
            // allocated this logical thin volume for this catalog entry. A
            // pre-existing mapping is either foreign or a crash leftover.
            if !record.encrypted {
                return Err(DriveError::Backend(
                    "managed drive catalog contains an unencrypted record".to_owned(),
                ));
            }
            if engine.thin_exists(&thin_name)? {
                return Err(DriveError::Backend(
                    "refusing to format a pre-existing thin device".to_owned(),
                ));
            }
            if engine.mapper_exists(&mapper)? {
                return Err(DriveError::Backend(
                    "refusing to format under a pre-existing LUKS mapper".to_owned(),
                ));
            }
            // Persisted before the strict allocate call: a crash exactly
            // after `allocate_thin_volume` returns `Ok` but before the
            // `Allocated` marker below is resolved on restart via the
            // engine ledger high-water mark, not via this marker alone.
            // See `headerless_volume_is_ours` for the full justification.
            mark_stage(AllocationStage::Intent)?;
            engine.allocate_thin_volume(record.thin_id)?;
            volume_allocated = true;
            mark_stage(AllocationStage::Allocated)?;
            engine.create_thin(&thin_name, record.thin_id, sectors)?;
            thin_created = true;
            let key = key.as_ref().ok_or_else(|| {
                DriveError::Backend("encrypted drive has no key material".to_owned())
            })?;
            engine.format_luks(&thin_path, key.as_slice(), &record.id)?;
            mark_stage(AllocationStage::Formatted)?;
            verify_luks_identity(engine.as_ref(), &thin_path, &record.id)?;
            engine.open_luks(&thin_path, &mapper, key.as_slice(), false)?;
            let data_path = mapper_path.clone();
            engine.make_filesystem(&data_path, record.filesystem)?;
            engine.close_luks(&mapper)?;
            engine.remove_thin(&thin_name)?;
            Ok(())
        };
        steps()
    };
    // The per-drive key is no longer needed once LUKS has been formatted and
    // opened; zeroize it before cleanup/logging paths run.
    drop(key);

    match outcome {
        Ok(()) => Ok(()),
        Err(error) => {
            let mut cleanup_ok = true;
            let mut cleanup_errors = Vec::new();
            if thin_created {
                if let Err(cleanup) = engine.close_luks(&mapper) {
                    cleanup_ok = false;
                    cleanup_errors.push(format!("close LUKS mapper: {cleanup}"));
                }
                if let Err(cleanup) = engine.remove_thin(&thin_name) {
                    cleanup_ok = false;
                    cleanup_errors.push(format!("remove thin mapping: {cleanup}"));
                }
            }
            if volume_allocated {
                if let Err(cleanup) = engine.delete_thin_volume(record.thin_id) {
                    cleanup_ok = false;
                    cleanup_errors.push(format!("delete thin volume: {cleanup}"));
                }
            }
            let error = if cleanup_errors.is_empty() {
                error
            } else {
                DriveError::Backend(format!(
                    "{error}; provisioning cleanup failed: {}",
                    cleanup_errors.join("; ")
                ))
            };
            Err(ProvisionFailure { error, cleanup_ok })
        }
    }
}

fn open_blocking(
    engine: &dyn DriveEngine,
    record: &StoredDrive,
    key: Option<&Zeroizing<Vec<u8>>>,
    read_only: bool,
) -> Result<PathBuf, DriveError> {
    let thin_name = record.thin_name()?;
    let mapper = record.mapper_name()?;
    let thin_path = engine.thin_path(&thin_name);
    let mapper_path = engine.mapper_path(&mapper);
    if !record.encrypted {
        return Err(DriveError::Backend(
            "managed drive catalog contains an unencrypted record".to_owned(),
        ));
    }
    let key =
        key.ok_or_else(|| DriveError::Backend("encrypted drive has no key material".to_owned()))?;
    let mut created_mapping = false;
    if engine.mapper_exists(&mapper)? {
        // cryptsetup luksUUID must inspect the underlying LUKS device, not
        // the decrypted dm-crypt mapper.
        if !engine.thin_exists(&thin_name)? {
            return Err(DriveError::Backend(
                "drive thin mapping is missing while its LUKS mapper is open".to_owned(),
            ));
        }
        verify_luks_identity(engine, &thin_path, &record.id)?;
        engine.close_luks(&mapper)?;
    } else {
        if !engine.thin_exists(&thin_name)? {
            // Mapping an inactive volume reattaches it. If the numeric id is
            // foreign or its identity is missing, only this temporary named
            // mapping may be removed; the underlying thin volume is never
            // deleted without a verified drive identity.
            engine.create_thin(&thin_name, record.thin_id, size_to_sectors(record.size_mb)?)?;
            created_mapping = true;
        }
        if let Err(error) = verify_luks_identity(engine, &thin_path, &record.id) {
            if created_mapping {
                let _ = engine.remove_thin(&thin_name);
            }
            return Err(error);
        }
    }
    match engine.open_luks(&thin_path, &mapper, key.as_slice(), read_only) {
        Ok(()) => Ok(mapper_path),
        Err(error) => {
            let _ = engine.close_luks(&mapper);
            if created_mapping {
                let _ = engine.remove_thin(&thin_name);
            }
            Err(error)
        }
    }
}

fn release_blocking(engine: &dyn DriveEngine, record: &StoredDrive) -> Result<(), DriveError> {
    if !record.encrypted {
        return Err(DriveError::Backend(
            "managed drive catalog contains an unencrypted record".to_owned(),
        ));
    }
    let thin_name = record.thin_name()?;
    let mapper = record.mapper_name()?;
    if engine.mapper_exists(&mapper)? {
        if !engine.thin_exists(&thin_name)? {
            return Err(DriveError::Backend(
                "drive thin mapping is missing while its LUKS mapper is open".to_owned(),
            ));
        }
        verify_luks_identity(engine, &engine.thin_path(&thin_name), &record.id)?;
        engine.close_luks(&mapper)?;
    } else if engine.thin_exists(&thin_name)? {
        verify_luks_identity(engine, &engine.thin_path(&thin_name), &record.id)?;
    }
    engine.remove_thin(&thin_name)
}

fn verify_ready_blocking(engine: &dyn DriveEngine, record: &StoredDrive) -> Result<(), DriveError> {
    let thin_name = record.thin_name()?;
    if !record.encrypted {
        return Err(DriveError::Backend(
            "managed drive catalog contains an unencrypted record".to_owned(),
        ));
    }
    let mapper = record.mapper_name()?;
    if engine.mapper_exists(&mapper)? {
        if !engine.thin_exists(&thin_name)? {
            return Err(DriveError::Backend(
                "drive thin mapping is missing while its LUKS mapper is open".to_owned(),
            ));
        }
        verify_luks_identity(engine, &engine.thin_path(&thin_name), &record.id)?;
        engine.close_luks(&mapper)?;
    }
    let mut created_mapping = false;
    if !engine.thin_exists(&thin_name)? {
        // Mapping an inactive volume reattaches it. A deleted volume yields an
        // empty device, which the LUKS identity check rejects below.
        engine.create_thin(&thin_name, record.thin_id, size_to_sectors(record.size_mb)?)?;
        created_mapping = true;
    }
    let thin_path = engine.thin_path(&thin_name);
    match verify_luks_identity(engine, &thin_path, &record.id) {
        Ok(()) => {
            engine.remove_thin(&thin_name)?;
            Ok(())
        }
        Err(error) => {
            if created_mapping {
                let _ = engine.remove_thin(&thin_name);
            }
            Err(error)
        }
    }
}

fn deprovision_blocking(
    engine: &dyn DriveEngine,
    record: &StoredDrive,
    pool_binding: &str,
) -> Result<(), DriveError> {
    if !record.encrypted {
        return Err(DriveError::Backend(
            "managed drive catalog contains an unencrypted record".to_owned(),
        ));
    }
    let thin_name = record.thin_name()?;
    let mapper = record.mapper_name()?;
    let thin_path = engine.thin_path(&thin_name);
    if engine.mapper_exists(&mapper)? {
        // cryptsetup luksUUID must inspect the underlying LUKS device, not
        // the decrypted dm-crypt mapper.
        if !engine.thin_exists(&thin_name)? {
            return Err(DriveError::Backend(
                "drive thin mapping is missing while its LUKS mapper is open".to_owned(),
            ));
        }
        verify_luks_identity(engine, &thin_path, &record.id)?;
        engine.close_luks(&mapper)?;
    }
    let mut created_mapping = false;
    if !engine.thin_exists(&thin_name)? {
        // A crash can leave the catalog Deleting after the logical volume was
        // already removed. Treat that exact missing-volume case as an
        // idempotent success; mapping or foreign-volume errors remain fatal.
        if !engine.thin_volume_exists(record.thin_id)? {
            return Ok(());
        }
        // This is mapping-only: it must never allocate a new logical volume.
        engine.create_thin(&thin_name, record.thin_id, size_to_sectors(record.size_mb)?)?;
        created_mapping = true;
    }
    match engine.luks_uuid(&thin_path)? {
        Some(uuid) if uuid.eq_ignore_ascii_case(&record.id) => {}
        Some(_) => {
            if created_mapping {
                let _ = engine.remove_thin(&thin_name);
            }
            return Err(DriveError::Backend(
                "refusing to delete a thin volume with a different LUKS identity".to_owned(),
            ));
        }
        None => {
            if headerless_volume_is_ours(engine, record, pool_binding)? {
                // Falls through to the unconditional numeric delete below,
                // same as the proven-header case: a crash after allocation
                // but before LUKS formatting leaves exactly this state, and
                // the catalog row durably proves it is ours (see
                // `headerless_volume_is_ours`).
            } else {
                if created_mapping {
                    let _ = engine.remove_thin(&thin_name);
                }
                return Err(DriveError::Backend(
                    "refusing to delete a thin volume without its matching LUKS identity"
                        .to_owned(),
                ));
            }
        }
    }
    engine.remove_thin(&thin_name)?;
    engine.delete_thin_volume(record.thin_id)
}

/// Decide whether a blank (headerless) thin volume at `record.thin_id`
/// belongs to this catalog row.
///
/// A crash after `allocate_thin_volume` but before LUKS formatting leaves
/// a durably catalog-tracked but blank logical volume; the no-foreign-
/// delete invariant above must not strand that volume forever. This is the
/// one narrow exception to "a missing LUKS header always refuses deletion".
///
/// The rule, and why it is safe:
/// - A `None` marker means this row never reached `allocate_thin_volume`,
///   so any blank volume coinciding with its id is necessarily foreign;
///   `None` never authorizes a numeric delete.
/// - A `Formatted` marker means `format_luks` already returned `Ok`, so a
///   missing header now is a contradiction (corruption/external tampering),
///   not a crash-recovery window; it is handled by the unconditional
///   header check in the caller, not by this numeric fallback.
/// - For `Intent`/`Allocated`, the volume is ours exactly when the engine
///   ledger high-water mark already covers `thin_id`. `create_inner`
///   durably advances the ledger *before* provisioning ever calls
///   `allocate_thin_volume` (drive.rs: ledger write happens before
///   `provision()`), so every id our engine allocates is <= the ledger
///   mark by construction, while an id our engine never touched can never
///   appear below it. `allocate_thin_volume` is strict (dm-thin
///   `create_thin` fails closed with EEXIST against a pre-existing id), so
///   a foreign volume already occupying this id can only ever make our own
///   `allocate_thin_volume` call fail; it can never produce the durable
///   combination of "ledger covers this id" + "catalog row intended to
///   allocate it" + "a blank volume now exists at it" other than through a
///   crash strictly after our own `allocate_thin_volume` returned `Ok`.
///   That is exactly the narrow crash-after-Ok-before-marker window: even
///   if the `Allocated` marker itself never made it to disk, the ledger
///   check alone is sufficient proof once the catalog row shows `Intent`.
fn headerless_volume_is_ours(
    engine: &dyn DriveEngine,
    record: &StoredDrive,
    pool_binding: &str,
) -> Result<bool, DriveError> {
    if !matches!(
        record.allocation_stage,
        AllocationStage::Intent | AllocationStage::Allocated
    ) {
        return Ok(false);
    }
    match engine.read_ledger(pool_binding)? {
        Some(high_water) if record.thin_id <= high_water => Ok(true),
        _ => Ok(false),
    }
}

/// Persist `stage` for `drive_id` immediately, from a blocking thread.
///
/// Called synchronously from inside `provision_blocking`'s blocking thread
/// (via `tokio::sync::Mutex::blocking_lock`, which is the documented way to
/// use an async mutex from a `spawn_blocking` thread) so each stage
/// transition is fsynced before the next engine side effect, matching the
/// "persist before side effects" rule used everywhere else in this module.
fn persist_allocation_stage(
    inner: &DriveManagerInner,
    drive_id: &str,
    stage: AllocationStage,
) -> Result<(), DriveError> {
    let mut state = inner.state.blocking_lock();
    let index = state.find(drive_id).ok_or_else(|| {
        DriveError::Backend("drive record disappeared during provisioning".to_owned())
    })?;
    let original = state.drives[index].allocation_stage;
    state.drives[index].allocation_stage = stage;
    if let Err(error) = state::persist_blocking(&inner.catalog, &state) {
        state.drives[index].allocation_stage = original;
        return Err(error);
    }
    Ok(())
}

fn verify_luks_identity(
    engine: &dyn DriveEngine,
    device: &Path,
    drive_id: &str,
) -> Result<(), DriveError> {
    match engine.luks_uuid(device)? {
        Some(uuid) if uuid.eq_ignore_ascii_case(drive_id) => Ok(()),
        Some(_) => Err(DriveError::Backend(
            "refusing to operate on a thin volume with a different LUKS identity".to_owned(),
        )),
        None => Err(DriveError::Backend(
            "drive backing has no LUKS header; refusing to attach or delete it".to_owned(),
        )),
    }
}

fn backing_path(engine: &dyn DriveEngine, record: &StoredDrive) -> Result<PathBuf, DriveError> {
    if !record.encrypted {
        return Err(DriveError::Backend(
            "managed drive catalog contains an unencrypted record".to_owned(),
        ));
    }
    Ok(engine.mapper_path(&record.mapper_name()?))
}

fn lease_from(record: &StoredDrive, path: PathBuf) -> Result<DriveLease, DriveError> {
    let sandbox_id = record.sandbox_id.clone().ok_or_else(|| {
        DriveError::Backend(format!("drive {} has no reservation owner", record.id))
    })?;
    let lease_id = record.lease_id.clone().ok_or_else(|| {
        DriveError::Backend(format!("drive {} has no reservation lease", record.id))
    })?;
    Ok(DriveLease {
        drive_id: DriveId::parse(&record.id)?,
        sandbox_id,
        lease_id,
        backing_path: path,
        read_only: record.read_only,
        encrypted: record.encrypted,
        filesystem: record.filesystem,
        size_mb: record.size_mb,
    })
}

fn clear_owner(record: &mut StoredDrive) {
    record.state = DriveState::Ready;
    record.sandbox_id = None;
    record.read_only = false;
    record.lease_id = None;
    record.status_message = None;
}

fn size_to_sectors(size_mb: u64) -> Result<u64, DriveError> {
    size_mb
        .checked_mul(2048)
        .filter(|sectors| *sectors > 0)
        .ok_or_else(|| DriveError::Backend("drive size overflows device sectors".to_owned()))
}

fn validate_owner(sandbox_id: &str) -> Result<(), DriveError> {
    if sandbox_id.is_empty() || sandbox_id.len() > MAX_OWNER_LEN {
        return Err(DriveError::Invalid(
            "sandbox id must be non-empty and at most 128 characters".to_owned(),
        ));
    }
    if !sandbox_id
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err(DriveError::Invalid(
            "sandbox id contains unsupported characters".to_owned(),
        ));
    }
    Ok(())
}

fn admit_existing(usage: &PoolUsage, limits: &DriveLimits) -> Result<(), DriveError> {
    if usage.needs_check {
        return Err(DriveError::Conflict(
            "thin pool metadata requires a check before drives can be attached".to_owned(),
        ));
    }
    if usage.data_total_blocks == 0 || usage.metadata_total_blocks == 0 {
        return Err(DriveError::Backend(
            "thin pool reports no usable data or metadata blocks".to_owned(),
        ));
    }
    let data_limit = (usage.data_total_blocks as u128)
        .saturating_mul(limits.data_usage_limit_percent as u128)
        / 100;
    if usage.data_used_blocks as u128 > data_limit {
        return Err(DriveError::Conflict(format!(
            "thin pool data usage exceeds the {}% attachment limit",
            limits.data_usage_limit_percent
        )));
    }
    let metadata_limit = (usage.metadata_total_blocks as u128)
        .saturating_mul(limits.metadata_usage_limit_percent as u128)
        / 100;
    if usage.metadata_used_blocks as u128 + limits.metadata_reserve_blocks as u128 > metadata_limit
    {
        return Err(DriveError::Conflict(format!(
            "thin pool metadata usage exceeds the {}% attachment limit",
            limits.metadata_usage_limit_percent
        )));
    }
    Ok(())
}

fn admit_create(
    usage: &PoolUsage,
    size_mb: u64,
    encrypted: bool,
    limits: &DriveLimits,
) -> Result<(), DriveError> {
    if usage.needs_check {
        return Err(DriveError::Conflict(
            "thin pool metadata requires a check before new drives can be created".to_owned(),
        ));
    }
    if usage.data_total_blocks == 0 || usage.metadata_total_blocks == 0 {
        return Err(DriveError::Backend(
            "thin pool reports no usable data or metadata blocks".to_owned(),
        ));
    }
    if usage.data_block_size_bytes == 0 {
        return Err(DriveError::Backend(
            "thin pool reports a zero data block size".to_owned(),
        ));
    }

    let overhead = if encrypted { LUKS_OVERHEAD_BYTES } else { 0 };
    let requested_bytes = size_mb
        .checked_mul(MIB)
        .and_then(|bytes| bytes.checked_add(overhead))
        .ok_or_else(|| DriveError::Backend("drive size overflows bytes".to_owned()))?;
    let requested_blocks = requested_bytes.div_ceil(usage.data_block_size_bytes).max(1);

    let data_limit = (usage.data_total_blocks as u128)
        .saturating_mul(limits.data_usage_limit_percent as u128)
        / 100;
    let projected_data = usage.data_used_blocks as u128 + requested_blocks as u128;
    if projected_data > data_limit {
        return Err(DriveError::Conflict(format!(
            "thin pool data capacity would exceed the {}% limit (projected {projected_data} of {data_limit} available blocks)",
            limits.data_usage_limit_percent
        )));
    }

    let metadata_limit = (usage.metadata_total_blocks as u128)
        .saturating_mul(limits.metadata_usage_limit_percent as u128)
        / 100;
    let projected_metadata =
        usage.metadata_used_blocks as u128 + limits.metadata_reserve_blocks as u128;
    if projected_metadata > metadata_limit {
        return Err(DriveError::Conflict(format!(
            "thin pool metadata would exceed the {}% limit (projected {projected_metadata} of {metadata_limit} blocks)",
            limits.metadata_usage_limit_percent
        )));
    }
    Ok(())
}

fn master_key_path(root: &Path) -> PathBuf {
    root.join("secrets").join("master.key")
}

fn load_master_key(root: &Path, records_exist: bool) -> Result<Zeroizing<Vec<u8>>, DriveError> {
    let path = master_key_path(root);
    match read_master_key(&path)? {
        Some(encoded) => crypto::parse_master_key(encoded.as_str()).map_err(|error| {
            DriveError::Backend(format!("invalid managed drive master key: {error}"))
        }),
        None => {
            if records_exist {
                return Err(DriveError::Backend(
                    "managed drive master key is missing while drive records exist; refusing to regenerate it".to_owned(),
                ));
            }
            let generated = crypto::generate_master_key()?;
            let encoded = Zeroizing::new(crypto::encode_master_key(generated.as_slice())?);
            match managed_secret::create(&path, encoded.as_bytes()) {
                Ok(CreateOutcome::Created) => Ok(generated),
                Ok(CreateOutcome::Existing(_)) => {
                    // Another process won the creation race. The persisted key
                    // is authoritative; never keep the generated one.
                    match read_master_key(&path)? {
                        Some(encoded) => crypto::parse_master_key(encoded.as_str()),
                        None => Err(DriveError::Backend(
                            "managed drive master key disappeared during initialization".to_owned(),
                        )),
                    }
                }
                Err(error) => Err(DriveError::Backend(format!(
                    "create managed drive master key: {error:#}"
                ))),
            }
        }
    }
}

/// Read the master key with no-follow semantics plus an opened-file identity
/// check, mode 0600, engine-uid ownership, and a single hard link.
fn read_master_key(path: &Path) -> Result<Option<Zeroizing<String>>, DriveError> {
    use std::io::Read;

    let parent = path
        .parent()
        .ok_or_else(|| DriveError::Backend("master key path has no parent".to_owned()))?;
    let parent_metadata = match std::fs::symlink_metadata(parent) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(DriveError::Backend(format!(
                "inspect managed drive master key directory: {error}"
            )));
        }
    };
    if parent_metadata.file_type().is_symlink() || !parent_metadata.is_dir() {
        return Err(DriveError::Backend(
            "managed drive master key directory must be a real directory".to_owned(),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let expected_uid = nix::unistd::Uid::effective().as_raw();
        if parent_metadata.uid() != expected_uid {
            return Err(DriveError::Backend(format!(
                "managed drive master key directory must be owned by uid {expected_uid}"
            )));
        }
        let mode = parent_metadata.permissions().mode() & 0o7777;
        if mode != 0o700 {
            return Err(DriveError::Backend(format!(
                "managed drive master key directory must have permissions 0700, found {mode:04o}"
            )));
        }
    }

    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(DriveError::Backend(format!(
                "inspect managed drive master key: {error}"
            )));
        }
    };
    state::validate_regular_file(&metadata, path)?;

    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options
        .open(path)
        .map_err(|error| DriveError::Backend(format!("open managed drive master key: {error}")))?;
    let opened = file
        .metadata()
        .map_err(|error| DriveError::Backend(format!("inspect opened master key: {error}")))?;
    state::validate_regular_file(&opened, path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        if metadata.dev() != opened.dev() || metadata.ino() != opened.ino() {
            return Err(DriveError::Backend(
                "managed drive master key changed identity while being opened".to_owned(),
            ));
        }
    }
    let mut contents = Zeroizing::new(String::new());
    let mut reader = std::io::BufReader::new(file).take(257);
    reader
        .read_to_string(&mut contents)
        .map_err(|error| DriveError::Backend(format!("read managed drive master key: {error}")))?;
    if contents.len() > 256 {
        return Err(DriveError::Backend(
            "managed drive master key is unexpectedly large".to_owned(),
        ));
    }
    Ok(Some(contents))
}

/// Marks an outer `create` future as cancelled. The detached create task checks
/// this before its first persisted side effect and otherwise finishes the
/// operation so devices can never outlive their catalog row.
struct CreateCancellationGuard {
    flag: Arc<std::sync::atomic::AtomicBool>,
    armed: bool,
}

impl CreateCancellationGuard {
    fn new(flag: Arc<std::sync::atomic::AtomicBool>) -> Self {
        Self { flag, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for CreateCancellationGuard {
    fn drop(&mut self) {
        if self.armed {
            self.flag.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }
}

/// Best-effort rollback when `reserve` is cancelled between persisting the
/// reservation and returning it. It only clears the exact lease it created.
struct ReservationCleanupGuard {
    manager: DriveManager,
    drive_id: String,
    sandbox_id: String,
    lease_id: String,
    armed: bool,
}

impl ReservationCleanupGuard {
    fn new(manager: DriveManager, drive_id: String, sandbox_id: String, lease_id: String) -> Self {
        Self {
            manager,
            drive_id,
            sandbox_id,
            lease_id,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for ReservationCleanupGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let Ok(handle) = Handle::try_current() else {
            return;
        };
        let manager = self.manager.clone();
        let drive_id = self.drive_id.clone();
        let sandbox_id = self.sandbox_id.clone();
        let lease_id = self.lease_id.clone();
        handle.spawn(async move {
            if let Err(error) = manager
                .rollback_by_lease(&drive_id, &sandbox_id, &lease_id)
                .await
            {
                warn!(drive_id = %drive_id, error = %error.detail(), "failed to roll back cancelled drive reservation");
            }
        });
    }
}
