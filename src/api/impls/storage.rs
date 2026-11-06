use std::path::Path;

use async_trait::async_trait;
use axum_extra::extract::CookieJar;
use headers::Host;
use http::Method;

use agentenv_http_server::apis::storage::*;
use agentenv_http_server::models;
use agentenv_http_server::types::Nullable;

use crate::repository::{RepositoryError, StorageHealthReport, StorageHealthStatus};
use crate::volume::gc::{self, StorageGcReport};

use super::ApiImpl;

/// Counts volume publications waiting to be flushed to the shared store.
///
/// Pending publications are host-local `*.json` records under the volumes
/// root's `pending` directory; a missing or unreadable directory means nothing
/// is queued.
fn pending_publish_count(pending_dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(pending_dir) else {
        return 0;
    };
    entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|file_type| file_type.is_file()))
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.ends_with(".json"))
        })
        .count() as u64
}

fn storage_health_model(report: StorageHealthReport, pending_dir: &Path) -> models::StorageHealth {
    let mut health = models::StorageHealth::new(
        report.fallback_configured,
        pending_publish_count(pending_dir),
    );
    health.primary = Some(match report.primary {
        Some(StorageHealthStatus::Up) => Nullable::Present("up".to_owned()),
        Some(StorageHealthStatus::Degraded) => Nullable::Present("degraded".to_owned()),
        Some(StorageHealthStatus::Down) => Nullable::Present("down".to_owned()),
        None => Nullable::Null,
    });
    health.breaker_open_until = Some(
        report
            .breaker_open_until_ms
            .filter(|open_until| *open_until > 0)
            .map_or(Nullable::Null, Nullable::Present),
    );
    health.last_error = Some(match report.last_error {
        Some(last_error) => Nullable::Present(last_error),
        None => Nullable::Null,
    });
    health
}

impl From<StorageGcReport> for models::StorageGcReport {
    fn from(report: StorageGcReport) -> Self {
        models::StorageGcReport {
            marked_layers: report.marked_layers,
            unreferenced_layers: report.unreferenced_layers,
            deleted_layers: report.deleted_layers,
            deleted_volumes: report.deleted_volumes,
            bytes_freed: report.bytes_freed,
            lease_held: report.lease_held,
        }
    }
}

fn gc_error_response(error: &RepositoryError) -> (i32, models::Error) {
    if matches!(error, RepositoryError::InvalidRequest { .. }) {
        (400, ApiImpl::error(400, error.to_string()))
    } else {
        (500, ApiImpl::error(500, error.to_string()))
    }
}

#[async_trait]
impl Storage<()> for ApiImpl {
    type Claims = super::Claims;

    async fn storage_health_get(
        &self,
        _method: &Method,
        _host: &Host,
        _cookies: &CookieJar,
        _claims: &Self::Claims,
    ) -> Result<StorageHealthGetResponse, ()> {
        let report = self.snapshot_manager.repository().storage_health();
        Ok(
            StorageHealthGetResponse::Status200_SuccessfullyRetrievedStorageHealth(
                storage_health_model(report, &self.volume_manager.pending_dir()),
            ),
        )
    }

    async fn storage_gc_post(
        &self,
        _method: &Method,
        _host: &Host,
        _cookies: &CookieJar,
        _claims: &Self::Claims,
        body: &models::StorageGcRequest,
    ) -> Result<StorageGcPostResponse, ()> {
        // Host-local pending publications have objects in flight that the
        // store cannot see yet; never sweep them.
        let pins = self.volume_manager.gc_pins().await;
        match gc::run(
            self.snapshot_manager.repository().as_ref(),
            &pins,
            body.grace_secs,
            body.dry_run.unwrap_or_default(),
            gc::now_unix_ms(),
        )
        .await
        {
            Ok(report) => Ok(
                StorageGcPostResponse::Status200_SuccessfullyRanStorageGarbageCollection(
                    report.into(),
                ),
            ),
            Err(error) => {
                let (code, error) = gc_error_response(&error);
                match code {
                    400 => Ok(StorageGcPostResponse::Status400_BadRequest(error)),
                    _ => Ok(StorageGcPostResponse::Status500_ServerError(error)),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{pending_publish_count, storage_health_model};
    use crate::repository::{StorageHealthReport, StorageHealthStatus};

    #[test]
    fn pending_publish_count_reads_only_pending_json_files() {
        let temp = tempfile::tempdir().expect("tempdir");
        let pending = temp.path().join("volumes/pending");
        assert_eq!(pending_publish_count(&pending), 0);
        std::fs::create_dir_all(&pending).unwrap();
        std::fs::write(pending.join("vol_a.json"), b"{}").unwrap();
        std::fs::write(pending.join("vol_b.json"), b"{}").unwrap();
        std::fs::write(pending.join("vol_a.layers"), b"").unwrap();
        std::fs::create_dir_all(pending.join("vol_c.layers")).unwrap();
        assert_eq!(pending_publish_count(&pending), 2);
    }

    #[test]
    fn storage_health_reports_breaker_and_pending_state() {
        let temp = tempfile::tempdir().expect("tempdir");
        let pending = temp.path().join("pending");
        std::fs::create_dir_all(&pending).unwrap();
        std::fs::write(pending.join("vol_a.json"), b"{}").unwrap();

        let report = StorageHealthReport {
            primary: Some(StorageHealthStatus::Down),
            fallback_configured: true,
            breaker_open_until_ms: Some(42),
            last_error: Some("connection refused".to_owned()),
            pending_publishes: 0,
        };
        let model = storage_health_model(report, &pending);
        assert_eq!(
            serde_json::to_value(&model).unwrap(),
            serde_json::json!({
                "primary": "down",
                "fallbackConfigured": true,
                "breakerOpenUntil": 42,
                "lastError": "connection refused",
                "pendingPublishes": 1
            })
        );

        // A local backend has no remote store and nothing queued.
        let model = storage_health_model(StorageHealthReport::default(), &pending);
        let value = serde_json::to_value(&model).unwrap();
        assert_eq!(value["primary"], serde_json::Value::Null);
        assert!(!value["fallbackConfigured"].as_bool().unwrap());
        assert_eq!(value["breakerOpenUntil"], serde_json::Value::Null);
        assert_eq!(value["lastError"], serde_json::Value::Null);
    }
}
