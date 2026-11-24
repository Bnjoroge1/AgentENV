mod file_backed;
#[cfg(test)]
mod mock;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::orchestrator::store::SandboxMetadata;
use crate::sandbox::{PausedSandboxState, SandboxBackendFactory};
use crate::types::SandboxId;

pub use file_backed::FileBackedSandboxPersister;
#[cfg(test)]
pub(crate) use mock::{RecordingCall, RecordingPersister};

pub type PersistenceResult<T> = std::result::Result<T, SandboxPersistenceError>;

/// Lifecycle of a journaled create operation.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CreatePhase {
    /// The create key is claimed and a sandbox ID is allocated; no VM work started.
    Reserved,
    /// VM creation for the reserved sandbox ID has been started.
    Launching,
    /// The sandbox exists and can be reused by replays of the same key.
    Ready,
    /// Creation failed; replays must not launch again.
    Failed { message: String },
}

impl std::fmt::Display for CreatePhase {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Reserved => formatter.write_str("reserved"),
            Self::Launching => formatter.write_str("launching"),
            Self::Ready => formatter.write_str("ready"),
            Self::Failed { .. } => formatter.write_str("failed"),
        }
    }
}

/// Durable record of one create operation, keyed by the caller's request key.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateRecord {
    pub version: u32,
    pub key: String,
    /// Stable hash of the request fields that shape the machine.
    pub fingerprint: String,
    pub sandbox_id: SandboxId,
    pub phase: CreatePhase,
}

