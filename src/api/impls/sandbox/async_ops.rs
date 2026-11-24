//! Opt-in asynchronous create and resume (`?async=true`).
//!
//! The endpoints accept the request, answer `202` with the sandbox id, and run
//! the unchanged synchronous work in a task detached from the request. The
//! work reports into an [`OperationRecord`] (see [`crate::operation`]) that
//! `GET /sandboxes/{id}` serves; `DELETE` cancels it.

use std::future::Future;
use std::time::Duration;

use tracing::Instrument;

use super::*;
use crate::operation::{
    self, Begin, NewOperation, OperationHandle, OperationKind, OperationRecord, OperationStatus,
};
use crate::orchestrator::CreateReservation;

/// How long a DELETE waits for a cancelled operation to clean up.
pub(super) const CANCEL_WAIT: Duration = Duration::from_secs(120);

/// What the work of an asynchronous operation produces.
type Outcome = Result<models::Sandbox, models::Error>;

/// How a create reaches the orchestrator.
#[derive(Clone)]
pub(super) enum CreateRoute {
    /// The request itself launches; the create journal, if the caller sent a
    /// request id, is claimed at launch time.
    Inline,
    /// The id was handed out at accept time, journaled when `journal_key` is set.
    Reserved {
        sandbox_id: SandboxId,
        journal_key: Option<String>,
    },
}

impl CreateRoute {
    pub(super) async fn launch(
        &self,
        orchestrator: &Arc<crate::orchestrator::Orchestrator>,
        request: CreateSandboxRequest,
    ) -> Result<SandboxMetadata, OrchestratorError> {
        match self {
            Self::Inline => orchestrator.create_sandbox_idempotent(request).await,
            Self::Reserved {
                sandbox_id,
                journal_key,
            } => {
                orchestrator
                    .create_sandbox_with_id(*sandbox_id, request, journal_key.clone())
                    .await
            }
        }
    }
}

/// What a create or resume request is known by before any work runs.
pub(super) struct CreateSpec {
    template_id: String,
    resources: SandboxResources,
    request_key: Option<String>,
    /// Stands for the request in the create journal: the same key replayed with
    /// another request is a conflict.
    fingerprint: String,
}

/// How an asynchronous request was received.
pub(super) enum Accepted {
    /// Work is running (or ran): the client polls this operation.
    Operation(OperationRecord),
    /// The key was replayed for a sandbox that is already up.
    Ready(models::Sandbox),
    /// Refused before any work, with the status the blocking call would answer.
    Rejected(models::Error),
}

pub(super) fn cancelled_error() -> models::Error {
    ApiImpl::error(409, "the operation was cancelled")
}

/// Runs `$future` unless the current operation is cancelled first, in which
/// case the enclosing function returns the cancellation as `$response`.
macro_rules! unless_cancelled {
    ($response:path, $future:expr) => {
        match crate::operation::or_cancelled($future).await {
            Ok(output) => output,
            Err(crate::operation::Cancelled) => {
                return Ok($response(
                    crate::api::impls::sandbox::async_ops::cancelled_error(),
                ))
            }
        }
    };
}
pub(super) use unless_cancelled;

/// The sandbox of a finished create response, or its error.
macro_rules! outcome_of_create {
    ($response:expr, $enum:ident) => {
        match $response {
            $enum::Status201_TheSandboxWasCreatedSuccessfully { body, .. } => Ok(body),
            $enum::Status202_TheOperationWasAccepted { .. } => Err(ApiImpl::error(
                500,
                "a synchronous create answered with an operation",
            )),
            $enum::Status400_BadRequest(error)
            | $enum::Status401_AuthenticationError(error)
            | $enum::Status404_NotFound(error)
            | $enum::Status409_Conflict(error)
            | $enum::Status503_ManagedDrivesAreNotAvailableOnThisNode(error)
            | $enum::Status500_ServerError(error) => Err(error),
        }
    };
}

fn status_of(kind: OperationKind) -> models::SandboxOperationKind {
    match kind {
        OperationKind::Create => models::SandboxOperationKind::Create,
        OperationKind::Resume => models::SandboxOperationKind::Resume,
    }
}

