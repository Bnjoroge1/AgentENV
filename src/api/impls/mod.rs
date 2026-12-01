mod admin;
mod attached_drives;
pub(crate) mod auth;
mod drives;
pub(crate) mod image_build;
mod pagination;
mod sandbox;
mod snapshots;
mod storage;
mod template;
mod template_helpers;
mod template_rebuild;
mod volumes;

use std::sync::Arc;

use anyhow::Error as AnyhowError;
use async_trait::async_trait;

use super::proxy::{build_proxy_client, ProxyClient};
use crate::api_key::ApiKey;
use crate::image::ImageResolver;
use crate::observability::ObservabilityService;
use crate::orchestrator::Orchestrator;
use crate::repository::RepositoryError;
use crate::snapshot::SnapshotManager;
use crate::template::TemplateBuilder;
use crate::volume::VolumeManager;
use agentenv_http_server::{apis, models};

#[derive(Clone, Debug)]
pub struct Claims;

impl From<models::LogLevel> for crate::logging::LogLevel {
    fn from(level: models::LogLevel) -> Self {
        match level {
            models::LogLevel::Debug => Self::Debug,
            models::LogLevel::Info => Self::Info,
            models::LogLevel::Warn => Self::Warn,
            models::LogLevel::Error => Self::Error,
        }
    }
}

impl From<crate::logging::LogLevel> for models::LogLevel {
    fn from(level: crate::logging::LogLevel) -> Self {
        match level {
            crate::logging::LogLevel::Debug => Self::Debug,
            crate::logging::LogLevel::Info => Self::Info,
            crate::logging::LogLevel::Warn => Self::Warn,
            crate::logging::LogLevel::Error => Self::Error,
        }
    }
}

#[derive(Clone)]
pub struct ApiImpl {
    orchestrator: Arc<Orchestrator>,
    snapshot_manager: Arc<SnapshotManager>,
    template_builder: Arc<TemplateBuilder>,
    image_resolver: Arc<ImageResolver>,
    volume_manager: Arc<VolumeManager>,
    observability: Option<Arc<ObservabilityService>>,
    proxy_client: ProxyClient,
    sandbox_proxy_domains: Vec<String>,
    api_key: ApiKey,
    build_sessions: Arc<image_build::BuildSessions>,
    build_logs: crate::template::logs::BuildLogs,
    operations: Arc<crate::operation::OperationRegistry>,
}

