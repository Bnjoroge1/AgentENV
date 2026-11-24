mod launch_plan;
mod metrics;
mod persistence;
mod proxy;
mod service;
mod store;
mod types;

use crate::types::SandboxId;
use crate::virtualization::VirtualizationMode;

pub use metrics::OrchestratorMetrics;
pub use persistence::{
    CreateReservation, DisabledSandboxPersister, FileBackedSandboxPersister, PersistenceResult,
    SandboxPersistenceError, SandboxPersister,
};
pub use proxy::{ProxyLookupResult, ProxyTarget};
pub use service::Orchestrator;
pub(crate) use service::{
    preloop_attrs_log_value, record_template_id, trace_preloop_attrs, validate_attribution_labels,
    validate_user_metadata, without_preloop_attrs,
};
pub use store::{
    InMemoryMetadataStore, MetadataStore, NewTimeout, SandboxListFilter, SandboxMetadata,
    SandboxTimeoutAction,
};
pub use types::{
    CreateSandboxRequest, ResumeVolumeMounts, SandboxForkChildSpec, SandboxLaunchSource,
    SandboxLifecycleEvent, SandboxLifecycleEventType, SandboxState, SnapshotCaptureResult,
};

pub type Result<T> = std::result::Result<T, OrchestratorError>;
pub type SandboxForkOutcome = std::result::Result<SandboxMetadata, OrchestratorError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxOperation {
    Build,
    Start,
    WaitReady,
    Pause,
    Resume,
    Snapshot,
    SnapshotVolumes,
    Fork,
    UpdateNetwork,
    PatchCustomExtensionParams,
    UpdateMetadata,
    Stop,
    ReadUsage,
}

/// Why one sandbox produced no reading in a batch usage request. The wire
/// carries these as stable reason codes beside the `missing` id list (the
/// list itself stays a plain array of ids for older clients).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UsageReadFailure {
    /// Unknown or already-deleted sandbox id.
    NotFound,
    /// The sandbox exists but is not running (paused, pausing, killing, ...).
    NotRunning(SandboxState),
    /// Running, but no live meter is attached: metering disabled, the meter
    /// failed to attach, or a capture has it frozen.
    Unmetered,
    /// An unexpected failure while reading the sandbox or its metadata.
    Error,
}

impl UsageReadFailure {
    pub(crate) fn reason(self) -> &'static str {
        match self {
            Self::NotFound => "not_found",
            Self::NotRunning(_) => "not_running",
            Self::Unmetered => "unmetered",
            Self::Error => "error",
        }
    }
}

#[derive(thiserror::Error, Debug)]
pub enum OrchestratorError {
    #[error("failed to load sandbox config")]
    ConfigLoadFailed(#[from] anyhow::Error),

    #[error(
        "{resource} uses virtualization mode '{resource_mode}', but this node runs in mode '{node_mode}'"
    )]
    VirtualizationModeMismatch {
        resource: String,
        resource_mode: VirtualizationMode,
        node_mode: VirtualizationMode,
    },

    #[error("orchestrator is shutting down")]
    ShuttingDown,

    #[error("sandbox {0} not found")]
    SandboxNotFound(SandboxId),

    #[error("sandbox {sandbox_id} is in invalid state {state:?}")]
    InvalidSandboxState {
        sandbox_id: SandboxId,
        state: SandboxState,
    },

    #[error("sandbox {sandbox_id} operation {operation:?} failed: {source}")]
    SandboxOperationFailed {
        sandbox_id: SandboxId,
        operation: SandboxOperation,
        #[source]
        source: anyhow::Error,
    },

    #[error(
        "sandbox {sandbox_id} operation {operation:?} conflicted with another operation: {detail}"
    )]
    SandboxOperationConflict {
        sandbox_id: SandboxId,
        operation: SandboxOperation,
        /// Human-readable reason naming the conflicting phase or request.
        detail: String,
    },

    /// A create request key replayed with a request of a different shape.
    ///
    /// The journal holds the machine description of the first request under
    /// this key, so the replay cannot be honoured and no retry will change
    /// that. Unlike [`Self::SandboxOperationConflict`], which reports an
    /// operation that settles on its own, callers must see this as permanent.
    #[error(
        "create request {request_key} for sandbox {sandbox_id} is already journaled for a different request"
    )]
    CreateRequestShapeMismatch {
        sandbox_id: SandboxId,
        request_key: String,
    },

    /// A create request key replayed after its first attempt failed.
    ///
    /// The failure is journaled so the VM is never launched twice under one
    /// key; replaying the key reports the recorded failure instead.
    #[error("create request {request_key} for sandbox {sandbox_id} already failed: {message}")]
    CreateRequestAlreadyFailed {
        sandbox_id: SandboxId,
        request_key: String,
        message: String,
    },

    /// An asynchronous operation was cancelled by a DELETE; the launch was
    /// rolled back.
    #[error("sandbox {sandbox_id} operation was cancelled")]
    OperationCancelled { sandbox_id: SandboxId },

    #[error("store operation failed: {0}")]
    StoreOperationFailed(#[source] store::StoreError),

    #[error("sandbox persistence failed: {0}")]
    SandboxPersistenceFailed(#[from] SandboxPersistenceError),

    #[error("invalid timeout for {sandbox_id}: {timeout}")]
    InvalidTimeout {
        sandbox_id: SandboxId,
        timeout: String,
    },

    #[error("invalid volume mounts for sandbox {sandbox_id}: {reason}")]
    InvalidVolumeMounts {
        sandbox_id: SandboxId,
        reason: String,
    },

    #[error("sandbox {sandbox_id} volume mounts conflict: {reason}")]
    VolumeMountConflict {
        sandbox_id: SandboxId,
        reason: String,
    },

    /// A metadata update that exceeds the accepted shape, such as too many
    /// entries or an oversized key or value.
    #[error("invalid metadata for sandbox {sandbox_id}: {reason}")]
    InvalidMetadata {
        sandbox_id: SandboxId,
        reason: String,
    },

    #[error("internal error: {0}")]
    InternalError(String),
}

impl From<store::StoreError> for OrchestratorError {
    fn from(value: store::StoreError) -> Self {
        match value {
            store::StoreError::SandboxNotFound { sandbox_id } => {
                OrchestratorError::SandboxNotFound(sandbox_id)
            }
            other => OrchestratorError::StoreOperationFailed(other),
        }
    }
}

impl From<OrchestratorError> for String {
    fn from(err: OrchestratorError) -> Self {
        err.to_string()
    }
}
