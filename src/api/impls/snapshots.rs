use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use axum_extra::extract::CookieJar;
use headers::Host;
use http::Method;

use agentenv_http_server::apis::snapshots::*;
use agentenv_http_server::models;

use crate::cfg::ConfigManager;
use crate::snapshot::{SnapshotId, SnapshotRecord, SnapshotSource};

use super::pagination::PaginationCursor;
use super::template_helpers::RecordIdentity;
use super::ApiImpl;

impl From<SnapshotRecord> for models::SnapshotInfo {
    fn from(record: SnapshotRecord) -> Self {
        let repository =
            SnapshotRecord::configured_repository_identity(ConfigManager::global_config());
        snapshot_info_from_record(record, repository)
    }
}

fn snapshot_info_from_record(
    record: SnapshotRecord,
    repository: Option<String>,
) -> models::SnapshotInfo {
    let identity = RecordIdentity::of(&record, ConfigManager::global_config());
    let snapshot_id = record.id.to_string();
    let image_ref = record.published_rootfs_image_ref().map(str::to_owned);
    // A commit is the terminal truth; `publication` carries progress and the
    // failure message while the record is still pending.
    let (status, error) = if record.committed.is_some() {
        (models::SnapshotStatus::Ready, None)
    } else {
        match record.publication.as_ref() {
            Some(publication) => match publication.status {
                crate::snapshot::SnapshotPublicationStatus::Publishing => {
                    (models::SnapshotStatus::Publishing, None)
                }
                crate::snapshot::SnapshotPublicationStatus::Failed => {
                    (models::SnapshotStatus::Failed, publication.error.clone())
                }
                crate::snapshot::SnapshotPublicationStatus::Ready => {
                    (models::SnapshotStatus::Ready, None)
                }
            },
            None => (models::SnapshotStatus::Ready, None),
        }
    };
    let names = if let Some(alias) = record.alias {
        vec![alias.to_string()]
    } else {
        vec![]
    };
    let source_sandbox_id = match record.source {
        SnapshotSource::Sandbox {
            source_sandbox_id, ..
        } => Some(source_sandbox_id),
        SnapshotSource::Template { .. } => None,
    };
    models::SnapshotInfo {
        snapshot_id,
        names,
        cpu_count: record.resources.cpu_count,
        memory_mb: record.resources.memory_mib,
        disk_size_mb: record.resources.disk_size_mib,
        created_at: chrono::DateTime::<chrono::Utc>::from(system_time_from_unix_ms(
            record.created_at_unix_ms,
        )),
        updated_at: chrono::DateTime::<chrono::Utc>::from(system_time_from_unix_ms(
            record.updated_at_unix_ms,
        )),
        image_ref,
        repository,
        source_sandbox_id,
        status,
        error,
        kernel_version: identity.kernel_version,
        kernel_deps_version: identity.kernel_deps_version,
        kernel_image_digest: identity.kernel_image_digest,
        kernel_is_default: identity.kernel_is_default,
        build_source: identity.build_source,
        bytes_uploaded: None,
        bytes_total: None,
    }
}

fn system_time_from_unix_ms(unix_ms: i64) -> SystemTime {
    if unix_ms >= 0 {
        UNIX_EPOCH + Duration::from_millis(unix_ms as u64)
    } else {
        UNIX_EPOCH - Duration::from_millis(unix_ms.unsigned_abs())
    }
}

impl ApiImpl {
    /// A record as clients see it, with the upload count of a publication this
    /// node ran.
    pub(crate) fn snapshot_info(&self, record: SnapshotRecord) -> models::SnapshotInfo {
        let progress = self.snapshot_manager.publication_progress(&record.id);
        let mut info = models::SnapshotInfo::from(record);
        if let Some((uploaded, total)) = progress {
            info.bytes_uploaded = i64::try_from(uploaded).ok();
            info.bytes_total = i64::try_from(total).ok();
        }
        info
    }
}

#[async_trait]
impl Snapshots<()> for ApiImpl {
    type Claims = super::Claims;