impl ApiImpl {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        orchestrator: Arc<Orchestrator>,
        snapshot_manager: Arc<SnapshotManager>,
        template_builder: Arc<TemplateBuilder>,
        image_resolver: Arc<ImageResolver>,
        volume_manager: Arc<VolumeManager>,
        observability: Option<Arc<ObservabilityService>>,
        sandbox_proxy_domains: Vec<String>,
        api_key: ApiKey,
    ) -> Self {
        Self {
            orchestrator,
            snapshot_manager,
            template_builder,
            image_resolver,
            volume_manager,
            observability,
            proxy_client: build_proxy_client(),
            sandbox_proxy_domains,
            api_key,
            build_sessions: Arc::new(image_build::BuildSessions::default()),
            build_logs: Default::default(),
            operations: Arc::new(crate::operation::OperationRegistry::in_memory()),
        }
    }

    /// Keeps asynchronous operation records in `operations` instead of memory.
    pub fn with_operations(mut self, operations: Arc<crate::operation::OperationRegistry>) -> Self {
        self.operations = operations;
        self
    }

    pub(crate) fn orchestrator(&self) -> Arc<Orchestrator> {
        Arc::clone(&self.orchestrator)
    }

    pub(crate) fn proxy_client(&self) -> &ProxyClient {
        &self.proxy_client
    }

    pub(crate) fn sandbox_proxy_domains(&self) -> &[String] {
        &self.sandbox_proxy_domains
    }

    pub(crate) fn image_resolver(&self) -> Arc<ImageResolver> {
        Arc::clone(&self.image_resolver)
    }

    /// Protect every cache-owned commit a build's resolved image config needs
    /// until the build publishes or fails, so a concurrent image-cache
    /// maintenance pass cannot reclaim them.
    async fn hold_build_image_commits(
        &self,
        build_id: &str,
        image_config_path: &std::path::Path,
    ) -> Result<crate::image::cache::ImageCacheOperationHold, models::Error> {
        self.image_resolver
            .begin_build_image_hold(build_id, image_config_path)
            .await
            .map_err(|error| {
                Self::error(
                    500,
                    format!("protect in-flight build image commits: {error:#}"),
                )
            })
    }

    /// Returns the optional observability service backing node/admin
    /// observability endpoints. This is `None` when the server is configured
    /// with `observability.enabled = false`.
    pub(crate) fn observability(&self) -> Option<Arc<ObservabilityService>> {
        self.observability.as_ref().map(Arc::clone)
    }

    fn error(code: i32, message: impl Into<String>) -> models::Error {
        models::Error::new(code, message.into())
    }

    fn internal_error(err: &dyn std::error::Error) -> models::Error {
        let mut message = err.to_string();
        let mut current = err.source();
        while let Some(source) = current {
            let cause = source.to_string();
            if cause != message {
                message.push_str(": ");
                message.push_str(&cause);
            }
            current = source.source();
        }
        Self::error(500, message)
    }

    fn repository_error(err: &RepositoryError) -> models::Error {
        match err {
            RepositoryError::InvalidRequest { .. } => Self::error(400, err.to_string()),
            RepositoryError::SnapshotNotFound { .. }
            | RepositoryError::VolumeNotFound { .. }
            | RepositoryError::AliasNotFound { .. }
            | RepositoryError::ArtifactNotFound { .. }
            | RepositoryError::ManagedLayerNotFound { .. } => Self::error(404, err.to_string()),
            // A snapshot that exists but is still publishing (or failed to)
            // is a conflict with its state, not a malformed request.
            RepositoryError::AliasConflict { .. }
            | RepositoryError::VolumeNameConflict { .. }
            | RepositoryError::IntegrityMismatch { .. }
            | RepositoryError::SnapshotNotReady { .. } => Self::error(409, err.to_string()),
            RepositoryError::Unsupported { .. } => Self::error(500, err.to_string()),
            RepositoryError::StoreUnavailable { .. } | RepositoryError::Backend { .. } => {
                Self::internal_error(err)
            }
        }
    }

    fn snapshot_manager_error(err: &AnyhowError) -> models::Error {
        if let Some(repo_err) = err
            .chain()
            .find_map(|e| e.downcast_ref::<RepositoryError>())
        {
            Self::repository_error(repo_err)
        } else {
            Self::internal_error(err.as_ref())
        }
    }

    /// Maps repository errors produced by build/publish flows to a client-facing
    /// error. `AliasConflict`, `InvalidRequest`, and `IntegrityMismatch` are
    /// treated as client-side input problems and returned as 400; any other
    /// variant falls back to `None` so the caller can choose a 500 default.
    fn bad_request_for_repository_build_error(err: &RepositoryError) -> Option<models::Error> {
        match err {
            RepositoryError::InvalidRequest { .. }
            | RepositoryError::AliasConflict { .. }
            | RepositoryError::IntegrityMismatch { .. } => Some(Self::error(400, err.to_string())),
            _ => None,
        }
    }

    /// Dispatches a built-up `models::Error` into either a 400 or 500 response
    /// variant based on its `code`. Keeps build/publish endpoints consistent
    /// across templates and snapshots.
    fn client_or_server_response<R>(
        err: models::Error,
        bad_request: impl FnOnce(models::Error) -> R,
        server_error: impl FnOnce(models::Error) -> R,
    ) -> R {
        if err.code == 400 {
            bad_request(err)
        } else {
            server_error(err)
        }
    }

    /// Map an attached-drive resolution error onto the sandbox-create response
    /// that carries the same status.
    ///
    /// The error already holds the intended code (`DriveError::status_code`:
    /// 400/404/409/503/500), so collapsing everything that is not 400 into the
    /// 500 variant answered an unknown drive with HTTP 500 while the body said
    /// `{"code":404}`.
    fn attached_drive_response<R>(
        err: models::Error,
        bad_request: impl FnOnce(models::Error) -> R,
        not_found: impl FnOnce(models::Error) -> R,
        conflict: impl FnOnce(models::Error) -> R,
        unavailable: impl FnOnce(models::Error) -> R,
        server_error: impl FnOnce(models::Error) -> R,
    ) -> R {
        match err.code {
            400 => bad_request(err),
            404 => not_found(err),
            409 => conflict(err),
            503 => unavailable(err),
            _ => server_error(err),
        }
    }
}

#[async_trait]
impl apis::ErrorHandler<()> for ApiImpl {}

#[async_trait]
impl apis::default::Default<()> for ApiImpl {
    async fn health_get(
        &self,
        _method: &http::Method,
        _host: &headers::Host,
        _cookies: &axum_extra::extract::CookieJar,
    ) -> Result<apis::default::HealthGetResponse, ()> {
        Ok(apis::default::HealthGetResponse::Status204_TheServiceIsHealthy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Route an error with `code` and return which response variant received it.
    fn route(code: i32) -> &'static str {
        ApiImpl::attached_drive_response(
            models::Error::new(code, "drive error".to_owned()),
            |_| "400",
            |_| "404",
            |_| "409",
            |_| "503",
            |_| "500",
        )
    }

    // An unknown drive used to answer HTTP 500 with `{"code":404}` in the body
    // because every non-400 resolution error was collapsed into the 500 variant.
    #[test]
    fn attached_drive_errors_reach_the_response_that_carries_their_status() {
        assert_eq!(route(400), "400");
        assert_eq!(route(404), "404");
        assert_eq!(route(409), "409");
        assert_eq!(route(503), "503");
    }

    #[test]
    fn attached_drive_errors_with_any_other_code_are_server_errors() {
        assert_eq!(route(500), "500");
        assert_eq!(route(418), "500");
    }
}