/// Outcome of claiming a create key before any VM work starts.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CreateReservation {
    /// The caller now owns the key and may launch `sandbox_id`.
    Reserved { sandbox_id: SandboxId },
    /// A concurrent create for the same key is already launching.
    Launching { sandbox_id: SandboxId },
    /// A previous create for this key succeeded; reuse `sandbox_id`.
    Ready { sandbox_id: SandboxId },
    /// A previous create for this key failed; do not launch again.
    Failed {
        sandbox_id: SandboxId,
        message: String,
    },
    /// The key is journaled for a different request shape.
    Conflict {
        sandbox_id: SandboxId,
        reason: String,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum SandboxPersistenceError {
    #[error("failed to {operation} {path}: {source}")]
    Io {
        operation: &'static str,
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid sandbox record: {reason}")]
    InvalidRecord {
        reason: String,
        #[source]
        source: Option<anyhow::Error>,
    },
    #[error("invalid paused sandbox runtime state: {reason}")]
    RuntimeState { reason: &'static str },
    #[error("paused sandbox store operation failed: {operation}: {source}")]
    Store {
        operation: &'static str,
        #[source]
        source: anyhow::Error,
    },
}

impl SandboxPersistenceError {
    pub(super) fn io(
        operation: &'static str,
        path: impl Into<PathBuf>,
        source: std::io::Error,
    ) -> Self {
        Self::Io {
            operation,
            path: path.into(),
            source,
        }
    }

    pub(super) fn store(operation: &'static str, source: anyhow::Error) -> Self {
        Self::Store { operation, source }
    }
}

#[async_trait]
/// Persistence interface for sandbox records and artifacts.
pub trait SandboxPersister: Send + Sync {
    /// Load all persisted sandbox metadata.
    async fn load_all<F>(&self, factory: &F) -> PersistenceResult<Vec<SandboxMetadata>>
    where
        F: SandboxBackendFactory;

    /// Allocate an UNIQUE directory for sandbox artifacts.
    ///
    /// `None` means persistence is disabled and the sandbox backend should manage
    /// the lifecycle of its temporary artifacts.
    async fn allocate_artifact_root(
        &self,
        sandbox_id: &SandboxId,
    ) -> PersistenceResult<Option<PathBuf>>;

    /// Persist metadata and runtime state for a paused sandbox.
    async fn persist_paused(
        &self,
        metadata: &SandboxMetadata,
        artifact_root: Option<&Path>,
        paused_state: &dyn PausedSandboxState,
    ) -> PersistenceResult<()>;

    /// Rewrite the persisted record of a sandbox whose metadata changed.
    ///
    /// Only a paused sandbox has a record to rewrite: a running sandbox is not
    /// restored after a restart, so it has nothing durable to update and this
    /// is a no-op for it. The write uses the persister's configured durability
    /// and is not fsynced separately, unlike [`Self::persist_paused`].
    ///
    /// Default is a no-op.
    async fn update_metadata(&self, _metadata: &SandboxMetadata) -> PersistenceResult<()> {
        Ok(())
    }

    /// Mark a paused sandbox as resuming.
    ///
    /// `user_metadata` is the record's full new user-metadata map when the
    /// resume replaces it, or `None` to keep the record's own. Supplying it
    /// here rather than through [`Self::update_metadata`] keeps a resume with
    /// attribution labels to a single record write: the resuming mark and the
    /// labels are persisted together.
    async fn mark_resuming(
        &self,
        sandbox_id: &SandboxId,
        user_metadata: Option<&HashMap<String, String>>,
    ) -> PersistenceResult<()>;

    /// Roll back a resuming mark after a failed resume attempt.
    async fn rollback_resuming(&self, sandbox_id: &SandboxId) -> PersistenceResult<()>;

    /// Delete the persistence record for a sandbox.
    async fn delete_record(&self, sandbox_id: &SandboxId) -> PersistenceResult<()>;

    /// Delete the persistence record and all associated artifacts.
    async fn delete_record_and_artifacts(&self, sandbox_id: &SandboxId) -> PersistenceResult<()>;

    /// Claim a durable create journal entry for `key` before any VM work starts.
    ///
    /// A fresh key is journaled as [`CreatePhase::Reserved`] with a newly
    /// allocated sandbox ID. A key already journaled for the same fingerprint
    /// reports its recorded phase; a different fingerprint is a conflict.
    ///
    /// The default implementation keeps no journal, so every call reserves a
    /// new sandbox ID and no deduplication happens.
    async fn reserve_create(
        &self,
        _key: &str,
        _fingerprint: &str,
    ) -> PersistenceResult<CreateReservation> {
        Ok(CreateReservation::Reserved {
            sandbox_id: SandboxId::new(),
        })
    }

    /// Record that VM work for a reserved create key has started.
    ///
    /// Default is a no-op.
    async fn mark_create_launching(&self, _key: &str) -> PersistenceResult<()> {
        Ok(())
    }

    /// Record the terminal phase of a journaled create operation.
    ///
    /// Default is a no-op.
    async fn finish_create(&self, _key: &str, _phase: CreatePhase) -> PersistenceResult<()> {
        Ok(())
    }

    /// Releases create journal entries that cannot survive a restart.
    ///
    /// Called once at startup, after [`Self::load_all`], with the IDs of every
    /// sandbox restored from persistence. A `Reserved` or `Launching` entry is
    /// removed because no VM survives a restart, so its key can launch again. A
    /// `Ready` entry is removed unless its sandbox was restored, because a replay
    /// would return a sandbox that no longer exists. `Failed` entries are kept so
    /// replays keep reporting the recorded failure. Returns how many were removed.
    ///
    /// The default keeps no journal and removes nothing.
    async fn reconcile_creates_at_startup(
        &self,
        _restored: &[SandboxId],
    ) -> PersistenceResult<usize> {
        Ok(0)
    }
}

#[derive(Default)]
pub struct DisabledSandboxPersister;

#[async_trait]
impl SandboxPersister for DisabledSandboxPersister {
    async fn load_all<F>(&self, _factory: &F) -> PersistenceResult<Vec<SandboxMetadata>>
    where
        F: SandboxBackendFactory,
    {
        Ok(Vec::new())
    }

    async fn allocate_artifact_root(
        &self,
        _sandbox_id: &SandboxId,
    ) -> PersistenceResult<Option<PathBuf>> {
        Ok(None)
    }

    async fn persist_paused(
        &self,
        _metadata: &SandboxMetadata,
        _artifact_root: Option<&Path>,
        _paused_state: &dyn PausedSandboxState,
    ) -> PersistenceResult<()> {
        Ok(())
    }

    async fn mark_resuming(
        &self,
        _sandbox_id: &SandboxId,
        _user_metadata: Option<&HashMap<String, String>>,
    ) -> PersistenceResult<()> {
        Ok(())
    }

    async fn rollback_resuming(&self, _sandbox_id: &SandboxId) -> PersistenceResult<()> {
        Ok(())
    }

    async fn delete_record(&self, _sandbox_id: &SandboxId) -> PersistenceResult<()> {
        Ok(())
    }

    async fn delete_record_and_artifacts(&self, _sandbox_id: &SandboxId) -> PersistenceResult<()> {
        Ok(())
    }
}
