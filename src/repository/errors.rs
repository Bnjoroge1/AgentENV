use anyhow::Error as AnyhowError;
use thiserror::Error;

use super::backends::oss;
use crate::types::SnapshotId;

pub type RepositoryResult<T> = Result<T, RepositoryError>;

#[derive(Debug, Error)]
pub enum RepositoryError {
    #[error("invalid repository request: {reason}")]
    InvalidRequest { reason: String },

    /// A snapshot record exists but cannot be resolved yet: its publication
    /// is still uploading, its publication failed, or it was never committed.
    /// This is not caller error, so it carries its own variant (and HTTP
    /// status) instead of `InvalidRequest`.
    #[error("snapshot '{id}' is not ready: {reason}")]
    SnapshotNotReady { id: SnapshotId, reason: String },

    #[error("snapshot not found: {lookup}")]
    SnapshotNotFound { lookup: String },

    #[error("volume not found: {lookup}")]
    VolumeNotFound { lookup: String },

    #[error("volume name already exists: {name}")]
    VolumeNameConflict { name: String },

    #[error("snapshot alias not found: {alias}")]
    AliasNotFound { alias: String },

    #[error("alias '{alias}' already points to '{existing}', cannot rebind to '{new_id}'")]
    AliasConflict {
        alias: String,
        existing: SnapshotId,
        new_id: SnapshotId,
    },

    #[error("artifact not found: {artifact}")]
    ArtifactNotFound { artifact: String },

    #[error("managed layer not found: {digest}")]
    ManagedLayerNotFound { digest: String },

    #[error("integrity mismatch for {artifact}: expected {expected}, got {actual}")]
    IntegrityMismatch {
        artifact: String,
        expected: String,
        actual: String,
    },

    #[error("primary object store is unavailable: {reason}")]
    StoreUnavailable { reason: String },

    #[error("unsupported operation: {feature}")]
    Unsupported { feature: String },

    #[error("backend error: {message}")]
    Backend {
        message: String,
        #[source]
        source: Option<AnyhowError>,
    },
}

impl RepositoryError {
    pub fn backend(message: impl Into<String>, source: impl Into<AnyhowError>) -> Self {
        let message = message.into();
        let source: AnyhowError = source.into();
        if oss::is_unavailable_error(&source) {
            return Self::StoreUnavailable {
                reason: format!("{message}: {source:#}"),
            };
        }
        Self::Backend {
            message,
            source: Some(source),
        }
    }

    /// Whether the operation failed because the primary object store could not
    /// be reached at all, as opposed to a definitive response (conflict,
    /// precondition, permission, missing object).
    pub fn is_store_unavailable(&self) -> bool {
        matches!(self, Self::StoreUnavailable { .. })
    }
}