pub(super) fn operation_model(record: &OperationRecord) -> models::SandboxOperation {
    let mut operation = models::SandboxOperation::new(
        record.sandbox_id.to_string(),
        status_of(record.kind),
        match record.status {
            OperationStatus::Creating => models::SandboxOperationStatus::Creating,
            OperationStatus::Resuming => models::SandboxOperationStatus::Resuming,
            OperationStatus::Running => models::SandboxOperationStatus::Running,
            OperationStatus::Failed => models::SandboxOperationStatus::Failed,
        },
        record.started_at,
    );
    operation.stage = record.stage.clone();
    operation.stage_at = record.stage_at;
    operation.bytes_done = record
        .bytes_done
        .and_then(|bytes| i64::try_from(bytes).ok());
    operation.bytes_total = record
        .bytes_total
        .and_then(|bytes| i64::try_from(bytes).ok());
    operation.finished_at = record.finished_at;
    operation.error = record.error.clone();
    operation.error_code = record.error_code.map(i32::from);
    operation
}

/// Describes a sandbox that has no record yet (still being created) or no
/// longer exists (its create failed) from its operation alone.
pub(super) fn detail_for_operation(record: &OperationRecord) -> models::SandboxDetail {
    models::SandboxDetail {
        template_id: record.template_id.clone(),
        alias: None,
        sandbox_id: record.sandbox_id.to_string(),
        client_id: String::new(),
        started_at: record.started_at,
        end_at: record.started_at,
        envd_version: ConfigManager::global_config().envd.version.clone(),
        envd_access_token: None,
        allow_internet_access: None,
        domain: None,
        cpu_count: record.cpu_count,
        memory_mb: record.memory_mib,
        disk_size_mb: record.disk_size_mib,
        metadata: None,
        state: if record.status == OperationStatus::Failed {
            models::SandboxState::Paused
        } else {
            models::SandboxState::Running
        },
        network: None,
        lifecycle: None,
        volume_mounts: None,
        operation: Some(operation_model(record)),
        vmm_rss_bytes: None,
        guest_memory_bytes: None,
    }
}

fn reject_create(error: models::Error) -> Accepted {
    Accepted::Rejected(error)
}

fn orchestrator_rejection(error: OrchestratorError) -> models::Error {
    create_replay_rejection(&error).unwrap_or_else(|| error.into())
}

impl ApiImpl {
    /// Runs `work` as the detached task of `handle` and records how it ends.
    ///
    /// The work runs in its own task inside the operation's scope, so a panic
    /// is reported as a failure instead of leaving the operation unfinished.
    fn run_operation<Fut>(&self, handle: OperationHandle, work: impl FnOnce(ApiImpl) -> Fut)
    where
        Fut: Future<Output = Outcome> + Send + 'static,
    {
        let api = self.clone();
        // The work outlives the request, so it runs under its own span, a
        // child of the request's: the stages nest in the request's trace
        // while the request span itself ends when the 202 is answered.
        let span = tracing::info_span!(
            "async_operation",
            sandbox_id = %handle.sandbox_id(),
            operation = ?handle.record().kind,
        );
        let work = tokio::spawn(operation::scope(
            handle.clone(),
            work(self.clone()).instrument(span.clone()),
        ));
        tokio::spawn(
            async move {
                let outcome = match work.await {
                    Ok(outcome) => outcome,
                    Err(error) => Err(ApiImpl::error(
                        500,
                        format!("the operation task failed: {error}"),
                    )),
                };
                let outcome = outcome
                    .map(drop)
                    .map_err(|error| (u16::try_from(error.code).unwrap_or(500), error.message));
                if let Err((_, message)) = &outcome {
                    warn!(sandbox_id = %handle.sandbox_id(), error = %message, "asynchronous operation failed");
                }
                api.operations.finish(&handle, outcome).await;
            }
            .instrument(span),
        );
    }