    async fn snapshots_get(
        &self,
        _method: &Method,
        _host: &Host,
        _cookies: &CookieJar,
        _claims: &Self::Claims,
        query_params: &models::SnapshotsGetQueryParams,
    ) -> Result<SnapshotsGetResponse, ()> {
        let cursor = match query_params.next_token.as_deref() {
            Some(token) => match PaginationCursor::<SnapshotId>::parse(token) {
                Ok(cursor) if cursor.is_descending() => cursor,
                Ok(_) => {
                    return Ok(SnapshotsGetResponse::Status400_BadRequest(Self::error(
                        400,
                        "next token was issued for a different sort order".to_string(),
                    )));
                }
                Err(err) => {
                    return Ok(SnapshotsGetResponse::Status400_BadRequest(Self::error(
                        400,
                        format!("invalid next token: {}", err),
                    )));
                }
            },
            None => PaginationCursor::new_descending(SystemTime::now(), SnapshotId::max()),
        };

        let summaries = match self
            .snapshot_manager
            .list(crate::snapshot::SnapshotListFilter::sandbox_snapshots(
                query_params.sandbox_id.clone(),
                query_params.name.clone(),
            ))
            .await
        {
            Ok(summaries) => summaries,
            Err(err) => {
                return Ok(SnapshotsGetResponse::Status500_ServerError(
                    Self::snapshot_manager_error(&err),
                ));
            }
        };

        let page = cursor.paginate_sorted(
            summaries,
            query_params.limit,
            |record, cursor| {
                PaginationCursor::compare_desc(
                    system_time_from_unix_ms(record.created_at_unix_ms),
                    &record.id,
                    cursor.time(),
                    cursor.value(),
                )
            },
            |record| {
                PaginationCursor::new_descending(
                    system_time_from_unix_ms(record.created_at_unix_ms),
                    record.id.clone(),
                )
            },
        );

        Ok(
            SnapshotsGetResponse::Status200_SuccessfullyReturnedSnapshots {
                body: page
                    .items
                    .into_iter()
                    .map(|record| self.snapshot_info(record))
                    .collect(),
                x_next_token: page.next_token,
            },
        )
    }

    async fn snapshots_snapshot_id_delete(
        &self,
        _method: &Method,
        _host: &Host,
        _cookies: &CookieJar,
        _claims: &Self::Claims,
        path_params: &models::SnapshotsSnapshotIdDeletePathParams,
    ) -> Result<SnapshotsSnapshotIdDeleteResponse, ()> {
        // Mirror the scoping of the get/list endpoints: only sandbox-sourced
        // snapshots are exposed here. Template records must be deleted through
        // the template APIs instead.
        let record = match self.snapshot_manager.get(&path_params.snapshot_id).await {
            Ok(Some(record)) if matches!(record.source, SnapshotSource::Sandbox { .. }) => record,
            Ok(_) => {
                return Ok(SnapshotsSnapshotIdDeleteResponse::Status404_NotFound(
                    Self::error(
                        404,
                        format!("snapshot '{}' not found", path_params.snapshot_id),
                    ),
                ))
            }
            Err(err) => {
                return Ok(SnapshotsSnapshotIdDeleteResponse::Status500_ServerError(
                    Self::snapshot_manager_error(&err),
                ))
            }
        };

        match self.snapshot_manager.delete(record.id.to_string()).await {
            Ok(()) => {
                Ok(SnapshotsSnapshotIdDeleteResponse::Status204_TheSnapshotWasDeletedSuccessfully)
            }
            Err(err) => Ok(SnapshotsSnapshotIdDeleteResponse::Status500_ServerError(
                Self::snapshot_manager_error(&err),
            )),
        }
    }

