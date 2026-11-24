use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::fs;
use tokio::sync::OnceCell;
use tracing::{debug, info, warn};
use uuid::Uuid;

use super::{
    CreatePhase, CreateRecord, CreateReservation, PersistenceResult, SandboxPersistenceError,
    SandboxPersister,
};
use crate::local_store::{LocalKvStore, LocalStoreDurability};
use crate::orchestrator::{store::SandboxMetadata, SandboxState};
use crate::sandbox::{PausedSandboxState, SandboxBackendFactory};
use crate::types::SandboxId;
use crate::virtualization::VirtualizationMode;

const RECORD_VERSION: u32 = 1;
const RECORD_DB_DIR: &str = "records.db";
/// Key prefix for create-operation journal entries. Sandbox records are keyed
/// by the bare sandbox ID, so this prefix keeps the two namespaces disjoint.
const CREATE_OP_KEY_PREFIX: &str = "op:";
const CREATE_RECORD_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum PersistedPausedLifecycle {
    Paused,
    Resuming,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedPausedRecord {
    version: u32,
    lifecycle: PersistedPausedLifecycle,
    metadata: SandboxMetadata,
    artifact_root: PathBuf,
    state: Value,
}

impl PersistedPausedRecord {
    fn into_metadata<F>(mut self, factory: &F) -> PersistenceResult<SandboxMetadata>
    where
        F: SandboxBackendFactory,
    {
        ensure_supported_version(self.version)?;

        let paused_state = factory
            .decode_paused_state(self.artifact_root, self.state)
            .map_err(|source| SandboxPersistenceError::InvalidRecord {
                reason: "failed to decode paused sandbox state".to_string(),
                source: Some(source),
            })?;
        self.metadata.state = SandboxState::Paused;
        self.metadata.paused_state = Some(paused_state);

        Ok(self.metadata)
    }

    fn into_metadata_without_runtime_state(mut self) -> SandboxMetadata {
        self.metadata.state = SandboxState::Paused;
        self.metadata.paused_state = None;
        self.metadata
    }
}

fn decode_record(bytes: &[u8]) -> PersistenceResult<PersistedPausedRecord> {
    let record: PersistedPausedRecord =
        serde_json::from_slice(bytes).map_err(|source| SandboxPersistenceError::InvalidRecord {
            reason: "failed to deserialize record".to_string(),
            source: Some(source.into()),
        })?;
    ensure_supported_version(record.version)?;
    Ok(record)
}

fn ensure_supported_version(version: u32) -> PersistenceResult<()> {
    if version == RECORD_VERSION {
        Ok(())
    } else {
        Err(SandboxPersistenceError::InvalidRecord {
            reason: format!("unsupported record version {version}"),
            source: None,
        })
    }
}

pub struct FileBackedSandboxPersister {
    root: PathBuf,
    virtualization_mode: VirtualizationMode,
    durability: LocalStoreDurability,
    db: OnceCell<LocalKvStore>,
    /// Serializes create journal decisions so two callers cannot both observe
    /// "no record" for the same key.
    create_lock: tokio::sync::Mutex<()>,
    /// Serializes writes to paused sandbox records. Several of them are
    /// read-modify-write (a metadata merge, the resuming marks), so an
    /// unserialized write could restore a stale lifecycle or resurrect a record
    /// that a concurrent delete had just removed.
    record_writes: tokio::sync::Mutex<()>,
}

impl FileBackedSandboxPersister {
    pub fn new(root: PathBuf, virtualization_mode: VirtualizationMode) -> Self {
        Self {
            root,
            virtualization_mode,
            // Lifecycle records tolerate weaker durability than a power loss:
            // a lost delete or resuming marker leaves a stale record that
            // `load_all` validates and discards, and sandbox metadata is
            // rebuilt from runtime state. The one write that must outlive the
            // machine — a paused sandbox's record — is fsynced explicitly in
            // `persist_paused`. `Sync` here cost an fsync on every kill:
            // measured at ~2.7k deletes/s versus ~36k creates/s on the same
            // node (docs/src/internals/load-testing.md §8).
            durability: LocalStoreDurability::Wal,
            db: OnceCell::new(),
            create_lock: tokio::sync::Mutex::new(()),
            record_writes: tokio::sync::Mutex::new(()),
        }
    }

    #[cfg(test)]
    pub(crate) fn new_for_test(root: PathBuf) -> Self {
        Self::new(root, VirtualizationMode::Kvm)
    }

    pub fn with_durability(mut self, durability: LocalStoreDurability) -> Self {
        self.durability = durability;
        self
    }

    fn records_db_path(&self) -> PathBuf {
        self.root.join(RECORD_DB_DIR)
    }

    fn artifacts_root(&self) -> PathBuf {
        self.root.join("artifacts")
    }

    fn sandbox_artifact_root(&self, sandbox_id: &SandboxId) -> PathBuf {
        self.artifacts_root().join(sandbox_id.to_string())
    }

    async fn db(&self) -> PersistenceResult<LocalKvStore> {
        self.db
            .get_or_try_init(|| async {
                LocalKvStore::open(self.records_db_path(), self.durability)
                    .await
                    .map_err(|source| SandboxPersistenceError::store("open RocksDB", source))
            })
            .await
            .cloned()
    }

    async fn get_record(&self, sandbox_id: &SandboxId) -> PersistenceResult<PersistedPausedRecord> {
        self.get_record_optional(sandbox_id).await?.ok_or_else(|| {
            SandboxPersistenceError::InvalidRecord {
                reason: format!("paused sandbox record {sandbox_id} not found"),
                source: None,
            }
        })
    }

    async fn get_record_optional(
        &self,
        sandbox_id: &SandboxId,
    ) -> PersistenceResult<Option<PersistedPausedRecord>> {
        let bytes = self
            .db()
            .await?
            .get(sandbox_id.to_string())
            .await
            .map_err(|source| {
                SandboxPersistenceError::store("read paused sandbox record", source)
            })?;
        bytes.map(|bytes| decode_record(&bytes)).transpose()
    }

    async fn put_record(&self, record: &PersistedPausedRecord) -> PersistenceResult<()> {
        let bytes = serde_json::to_vec(record).map_err(|source| {
            SandboxPersistenceError::InvalidRecord {
                reason: "failed to serialize record".to_string(),
                source: Some(source.into()),
            }
        })?;

        self.db()
            .await?
            .put(record.metadata.id.to_string(), bytes)
            .await
            .map_err(|source| {
                SandboxPersistenceError::store("persist paused sandbox record", source)
            })
    }

    async fn remove_record(&self, sandbox_id: &SandboxId) -> PersistenceResult<()> {
        self.db()
            .await?
            .delete(sandbox_id.to_string())
            .await
            .map_err(|source| {
                SandboxPersistenceError::store("remove paused sandbox record", source)
            })
    }

    fn create_op_key(key: &str) -> String {
        format!("{CREATE_OP_KEY_PREFIX}{key}")
    }

    async fn get_create_record(&self, key: &str) -> PersistenceResult<Option<CreateRecord>> {
        let Some(bytes) = self
            .db()
            .await?
            .get(Self::create_op_key(key))
            .await
            .map_err(|source| SandboxPersistenceError::store("read create record", source))?
        else {
            return Ok(None);
        };
        let record: CreateRecord = serde_json::from_slice(&bytes).map_err(|source| {
            SandboxPersistenceError::InvalidRecord {
                reason: "failed to deserialize create record".to_string(),
                source: Some(source.into()),
            }
        })?;
        if record.version != CREATE_RECORD_VERSION {
            return Err(SandboxPersistenceError::InvalidRecord {
                reason: format!(
                    "unsupported create record version {} for key {key}",
                    record.version
                ),
                source: None,
            });
        }
        Ok(Some(record))
    }

    async fn create_record_or_error(&self, key: &str) -> PersistenceResult<CreateRecord> {
        self.get_create_record(key)
            .await?
            .ok_or_else(|| SandboxPersistenceError::InvalidRecord {
                reason: format!("create record {key} not found"),
                source: None,
            })
    }

    /// Writes through the store's configured durability. The file-backed
    /// persister is WAL-only, so the journal entry survives a process crash
    /// before a caller can start VM work, but a power loss can drop it.
    async fn put_create_record(&self, record: &CreateRecord) -> PersistenceResult<()> {
        let bytes = serde_json::to_vec(record).map_err(|source| {
            SandboxPersistenceError::InvalidRecord {
                reason: "failed to serialize create record".to_string(),
                source: Some(source.into()),
            }
        })?;
        self.db()
            .await?
            .put(Self::create_op_key(&record.key), bytes)
            .await
            .map_err(|source| SandboxPersistenceError::store("persist create record", source))
    }

    async fn remove_artifact_root(path: &Path) -> PersistenceResult<()> {
        match fs::remove_dir_all(path).await {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(source) => Err(SandboxPersistenceError::io(
                "remove paused sandbox artifacts",
                path,
                source,
            )),
        }
    }

    async fn cleanup_invalid_record(&self, sandbox_id: &SandboxId) -> PersistenceResult<()> {
        debug!(sandbox_id = %sandbox_id, "cleaning up invalid paused sandbox record");
        self.remove_record(sandbox_id).await?;
        Self::remove_artifact_root(&self.sandbox_artifact_root(sandbox_id)).await?;
        Ok(())
    }

    async fn cleanup_orphan_artifacts(
        &self,
        retained_sandbox_ids: &HashSet<SandboxId>,
    ) -> PersistenceResult<()> {
        let artifacts_root = self.artifacts_root();
        let mut entries = match fs::read_dir(&artifacts_root).await {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(source) => {
                return Err(SandboxPersistenceError::io(
                    "read paused sandbox artifacts",
                    &artifacts_root,
                    source,
                ));
            }
        };

        while let Some(entry) = entries.next_entry().await.map_err(|source| {
            SandboxPersistenceError::io("scan paused sandbox artifacts", &artifacts_root, source)
        })? {
            let file_type = entry.file_type().await.map_err(|source| {
                SandboxPersistenceError::io(
                    "inspect paused sandbox artifacts",
                    entry.path(),
                    source,
                )
            })?;
            if !file_type.is_dir() {
                continue;
            }

            let Some(sandbox_id) = entry
                .file_name()
                .to_str()
                .and_then(|name| SandboxId::parse_str(name).ok())
            else {
                continue;
            };

            if !retained_sandbox_ids.contains(&sandbox_id) {
                info!(
                    sandbox_id = %sandbox_id,
                    artifacts = %entry.path().display(),
                    "removing orphaned paused sandbox artifacts"
                );
                Self::remove_artifact_root(&entry.path()).await?;
            }
        }

        Ok(())
    }
}

#[async_trait]
impl SandboxPersister for FileBackedSandboxPersister {
    async fn load_all<F>(&self, factory: &F) -> PersistenceResult<Vec<SandboxMetadata>>
    where
        F: SandboxBackendFactory,
    {
        info!(store = %self.root.display(), "loading paused sandbox records");
        let records = self.db().await?.entries().await.map_err(|source| {
            SandboxPersistenceError::store("scan paused sandbox records", source)
        })?;
        let mut sandboxes = Vec::new();
        let mut retained_artifacts = HashSet::new();

        for (key, bytes) in records {
            if key.starts_with(CREATE_OP_KEY_PREFIX.as_bytes()) {
                continue;
            }
            let sandbox_id_from_key = std::str::from_utf8(&key)
                .ok()
                .and_then(|value| SandboxId::parse_str(value).ok());
            let record = match decode_record(&bytes) {
                Ok(record) => record,
                Err(err) => {
                    warn!(record_key = %String::from_utf8_lossy(&key), error = %err, "discarding invalid paused sandbox record");
                    if let Some(sandbox_id) = sandbox_id_from_key {
                        let _ = self.remove_record(&sandbox_id).await;
                    }
                    continue;
                }
            };
            let sandbox_id = record.metadata.id;

            if record.lifecycle == PersistedPausedLifecycle::Resuming {
                warn!(sandbox_id = %sandbox_id, "discarding paused sandbox record left in resuming state");
                self.cleanup_invalid_record(&sandbox_id).await?;
                continue;
            }

            if record.metadata.virtualization_mode != self.virtualization_mode {
                warn!(
                    sandbox_id = %sandbox_id,
                    record_mode = %record.metadata.virtualization_mode,
                    node_mode = %self.virtualization_mode,
                    "loading paused sandbox metadata without resumable runtime state because its virtualization mode is incompatible"
                );
                retained_artifacts.insert(sandbox_id);
                sandboxes.push(record.into_metadata_without_runtime_state());
                continue;
            }

            match record.into_metadata(factory) {
                Ok(metadata) => {
                    retained_artifacts.insert(sandbox_id);
                    sandboxes.push(metadata);
                }
                Err(err) => {
                    warn!(sandbox_id = %sandbox_id, error = %err, "discarding unusable paused sandbox record");
                    self.cleanup_invalid_record(&sandbox_id).await?;
                }
            }
        }

        self.cleanup_orphan_artifacts(&retained_artifacts).await?;

        info!(
            loaded = sandboxes.len(),
            retained = retained_artifacts.len(),
            "loaded paused sandbox records"
        );

        Ok(sandboxes)
    }

    async fn allocate_artifact_root(
        &self,
        sandbox_id: &SandboxId,
    ) -> PersistenceResult<Option<PathBuf>> {
        let artifact_root = self
            .sandbox_artifact_root(sandbox_id)
            .join(Uuid::now_v7().to_string());
        fs::create_dir_all(&artifact_root).await.map_err(|source| {
            SandboxPersistenceError::io(
                "allocate paused sandbox artifact root",
                &artifact_root,
                source,
            )
        })?;
        Ok(Some(artifact_root))
    }

    async fn persist_paused(
        &self,
        metadata: &SandboxMetadata,
        artifact_root: Option<&Path>,
        paused_state: &dyn PausedSandboxState,
    ) -> PersistenceResult<()> {
        let artifact_root = artifact_root.ok_or_else(|| SandboxPersistenceError::RuntimeState {
            reason: "file-backed persister requires an allocated artifact root",
        })?;
        debug!(
            sandbox_id = %metadata.id,
            artifact_root = %artifact_root.display(),
            "persisting paused sandbox"
        );
        let state = match paused_state.encode() {
            Ok(state) => state,
            Err(source) => {
                let _ = Self::remove_artifact_root(artifact_root).await;
                return Err(SandboxPersistenceError::InvalidRecord {
                    reason: "failed to encode paused sandbox state".to_string(),
                    source: Some(source),
                });
            }
        };
        let record = PersistedPausedRecord {
            version: RECORD_VERSION,
            lifecycle: PersistedPausedLifecycle::Paused,
            metadata: metadata.clone(),
            artifact_root: artifact_root.to_path_buf(),
            state,
        };
        let result: PersistenceResult<()> = async {
            {
                let _writes = self.record_writes.lock().await;
                self.put_record(&record).await?;
            }
            // A paused sandbox is durable state: fsync the record before
            // acknowledging, even though routine writes are WAL-only. The fsync
            // runs outside `record_writes` so it does not stall lifecycle writes.
            self.db()
                .await?
                .flush_wal()
                .await
                .map_err(|source| SandboxPersistenceError::store("flush paused record", source))
        }
        .await;
        if result.is_err() {
            let _ = Self::remove_artifact_root(artifact_root).await;
        }
        result
    }

    async fn update_metadata(&self, metadata: &SandboxMetadata) -> PersistenceResult<()> {
        let _writes = self.record_writes.lock().await;
        let Some(mut record) = self.get_record_optional(&metadata.id).await? else {
            // A running sandbox has no record: it is never restored after a
            // restart, so its metadata has nothing durable to update.
            debug!(
                sandbox_id = %metadata.id,
                "no persisted record to update for this sandbox"
            );
            return Ok(());
        };
        record.metadata = metadata.clone();
        self.put_record(&record).await
    }

    async fn mark_resuming(
        &self,
        sandbox_id: &SandboxId,
        user_metadata: Option<&HashMap<String, String>>,
    ) -> PersistenceResult<()> {
        debug!(sandbox_id = %sandbox_id, "marking paused sandbox as resuming");
        let _writes = self.record_writes.lock().await;
        let mut record = self.get_record(sandbox_id).await?;
        record.lifecycle = PersistedPausedLifecycle::Resuming;
        if let Some(user_metadata) = user_metadata {
            // The label replacement rides the resuming mark's own write, so a
            // resume with attribution labels costs one record update.
            record.metadata.user_metadata = Some(user_metadata.clone());
        }
        self.put_record(&record).await
    }

    async fn rollback_resuming(&self, sandbox_id: &SandboxId) -> PersistenceResult<()> {
        debug!(sandbox_id = %sandbox_id, "rolling back paused sandbox to paused");
        let _writes = self.record_writes.lock().await;
        let mut record = self.get_record(sandbox_id).await?;
        record.lifecycle = PersistedPausedLifecycle::Paused;
        self.put_record(&record).await
    }

    async fn delete_record(&self, sandbox_id: &SandboxId) -> PersistenceResult<()> {
        debug!(sandbox_id = %sandbox_id, "deleting paused sandbox record");
        let _writes = self.record_writes.lock().await;
        self.remove_record(sandbox_id).await
    }

    async fn delete_record_and_artifacts(&self, sandbox_id: &SandboxId) -> PersistenceResult<()> {
        debug!(sandbox_id = %sandbox_id, "deleting paused sandbox record and artifacts");
        {
            let _writes = self.record_writes.lock().await;
            self.remove_record(sandbox_id).await?;
        }
        Self::remove_artifact_root(&self.sandbox_artifact_root(sandbox_id)).await?;
        Ok(())
    }

    async fn reserve_create(
        &self,
        key: &str,
        fingerprint: &str,
    ) -> PersistenceResult<CreateReservation> {
        let _guard = self.create_lock.lock().await;
        let Some(record) = self.get_create_record(key).await? else {
            let record = CreateRecord {
                version: CREATE_RECORD_VERSION,
                key: key.to_string(),
                fingerprint: fingerprint.to_string(),
                sandbox_id: SandboxId::new(),
                phase: CreatePhase::Reserved,
            };
            // Durable before the caller may launch anything.
            self.put_create_record(&record).await?;
            debug!(key, sandbox_id = %record.sandbox_id, "reserved create key");
            return Ok(CreateReservation::Reserved {
                sandbox_id: record.sandbox_id,
            });
        };

        if record.fingerprint != fingerprint {
            return Ok(CreateReservation::Conflict {
                sandbox_id: record.sandbox_id,
                reason: format!(
                    "create key {key} is journaled for sandbox {} with a different request",
                    record.sandbox_id
                ),
            });
        }

        Ok(match record.phase {
            CreatePhase::Reserved => CreateReservation::Reserved {
                sandbox_id: record.sandbox_id,
            },
            CreatePhase::Launching => CreateReservation::Launching {
                sandbox_id: record.sandbox_id,
            },
            CreatePhase::Ready => CreateReservation::Ready {
                sandbox_id: record.sandbox_id,
            },
            CreatePhase::Failed { message } => CreateReservation::Failed {
                sandbox_id: record.sandbox_id,
                message,
            },
        })
    }

    async fn mark_create_launching(&self, key: &str) -> PersistenceResult<()> {
        let _guard = self.create_lock.lock().await;
        let mut record = self.create_record_or_error(key).await?;
        if !matches!(
            &record.phase,
            CreatePhase::Reserved | CreatePhase::Launching
        ) {
            return Err(SandboxPersistenceError::InvalidRecord {
                reason: format!("create key {key} is already {}", record.phase),
                source: None,
            });
        }
        record.phase = CreatePhase::Launching;
        self.put_create_record(&record).await
    }

    async fn finish_create(&self, key: &str, phase: CreatePhase) -> PersistenceResult<()> {
        let _guard = self.create_lock.lock().await;
        let mut record = self.create_record_or_error(key).await?;
        record.phase = phase;
        self.put_create_record(&record).await
    }

    async fn reconcile_creates_at_startup(
        &self,
        restored: &[SandboxId],
    ) -> PersistenceResult<usize> {
        let _guard = self.create_lock.lock().await;
        let restored: HashSet<SandboxId> = restored.iter().copied().collect();
        let db = self.db().await?;
        let entries = db
            .entries()
            .await
            .map_err(|source| SandboxPersistenceError::store("scan create records", source))?;
        let mut removed = 0;
        for (key, bytes) in entries {
            if !key.starts_with(CREATE_OP_KEY_PREFIX.as_bytes()) {
                continue;
            }
            let record = match serde_json::from_slice::<CreateRecord>(&bytes) {
                Ok(record) if record.version == CREATE_RECORD_VERSION => record,
                _ => {
                    // Kept untouched: this build cannot tell what it means.
                    warn!(
                        record_key = %String::from_utf8_lossy(&key),
                        "keeping unreadable create record"
                    );
                    continue;
                }
            };
            let replayable = match &record.phase {
                CreatePhase::Reserved | CreatePhase::Launching => false,
                CreatePhase::Ready => restored.contains(&record.sandbox_id),
                CreatePhase::Failed { .. } => true,
            };
            if replayable {
                continue;
            }
            info!(
                key = %record.key,
                sandbox_id = %record.sandbox_id,
                phase = %record.phase,
                "removing create journal entry that cannot survive a restart"
            );
            db.delete(key)
                .await
                .map_err(|source| SandboxPersistenceError::store("remove create record", source))?;
            removed += 1;
        }
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sandbox::{
        mock::{MockBackendFactory, MockSnapshot},
        FreshSandboxBuildSpec, PausedSandboxState, RuntimeArtifactSet, SandboxBackend,
        SandboxLaunchConfig,
    };
    use crate::snapshot::RunnableSnapshot;
    use anyhow::Result;
    use std::sync::Arc;
    use std::time::Duration;
    use tempfile::TempDir;

    #[derive(Debug)]
    struct FailingEncodeState;

    impl PausedSandboxState for FailingEncodeState {
        fn encode(&self) -> Result<Value> {
            anyhow::bail!("forced encode failure")
        }

        fn runtime_artifacts(&self) -> RuntimeArtifactSet {
            RuntimeArtifactSet::empty()
        }
    }

    #[derive(Default)]
    struct RejectingFactory;

    impl SandboxBackendFactory for RejectingFactory {
        fn build(
            &self,
            _build_spec: FreshSandboxBuildSpec,
            _launch_config: SandboxLaunchConfig,
        ) -> Result<Box<dyn SandboxBackend>> {
            unreachable!("persister tests only decode state")
        }

        fn build_from_snapshot(
            &self,
            _snapshot: &RunnableSnapshot,
            _launch_config: SandboxLaunchConfig,
        ) -> Result<Box<dyn SandboxBackend>> {
            unreachable!("persister tests only decode state")
        }

        fn build_from_paused_state(
            &self,
            _sandbox_id: SandboxId,
            _state: &dyn PausedSandboxState,
            _launch_config: SandboxLaunchConfig,
        ) -> Result<Box<dyn SandboxBackend>> {
            unreachable!("persister tests only decode state")
        }

        fn decode_paused_state(
            &self,
            _artifact_root: PathBuf,
            _state: Value,
        ) -> Result<Arc<dyn PausedSandboxState>> {
            anyhow::bail!("forced decode failure")
        }
    }

    fn paused_state(root: &Path) -> Arc<dyn PausedSandboxState> {
        std::fs::create_dir_all(root).expect("create test artifact root");
        Arc::new(MockSnapshot::default())
    }

    fn test_persister(root: &Path) -> FileBackedSandboxPersister {
        FileBackedSandboxPersister::new_for_test(root.to_path_buf())
            .with_durability(LocalStoreDurability::Memory)
    }

    async fn persist_test_record(
        persister: &FileBackedSandboxPersister,
        snapshot_root: &Path,
    ) -> anyhow::Result<(SandboxId, Arc<dyn PausedSandboxState>)> {
        let paused_state = paused_state(snapshot_root);
        let metadata = SandboxMetadata {
            id: SandboxId::new(),
            virtualization_mode: persister.virtualization_mode,
            paused_state: Some(Arc::clone(&paused_state)),
            ..Default::default()
        };
        let sandbox_id = metadata.id;
        persister
            .persist_paused(&metadata, Some(snapshot_root), paused_state.as_ref())
            .await?;
        Ok((sandbox_id, paused_state))
    }

    async fn has_record(
        persister: &FileBackedSandboxPersister,
        sandbox_id: &SandboxId,
    ) -> anyhow::Result<bool> {
        Ok(persister
            .db()
            .await?
            .get(sandbox_id.to_string())
            .await?
            .is_some())
    }

    #[tokio::test]
    async fn file_persister_round_trips_paused_record() -> anyhow::Result<()> {
        let temp = TempDir::new()?;
        let persister = test_persister(temp.path());
        let snapshot_root = temp.path().join("artifacts");
        let paused_state = paused_state(&snapshot_root);
        let metadata = SandboxMetadata {
            timeout: Some(Duration::from_secs(5)),
            paused_state: Some(Arc::clone(&paused_state)),
            ..Default::default()
        };

        persister
            .persist_paused(&metadata, Some(&snapshot_root), paused_state.as_ref())
            .await?;
        let loaded = persister.load_all(&MockBackendFactory::new()).await?;

        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, metadata.id);
        assert!(loaded[0]
            .paused_state
            .as_ref()
            .expect("paused state should be restored")
            .downcast_ref::<MockSnapshot>()
            .is_some());
        Ok(())
    }

    #[tokio::test]
    async fn paused_record_survives_reopen_with_default_durability() -> anyhow::Result<()> {
        let temp = TempDir::new()?;
        let persister = FileBackedSandboxPersister::new_for_test(temp.path().to_path_buf());
        let snapshot_root = temp.path().join("artifacts");
        let (sandbox_id, _paused_state) = persist_test_record(&persister, &snapshot_root).await?;
        assert!(snapshot_root.exists());
        drop(persister);

        let reopened = FileBackedSandboxPersister::new_for_test(temp.path().to_path_buf());
        let loaded = reopened.load_all(&MockBackendFactory::new()).await?;

        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, sandbox_id);
        Ok(())
    }

    #[tokio::test]
    async fn paused_record_from_other_mode_is_visible_but_not_resumable() -> anyhow::Result<()> {
        let temp = TempDir::new()?;
        let kvm_persister = test_persister(temp.path());
        let snapshot_root = temp.path().join("artifacts");
        let (sandbox_id, _paused_state) =
            persist_test_record(&kvm_persister, &snapshot_root).await?;
        drop(kvm_persister);
        let pvm_persister =
            FileBackedSandboxPersister::new(temp.path().to_path_buf(), VirtualizationMode::Pvm)
                .with_durability(LocalStoreDurability::Memory);

        let loaded = pvm_persister.load_all(&MockBackendFactory::new()).await?;

        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, sandbox_id);
        assert_eq!(loaded[0].state, SandboxState::Paused);
        assert_eq!(loaded[0].virtualization_mode, VirtualizationMode::Kvm);
        assert!(loaded[0].paused_state.is_none());
        assert!(has_record(&pvm_persister, &sandbox_id).await?);
        assert!(snapshot_root.exists());
        Ok(())
    }

    #[tokio::test]
    async fn mixed_mode_records_are_both_visible_and_retained() -> anyhow::Result<()> {
        let temp = TempDir::new()?;
        let kvm_persister = test_persister(temp.path());
        let kvm_root = temp.path().join("kvm-artifacts");
        let (kvm_id, _kvm_state) = persist_test_record(&kvm_persister, &kvm_root).await?;
        drop(kvm_persister);

        let pvm_persister =
            FileBackedSandboxPersister::new(temp.path().to_path_buf(), VirtualizationMode::Pvm)
                .with_durability(LocalStoreDurability::Memory);
        let pvm_root = temp.path().join("pvm-artifacts");
        let (pvm_id, _pvm_state) = persist_test_record(&pvm_persister, &pvm_root).await?;

        let mut loaded = pvm_persister.load_all(&MockBackendFactory::new()).await?;
        loaded.sort_by_key(|metadata| metadata.id);

        let kvm_metadata = loaded
            .iter()
            .find(|metadata| metadata.id == kvm_id)
            .expect("KVM metadata should remain visible");
        assert_eq!(kvm_metadata.virtualization_mode, VirtualizationMode::Kvm);
        assert!(kvm_metadata.paused_state.is_none());

        let pvm_metadata = loaded
            .iter()
            .find(|metadata| metadata.id == pvm_id)
            .expect("PVM metadata should load");
        assert_eq!(pvm_metadata.virtualization_mode, VirtualizationMode::Pvm);
        assert!(pvm_metadata.paused_state.is_some());

        assert!(has_record(&pvm_persister, &kvm_id).await?);
        assert!(has_record(&pvm_persister, &pvm_id).await?);
        assert!(kvm_root.exists());
        assert!(pvm_root.exists());
        Ok(())
    }

    #[tokio::test]
    async fn allocate_artifact_root_creates_unique_snapshot_roots() -> anyhow::Result<()> {
        let temp = TempDir::new()?;
        let persister = test_persister(temp.path());
        let sandbox_id = SandboxId::new();

        let first_root = persister
            .allocate_artifact_root(&sandbox_id)
            .await?
            .expect("file-backed persister should allocate artifact root");
        let second_root = persister
            .allocate_artifact_root(&sandbox_id)
            .await?
            .expect("file-backed persister should allocate artifact root");
        let sandbox_id_dir = sandbox_id.to_string();

        assert_ne!(first_root, second_root);
        assert!(first_root.is_dir());
        assert!(second_root.is_dir());
        assert_eq!(
            first_root.parent().and_then(Path::file_name),
            Some(std::ffi::OsStr::new(&sandbox_id_dir))
        );
        assert_eq!(
            first_root
                .parent()
                .and_then(Path::parent)
                .and_then(Path::file_name),
            Some(std::ffi::OsStr::new("artifacts"))
        );
        Ok(())
    }

    #[tokio::test]
    async fn resuming_records_are_cleaned_on_load() -> anyhow::Result<()> {
        let temp = TempDir::new()?;
        let persister = test_persister(temp.path());
        let sandbox_id = SandboxId::new();
        let snapshot_root = persister
            .sandbox_artifact_root(&sandbox_id)
            .join("snapshot");
        let paused_state = paused_state(&snapshot_root);
        let metadata = SandboxMetadata {
            id: sandbox_id,
            paused_state: Some(Arc::clone(&paused_state)),
            ..Default::default()
        };

        persister
            .persist_paused(&metadata, Some(&snapshot_root), paused_state.as_ref())
            .await?;
        persister.mark_resuming(&metadata.id, None).await?;

        let loaded = persister.load_all(&MockBackendFactory::new()).await?;

        assert!(loaded.is_empty());
        assert!(!has_record(&persister, &metadata.id).await?);
        assert!(!persister.sandbox_artifact_root(&metadata.id).exists());
        Ok(())
    }

    #[tokio::test]
    async fn persist_paused_accepts_backend_agnostic_state() -> anyhow::Result<()> {
        let temp = TempDir::new()?;
        let persister = test_persister(temp.path());
        let snapshot_root = temp.path().join("artifacts");
        let paused_state = paused_state(&snapshot_root);
        let metadata = SandboxMetadata::default();

        persister
            .persist_paused(&metadata, Some(&snapshot_root), paused_state.as_ref())
            .await?;
        drop(paused_state);

        assert!(snapshot_root.exists());
        Ok(())
    }

    #[tokio::test]
    async fn persist_paused_cleans_artifacts_when_encode_fails() -> anyhow::Result<()> {
        let temp = TempDir::new()?;
        let persister = test_persister(temp.path());
        let snapshot_root = temp.path().join("artifacts");
        tokio::fs::create_dir_all(&snapshot_root).await?;
        let paused_state: Arc<dyn PausedSandboxState> = Arc::new(FailingEncodeState);
        let err = persister
            .persist_paused(
                &SandboxMetadata::default(),
                Some(&snapshot_root),
                paused_state.as_ref(),
            )
            .await
            .expect_err("encode failure should reject paused state");

        assert!(matches!(err, SandboxPersistenceError::InvalidRecord { .. }));
        assert!(!snapshot_root.exists());
        Ok(())
    }

    #[tokio::test]
    async fn mark_resuming_and_rollback_preserve_loadability() -> anyhow::Result<()> {
        let temp = TempDir::new()?;
        let persister = test_persister(temp.path());
        let snapshot_root = temp.path().join("artifacts");
        let (sandbox_id, _paused_state) = persist_test_record(&persister, &snapshot_root).await?;

        persister.mark_resuming(&sandbox_id, None).await?;
        assert_eq!(
            persister.get_record(&sandbox_id).await?.lifecycle,
            PersistedPausedLifecycle::Resuming
        );

        persister.rollback_resuming(&sandbox_id).await?;
        let loaded = persister.load_all(&MockBackendFactory::new()).await?;

        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, sandbox_id);
        assert!(snapshot_root.exists());
        Ok(())
    }

    #[tokio::test]
    async fn delete_record_removes_record_but_keeps_artifacts() -> anyhow::Result<()> {
        let temp = TempDir::new()?;
        let persister = test_persister(temp.path());
        let snapshot_root = temp.path().join("artifacts");
        let (sandbox_id, _paused_state) = persist_test_record(&persister, &snapshot_root).await?;

        persister.delete_record(&sandbox_id).await?;

        assert!(!has_record(&persister, &sandbox_id).await?);
        assert!(snapshot_root.exists());
        Ok(())
    }

    #[tokio::test]
    async fn load_all_removes_orphan_artifacts_without_records() -> anyhow::Result<()> {
        let temp = TempDir::new()?;
        let persister = test_persister(temp.path());
        let sandbox_id = SandboxId::new();
        let artifact_root = persister
            .sandbox_artifact_root(&sandbox_id)
            .join("resumed-generation");
        tokio::fs::create_dir_all(&artifact_root).await?;

        let loaded = persister.load_all(&MockBackendFactory::new()).await?;

        assert!(loaded.is_empty());
        assert!(!persister.sandbox_artifact_root(&sandbox_id).exists());
        Ok(())
    }

    #[tokio::test]
    async fn load_all_keeps_artifacts_for_valid_paused_record() -> anyhow::Result<()> {
        let temp = TempDir::new()?;
        let persister = test_persister(temp.path());
        let sandbox_id = SandboxId::new();
        let snapshot_root = persister
            .sandbox_artifact_root(&sandbox_id)
            .join("paused-generation");
        let paused_state = paused_state(&snapshot_root);
        let metadata = SandboxMetadata {
            id: sandbox_id,
            paused_state: Some(Arc::clone(&paused_state)),
            ..Default::default()
        };
        persister
            .persist_paused(&metadata, Some(&snapshot_root), paused_state.as_ref())
            .await?;

        let loaded = persister.load_all(&MockBackendFactory::new()).await?;

        assert_eq!(loaded.len(), 1);
        assert!(persister.sandbox_artifact_root(&sandbox_id).exists());
        Ok(())
    }

    #[tokio::test]
    async fn delete_record_and_artifacts_removes_both() -> anyhow::Result<()> {
        let temp = TempDir::new()?;
        let persister = test_persister(temp.path());
        let sandbox_id = SandboxId::new();
        let snapshot_root = persister
            .sandbox_artifact_root(&sandbox_id)
            .join("snapshot");
        let paused_state = paused_state(&snapshot_root);
        let metadata = SandboxMetadata {
            id: sandbox_id,
            paused_state: Some(Arc::clone(&paused_state)),
            ..Default::default()
        };
        persister
            .persist_paused(&metadata, Some(&snapshot_root), paused_state.as_ref())
            .await?;

        persister.delete_record_and_artifacts(&sandbox_id).await?;

        assert!(!has_record(&persister, &sandbox_id).await?);
        assert!(!persister.sandbox_artifact_root(&sandbox_id).exists());
        Ok(())
    }

    #[tokio::test]
    async fn delete_record_and_artifacts_removes_artifacts_without_record() -> anyhow::Result<()> {
        let temp = TempDir::new()?;
        let persister = test_persister(temp.path());
        let sandbox_id = SandboxId::new();
        let sandbox_artifact_root = persister.sandbox_artifact_root(&sandbox_id);
        tokio::fs::create_dir_all(sandbox_artifact_root.join("stale-generation")).await?;

        persister.delete_record_and_artifacts(&sandbox_id).await?;

        assert!(!sandbox_artifact_root.exists());
        Ok(())
    }

    #[tokio::test]
    async fn delete_record_and_artifacts_removes_invalid_record() -> anyhow::Result<()> {
        let temp = TempDir::new()?;
        let persister = test_persister(temp.path());
        let sandbox_id = SandboxId::new();
        persister
            .db()
            .await?
            .put(sandbox_id.to_string(), b"not-json")
            .await?;

        persister.delete_record_and_artifacts(&sandbox_id).await?;

        assert!(!has_record(&persister, &sandbox_id).await?);
        Ok(())
    }

    #[tokio::test]
    async fn load_all_discards_invalid_record() -> anyhow::Result<()> {
        let temp = TempDir::new()?;
        let persister = test_persister(temp.path());
        let sandbox_id = SandboxId::new();
        persister
            .db()
            .await?
            .put(sandbox_id.to_string(), b"not-json")
            .await?;

        let loaded = persister.load_all(&MockBackendFactory::new()).await?;

        assert!(loaded.is_empty());
        assert!(!has_record(&persister, &sandbox_id).await?);
        Ok(())
    }

    #[tokio::test]
    async fn load_all_discards_unusable_record_and_artifacts() -> anyhow::Result<()> {
        let temp = TempDir::new()?;
        let persister = test_persister(temp.path());
        let sandbox_id = SandboxId::new();
        let snapshot_root = persister
            .sandbox_artifact_root(&sandbox_id)
            .join("snapshot");
        let paused_state = paused_state(&snapshot_root);
        let metadata = SandboxMetadata {
            id: sandbox_id,
            paused_state: Some(Arc::clone(&paused_state)),
            ..Default::default()
        };
        persister
            .persist_paused(&metadata, Some(&snapshot_root), paused_state.as_ref())
            .await?;

        let loaded = persister.load_all(&RejectingFactory).await?;

        assert!(loaded.is_empty());
        assert!(!has_record(&persister, &sandbox_id).await?);
        assert!(!persister.sandbox_artifact_root(&sandbox_id).exists());
        Ok(())
    }

    #[tokio::test]
    async fn create_record_round_trips_reserved_launching_ready() -> anyhow::Result<()> {
        let temp = TempDir::new()?;
        let persister = test_persister(temp.path());

        let CreateReservation::Reserved { sandbox_id } = persister
            .reserve_create("create-1", "fingerprint-a")
            .await?
        else {
            panic!("fresh key should reserve");
        };
        let record = persister
            .get_create_record("create-1")
            .await?
            .expect("create record should be journaled before any launch");
        assert_eq!(record.version, CREATE_RECORD_VERSION);
        assert_eq!(record.key, "create-1");
        assert_eq!(record.fingerprint, "fingerprint-a");
        assert_eq!(record.sandbox_id, sandbox_id);
        assert_eq!(record.phase, CreatePhase::Reserved);
        // Journal entries must not be mistaken for paused sandbox records.
        assert!(persister
            .load_all(&MockBackendFactory::new())
            .await?
            .is_empty());

        persister.mark_create_launching("create-1").await?;
        assert_eq!(
            persister
                .get_create_record("create-1")
                .await?
                .expect("create record")
                .phase,
            CreatePhase::Launching
        );

        persister
            .finish_create("create-1", CreatePhase::Ready)
            .await?;
        let record = persister
            .get_create_record("create-1")
            .await?
            .expect("create record");
        assert_eq!(record.phase, CreatePhase::Ready);
        // Replays never change the recorded sandbox ID.
        assert_eq!(record.sandbox_id, sandbox_id);
        Ok(())
    }

    #[tokio::test]
    async fn ready_create_record_replays_as_ready() -> anyhow::Result<()> {
        let temp = TempDir::new()?;
        let persister = test_persister(temp.path());
        let CreateReservation::Reserved { sandbox_id } = persister
            .reserve_create("create-2", "fingerprint-b")
            .await?
        else {
            panic!("fresh key should reserve");
        };
        persister.mark_create_launching("create-2").await?;
        persister
            .finish_create("create-2", CreatePhase::Ready)
            .await?;

        assert_eq!(
            persister
                .reserve_create("create-2", "fingerprint-b")
                .await?,
            CreateReservation::Ready { sandbox_id }
        );
        Ok(())
    }

    #[tokio::test]
    async fn different_fingerprint_conflicts_without_side_effects() -> anyhow::Result<()> {
        let temp = TempDir::new()?;
        let persister = test_persister(temp.path());
        let CreateReservation::Reserved { sandbox_id } = persister
            .reserve_create("create-3", "fingerprint-c")
            .await?
        else {
            panic!("fresh key should reserve");
        };

        let reservation = persister
            .reserve_create("create-3", "fingerprint-d")
            .await?;
        assert!(matches!(
            &reservation,
            CreateReservation::Conflict { sandbox_id: conflict_id, .. } if *conflict_id == sandbox_id
        ));

        let record = persister
            .get_create_record("create-3")
            .await?
            .expect("create record");
        assert_eq!(record.fingerprint, "fingerprint-c");
        assert_eq!(record.sandbox_id, sandbox_id);
        assert_eq!(record.phase, CreatePhase::Reserved);
        Ok(())
    }

    #[tokio::test]
    async fn startup_reconcile_removes_reserved_and_launching_entries() -> Result<()> {
        let temp = TempDir::new()?;
        let persister = test_persister(temp.path());
        persister
            .reserve_create("reserved-key", "fingerprint-e")
            .await?;
        persister
            .reserve_create("launching-key", "fingerprint-f")
            .await?;
        persister.mark_create_launching("launching-key").await?;

        assert_eq!(persister.reconcile_creates_at_startup(&[]).await?, 2);
        assert!(persister.get_create_record("reserved-key").await?.is_none());
        assert!(persister
            .get_create_record("launching-key")
            .await?
            .is_none());
        // The key is free again, so a replay reserves a new sandbox ID.
        assert!(matches!(
            persister
                .reserve_create("launching-key", "fingerprint-f")
                .await?,
            CreateReservation::Reserved { .. }
        ));
        Ok(())
    }

    #[tokio::test]
    async fn startup_reconcile_keeps_failed_entries() -> Result<()> {
        let temp = TempDir::new()?;
        let persister = test_persister(temp.path());
        persister
            .reserve_create("failed-key", "fingerprint-g")
            .await?;
        persister.mark_create_launching("failed-key").await?;
        persister
            .finish_create(
                "failed-key",
                CreatePhase::Failed {
                    message: "boot failed".to_string(),
                },
            )
            .await?;

        assert_eq!(persister.reconcile_creates_at_startup(&[]).await?, 0);
        assert!(matches!(
            persister.reserve_create("failed-key", "fingerprint-g").await?,
            CreateReservation::Failed { ref message, .. } if message == "boot failed"
        ));
        Ok(())
    }

    #[tokio::test]
    async fn startup_reconcile_keeps_ready_entry_only_when_its_sandbox_was_restored() -> Result<()>
    {
        let temp = TempDir::new()?;
        let persister = test_persister(temp.path());
        let CreateReservation::Reserved {
            sandbox_id: restored_id,
        } = persister
            .reserve_create("restored-key", "fingerprint-h")
            .await?
        else {
            panic!("fresh key should reserve");
        };
        persister.mark_create_launching("restored-key").await?;
        persister
            .finish_create("restored-key", CreatePhase::Ready)
            .await?;
        let CreateReservation::Reserved {
            sandbox_id: lost_id,
        } = persister
            .reserve_create("lost-key", "fingerprint-i")
            .await?
        else {
            panic!("fresh key should reserve");
        };
        persister.mark_create_launching("lost-key").await?;
        persister
            .finish_create("lost-key", CreatePhase::Ready)
            .await?;

        // Only the restored sandbox came back from persistence.
        assert_eq!(
            persister
                .reconcile_creates_at_startup(&[restored_id])
                .await?,
            1
        );
        assert_eq!(
            persister
                .reserve_create("restored-key", "fingerprint-h")
                .await?,
            CreateReservation::Ready {
                sandbox_id: restored_id
            }
        );
        assert!(persister.get_create_record("lost-key").await?.is_none());
        assert!(matches!(
            persister.reserve_create("lost-key", "fingerprint-i").await?,
            CreateReservation::Reserved { sandbox_id } if sandbox_id != lost_id
        ));
        Ok(())
    }

    #[tokio::test]
    async fn startup_reconcile_keeps_unreadable_entries() -> Result<()> {
        let temp = TempDir::new()?;
        let persister = test_persister(temp.path());
        let db = persister.db().await?;
        db.put(
            FileBackedSandboxPersister::create_op_key("garbled-key"),
            b"{not json".to_vec(),
        )
        .await?;

        assert_eq!(persister.reconcile_creates_at_startup(&[]).await?, 0);
        assert!(db
            .get(FileBackedSandboxPersister::create_op_key("garbled-key"))
            .await?
            .is_some());
        Ok(())
    }

    #[tokio::test]
    async fn update_metadata_rewrites_only_the_metadata() -> anyhow::Result<()> {
        let temp = TempDir::new()?;
        let persister = test_persister(temp.path());
        let snapshot_root = temp.path().join("artifacts");
        let (sandbox_id, _paused_state) = persist_test_record(&persister, &snapshot_root).await?;
        let before = persister.get_record(&sandbox_id).await?;

        let mut merged = before.metadata.clone();
        merged.user_metadata = Some(std::collections::HashMap::from([(
            "owner".to_string(),
            "preloop".to_string(),
        )]));
        persister.update_metadata(&merged).await?;

        let after = persister.get_record(&sandbox_id).await?;
        assert_eq!(after.metadata.user_metadata, merged.user_metadata);
        assert_eq!(after.artifact_root, before.artifact_root);
        assert_eq!(after.state, before.state);
        assert_eq!(after.lifecycle, PersistedPausedLifecycle::Paused);
        let loaded = persister.load_all(&MockBackendFactory::new()).await?;
        assert_eq!(loaded.len(), 1);
        assert_eq!(
            loaded[0]
                .user_metadata
                .as_ref()
                .and_then(|metadata| metadata.get("owner"))
                .map(String::as_str),
            Some("preloop")
        );
        Ok(())
    }

    #[tokio::test]
    async fn update_metadata_keeps_the_resuming_lifecycle() -> anyhow::Result<()> {
        let temp = TempDir::new()?;
        let persister = test_persister(temp.path());
        let snapshot_root = temp.path().join("artifacts");
        let (sandbox_id, _paused_state) = persist_test_record(&persister, &snapshot_root).await?;
        persister.mark_resuming(&sandbox_id, None).await?;

        let mut merged = persister.get_record(&sandbox_id).await?.metadata;
        merged.user_metadata = Some(std::collections::HashMap::from([(
            "owner".to_string(),
            "preloop".to_string(),
        )]));
        persister.update_metadata(&merged).await?;

        // A merge must not turn a resuming record back into a loadable paused
        // one, which would restore a sandbox whose resume is still in flight.
        assert_eq!(
            persister.get_record(&sandbox_id).await?.lifecycle,
            PersistedPausedLifecycle::Resuming
        );
        assert!(persister
            .load_all(&MockBackendFactory::new())
            .await?
            .is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn mark_resuming_carries_replacement_metadata_in_one_write() -> anyhow::Result<()> {
        let temp = TempDir::new()?;
        let persister = test_persister(temp.path());
        let snapshot_root = temp.path().join("artifacts");
        let paused_state = paused_state(&snapshot_root);
        let metadata = SandboxMetadata {
            id: SandboxId::new(),
            virtualization_mode: persister.virtualization_mode,
            paused_state: Some(Arc::clone(&paused_state)),
            user_metadata: Some(HashMap::from([("team".to_string(), "infra".to_string())])),
            ..Default::default()
        };
        let sandbox_id = metadata.id;
        persister
            .persist_paused(&metadata, Some(&snapshot_root), paused_state.as_ref())
            .await?;

        // The replacement is the record's full new user metadata, as the
        // orchestrator computes it (foreign keys carried over).
        let replacement = HashMap::from([
            ("team".to_string(), "infra".to_string()),
            ("preloop.attr.run".to_string(), "run-2".to_string()),
        ]);
        persister
            .mark_resuming(&sandbox_id, Some(&replacement))
            .await?;

        // The record read back holds the resuming mark and the replacement
        // labels: the write the resume already performs is the only one, so
        // there is no window where one is durable without the other.
        let record = persister.get_record(&sandbox_id).await?;
        assert_eq!(record.lifecycle, PersistedPausedLifecycle::Resuming);
        assert_eq!(record.metadata.user_metadata, Some(replacement));

        // Rolling the resuming mark back keeps those labels and restores a
        // loadable paused record carrying the claim that was written.
        persister.rollback_resuming(&sandbox_id).await?;
        let loaded = persister.load_all(&MockBackendFactory::new()).await?;
        assert_eq!(loaded.len(), 1);
        assert_eq!(
            loaded[0]
                .user_metadata
                .as_ref()
                .and_then(|metadata| metadata.get("preloop.attr.run"))
                .map(String::as_str),
            Some("run-2")
        );
        assert_eq!(
            loaded[0]
                .user_metadata
                .as_ref()
                .and_then(|metadata| metadata.get("team"))
                .map(String::as_str),
            Some("infra")
        );
        Ok(())
    }

    #[tokio::test]
    async fn mark_resuming_without_metadata_keeps_the_record_metadata() -> anyhow::Result<()> {
        let temp = TempDir::new()?;
        let persister = test_persister(temp.path());
        let snapshot_root = temp.path().join("artifacts");
        let paused_state = paused_state(&snapshot_root);
        let metadata = SandboxMetadata {
            id: SandboxId::new(),
            virtualization_mode: persister.virtualization_mode,
            paused_state: Some(Arc::clone(&paused_state)),
            user_metadata: Some(HashMap::from([("team".to_string(), "infra".to_string())])),
            ..Default::default()
        };
        let sandbox_id = metadata.id;
        persister
            .persist_paused(&metadata, Some(&snapshot_root), paused_state.as_ref())
            .await?;

        persister.mark_resuming(&sandbox_id, None).await?;

        let record = persister.get_record(&sandbox_id).await?;
        assert_eq!(record.lifecycle, PersistedPausedLifecycle::Resuming);
        assert_eq!(record.metadata.user_metadata, metadata.user_metadata);
        Ok(())
    }

    #[tokio::test]
    async fn update_metadata_without_a_record_writes_nothing() -> anyhow::Result<()> {
        let temp = TempDir::new()?;
        let persister = test_persister(temp.path());
        let metadata = SandboxMetadata {
            id: SandboxId::new(),
            ..Default::default()
        };

        persister.update_metadata(&metadata).await?;

        assert!(!has_record(&persister, &metadata.id).await?);
        Ok(())
    }
}