    /// Accepts a create: claims the sandbox id, records the operation and
    /// starts `work` on it.
    async fn accept_create<Fut>(
        &self,
        spec: CreateSpec,
        work: impl FnOnce(ApiImpl, CreateRoute) -> Fut,
    ) -> Accepted
    where
        Fut: Future<Output = Outcome> + Send + 'static,
    {
        let CreateSpec {
            template_id,
            resources,
            request_key,
            fingerprint,
        } = spec;
        let sandbox_id = match request_key.as_deref() {
            None => SandboxId::new(),
            Some(key) => match self.orchestrator.reserve_create(key, &fingerprint).await {
                Err(error) => return Accepted::Rejected(error.into()),
                Ok(CreateReservation::Reserved { sandbox_id }) => sandbox_id,
                Ok(CreateReservation::Launching { sandbox_id }) => {
                    match self.operations.handle(sandbox_id) {
                        Some(handle) => return Accepted::Operation(handle.record()),
                        None => {
                            return Accepted::Rejected(ApiImpl::error(
                                409,
                                format!(
                                    "sandbox {sandbox_id} operation Start conflicted with \
                                     another operation: create request {key} is already launching"
                                ),
                            ))
                        }
                    }
                }
                Ok(CreateReservation::Ready { sandbox_id }) => {
                    return match self.orchestrator.get_sandbox(&sandbox_id).await {
                        Ok(Some(metadata)) => Accepted::Ready(self.sandbox_model(metadata)),
                        Ok(None) => Accepted::Rejected(ApiImpl::error(
                            409,
                            format!(
                                "create request {key} is journaled ready but sandbox {sandbox_id} is gone"
                            ),
                        )),
                        Err(error) => Accepted::Rejected(error.into()),
                    };
                }
                Ok(CreateReservation::Failed {
                    sandbox_id,
                    message,
                }) => {
                    return Accepted::Rejected(orchestrator_rejection(
                        OrchestratorError::CreateRequestAlreadyFailed {
                            sandbox_id,
                            request_key: key.to_owned(),
                            message,
                        },
                    ))
                }
                Ok(CreateReservation::Conflict { sandbox_id, .. }) => {
                    return Accepted::Rejected(orchestrator_rejection(
                        OrchestratorError::CreateRequestShapeMismatch {
                            sandbox_id,
                            request_key: key.to_owned(),
                        },
                    ))
                }
            },
        };
        let handle = match self.operations.begin(NewOperation {
            sandbox_id,
            kind: OperationKind::Create,
            request_key: request_key.clone(),
            template_id,
            cpu_count: resources.cpu_count,
            memory_mib: resources.memory_mib,
            disk_size_mib: resources.disk_size_mib,
        }) {
            Begin::Existing(handle) => return Accepted::Operation(handle.record()),
            Begin::Started(handle) => handle,
        };
        self.operations.persist(&handle).await;
        let route = CreateRoute::Reserved {
            sandbox_id,
            journal_key: request_key,
        };
        self.run_operation(handle.clone(), |api| work(api, route));
        Accepted::Operation(handle.record())
    }

    /// `POST /sandboxes-cold?async=true`.
    pub(super) async fn accept_cold_create(
        &self,
        body: &models::NewColdSandbox,
    ) -> SandboxesColdPostResponse {
        let accepted = self.accept_cold(body).await;
        match accepted {
            Accepted::Operation(record) => {
                SandboxesColdPostResponse::Status202_TheOperationWasAccepted {
                    x_agentenv_sandbox_id: Some(record.sandbox_id.to_string()),
                    body: operation_model(&record),
                }
            }
            Accepted::Ready(sandbox) => {
                SandboxesColdPostResponse::Status201_TheSandboxWasCreatedSuccessfully {
                    x_agentenv_sandbox_id: Some(sandbox.sandbox_id.clone()),
                    body: sandbox,
                }
            }
            Accepted::Rejected(error) => match error.code {
                400 => SandboxesColdPostResponse::Status400_BadRequest(error),
                404 => SandboxesColdPostResponse::Status404_NotFound(error),
                409 => SandboxesColdPostResponse::Status409_Conflict(error),
                503 => SandboxesColdPostResponse::Status503_ManagedDrivesAreNotAvailableOnThisNode(
                    error,
                ),
                _ => SandboxesColdPostResponse::Status500_ServerError(error),
            },
        }
    }

    async fn accept_cold(&self, body: &models::NewColdSandbox) -> Accepted {
        let configured_repository =
            SnapshotRecord::configured_repository_identity(ConfigManager::global_config());
        if let Err(error) = validate_repository_identity(
            body.repository.as_deref(),
            configured_repository.as_deref(),
        )
        .and_then(|()| validate_create_metadata(body.metadata.as_ref()))
        {
            return reject_create(error);
        }
        let resources = match cold_start_resources(body) {
            Ok(resources) => resources,
            Err(error) => return reject_create(error),
        };
        let fingerprint = match serde_json::to_string(&("cold", body)) {
            Ok(fingerprint) => fingerprint,
            Err(error) => {
                return reject_create(ApiImpl::error(500, format!("fingerprint request: {error}")))
            }
        };
        let spec = CreateSpec {
            template_id: body.image.clone(),
            resources,
            request_key: body.request_id.clone(),
            fingerprint,
        };
        let body = body.clone();
        self.accept_create(spec, |api, route| async move {
            let response = api
                .create_cold_sandbox(&body, &route)
                .await
                .map_err(|()| ApiImpl::error(500, "create failed"))?;
            outcome_of_create!(response, SandboxesColdPostResponse)
        })
        .await
    }