    async fn snapshots_snapshot_id_get(
        &self,
        _method: &Method,
        _host: &Host,
        _cookies: &CookieJar,
        _claims: &Self::Claims,
        path_params: &models::SnapshotsSnapshotIdGetPathParams,
    ) -> Result<SnapshotsSnapshotIdGetResponse, ()> {
        match self.snapshot_manager.get(&path_params.snapshot_id).await {
            // Scope this endpoint to sandbox-sourced snapshots so it stays
            // consistent with the list API, which only exposes
            // `SnapshotSourceKind::Sandbox` records. Template records are
            // surfaced through the template APIs instead.
            Ok(Some(record)) if matches!(record.source, SnapshotSource::Sandbox { .. }) => Ok(
                SnapshotsSnapshotIdGetResponse::Status200_SuccessfullyReturnedTheSnapshot(
                    self.snapshot_info(record),
                ),
            ),
            Ok(_) => Ok(SnapshotsSnapshotIdGetResponse::Status404_NotFound(
                Self::error(
                    404,
                    format!("snapshot '{}' not found", path_params.snapshot_id),
                ),
            )),
            Err(err) => Ok(SnapshotsSnapshotIdGetResponse::Status500_ServerError(
                Self::snapshot_manager_error(&err),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::{
        rootfs_snapshot_image_tag, CommittedSnapshot, PersistedDiskImagePublication,
    };

    #[test]
    fn snapshot_info_includes_published_rootfs_image_ref() {
        let mut record = SnapshotRecord::mock_ready(CommittedSnapshot::mock());
        let tag = rootfs_snapshot_image_tag(&record.id);
        let expected = format!("registry.example/ns/app:{tag}");
        record.committed.as_mut().unwrap().disk_publications =
            vec![PersistedDiskImagePublication {
                image_ref: expected.clone(),
                tag,
                manifest_digest: "sha256:manifest".to_string(),
                repo_blob_url: "https://registry.example/v2/ns/app/blobs".to_string(),
            }];

        let info = models::SnapshotInfo::from(record);

        assert_eq!(info.image_ref.as_deref(), Some(expected.as_str()));
    }

    #[test]
    fn snapshot_info_omits_image_ref_without_publication() {
        let record = SnapshotRecord::mock_ready(CommittedSnapshot::mock());

        let info = models::SnapshotInfo::from(record);

        assert_eq!(info.image_ref, None);
        let serialized = serde_json::to_value(&info).expect("serialize SnapshotInfo");
        assert!(serialized.get("imageRef").is_none());
    }

    #[test]
    fn snapshot_info_includes_repository_and_source_sandbox_id() {
        let mut record = SnapshotRecord::mock_ready(CommittedSnapshot::mock());
        record.source = SnapshotSource::Sandbox {
            source_sandbox_id: "sandbox-123".to_string(),
            source_sandbox_metadata: None,
        };

        let info = snapshot_info_from_record(record, Some("oss:bucket/prefix".to_string()));

        assert_eq!(info.repository.as_deref(), Some("oss:bucket/prefix"));
        assert_eq!(info.source_sandbox_id.as_deref(), Some("sandbox-123"));
        let serialized = serde_json::to_value(&info).expect("serialize SnapshotInfo");
        assert_eq!(serialized["repository"].as_str(), Some("oss:bucket/prefix"));
        assert_eq!(serialized["sourceSandboxID"].as_str(), Some("sandbox-123"));
    }

    #[test]
    fn snapshot_info_omits_repository_and_template_source_sandbox_id() {
        let record = SnapshotRecord::mock_ready(CommittedSnapshot::mock());

        let info = snapshot_info_from_record(record, None);

        assert_eq!(info.repository, None);
        assert_eq!(info.source_sandbox_id, None);
        let serialized = serde_json::to_value(&info).expect("serialize SnapshotInfo");
        assert!(serialized.get("repository").is_none());
        assert!(serialized.get("sourceSandboxID").is_none());
    }

    #[test]
    fn snapshot_info_from_template_record_omits_source_sandbox_id() {
        let record = SnapshotRecord::mock_ready(CommittedSnapshot::mock());

        let info = models::SnapshotInfo::from(record);

        assert_eq!(info.source_sandbox_id, None);
        let serialized = serde_json::to_value(&info).expect("serialize SnapshotInfo");
        assert!(serialized.get("sourceSandboxID").is_none());
    }

    #[test]
    fn snapshot_info_from_record_uses_configured_repository_identity() {
        let record = SnapshotRecord::mock_ready(CommittedSnapshot::mock());
        let expected =
            SnapshotRecord::configured_repository_identity(ConfigManager::global_config());

        let info = models::SnapshotInfo::from(record);

        assert_eq!(info.repository, expected);
    }

    #[test]
    fn snapshot_info_returns_kernel_identity_and_build_source() {
        let mut committed = CommittedSnapshot::mock();
        committed.runtime_versions = crate::snapshot::SnapshotRuntimeVersions::new(
            "6.18.0-preloop3".to_string(),
            "1.16.1".to_string(),
            "0.2.0".to_string(),
            "0.1.0".to_string(),
        )
        .with_kernel_identity(
            Some("6.18.0-preloop3".to_string()),
            Some(format!("sha256:{}", "a".repeat(64))),
        );
        committed.build_source = Some(crate::snapshot::TemplateBuildSource::Template {
            template_id: SnapshotId::generate(),
            recipe: None,
        });
        let record = SnapshotRecord::mock_ready(committed);

        let serialized = serde_json::to_value(snapshot_info_from_record(record, None)).unwrap();

        assert_eq!(serialized["kernelVersion"], "6.18.0-preloop3");
        assert_eq!(serialized["kernelDepsVersion"], "6.18.0-preloop3");
        assert_eq!(
            serialized["kernelImageDigest"],
            format!("sha256:{}", "a".repeat(64))
        );
        assert_eq!(serialized["buildSource"]["kind"], "template");
        assert!(serialized["buildSource"]["baseTemplateID"].is_string());
    }

    #[test]
    fn snapshot_info_reports_legacy_kernel_identity_as_null() {
        let mut committed = CommittedSnapshot::mock();
        committed.runtime_versions.kernel_version = "unknown".to_string();
        let record = SnapshotRecord::mock_ready(committed);

        let serialized = serde_json::to_value(snapshot_info_from_record(record, None)).unwrap();

        for field in [
            "kernelVersion",
            "kernelDepsVersion",
            "kernelImageDigest",
            "kernelIsDefault",
            "buildSource",
        ] {
            assert_eq!(serialized[field], serde_json::Value::Null, "{field}");
        }
    }
}