    /// `POST /sandboxes?async=true`.
    pub(super) async fn accept_snapshot_create(
        &self,
        body: &models::NewSandbox,
    ) -> SandboxesPostResponse {
        let accepted = self.accept_snapshot(body).await;
        match accepted {
            Accepted::Operation(record) => {
                SandboxesPostResponse::Status202_TheOperationWasAccepted {
                    x_agentenv_sandbox_id: Some(record.sandbox_id.to_string()),
                    body: operation_model(&record),
                }
            }
            Accepted::Ready(sandbox) => {
                SandboxesPostResponse::Status201_TheSandboxWasCreatedSuccessfully {
                    x_agentenv_sandbox_id: Some(sandbox.sandbox_id.clone()),
                    body: sandbox,
                }
            }
            Accepted::Rejected(error) => match error.code {
                400 => SandboxesPostResponse::Status400_BadRequest(error),
                404 => SandboxesPostResponse::Status404_NotFound(error),
                409 => SandboxesPostResponse::Status409_Conflict(error),
                503 => {
                    SandboxesPostResponse::Status503_ManagedDrivesAreNotAvailableOnThisNode(error)
                }
                _ => SandboxesPostResponse::Status500_ServerError(error),
            },
        }
    }

    async fn accept_snapshot(&self, body: &models::NewSandbox) -> Accepted {
        let configured_repository =
            SnapshotRecord::configured_repository_identity(ConfigManager::global_config());
        if let Err(error) = validate_repository_identity(
            body.repository.as_deref(),
            configured_repository.as_deref(),
        )
        .and_then(|()| validate_create_metadata(body.metadata.as_ref()))
        {
            return reject_create(error);
        }
        let fingerprint = match serde_json::to_string(&("snapshot", body)) {
            Ok(fingerprint) => fingerprint,
            Err(error) => {
                return reject_create(ApiImpl::error(500, format!("fingerprint request: {error}")))
            }
        };
        let spec = CreateSpec {
            template_id: body.template_id.clone(),
            resources: SandboxResources {
                cpu_count: 0,
                memory_mib: 0,
                disk_size_mib: 0,
            },
            request_key: body.request_id.clone(),
            fingerprint,
        };
        let body = body.clone();
        self.accept_create(spec, |api, route| async move {
            let response = api
                .create_sandbox_from_snapshot(&body, body.attached_drives.as_deref(), false, &route)
                .await
                .map_err(|()| ApiImpl::error(500, "create failed"))?;
            outcome_of_create!(response, SandboxesPostResponse)
        })
        .await
    }

    /// Accepts a resume of the paused sandbox `metadata` describes.
    pub(super) async fn accept_resume(
        &self,
        sandbox_id: SandboxId,
        metadata: &SandboxMetadata,
        timeout: NewTimeout,
        requested: Option<HashMap<String, String>>,
        requested_metadata: Option<HashMap<String, String>>,
    ) -> Accepted {
        let handle = match self.operations.begin(NewOperation {
            sandbox_id,
            kind: OperationKind::Resume,
            request_key: None,
            template_id: metadata.snapshot_id.clone(),
            cpu_count: metadata.resources.cpu_count,
            memory_mib: metadata.resources.memory_mib,
            disk_size_mib: metadata.resources.disk_size_mib,
        }) {
            // A request that carries volume mounts or attribution labels is a
            // distinct claim, not a replay: joining the in-flight operation
            // would apply the earlier request's inputs and answer this one
            // with a result its mounts and labels never produced. Wait for the
            // operation, then run this request through the blocking path,
            // which re-checks mounts and applies the labels itself.
            Begin::Existing(handle) => {
                if requested.is_some() || requested_metadata.is_some() {
                    handle.finished().await;
                    return match resume_sandbox_with_volume_mounts(
                        self,
                        sandbox_id,
                        timeout,
                        requested,
                        requested_metadata,
                    )
                    .await
                    {
                        Ok(metadata) => Accepted::Ready(self.sandbox_model(metadata)),
                        Err(error) => Accepted::Rejected(error),
                    };
                }
                return Accepted::Operation(handle.record());
            }
            Begin::Started(handle) => handle,
        };
        self.operations.persist(&handle).await;
        self.run_operation(handle.clone(), |api| async move {
            operation::stage("resume");
            let metadata = resume_sandbox_with_volume_mounts(
                &api,
                sandbox_id,
                timeout,
                requested,
                requested_metadata,
            )
            .await?;
            Ok(api.sandbox_model(metadata))
        });
        Accepted::Operation(handle.record())
    }
}
